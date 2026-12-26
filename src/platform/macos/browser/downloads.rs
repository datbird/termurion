//! macOS `WKDownloadDelegate`, HTTP authentication challenges, certificate failure handling,
//! cookie/data clearing, and download progress KVO for `WKWebView`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use core_foundation::base::TCFType;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_foundation::{
    NSData, NSDate, NSDictionary, NSError, NSHTTPURLResponse, NSKeyValueChangeKey,
    NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration, NSOperationQueue,
    NSProgress, NSSet, NSString, NSURL, NSURLAuthenticationChallenge,
    NSURLAuthenticationMethodHTTPBasic, NSURLAuthenticationMethodHTTPDigest,
    NSURLAuthenticationMethodNTLM, NSURLAuthenticationMethodServerTrust, NSURLCredential,
    NSURLCredentialPersistence, NSURLProtectionSpaceHTTPProxy, NSURLProtectionSpaceHTTPSProxy,
    NSURLRequest, NSURLResponse, NSURLSessionAuthChallengeDisposition, NSUTF8StringEncoding,
};
use objc2_web_kit::{
    WKDownload, WKDownloadDelegate, WKDownloadRedirectPolicy, WKWebsiteDataStore,
    WKWebsiteDataTypeCookies,
};
use security_framework::trust::SecTrust;

use super::{Inner, Poster, store};
use crate::webhost::{self, Event};

const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(250);
const KVO_PROGRESS_KEYS: [&str; 2] = ["completedUnitCount", "totalUnitCount"];

/// Minimum 250 ms rate limit per download for `Event::DownloadProgress`.
pub struct ProgressThrottle {
    last: Option<Instant>,
    pub expected_total: Option<u64>,
    stopped: bool,
}

impl ProgressThrottle {
    pub fn new(expected_total: Option<u64>) -> Self {
        Self {
            last: None,
            expected_total,
            stopped: false,
        }
    }

    pub fn should_emit(&mut self, now: Instant) -> bool {
        if self.stopped {
            return false;
        }
        if self
            .last
            .is_some_and(|t| now.saturating_duration_since(t) < PROGRESS_MIN_INTERVAL)
        {
            return false;
        }
        self.last = Some(now);
        true
    }

    pub fn stop(&mut self) {
        self.stopped = true;
    }
}

pub struct ProgressIvars {
    poster: Poster,
    id: u64,
    state: Arc<Mutex<ProgressThrottle>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "TermurionDownloadKvoObserver"]
    #[ivars = ProgressIvars]
    pub struct DownloadKvoObserver;

    unsafe impl NSObjectProtocol for DownloadKvoObserver {}

    impl DownloadKvoObserver {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        unsafe fn observe_value(
            &self,
            _key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            let Some(progress) = object.and_then(|o| o.downcast_ref::<NSProgress>()) else {
                return;
            };
            let ivars = self.ivars();
            let received = u64::try_from(progress.completedUnitCount()).unwrap_or(0);
            let total_raw = u64::try_from(progress.totalUnitCount())
                .ok()
                .filter(|&t| t > 0);
            let total = {
                let Ok(mut st) = ivars.state.lock() else {
                    return;
                };
                if !st.should_emit(Instant::now()) {
                    return;
                }
                total_raw.or(st.expected_total)
            };
            ivars.poster.post(Event::DownloadProgress {
                view: ivars.poster.view,
                id: ivars.id,
                received,
                total,
            });
        }
    }
);

impl DownloadKvoObserver {
    fn new(poster: Poster, id: u64, state: Arc<Mutex<ProgressThrottle>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ProgressIvars { poster, id, state });
        unsafe { msg_send![super(this), init] }
    }
}

pub struct DelegateIvars {
    inner: Weak<RefCell<Inner>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionDownloadDelegate"]
    #[ivars = DelegateIvars]
    pub struct DownloadDelegate;

    unsafe impl NSObjectProtocol for DownloadDelegate {}

    unsafe impl WKDownloadDelegate for DownloadDelegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        unsafe fn decide_destination(
            &self,
            download: &WKDownload,
            response: &NSURLResponse,
            _suggested_filename: &NSString,
            completion_handler: &block2::DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                completion_handler.call((std::ptr::null_mut(),));
                return;
            };
            on_decide_destination(&inner_rc, download, response, completion_handler);
        }

        #[unsafe(method(download:willPerformHTTPRedirection:newRequest:decisionHandler:))]
        unsafe fn will_perform_redirect(
            &self,
            _download: &WKDownload,
            _response: &NSHTTPURLResponse,
            request: &NSURLRequest,
            decision_handler: &block2::DynBlock<dyn Fn(WKDownloadRedirectPolicy)>,
        ) {
            let allow = request
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .is_some_and(|uri| {
                    let scheme = webhost::scheme_of(&uri);
                    scheme == "http" || scheme == "https"
                });
            let policy = if allow {
                WKDownloadRedirectPolicy::Allow
            } else {
                WKDownloadRedirectPolicy::Cancel
            };
            decision_handler.call((policy,));
        }

        #[unsafe(method(download:didReceiveAuthenticationChallenge:completionHandler:))]
        unsafe fn did_receive_auth_challenge(
            &self,
            _download: &WKDownload,
            challenge: &NSURLAuthenticationChallenge,
            completion_handler: &block2::DynBlock<
                dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential),
            >,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                completion_handler.call((
                    NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                    std::ptr::null_mut(),
                ));
                return;
            };
            handle_auth_challenge(&inner_rc, challenge, completion_handler, false);
        }

        #[unsafe(method(downloadDidFinish:))]
        unsafe fn download_did_finish(&self, download: &WKDownload) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            on_download_finished(&inner_rc, download);
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        unsafe fn download_did_fail(
            &self,
            download: &WKDownload,
            _error: &NSError,
            _resume_data: Option<&NSData>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            on_download_failed(&inner_rc, download);
        }
    }
);

impl DownloadDelegate {
    fn new(mtm: MainThreadMarker, inner: Weak<RefCell<Inner>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { inner });
        unsafe { msg_send![super(this), init] }
    }
}

pub struct StartingDownload {
    pub download: Retained<WKDownload>,
    pub delegate: Retained<DownloadDelegate>,
    pub source_url: Option<String>,
    pub page_url: Option<String>,
}

pub struct PendingDownload {
    pub download: Retained<WKDownload>,
    pub delegate: Retained<DownloadDelegate>,
    pub handler: RcBlock<dyn Fn(*mut NSURL)>,
    pub url: String,
    pub total: Option<u64>,
    pub page_url: Option<String>,
}

pub struct ActiveDownload {
    pub download: Retained<WKDownload>,
    pub delegate: Retained<DownloadDelegate>,
    pub progress: Retained<NSProgress>,
    pub kvo: Retained<DownloadKvoObserver>,
    pub kvo_state: Arc<Mutex<ProgressThrottle>>,
    pub dest_path: PathBuf,
    pub url: String,
    pub page_url: Option<String>,
}

impl ActiveDownload {
    fn cleanup_kvo(&self) {
        if let Ok(mut st) = self.kvo_state.lock() {
            st.stop();
        }
        let prog_obj: &NSObject = self.progress.as_ref();
        let kvo_obj: &NSObject = self.kvo.as_ref();
        for key in KVO_PROGRESS_KEYS {
            unsafe {
                prog_obj.removeObserver_forKeyPath_context(
                    kvo_obj,
                    &NSString::from_str(key),
                    std::ptr::null_mut(),
                );
            }
        }
    }
}

pub struct PendingAuth {
    pub handler: RcBlock<dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential)>,
    /// Asked for the page, not a download: only then does a refusal describe the page's load.
    pub for_page: bool,
}

pub struct PendingTrust {
    pub handler: RcBlock<dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential)>,
    pub for_page: bool,
}

pub struct ShutdownDrain {
    starting: Vec<StartingDownload>,
    pending_dl_refusals: Vec<Box<dyn FnOnce()>>,
    active_downloads: Vec<ActiveDownload>,
    auth_refusals: Vec<Box<dyn FnOnce()>>,
    trust_refusals: Vec<Box<dyn FnOnce()>>,
}

pub fn drain_shutdown(inner: &Rc<RefCell<Inner>>) -> ShutdownDrain {
    let mut i = inner.borrow_mut();
    let starting: Vec<StartingDownload> = i.dl_starting.drain().map(|(_, s)| s).collect();
    let pending_dl_refusals = i.held_downloads.drain_refusals();
    i.dl_active_by_ptr.clear();
    let active_downloads: Vec<ActiveDownload> = i.dl_active.drain().map(|(_, a)| a).collect();
    let auth_refusals = i.held_auths.drain_refusals();
    let trust_refusals = i.held_trust.drain_refusals();
    ShutdownDrain {
        starting,
        pending_dl_refusals,
        active_downloads,
        auth_refusals,
        trust_refusals,
    }
}

pub fn finish_shutdown(drain: ShutdownDrain) {
    for refuse in drain.pending_dl_refusals {
        refuse();
    }
    for s in drain.starting {
        unsafe {
            s.download.setDelegate(None);
            s.download.cancel(None);
        }
    }
    for active in drain.active_downloads {
        active.cleanup_kvo();
        unsafe {
            active.download.setDelegate(None);
            active.download.cancel(None);
        }
    }
    for refuse in drain.auth_refusals {
        refuse();
    }
    for refuse in drain.trust_refusals {
        refuse();
    }
}

pub fn handle_became_download(
    inner: &Rc<RefCell<Inner>>,
    download: &WKDownload,
    source_url: Option<String>,
    page_url: Option<String>,
) {
    let Some(mtm) = MainThreadMarker::new() else {
        unsafe { download.cancel(None) };
        return;
    };
    let enabled = {
        inner.borrow().setup.downloads
    };
    if !enabled {
        unsafe { download.cancel(None) };
        return;
    }
    let dl_key = download as *const WKDownload as usize;
    let delegate = DownloadDelegate::new(mtm, Rc::downgrade(inner));
    let retained_dl: Retained<WKDownload> = unsafe { Retained::retain(download as *const WKDownload as *mut WKDownload) }
        .expect("WKDownload retain");
    {
        let mut i = inner.borrow_mut();
        i.dl_starting.insert(
            dl_key,
            StartingDownload {
                download: retained_dl,
                delegate: delegate.clone(),
                source_url,
                page_url,
            },
        );
    }
    let proto: &ProtocolObject<dyn WKDownloadDelegate> = ProtocolObject::from_ref(&*delegate);
    unsafe { download.setDelegate(Some(proto)) };
}

fn on_decide_destination(
    inner: &Rc<RefCell<Inner>>,
    download: &WKDownload,
    response: &NSURLResponse,
    completion_handler: &block2::DynBlock<dyn Fn(*mut NSURL)>,
) {
    let dl_key = download as *const WKDownload as usize;
    let resp_url = response
        .URL()
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string());
    let orig_url = unsafe { download.originalRequest() }
        .and_then(|r| r.URL())
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string());
    let total = u64::try_from(response.expectedContentLength()).ok();
    let block = completion_handler.copy();

    enum Outcome {
        NoStarting,
        Refuse(Option<Retained<WKDownload>>, Option<(Poster, Event)>),
        Hold(Poster, Event),
    }

    let outcome = {
        let mut i = inner.borrow_mut();
        let starting = i.dl_starting.remove(&dl_key);
        match starting {
            None => Outcome::NoStarting,
            Some(starting) if !i.setup.downloads => Outcome::Refuse(Some(starting.download), None),
            Some(starting) if store::macos_version() < (11, 3) => Outcome::Refuse(
                Some(starting.download),
                Some((i.poster.clone(), Event::DownloadRefused { view: i.id })),
            ),
            Some(starting) => {
                let pending_count = i.held_downloads.len() + i.dl_active.len();
                if !i.dl_limit.allow(Instant::now(), pending_count) {
                    Outcome::Refuse(
                        Some(starting.download),
                        Some((i.poster.clone(), Event::DownloadRefused { view: i.id })),
                    )
                } else {
                    let raw_url = resp_url
                        .or(starting.source_url)
                        .or(orig_url)
                        .unwrap_or_default();
                    let (url, cut) = webhost::cap_url(&raw_url);
                    if cut {
                        Outcome::Refuse(Some(starting.download), None)
                    } else {
                        let pending = PendingDownload {
                            download: starting.download,
                            delegate: starting.delegate,
                            handler: block,
                            url: url.clone(),
                            total,
                            page_url: starting.page_url,
                        };
                        let token = i.held_downloads.insert(pending, |p| {
                            p.handler.call((std::ptr::null_mut(),));
                        });
                        let ev = Event::DownloadStarting {
                            view: i.id,
                            token,
                            url,
                            total,
                        };
                        Outcome::Hold(i.poster.clone(), ev)
                    }
                }
            }
        }
    };

    match outcome {
        Outcome::NoStarting => {
            completion_handler.call((std::ptr::null_mut(),));
        }
        Outcome::Refuse(dl_opt, ev_opt) => {
            if let Some((poster, ev)) = ev_opt {
                poster.post(ev);
            }
            if let Some(dl) = dl_opt {
                unsafe { dl.setDelegate(None) };
            }
            completion_handler.call((std::ptr::null_mut(),));
        }
        Outcome::Hold(poster, ev) => {
            poster.post(ev);
        }
    }
}

pub fn answer_download(inner: &Rc<RefCell<Inner>>, token: u64, id: u64, path: Option<&Path>) {
    let (pending, poster, id_taken) = {
        let mut i = inner.borrow_mut();
        let mut removed = None;
        i.held_downloads.answer(token, |p| removed = Some(p));
        (removed, i.poster.clone(), i.dl_active.contains_key(&id))
    };
    let Some(pending) = pending else {
        return;
    };

    let valid_path = path.and_then(|p| {
        if !p.is_absolute() {
            return None;
        }
        let s = p.to_str()?;
        crate::localfs::LocalPath::judge(p)?;
        Some((p.to_path_buf(), s.to_string()))
    });

    // An id already running would lose track of its download.
    let valid_path = valid_path.filter(|_| !id_taken);

    let (Some((dest_path, path_str)), Some(_mtm)) = (valid_path, MainThreadMarker::new()) else {
        pending.handler.call((std::ptr::null_mut(),));
        unsafe { pending.download.setDelegate(None) };
        return;
    };

    let dl_key = Retained::as_ptr(&pending.download) as usize;
    let progress: Retained<NSProgress> = unsafe { msg_send![&*pending.download, progress] };
    let kvo_state = Arc::new(Mutex::new(ProgressThrottle::new(pending.total)));
    let kvo = DownloadKvoObserver::new(poster, id, kvo_state.clone());

    {
        let prog_obj: &NSObject = progress.as_ref();
        let kvo_obj: &NSObject = kvo.as_ref();
        for key in KVO_PROGRESS_KEYS {
            unsafe {
                prog_obj.addObserver_forKeyPath_options_context(
                    kvo_obj,
                    &NSString::from_str(key),
                    NSKeyValueObservingOptions::New,
                    std::ptr::null_mut(),
                );
            }
        }
    }

    let active = ActiveDownload {
        download: pending.download.clone(),
        delegate: pending.delegate,
        progress,
        kvo,
        kvo_state,
        dest_path,
        url: pending.url,
        page_url: pending.page_url,
    };

    {
        let mut i = inner.borrow_mut();
        i.dl_active_by_ptr.insert(dl_key, id);
        i.dl_active.insert(id, active);
    }

    let file_url = NSURL::fileURLWithPath(&NSString::from_str(&path_str));
    pending
        .handler
        .call((Retained::as_ptr(&file_url) as *mut NSURL,));
}

pub fn cancel_download(inner: &Rc<RefCell<Inner>>, id: u64) {
    let dl = {
        let i = inner.borrow();
        i.dl_active.get(&id).map(|a| a.download.clone())
    };
    if let Some(dl) = dl {
        unsafe { dl.cancel(None) };
    }
}

fn quarantine_finished(path: &Path, dl_url: &str, page_url: Option<&str>) -> Result<(), String> {
    let source = crate::browser_download::mark_url(dl_url)
        .or_else(|| page_url.and_then(crate::browser_download::mark_url));
    if crate::inert_files::mark_strict(path, source.as_deref()).is_err() {
        if let Ok(local) = crate::localfs::judge_io(path) {
            let _ = crate::localfs::remove_file(&local);
        }
        return Err("Failed to quarantine".to_string());
    }
    Ok(())
}

fn on_download_finished(inner: &Rc<RefCell<Inner>>, download: &WKDownload) {
    let dl_key = download as *const WKDownload as usize;
    let (active, poster, view) = {
        let mut i = inner.borrow_mut();
        let id = i.dl_active_by_ptr.remove(&dl_key);
        let active = id.and_then(|dl_id| i.dl_active.remove(&dl_id).map(|a| (dl_id, a)));
        (active, i.poster.clone(), i.id)
    };
    let Some((id, active)) = active else {
        return;
    };
    active.cleanup_kvo();
    unsafe { active.download.setDelegate(None) };
    let result = quarantine_finished(
        &active.dest_path,
        &active.url,
        active.page_url.as_deref(),
    );
    poster.post(Event::DownloadDone { view, id, result });
}

fn on_download_failed(inner: &Rc<RefCell<Inner>>, download: &WKDownload) {
    let dl_key = download as *const WKDownload as usize;
    enum Outcome {
        None,
        Starting(StartingDownload),
        Held(Vec<Box<dyn FnOnce()>>),
        Active(u64, ActiveDownload, Poster, webhost::ViewId),
    }
    let outcome = {
        let mut i = inner.borrow_mut();
        if let Some(s) = i.dl_starting.remove(&dl_key) {
            Outcome::Starting(s)
        } else if let Some(id) = i.dl_active_by_ptr.remove(&dl_key) {
            if let Some(a) = i.dl_active.remove(&id) {
                Outcome::Active(id, a, i.poster.clone(), i.id)
            } else {
                Outcome::None
            }
        } else {
            let refusals = i
                .held_downloads
                .drain_if(|p| Retained::as_ptr(&p.download) as usize == dl_key);
            if refusals.is_empty() {
                Outcome::None
            } else {
                Outcome::Held(refusals)
            }
        }
    };
    match outcome {
        Outcome::None => {}
        Outcome::Starting(s) => {
            unsafe { s.download.setDelegate(None) };
        }
        Outcome::Held(refusals) => {
            for r in refusals {
                r();
            }
        }
        Outcome::Active(id, active, poster, view) => {
            active.cleanup_kvo();
            unsafe { active.download.setDelegate(None) };
            poster.post(Event::DownloadDone {
                view,
                id,
                result: Err("The download was interrupted".to_string()),
            });
        }
    }
}

/// Formats an HTTP authentication challenge header string that `browser_basic_auth::parse_challenge`
/// decodes cleanly, preferring the response's raw header when available.
pub fn format_auth_challenge(scheme: &str, realm: Option<&str>, raw_header: Option<&str>) -> String {
    if let Some(raw) = raw_header {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    match realm.filter(|r| !r.is_empty()) {
        Some(r) => {
            let escaped = r.replace('\\', "\\\\").replace('"', "\\\"");
            format!("{scheme} realm=\"{escaped}\"")
        }
        None => scheme.to_string(),
    }
}

/// Builds the protection-space URL string for `browser_basic_auth::space_of`.
pub fn format_auth_uri(
    is_proxy: bool,
    response_url: Option<&str>,
    protocol: Option<&str>,
    proxy_type: Option<&str>,
    host: &str,
    port: i64,
) -> String {
    if !is_proxy
        && let Some(u) = response_url
        && !u.is_empty()
    {
        return u.to_string();
    }
    let scheme = if is_proxy {
        match proxy_type.map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("https") => "https",
            _ => "http",
        }
    } else {
        match protocol.map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("https") => "https",
            Some("http") => "http",
            _ => "https",
        }
    };
    let host_low = host.to_ascii_lowercase();
    let host_part = if host_low.contains(':') && !host_low.starts_with('[') {
        format!("[{host_low}]")
    } else {
        host_low
    };
    if port > 0 {
        format!("{scheme}://{host_part}:{port}/")
    } else {
        format!("{scheme}://{host_part}/")
    }
}

// WebKit wraps NSURLAuthenticationChallenge (and sometimes its protectionSpace) in an NSProxy
// subclass (WKNSURLAuthenticationChallenge) whose forwarded selectors are not in class_getInstanceMethod,
// which trips objc2's debug msg_send! verification. Send directly via objc_msgSend.
unsafe fn raw_msg_ptr(obj: *const AnyObject, selector: Sel) -> *mut AnyObject {
    let f: unsafe extern "C-unwind" fn(*const AnyObject, Sel) -> *mut AnyObject =
        unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as *const ()) };
    unsafe { f(obj, selector) }
}

unsafe fn raw_msg_isize(obj: *const AnyObject, selector: Sel) -> isize {
    let f: unsafe extern "C-unwind" fn(*const AnyObject, Sel) -> isize =
        unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as *const ()) };
    unsafe { f(obj, selector) }
}

unsafe fn raw_msg_bool(obj: *const AnyObject, selector: Sel) -> bool {
    let f: unsafe extern "C-unwind" fn(*const AnyObject, Sel) -> Bool =
        unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as *const ()) };
    unsafe { f(obj, selector) }.as_bool()
}

unsafe fn raw_nsstring(obj: *const AnyObject, selector: Sel) -> Option<String> {
    let ptr = unsafe { raw_msg_ptr(obj, selector) };
    if ptr.is_null() {
        return None;
    }
    let s: &NSString = unsafe { &*(ptr as *const NSString) };
    Some(s.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMethodAction {
    ServerTrustEvaluate,
    ServerTrustDefaultHandling,
    Prompt(&'static str),
    Cancel,
}

/// Decides how `didReceiveAuthenticationChallenge` handles a protection space's authentication
/// method. `Negotiate`, `ClientCertificate`, and any unrecognized method always cancel rather than
/// falling back to `PerformDefaultHandling`.
pub fn auth_method_action(method: &str, fail_cert_errors: bool, basic_auth: bool) -> AuthMethodAction {
    if method == "NSURLAuthenticationMethodServerTrust" {
        return if fail_cert_errors {
            AuthMethodAction::ServerTrustEvaluate
        } else {
            AuthMethodAction::ServerTrustDefaultHandling
        };
    }
    let scheme = match method {
        "NSURLAuthenticationMethodHTTPBasic" => Some("Basic"),
        "NSURLAuthenticationMethodHTTPDigest" => Some("Digest"),
        "NSURLAuthenticationMethodNTLM" => Some("NTLM"),
        _ => None,
    };
    match scheme {
        Some(word) if basic_auth => AuthMethodAction::Prompt(word),
        _ => AuthMethodAction::Cancel,
    }
}

pub fn handle_auth_challenge(
    inner: &Rc<RefCell<Inner>>,
    challenge: &NSURLAuthenticationChallenge,
    completion_handler: &block2::DynBlock<
        dyn Fn(NSURLSessionAuthChallengeDisposition, *mut NSURLCredential),
    >,
    for_page: bool,
) {
    let (fail_certs, basic_auth_enabled, view_id) = {
        let i = inner.borrow();
        (i.setup.fail_cert_errors, i.setup.basic_auth, i.id)
    };
    let chal_ptr: *const AnyObject = (challenge as *const NSURLAuthenticationChallenge).cast();
    let (
        action,
        trust_ptr,
        is_proxy,
        host,
        port,
        protocol,
        proxy_type,
        realm,
        resp_url,
        raw_header,
    ) = autoreleasepool(|_| {
        let ps_ptr = unsafe { raw_msg_ptr(chal_ptr, sel!(protectionSpace)) };
        let method = unsafe { raw_nsstring(ps_ptr, sel!(authenticationMethod)) }.unwrap_or_default();
        let action = auth_method_action(&method, fail_certs, basic_auth_enabled);
        if matches!(
            action,
            AuthMethodAction::ServerTrustEvaluate | AuthMethodAction::ServerTrustDefaultHandling
        ) {
            let trust_ptr = unsafe { raw_msg_ptr(ps_ptr, sel!(serverTrust)) }.cast::<c_void>();
            return (
                action,
                trust_ptr,
                false,
                String::new(),
                0,
                None,
                None,
                None,
                None,
                None,
            );
        }

        if !matches!(action, AuthMethodAction::Prompt(_)) {
            return (
                action,
                std::ptr::null_mut(),
                false,
                String::new(),
                0,
                None,
                None,
                None,
                None,
                None,
            );
        }

        let is_proxy = unsafe { raw_msg_bool(ps_ptr, sel!(isProxy)) };
        let host = unsafe { raw_nsstring(ps_ptr, sel!(host)) }.unwrap_or_default();
        let port = unsafe { raw_msg_isize(ps_ptr, sel!(port)) } as i64;
        let protocol = unsafe { raw_nsstring(ps_ptr, sel!(protocol)) };
        let proxy_type = unsafe { raw_nsstring(ps_ptr, sel!(proxyType)) }.map(|s| {
            if s == unsafe { NSURLProtectionSpaceHTTPSProxy }.to_string() {
                "https".to_string()
            } else if s == unsafe { NSURLProtectionSpaceHTTPProxy }.to_string() {
                "http".to_string()
            } else {
                s
            }
        });
        let realm = unsafe { raw_nsstring(ps_ptr, sel!(realm)) };

        let resp_ptr = unsafe { raw_msg_ptr(chal_ptr, sel!(failureResponse)) };
        let failure_resp = unsafe { Retained::retain(resp_ptr as *mut NSURLResponse) };
        let resp_url = failure_resp
            .as_ref()
            .and_then(|r| r.URL())
            .and_then(|u| u.absoluteString())
            .map(|s| s.to_string());
        let header_name = if is_proxy {
            "Proxy-Authenticate"
        } else {
            "WWW-Authenticate"
        };
        let raw_header = failure_resp
            .as_ref()
            .and_then(|r| r.downcast_ref::<NSHTTPURLResponse>())
            .and_then(|h| h.valueForHTTPHeaderField(&NSString::from_str(header_name)))
            .map(|s| s.to_string());

        (
            action,
            std::ptr::null_mut(),
            is_proxy,
            host,
            port,
            protocol,
            proxy_type,
            realm,
            resp_url,
            raw_header,
        )
    });

    let scheme_word = match action {
        AuthMethodAction::ServerTrustDefaultHandling => {
            completion_handler.call((
                NSURLSessionAuthChallengeDisposition::PerformDefaultHandling,
                std::ptr::null_mut(),
            ));
            return;
        }
        AuthMethodAction::ServerTrustEvaluate => {
            if trust_ptr.is_null() {
                {
                    inner.borrow_mut().cert_failed |= for_page;
                }
                completion_handler.call((
                    NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                    std::ptr::null_mut(),
                ));
                return;
            }
            let trust = unsafe { SecTrust::wrap_under_get_rule(trust_ptr.cast()) };
            let block = completion_handler.copy();
            let tok = {
                let mut i = inner.borrow_mut();
                i.held_trust.insert(PendingTrust { handler: block, for_page }, |t| {
                    t.handler.call((
                        NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                        std::ptr::null_mut(),
                    ));
                })
            };
            std::thread::spawn(move || {
                let ok = trust.evaluate_with_error().is_ok();
                let main_block = RcBlock::new(move || {
                    super::finish_trust_evaluation(view_id, tok, ok);
                });
                unsafe {
                    NSOperationQueue::mainQueue().addOperationWithBlock(&main_block);
                }
            });
            return;
        }
        AuthMethodAction::Cancel => {
            completion_handler.call((
                NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                std::ptr::null_mut(),
            ));
            return;
        }
        AuthMethodAction::Prompt(word) => word,
    };

    let raw_uri = format_auth_uri(
        is_proxy,
        resp_url.as_deref(),
        protocol.as_deref(),
        proxy_type.as_deref(),
        &host,
        port,
    );
    let (uri, uri_cut) = webhost::cap_url(&raw_uri);
    let challenge_text =
        format_auth_challenge(scheme_word, realm.as_deref(), raw_header.as_deref());
    if uri_cut || challenge_text.chars().count() > webhost::MAX_CHALLENGE {
        completion_handler.call((
            NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
            std::ptr::null_mut(),
        ));
        return;
    }

    let block = completion_handler.copy();
    let post_ev = {
        let mut i = inner.borrow_mut();
        let pending = i.perms.held_perms.len() + i.held_auths.len();
        if !i.setup.basic_auth || !i.perms.perm_limit.allow(Instant::now(), pending) {
            None
        } else {
            let token = i.held_auths.insert(PendingAuth { handler: block, for_page }, |a| {
                a.handler.call((
                    NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                    std::ptr::null_mut(),
                ));
            });
            Some((
                i.poster.clone(),
                Event::BasicAuth {
                    view: i.id,
                    token,
                    uri,
                    challenge: challenge_text,
                },
            ))
        }
    };

    match post_ev {
        Some((poster, ev)) => poster.post(ev),
        None => completion_handler.call((
            NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
            std::ptr::null_mut(),
        )),
    }
}

pub fn answer_basic_auth(
    inner: &Rc<RefCell<Inner>>,
    token: u64,
    answer: Option<(String, crate::pwm::Secret)>,
) {
    let pending = {
        let mut i = inner.borrow_mut();
        let mut removed = None;
        i.held_auths.answer(token, |a| removed = Some(a));
        if removed.as_ref().is_some_and(|a: &PendingAuth| a.for_page) && answer.is_none() {
            i.auth_cancelled = true;
        }
        removed
    };
    let Some(pending) = pending else {
        return;
    };

    match answer {
        None => {
            pending.handler.call((
                NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                std::ptr::null_mut(),
            ));
        }
        Some((user, secret)) => {
            // Construct NSString directly from Secret bytes without an unzeroed Rust String copy,
            // and release pw_ns immediately after creating the ForSession NSURLCredential.
            let cred = {
                let bytes = secret.expose().as_bytes();
                let ptr = NonNull::new(bytes.as_ptr().cast_mut().cast::<c_void>())
                    .expect("slice pointer is non-null");
                let pw_ns = unsafe {
                    NSString::initWithBytes_length_encoding(
                        NSString::alloc(),
                        ptr,
                        bytes.len(),
                        NSUTF8StringEncoding,
                    )
                };
                let user_ns = NSString::from_str(&user);
                pw_ns.map(|pw| {
                    let c = NSURLCredential::initWithUser_password_persistence(
                        NSURLCredential::alloc(),
                        &user_ns,
                        &pw,
                        NSURLCredentialPersistence::ForSession,
                    );
                    drop(pw);
                    c
                })
            };
            drop(secret);
            match cred {
                Some(cred) => pending.handler.call((
                    NSURLSessionAuthChallengeDisposition::UseCredential,
                    Retained::as_ptr(&cred) as *mut NSURLCredential,
                )),
                None => pending.handler.call((
                    NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge,
                    std::ptr::null_mut(),
                )),
            }
        }
    }
}

pub fn delete_all_cookies(inner: &Rc<RefCell<Inner>>) {
    let wv = {
        inner.borrow().web_view.clone()
    };
    let (Some(wv), Some(_mtm)) = (wv, MainThreadMarker::new()) else {
        return;
    };
    let cookie_type: &NSString = unsafe { WKWebsiteDataTypeCookies };
    let types = NSSet::from_slice(&[cookie_type]);
    let since = NSDate::distantPast();
    let done = RcBlock::new(|| {});
    let store: Retained<WKWebsiteDataStore> = unsafe { wv.configuration().websiteDataStore() };
    unsafe {
        store.removeDataOfTypes_modifiedSince_completionHandler(&types, &since, &done);
    }
}

pub fn clear_browsing_data(inner: &Rc<RefCell<Inner>>) {
    let (wv, poster, view) = {
        let i = inner.borrow();
        (i.web_view.clone(), i.poster.clone(), i.id)
    };
    let (Some(wv), Some(mtm)) = (wv, MainThreadMarker::new()) else {
        poster.post(Event::DataCleared { view, ok: false });
        return;
    };
    let types = unsafe { WKWebsiteDataStore::allWebsiteDataTypes(mtm) };
    let since = NSDate::distantPast();
    let done = RcBlock::new(move || {
        poster.post(Event::DataCleared { view, ok: true });
    });
    let store: Retained<WKWebsiteDataStore> = unsafe { wv.configuration().websiteDataStore() };
    unsafe {
        store.removeDataOfTypes_modifiedSince_completionHandler(&types, &since, &done);
    }
}
