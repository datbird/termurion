//! Embedded browser on macOS via `WKWebView` (`objc2-web-kit`).

pub mod adblock;
pub mod delegate;
pub mod downloads;
pub mod extensions;
pub mod geometry;
pub mod held;
pub mod input;
pub mod perms;
pub mod popover;
pub mod raster;
pub mod resources;
pub mod schemes;
pub mod store;
pub mod world;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, ClassType, MainThreadMarker, MainThreadOnly, sel};
use objc2_app_kit::{
    NSApplication, NSBitmapImageFileType, NSBitmapImageRep, NSBitmapImageRepPropertyKey, NSColor,
    NSImage, NSMenu, NSPrintInfo, NSResponder, NSView, NSWorkspace,
};
use objc2_foundation::{
    NSBundle, NSCopying, NSData, NSDictionary, NSError, NSHTTPURLResponse,
    NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration, NSPoint, NSRect, NSSize,
    NSString, NSURL, NSURLRequest, NSURLResponse, NSURLSessionAuthChallengeDisposition,
};
use objc2_web_kit::{
    WKNavigationActionPolicy, WKNavigationDelegate, WKPreferences, WKSnapshotConfiguration,
    WKUIDelegate, WKWebView, WKWebViewConfiguration,
};

use super::super::Unsupported;
use super::super::browser::{NoteReport, ViewSetup};
use crate::webhost::{self, Answer, EnvOptions, Event, Sink, Store, ViewGate, ViewId};

pub use popover::WebPopover;
pub use raster::Rasterizer;

use self::delegate::{BrowserDelegate, KvoObserver, TermurionWebView};
use self::held::Held;

const KVO_KEYS: [&str; 4] = ["title", "URL", "canGoBack", "canGoForward"];

thread_local! {
    static LIVE: RefCell<Vec<Weak<RefCell<Inner>>>> = const { RefCell::new(Vec::new()) };
}

/// Becoming first responder is posted as `Event::Focus(view, true)` (`input::handle_focus_change`).
pub const REPORTS_PAGE_FOCUS: bool = true;

/// Not counted: the focus report is the signal here.
pub fn frames_drawn(_view: u64) -> u64 {
    0
}

pub fn page_key_dispatch() -> Result<(), Unsupported> {
    Ok(())
}

pub fn available() -> Result<(), Unsupported> {
    Ok(())
}

pub fn missing_runtime_text() -> &'static str {
    ""
}

pub fn frame_quad(_view: u64, _rect: crate::layout::Rect) -> Option<crate::scene::ImageQuad> {
    None
}

pub fn take_frame_dirty(_view: u64) -> bool {
    false
}

pub fn handles_winit_input() -> bool {
    false
}

pub fn note_monitor_scale(_scale: f64) {}

pub fn note_foreground_window(_handle: Option<isize>) {}

pub fn web_tick() {}

pub fn forward_winit_key(
    _view: &WebView,
    _physical: winit::keyboard::PhysicalKey,
    _logical: winit::keyboard::Key,
    _text: Option<&str>,
    _pressed: bool,
    _mods: crate::mouse::Mods,
) -> bool {
    false
}

pub fn forward_winit_text(_view: &WebView, _text: &str) {}

pub fn forward_winit_mouse_button(
    _view: &WebView,
    _button: winit::event::MouseButton,
    _pressed: bool,
    _x_phys: f64,
    _y_phys: f64,
    _mods: crate::mouse::Mods,
) {}

pub fn forward_winit_mouse_move(
    _view: &WebView,
    _x_phys: f64,
    _y_phys: f64,
    _mods: crate::mouse::Mods,
) {}

pub fn forward_winit_wheel(
    _view: &WebView,
    _dx: f64,
    _dy: f64,
    _x_phys: f64,
    _y_phys: f64,
    _mods: crate::mouse::Mods,
) {}

pub fn forward_winit_focus(_view: &WebView, _gained: bool) {}

/// WebKit bundle version from `WebKit.framework`.
pub fn runtime_version(_fixed: Option<&Path>) -> Result<String, i32> {
    let bundle = unsafe { NSBundle::bundleForClass(WKWebView::class()) };
    if let Some(info) = bundle.infoDictionary() {
        for key in ["CFBundleVersion", "CFBundleShortVersionString"] {
            let k = NSString::from_str(key);
            if let Some(val) = info.objectForKey(&k)
                && let Some(s) = val.downcast_ref::<NSString>()
            {
                let text = s.to_string();
                if !text.trim().is_empty() {
                    return Ok(text);
                }
            }
        }
    }
    Err(-1)
}

/// Fixed-version runtime overrides are Windows-only; macOS uses the system WebKit.
pub fn fixed_runtime_check(_hint: &str) -> Result<PathBuf, String> {
    Err("WebKit is built into macOS.".to_string())
}

/// Base Application Support folder, judged local (callers apply `suite::app_dir`).
pub fn local_appdata() -> Option<PathBuf> {
    let base = crate::platform::paths::data_base();
    crate::localfs::judged(&base).then_some(base)
}

pub fn prepare_folder(folder: &Path) -> Result<(), String> {
    let judged = crate::localfs::LocalPath::judge(folder)
        .ok_or_else(|| format!("{} is on a share or behind a link", folder.display()))?;
    crate::localfs::create_dir_all(&judged).map_err(|e| format!("{}: {e}", folder.display()))
}

pub fn cleanup_files() {}

pub fn close_all() -> usize {
    let live: Vec<Rc<RefCell<Inner>>> = LIVE.with(|list| {
        let Ok(mut list) = list.try_borrow_mut() else {
            return Vec::new();
        };
        let out: Vec<Rc<RefCell<Inner>>> = list.iter().filter_map(Weak::upgrade).collect();
        list.clear();
        out
    });
    let mut closed = 0;
    for inner in live {
        if shut(&inner) {
            closed += 1;
        }
    }
    closed
}

/// winit's focus is the key window's: a web view in it takes nothing from it.
pub const CHILD_TAKES_FOCUS: bool = false;

/// Native `NSView` handle of the key window's content view, matching `platform::window::view_of`.
pub fn foreground_root() -> Option<isize> {
    let mtm = MainThreadMarker::new()?;
    let win = NSApplication::sharedApplication(mtm).keyWindow()?;
    let content = win.contentView()?;
    Some(Retained::as_ptr(&content) as isize)
}

/// Returns first-responder focus to `parent_view` (the winit content `NSView`).
pub fn focus_window(parent_view: isize) {
    if parent_view == 0 || MainThreadMarker::new().is_none() {
        return;
    }
    let view: &NSView = unsafe { &*(parent_view as *const NSView) };
    if let Some(win) = view.window() {
        let resp: &NSResponder = view;
        let _ = win.makeFirstResponder(Some(resp));
    }
}

fn handler_name_for(url_str: &str) -> Option<String> {
    let url = NSURL::URLWithString(&NSString::from_str(url_str))?;
    let app_url = NSWorkspace::sharedWorkspace().URLForApplicationToOpenURL(&url)?;
    if let Some(bundle) = NSBundle::bundleWithURL(&app_url)
        && let Some(info) = bundle.infoDictionary()
    {
        for key in ["CFBundleDisplayName", "CFBundleName"] {
            let k = NSString::from_str(key);
            if let Some(val) = info.objectForKey(&k)
                && let Some(s) = val.downcast_ref::<NSString>()
            {
                let trimmed = s.to_string().trim().to_string();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
    }
    let last = app_url.lastPathComponent()?.to_string();
    let stripped = last.strip_suffix(".app").unwrap_or(&last).trim().to_string();
    (!stripped.is_empty()).then_some(stripped)
}

pub fn default_browser_name() -> Option<String> {
    handler_name_for("http://example.com")
}

pub fn https_handler_name() -> Option<String> {
    handler_name_for("https://example.com")
}

pub fn default_view_in_private() -> bool {
    ViewSetup::default().in_private
}

fn safari_user_agent() -> String {
    let path = NSString::from_str("/Applications/Safari.app");
    let url = NSURL::fileURLWithPath(&path);
    if let Some(bundle) = NSBundle::bundleWithURL(&url)
        && let Some(info) = bundle.infoDictionary()
        && let Some(val) = info.objectForKey(&NSString::from_str("CFBundleShortVersionString"))
        && let Some(ver) = val.downcast_ref::<NSString>()
    {
        let v = ver.to_string();
        if !v.trim().is_empty() {
            return format!(
                "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/{v} Safari/605.1.15"
            );
        }
    }
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/16.4 Safari/605.1.15".to_string()
}

pub(crate) fn macos_file_url_local(url: &str) -> bool {
    if webhost::scheme_of(url) != "file" {
        return false;
    }
    let Some(path) = crate::semantic::file_url_path(url) else {
        return false;
    };
    if path.chars().any(|c| c.is_control()) || !path.starts_with('/') {
        return false;
    }
    crate::localfs::LocalPath::judge(Path::new(&path)).is_some()
}

#[derive(Clone)]
pub struct Poster {
    pub view: ViewId,
    pub tx: Sink,
    pub gate: Arc<ViewGate>,
}

impl Poster {
    pub fn post(&self, event: Event) {
        if let Ok(charge) = self.gate.admit(&event) {
            let _ = self.tx.send(webhost::Posted::event(event, Some(charge)));
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PendingNav {
    pub nav: u64,
    pub url: String,
}

#[derive(Clone, Debug)]
pub(crate) struct NavRecord {
    pub nav: u64,
    pub url: String,
}

pub(crate) struct Inner {
    pub id: ViewId,
    pub poster: Poster,
    pub setup: ViewSetup,
    pub web_view: Option<Retained<TermurionWebView>>,
    pub delegate: Option<Retained<BrowserDelegate>>,
    pub kvo: Option<Retained<KvoObserver>>,
    pub parent_flipped: bool,
    pub last_bounds: Option<(i32, i32, i32, i32)>,
    pub visible: Option<bool>,
    pub key_gate: webhost::KeyGate,
    pub nav_counter: u64,
    pub pending_main: Option<PendingNav>,
    pub active_navs: HashMap<usize, NavRecord>,
    pub current_main_nav: Option<u64>,
    pub in_redirect: bool,
    pub redirect_nav: Option<u64>,
    pub main_response: Option<(u64, i32)>,
    pub termurion_uri: Option<(String, Instant)>,
    pub termurion_nav: Option<u64>,
    pub model_load: Option<Instant>,
    pub model_nav: Option<u64>,
    pub new_windows: webhost::NewWindowLimiter,
    pub last_new_window: Option<(String, Instant)>,
    pub last_title: Option<String>,
    pub held_policy: Held<block2::RcBlock<dyn Fn(WKNavigationActionPolicy)>>,
    pub held_schemes: Held<schemes::SchemeTask>,
    pub held_menus: Held<input::HeldMenu>,
    pub menu_probe: Option<input::MenuProbe>,
    pub menu_probe_seq: u64,
    pub active_menu: Option<Retained<NSMenu>>,
    pub scheme_tasks_by_ptr: HashMap<usize, (u64, Rc<Cell<bool>>)>,
    pub scheme_handler: Option<Retained<schemes::SchemeHandler>>,
    pub history_back_stop: bool,
    pub msg_handler: Option<Retained<world::ScriptMessageHandler>>,
    pub world_open: bool,
    pub world_opened: bool,
    pub script_seq: u64,
    pub world_scripts: Vec<world::InstalledScript>,
    pub frames: world::FrameTable,
    pub page_frames: world::PageFrameTable,
    pub perms: perms::PermsState,
    pub held_downloads: Held<downloads::PendingDownload>,
    pub dl_starting: HashMap<usize, downloads::StartingDownload>,
    pub dl_active: HashMap<u64, downloads::ActiveDownload>,
    pub dl_active_by_ptr: HashMap<usize, u64>,
    pub dl_limit: webhost::PermissionLimiter,
    pub held_auths: Held<downloads::PendingAuth>,
    pub held_trust: Held<downloads::PendingTrust>,
    pub cert_failed: bool,
    pub auth_cancelled: bool,
    pub download_interrupted: bool,
    pub local_doc_seq: u64,
    pub pending_local_docs: HashMap<u64, String>,
    pub ext_store: Option<extensions::ControllerKey>,
}

pub(crate) fn finish_trust_evaluation(view_id: ViewId, token: u64, ok: bool) {
    let matches: Vec<Rc<RefCell<Inner>>> = LIVE.with(|list| {
        let Ok(list) = list.try_borrow() else {
            return Vec::new();
        };
        list.iter()
            .filter_map(Weak::upgrade)
            .filter(|inner| inner.try_borrow().is_ok_and(|i| i.id == view_id))
            .collect()
    });
    for inner in matches {
        let pending = {
            let mut i = inner.borrow_mut();
            let mut removed = None;
            i.held_trust.answer(token, |t| removed = Some(t));
            if removed.as_ref().is_some_and(|t: &downloads::PendingTrust| t.for_page) && !ok {
                i.cert_failed = true;
            }
            removed
        };
        if let Some(t) = pending {
            let disp = if ok {
                NSURLSessionAuthChallengeDisposition::PerformDefaultHandling
            } else {
                NSURLSessionAuthChallengeDisposition::CancelAuthenticationChallenge
            };
            t.handler.call((disp, std::ptr::null_mut()));
            break;
        }
    }
}

impl Inner {
    pub fn maybe_new_window(&mut self, uri: &str, user: bool) -> Option<(Poster, Event)> {
        let suppressed = self
            .setup
            .suppress_interruptions
            .as_ref()
            .is_some_and(|f| f.load(std::sync::atomic::Ordering::SeqCst));
        let capped = webhost::cap_url(uri).0;
        if !self.setup.new_windows || suppressed || !webhost::new_window_scheme_ok(&capped) {
            return None;
        }
        if self.new_window_already_posted(&capped) {
            return None;
        }
        let pending = self.poster.gate.new_windows_pending();
        if !self.new_windows.allow(Instant::now(), user, pending) {
            return None;
        }
        self.record_new_window(&capped);
        Some((
            self.poster.clone(),
            Event::NewWindow {
                view: self.id,
                url: capped,
            },
        ))
    }

    fn record_new_window(&mut self, url: &str) {
        self.last_new_window = Some((url.to_string(), Instant::now()));
    }

    fn new_window_already_posted(&mut self, url: &str) -> bool {
        if let Some((ref prev, at)) = self.last_new_window
            && at.elapsed() <= Duration::from_millis(250)
            && prev == url
        {
            self.last_new_window = None;
            return true;
        }
        false
    }
}

#[derive(Clone)]
pub struct Env {
    pub store: Store,
    pub proxy: Option<(String, u16)>,
}

impl Env {
    pub fn create(
        store: Store,
        _folder: &Path,
        _fixed: Option<&Path>,
        opts: &EnvOptions,
        done: Box<dyn FnOnce(Result<Env, String>)>,
    ) {
        let proxy = if store == Store::Default {
            None
        } else {
            store::parse_proxy_args(&opts.args)
        };
        if proxy.is_some() && store::macos_version().0 < 14 {
            store::log_proxy_before_14_once();
        }
        done(Ok(Env { store, proxy }));
    }
}

pub struct WebView {
    inner: Rc<RefCell<Inner>>,
}

fn shut(inner: &Rc<RefCell<Inner>>) -> bool {
    let (web_view, kvo, refusals, scheme_refusals, menu_refusals, active_menu) = {
        let mut i = inner.borrow_mut();
        let wv = i.web_view.take();
        let kvo = i.kvo.take();
        i.delegate.take();
        i.msg_handler.take();
        i.active_navs.clear();
        i.pending_main = None;
        i.frames.reset();
        i.page_frames.reset();
        i.world_scripts.clear();
        i.menu_probe = None;
        let active_menu = i.active_menu.take();
        i.pending_local_docs.clear();
        let refusals = i.held_policy.drain_refusals();
        let scheme_refusals = i.held_schemes.drain_refusals();
        let menu_refusals = i.held_menus.drain_refusals();
        (wv, kvo, refusals, scheme_refusals, menu_refusals, active_menu)
    };
    input::cancel_active_menu(active_menu);
    for refuse in refusals {
        refuse();
    }
    for refuse in menu_refusals {
        refuse();
    }
    let (perm_refusals, geo_mgr) = perms::drain_shutdown(inner);
    perms::finish_shutdown(perm_refusals, geo_mgr);
    let dl_drain = downloads::drain_shutdown(inner);
    let Some(wv) = web_view else {
        downloads::finish_shutdown(dl_drain);
        for refuse in scheme_refusals {
            refuse();
        }
        let mut i = inner.borrow_mut();
        i.scheme_tasks_by_ptr.clear();
        i.scheme_handler.take();
        return false;
    };
    if let Some(kvo) = kvo {
        let wk: &WKWebView = &wv;
        let wv_obj: &NSObject = wk.as_ref();
        let kvo_obj: &NSObject = kvo.as_ref();
        for key in KVO_KEYS {
            unsafe {
                wv_obj.removeObserver_forKeyPath_context(
                    kvo_obj,
                    &NSString::from_str(key),
                    std::ptr::null_mut(),
                );
            }
        }
    }
    unsafe {
        let ucc = wv.configuration().userContentController();
        ucc.removeAllScriptMessageHandlers();
        ucc.removeAllUserScripts();
        wv.setNavigationDelegate(None);
        wv.setUIDelegate(None);
        wv.stopLoading();
    }
    for refuse in scheme_refusals {
        refuse();
    }
    downloads::finish_shutdown(dl_drain);
    {
        let mut i = inner.borrow_mut();
        i.scheme_tasks_by_ptr.clear();
        i.scheme_handler.take();
    }
    wv.removeFromSuperview();
    true
}

fn back_item_is_first_about_blank(wv: &WKWebView) -> bool {
    let list = unsafe { wv.backForwardList() };
    let back_list = unsafe { list.backList() };
    if back_list.count() != 1 {
        return false;
    }
    let Some(item) = (unsafe { list.backItem() }) else {
        return false;
    };
    let url = unsafe { item.URL() }
        .absoluteString()
        .map(|s| s.to_string())
        .unwrap_or_default();
    url.eq_ignore_ascii_case("about:blank")
}

impl Drop for WebView {
    fn drop(&mut self) {
        shut(&self.inner);
    }
}

impl WebView {
    pub fn create(
        env: &Env,
        parent_view: isize,
        id: ViewId,
        bounds: (i32, i32, i32, i32),
        setup: ViewSetup,
        sink: impl Into<Sink>,
    ) -> WebView {
        let poster = Poster {
            view: id,
            tx: sink.into(),
            gate: ViewGate::new(),
        };
        let inner = Rc::new(RefCell::new(Inner {
            id,
            poster: poster.clone(),
            setup: setup.clone(),
            web_view: None,
            delegate: None,
            kvo: None,
            parent_flipped: false,
            last_bounds: None,
            visible: None,
            key_gate: webhost::KeyGate::default(),
            nav_counter: 0,
            pending_main: None,
            active_navs: HashMap::new(),
            current_main_nav: None,
            in_redirect: false,
            redirect_nav: None,
            main_response: None,
            termurion_uri: None,
            termurion_nav: None,
            model_load: None,
            model_nav: None,
            new_windows: webhost::NewWindowLimiter::default(),
            last_new_window: None,
            last_title: None,
            held_policy: Held::new(),
            held_schemes: Held::new(),
            held_menus: Held::new(),
            menu_probe: None,
            menu_probe_seq: 0,
            active_menu: None,
            scheme_tasks_by_ptr: HashMap::new(),
            scheme_handler: None,
            history_back_stop: false,
            msg_handler: None,
            world_open: false,
            world_opened: false,
            script_seq: 0,
            world_scripts: Vec::new(),
            frames: world::FrameTable::new(),
            page_frames: world::PageFrameTable::new(),
            perms: perms::PermsState::new(setup.permissions),
            held_downloads: Held::new(),
            dl_starting: HashMap::new(),
            dl_active: HashMap::new(),
            dl_active_by_ptr: HashMap::new(),
            dl_limit: webhost::PermissionLimiter::default(),
            held_auths: Held::new(),
            held_trust: Held::new(),
            cert_failed: false,
            auth_cancelled: false,
            download_interrupted: false,
            local_doc_seq: 1 << 62,
            pending_local_docs: HashMap::new(),
            ext_store: None,
        }));

        let Some(mtm) = MainThreadMarker::new() else {
            poster.post(Event::Failed(
                id,
                "web views can only be created on the main thread".to_string(),
            ));
            return WebView { inner };
        };

        LIVE.with(|l| {
            if let Ok(mut l) = l.try_borrow_mut() {
                l.retain(|w| w.strong_count() > 0);
                l.push(Rc::downgrade(&inner));
            }
        });

        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        let prefs = unsafe { WKPreferences::new(mtm) };
        unsafe {
            prefs.setJavaScriptCanOpenWindowsAutomatically(false);
            config.setPreferences(&prefs);
        }
        let data_store = store::website_data_store(env.store, setup.in_private, mtm);
        store::apply_proxy_configuration(
            &data_store,
            env.store,
            env.proxy.as_ref().map(|(h, p)| (h.as_str(), *p)),
            store::macos_version(),
        );
        unsafe {
            config.setWebsiteDataStore(&data_store);
        }
        let ext_store = if let Some((key, ext_ctrl)) =
            extensions::controller_for_view(env.store, setup.in_private, &data_store, mtm)
        {
            extensions::attach_to_config(&config, &ext_ctrl);
            Some(key)
        } else {
            None
        };
        let msg_handler = world::ScriptMessageHandler::new(mtm, Rc::downgrade(&inner));
        let ucc = unsafe { config.userContentController() };
        world::install_handlers(
            &ucc,
            &msg_handler,
            setup.web_message,
            setup.permissions,
            mtm,
        );
        if setup.adblock
            && let Some(rule_list) = adblock::cached_active_list()
        {
            unsafe {
                ucc.addContentRuleList(&rule_list);
            }
        }
        let scheme_handler = if schemes::enabled_schemes(&setup.resource_filters).is_empty() {
            None
        } else {
            let h = schemes::SchemeHandler::new(mtm, Rc::downgrade(&inner));
            schemes::install_scheme_handlers(&config, &h, &setup.resource_filters);
            Some(h)
        };

        let (frame, flipped) = if parent_view != 0 {
            let parent: &NSView = unsafe { &*(parent_view as *const NSView) };
            let flipped = parent.isFlipped();
            let frame = geometry::frame_for_parent(parent, bounds, setup.scale, flipped);
            (frame, flipped)
        } else {
            (
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
                false,
            )
        };

        let web_view = TermurionWebView::new(mtm, frame, &config, Rc::downgrade(&inner));
        if setup.transparent {
            unsafe {
                web_view.setUnderPageBackgroundColor(Some(&NSColor::clearColor()));
            }
        }

        if let Some(ref setting) = setup.user_agent {
            let ua = webhost::user_agent(setting, &safari_user_agent());
            unsafe {
                web_view.setCustomUserAgent(Some(&NSString::from_str(&ua)));
            }
        }
        unsafe {
            web_view.setAllowsBackForwardNavigationGestures(true);
            if web_view.respondsToSelector(sel!(setInspectable:)) {
                web_view.setInspectable(setup.devtools);
            }
        }

        let delegate = BrowserDelegate::new(mtm, Rc::downgrade(&inner));
        let kvo = KvoObserver::new(mtm, Rc::downgrade(&inner));
        unsafe {
            let nav_del: &ProtocolObject<dyn WKNavigationDelegate> =
                ProtocolObject::from_ref(&*delegate);
            let ui_del: &ProtocolObject<dyn WKUIDelegate> = ProtocolObject::from_ref(&*delegate);
            web_view.setNavigationDelegate(Some(nav_del));
            web_view.setUIDelegate(Some(ui_del));

            let wk: &WKWebView = &web_view;
            let wv_obj: &NSObject = wk.as_ref();
            let kvo_obj: &NSObject = kvo.as_ref();
            for key in KVO_KEYS {
                wv_obj.addObserver_forKeyPath_options_context(
                    kvo_obj,
                    &NSString::from_str(key),
                    NSKeyValueObservingOptions::New,
                    std::ptr::null_mut(),
                );
            }
        }

        if parent_view != 0 {
            let parent: &NSView = unsafe { &*(parent_view as *const NSView) };
            parent.addSubview(&web_view);
        }

        let perms_cfg = { inner.borrow().perms.script_config() };
        world::rebuild_user_scripts(
            &web_view,
            mtm,
            setup.web_message,
            &setup.scripts,
            false,
            &[],
            &perms_cfg,
        );

        {
            let mut i = inner.borrow_mut();
            i.web_view = Some(web_view);
            i.delegate = Some(delegate);
            i.kvo = Some(kvo);
            i.scheme_handler = scheme_handler;
            i.msg_handler = Some(msg_handler);
            i.parent_flipped = flipped;
            i.last_bounds = Some(bounds);
            i.visible = Some(true);
            i.ext_store = ext_store;
        }

        poster.post(Event::Created(id));
        WebView { inner }
    }

    fn web_view(&self) -> Option<Retained<TermurionWebView>> {
        self.inner.borrow().web_view.clone()
    }

    pub fn navigate(&self, url: &str) {
        let Some(wv) = self.web_view() else { return };
        let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
            return;
        };
        let req = NSURLRequest::requestWithURL(&ns_url);
        unsafe {
            let _ = wv.loadRequest(&req);
        }
    }

    /// Whether `url` parses, so a load of it will start.
    fn loadable(url: &str) -> bool {
        NSURL::URLWithString(&NSString::from_str(url)).is_some()
    }

    pub fn navigate_model(&self, url: &str) {
        // A url that starts no load leaves no mark for the next navigation to take.
        if !Self::loadable(url) {
            return;
        }
        self.inner.borrow_mut().model_load = Some(Instant::now());
        self.navigate(url);
    }

    pub fn navigate_termurion(&self, url: &str) {
        if is_local_doc_url(url) {
            let (poster, view, token) = {
                let mut i = self.inner.borrow_mut();
                i.termurion_uri = Some((url.to_string(), Instant::now()));
                i.local_doc_seq = i.local_doc_seq.wrapping_add(1).max(1 << 62);
                let tok = i.local_doc_seq;
                i.pending_local_docs.insert(tok, url.to_string());
                (i.poster.clone(), i.id, tok)
            };
            poster.post(Event::Request {
                view,
                token,
                url: url.to_string(),
                context: webhost::CONTEXT_DOCUMENT,
                top_url: url.to_string(),
            });
            return;
        }
        if !Self::loadable(url) {
            return;
        }
        self.inner.borrow_mut().termurion_uri = Some((url.to_string(), Instant::now()));
        self.navigate(url);
    }

    pub fn set_bounds(&self, b: (i32, i32, i32, i32)) {
        let (wv, scale_override, flipped, menu_refusals, active_menu) = {
            let mut i = self.inner.borrow_mut();
            if i.last_bounds == Some(b) {
                return;
            }
            i.last_bounds = Some(b);
            i.menu_probe = None;
            (
                i.web_view.clone(),
                i.setup.scale,
                i.parent_flipped,
                i.held_menus.drain_refusals(),
                i.active_menu.take(),
            )
        };
        input::cancel_active_menu(active_menu);
        for refuse in menu_refusals {
            refuse();
        }
        let Some(wv) = wv else { return };
        if let Some(parent) = unsafe { wv.superview() } {
            let frame = geometry::frame_for_parent(&parent, b, scale_override, flipped);
            wv.setFrame(frame);
        }
    }

    pub fn set_visible(&self, on: bool) {
        let (wv, menu_refusals, active_menu) = {
            let mut i = self.inner.borrow_mut();
            if i.visible == Some(on) {
                return;
            }
            i.visible = Some(on);
            let (refusals, active_menu) = if !on {
                i.menu_probe = None;
                (i.held_menus.drain_refusals(), i.active_menu.take())
            } else {
                (Vec::new(), None)
            };
            (i.web_view.clone(), refusals, active_menu)
        };
        input::cancel_active_menu(active_menu);
        for refuse in menu_refusals {
            refuse();
        }
        if let Some(wv) = wv {
            wv.setHidden(!on);
        }
    }

    pub fn set_parent(&self, parent_view: isize) {
        input::drop_pending_menus(&self.inner);
        let (wv, bounds, scale_override) = {
            let i = self.inner.borrow();
            (i.web_view.clone(), i.last_bounds, i.setup.scale)
        };
        let Some(wv) = wv else { return };
        wv.removeFromSuperview();
        if parent_view == 0 || MainThreadMarker::new().is_none() {
            return;
        }
        let parent: &NSView = unsafe { &*(parent_view as *const NSView) };
        let flipped = parent.isFlipped();
        self.inner.borrow_mut().parent_flipped = flipped;
        if let Some(b) = bounds {
            let frame = geometry::frame_for_parent(parent, b, scale_override, flipped);
            wv.setFrame(frame);
        }
        parent.addSubview(&wv);
    }

    pub fn set_key_gate(&self, gate: webhost::KeyGate) {
        self.inner.borrow_mut().key_gate = gate;
    }

    pub fn engine_autofill(&self) -> Option<(bool, bool)> {
        None
    }

    pub fn focus(&self) {
        let Some(wv) = self.web_view() else { return };
        if let Some(win) = wv.window() {
            let resp: &NSResponder = &wv;
            let _ = win.makeFirstResponder(Some(resp));
        }
    }

    pub fn execute_script(&self, js: &str, token: u64) {
        world::eval_in_page(&self.inner, None, js, webhost::PageEval::default(), token);
    }

    pub fn watch_frames(&self) {}

    pub fn execute_script_in_frame(&self, frame: u64, js: &str, token: u64) {
        world::eval_in_page(
            &self.inner,
            Some(webhost::PageFrameId(frame)),
            js,
            webhost::PageEval::default(),
            token,
        );
    }

    pub fn post_json(&self, _json: &str) {}

    pub fn go_back(&self) {
        let (wv, back_stop) = {
            let i = self.inner.borrow();
            (i.web_view.clone(), i.history_back_stop)
        };
        let Some(wv) = wv else { return };
        if !unsafe { wv.canGoBack() } {
            return;
        }
        if back_stop && back_item_is_first_about_blank(&wv) {
            return;
        }
        unsafe {
            let _ = wv.goBack();
        }
    }

    pub fn go_forward(&self) {
        if let Some(wv) = self.web_view()
            && unsafe { wv.canGoForward() }
        {
            unsafe {
                let _ = wv.goForward();
            }
        }
    }

    pub fn delete_all_cookies(&self) {
        downloads::delete_all_cookies(&self.inner);
    }

    pub fn clear_browsing_data(&self) {
        downloads::clear_browsing_data(&self.inner);
    }

    pub fn set_local_root(&self, root: Option<crate::browser_pages::PageRoot>) {
        self.inner.borrow().poster.gate.set_local_root(root);
    }

    pub fn local_root(&self) -> Option<crate::browser_pages::PageRoot> {
        self.inner.borrow().poster.gate.local_root()
    }

    pub fn add_extension(&self, folder: &Path) {
        extensions::add_extension(&self.inner, folder);
    }

    pub fn list_extensions(&self) {
        extensions::list_extensions(&self.inner);
    }

    pub fn set_extension_enabled(&self, ext_id: &str, on: bool) {
        extensions::set_extension_enabled(&self.inner, ext_id, on);
    }

    pub fn remove_extension(&self, ext_id: &str) {
        extensions::remove_extension(&self.inner, ext_id);
    }

    pub fn reload(&self) {
        if let Some(wv) = self.web_view() {
            unsafe {
                let _ = wv.reload();
            }
        }
    }

    pub fn stop(&self) {
        if let Some(wv) = self.web_view() {
            unsafe {
                wv.stopLoading();
            }
        }
    }

    pub fn set_zoom(&self, factor: f64) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        if let Some(wv) = self.web_view() {
            unsafe {
                wv.setPageZoom(factor);
            }
        }
    }

    pub fn capture_png(&self, token: u64) {
        self.capture(token, false);
    }

    pub fn capture(&self, token: u64, jpeg: bool) {
        let (wv, poster, view_id) = {
            let i = self.inner.borrow();
            (i.web_view.clone(), i.poster.clone(), i.id)
        };
        let (Some(wv), Some(mtm)) = (wv, MainThreadMarker::new()) else {
            poster.post(Event::ScriptDone {
                view: view_id,
                token,
                json: Err("view closed".to_string()),
            });
            return;
        };
        let cfg = unsafe { WKSnapshotConfiguration::new(mtm) };
        let block = block2::RcBlock::new(move |image: *mut NSImage, err: *mut NSError| {
            let json = if !err.is_null() {
                let e = unsafe { &*err };
                Err(e.localizedDescription().to_string())
            } else if image.is_null() {
                Err("snapshot produced no image".to_string())
            } else {
                encode_snapshot(unsafe { &*image }, jpeg)
            };
            poster.post(Event::ScriptDone {
                view: view_id,
                token,
                json,
            });
        });
        unsafe {
            wv.takeSnapshotWithConfiguration_completionHandler(Some(&cfg), &block);
        }
    }

    pub fn answer_request(&self, token: u64, answer: Answer) {
        let local_doc = {
            let mut i = self.inner.borrow_mut();
            i.pending_local_docs
                .remove(&token)
                .map(|url| (url, i.web_view.clone(), i.poster.clone(), i.id))
        };
        if let Some((url, wv, poster, view_id)) = local_doc {
            serve_local_doc(wv, poster, view_id, &url, answer);
            return;
        }
        schemes::answer_request(&self.inner, token, answer);
    }

    pub fn print_ui(&self) {
        let Some(wv) = self.web_view() else { return };
        if MainThreadMarker::new().is_none() {
            return;
        }
        let Some(window) = wv.window() else { return };
        let info = NSPrintInfo::sharedPrintInfo().copy();
        let op = unsafe { wv.printOperationWithPrintInfo(&info) };
        op.setShowsPrintPanel(true);
        op.setShowsProgressPanel(true);
        unsafe {
            op.runOperationModalForWindow_delegate_didRunSelector_contextInfo(
                &window,
                None,
                None,
                std::ptr::null_mut(),
            );
        }
    }
    pub fn answer_context_menu(&self, token: u64, entries: Vec<webhost::MenuEntry>) {
        input::answer_context_menu(&self.inner, token, entries);
    }

    #[doc(hidden)]
    pub fn probe_pick_active_menu(&self, index: isize) -> Option<Vec<String>> {
        let menu = self.inner.borrow().active_menu.clone()?;
        let items = menu.itemArray();
        let labels: Vec<String> = items
            .iter()
            .map(|it| {
                if it.isSeparatorItem() {
                    "-".to_string()
                } else {
                    it.title().to_string()
                }
            })
            .collect();
        if index >= 0 && (index as usize) < items.len() {
            menu.performActionForItemAtIndex(index);
        }
        menu.cancelTrackingWithoutAnimation();
        Some(labels)
    }

    #[doc(hidden)]
    pub fn probe_load_simulated_html(&self, url: &str, html: &str) {
        let Some(wv) = self.web_view() else { return };
        let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
            return;
        };
        let req = NSURLRequest::requestWithURL(&ns_url);
        let body = NSString::from_str(html);
        unsafe {
            let _ = wv.loadSimulatedRequest_responseHTMLString(&req, &body);
        }
    }

    #[doc(hidden)]
    pub fn probe_web_view(&self) -> Option<Retained<WKWebView>> {
        self.web_view().map(Retained::into_super)
    }
    pub fn answer_permission(&self, token: u64, answer: webhost::PermAnswer) {
        perms::answer_permission(&self.inner, token, answer);
    }
    pub fn answer_basic_auth(&self, token: u64, answer: Option<(String, crate::pwm::Secret)>) {
        downloads::answer_basic_auth(&self.inner, token, answer);
    }
    pub fn answer_download(&self, token: u64, id: u64, path: Option<&Path>) {
        downloads::answer_download(&self.inner, token, id, path);
    }
    pub fn cancel_download(&self, id: u64) {
        downloads::cancel_download(&self.inner, id);
    }
    pub fn allow_script_dialogs(&self) {}
    pub fn notification_report(&self, token: u64, r: NoteReport) {
        perms::notification_report(&self.inner, token, r);
    }
    pub fn set_muted(&self, on: bool) {
        perms::set_muted(&self.inner, on);
    }

    pub fn is_muted(&self) -> bool {
        perms::is_muted(&self.inner)
    }

    pub fn set_permission_state(&self, seq: u64, kind: i32, origin: &str, state: i32) {
        perms::set_permission_state(&self.inner, seq, kind, origin, state);
    }

    pub fn read_permission_states(&self) {
        perms::read_permission_states(&self.inner);
    }

    pub fn workers_cleared(&self) -> bool {
        true
    }

    pub fn close(self) {}

    pub fn set_adblock_rules(&self, json: Option<&str>) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        adblock::set_rules(json, mtm);
    }
}

impl webhost::WebEngine for WebView {
    fn navigate(&self, url: &str) {
        WebView::navigate(self, url);
    }
    fn navigate_model(&self, url: &str) {
        WebView::navigate_model(self, url);
    }
    fn navigate_termurion(&self, url: &str) {
        WebView::navigate_termurion(self, url);
    }
    fn set_bounds(&self, b: (i32, i32, i32, i32)) {
        WebView::set_bounds(self, b);
    }
    fn set_visible(&self, on: bool) {
        WebView::set_visible(self, on);
    }
    fn set_parent(&self, hwnd: isize) {
        WebView::set_parent(self, hwnd);
    }
    fn set_key_gate(&self, gate: webhost::KeyGate) {
        WebView::set_key_gate(self, gate);
    }
    fn engine_autofill(&self) -> Option<(bool, bool)> {
        WebView::engine_autofill(self)
    }
    fn focus(&self) {
        WebView::focus(self);
    }
    fn post_json(&self, json: &str) {
        WebView::post_json(self, json);
    }
    fn go_back(&self) {
        WebView::go_back(self);
    }
    fn go_forward(&self) {
        WebView::go_forward(self);
    }
    fn reload(&self) {
        WebView::reload(self);
    }
    fn stop(&self) {
        WebView::stop(self);
    }
    fn set_zoom(&self, factor: f64) {
        WebView::set_zoom(self, factor);
    }
    fn delete_all_cookies(&self) {
        WebView::delete_all_cookies(self);
    }
    fn clear_browsing_data(&self) {
        WebView::clear_browsing_data(self);
    }
    fn set_local_root(&self, root: Option<crate::browser_pages::PageRoot>) {
        WebView::set_local_root(self, root);
    }
    fn local_root(&self) -> Option<crate::browser_pages::PageRoot> {
        WebView::local_root(self)
    }
    fn add_extension(&self, folder: &Path) {
        WebView::add_extension(self, folder);
    }
    fn list_extensions(&self) {
        WebView::list_extensions(self);
    }
    fn set_extension_enabled(&self, ext_id: &str, on: bool) {
        WebView::set_extension_enabled(self, ext_id, on);
    }
    fn remove_extension(&self, ext_id: &str) {
        WebView::remove_extension(self, ext_id);
    }
    fn capture_png(&self, token: u64) {
        WebView::capture_png(self, token);
    }
    fn capture(&self, token: u64, jpeg: bool) {
        WebView::capture(self, token, jpeg);
    }
    fn answer_request(&self, token: u64, answer: Answer) {
        WebView::answer_request(self, token, answer);
    }
    fn print_ui(&self) {
        WebView::print_ui(self);
    }
    fn answer_context_menu(&self, token: u64, entries: Vec<webhost::MenuEntry>) {
        WebView::answer_context_menu(self, token, entries);
    }
    fn answer_permission(&self, token: u64, answer: webhost::PermAnswer) {
        WebView::answer_permission(self, token, answer);
    }
    fn answer_basic_auth(&self, token: u64, answer: Option<(String, crate::pwm::Secret)>) {
        WebView::answer_basic_auth(self, token, answer);
    }
    fn answer_download(&self, token: u64, id: u64, path: Option<&Path>) {
        WebView::answer_download(self, token, id, path);
    }
    fn cancel_download(&self, id: u64) {
        WebView::cancel_download(self, id);
    }
    fn allow_script_dialogs(&self) {
        WebView::allow_script_dialogs(self);
    }
    fn notification_report(&self, token: u64, r: NoteReport) {
        WebView::notification_report(self, token, r);
    }
    fn set_muted(&self, on: bool) {
        WebView::set_muted(self, on);
    }
    fn is_muted(&self) -> bool {
        WebView::is_muted(self)
    }
    fn set_permission_state(&self, seq: u64, kind: i32, origin: &str, state: i32) {
        WebView::set_permission_state(self, seq, kind, origin, state);
    }
    fn read_permission_states(&self) {
        WebView::read_permission_states(self);
    }
    fn workers_cleared(&self) -> bool {
        WebView::workers_cleared(self)
    }
    fn watch_frames(&self) {
        WebView::watch_frames(self);
    }

    fn caps(&self) -> webhost::EngineCaps {
        webhost::EngineCaps {
            engine: "WebKit",
            check_reload: false,
            native_mute: false,
            native_permission_store: false,
            extensions: extensions::support_for_version(store::macos_version()),
        }
    }

    fn open_world(&self, token: u64) {
        let (wv, poster, view_id, setup_web_message, setup_scripts, perms_cfg) = {
            let mut i = self.inner.borrow_mut();
            i.world_open = false;
            i.world_opened = true;
            i.world_scripts.clear();
            i.frames.reset();
            (
                i.web_view.clone(),
                i.poster.clone(),
                i.id,
                i.setup.web_message,
                i.setup.scripts.clone(),
                i.perms.script_config(),
            )
        };
        if let (Some(wv), Some(mtm)) = (wv, MainThreadMarker::new()) {
            world::rebuild_user_scripts(
                &wv,
                mtm,
                setup_web_message,
                &setup_scripts,
                true,
                &[],
                &perms_cfg,
            );
            let client = world::client_world(mtm);
            world::run_hello_now(&wv, &client);
        }
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Ok("{}".to_string()),
        });
    }
    fn install_world_script(
        &self,
        world: crate::browser_js::World,
        source: &str,
        all_frames: bool,
        token: u64,
    ) {
        let (wv, poster, view_id, id, effective_source, world_open) = {
            let mut i = self.inner.borrow_mut();
            i.script_seq = i.script_seq.wrapping_add(1).max(1);
            let id = format!("wk-{}", i.script_seq);
            let effective_source = match world {
                crate::browser_js::World::Client => format!("{}{source}", world::CLIENT_SHIM),
                crate::browser_js::World::Page => source.to_string(),
            };
            i.world_scripts.push(world::InstalledScript {
                id: id.clone(),
                world,
                source: effective_source.clone(),
                all_frames,
            });
            (
                i.web_view.clone(),
                i.poster.clone(),
                i.id,
                id,
                effective_source,
                i.world_open,
            )
        };
        let (Some(wv), Some(mtm)) = (wv, MainThreadMarker::new()) else {
            poster.post(Event::ScriptDone {
                view: view_id,
                token,
                json: Err("view closed".to_string()),
            });
            return;
        };
        let target_world = match world {
            crate::browser_js::World::Client => world::client_world(mtm),
            crate::browser_js::World::Page => unsafe {
                objc2_web_kit::WKContentWorld::pageWorld(mtm)
            },
        };
        let config = unsafe { wv.configuration() };
        let ucc = unsafe { config.userContentController() };
        world::add_user_script(mtm, &ucc, &effective_source, all_frames, &target_world);
        if source == crate::browser_world::CANARY || world_open {
            world::install_script_now(
                &self.inner,
                &wv,
                &target_world,
                &effective_source,
                id,
                token,
            );
        } else {
            let json = serde_json::json!({ "id": id }).to_string();
            poster.post(Event::ScriptDone {
                view: view_id,
                token,
                json: Ok(json),
            });
        }
    }
    fn remove_world_script(&self, id: &str) {
        let (wv, setup_web_message, setup_scripts, world_opened, world_scripts, perms_cfg) = {
            let mut i = self.inner.borrow_mut();
            i.world_scripts.retain(|s| s.id != id);
            if i.world_scripts.is_empty() && !i.world_open {
                i.world_opened = false;
            }
            (
                i.web_view.clone(),
                i.setup.web_message,
                i.setup.scripts.clone(),
                i.world_opened,
                i.world_scripts.clone(),
                i.perms.script_config(),
            )
        };
        if let (Some(wv), Some(mtm)) = (wv, MainThreadMarker::new()) {
            world::rebuild_user_scripts(
                &wv,
                mtm,
                setup_web_message,
                &setup_scripts,
                world_opened,
                &world_scripts,
                &perms_cfg,
            );
        }
    }
    fn set_world_open(&self, open: bool) {
        self.inner.borrow_mut().world_open = open;
    }
    fn eval_in_world(&self, frame: Option<webhost::FrameId>, script: &str, token: u64) {
        world::eval_in_world(&self.inner, frame, script, token);
    }
    fn eval_in_world_secret(
        &self,
        frame: Option<webhost::FrameId>,
        script: &crate::pwm::Secret,
        token: u64,
    ) {
        world::eval_in_world_secret(&self.inner, frame, script, token);
    }
    fn eval_in_page(
        &self,
        frame: Option<webhost::PageFrameId>,
        script: &str,
        how: webhost::PageEval,
        token: u64,
    ) {
        world::eval_in_page(&self.inner, frame, script, how, token);
    }
    fn list_frames(&self) -> Vec<webhost::FrameId> {
        self.inner.borrow().frames.list()
    }
    fn resource_tree(&self, token: u64) {
        resources::resource_tree(&self.inner, token);
    }
    fn read_frame_resource(
        &self,
        frame: Option<webhost::FrameId>,
        url: &str,
        cap: usize,
        token: u64,
    ) {
        resources::read_frame_resource(&self.inner, frame, url, cap, token);
    }
    fn insert_text(&self, text: &str, token: u64) {
        input::insert_text(&self.inner, text, token);
    }
    fn dispatch_key(&self, e: &webhost::KeyEvent, token: u64) {
        input::dispatch_key(&self.inner, e, token);
    }
    fn dispatch_mouse(&self, e: &webhost::MouseEvent, token: u64) {
        input::dispatch_mouse(&self.inner, e, token);
    }
    fn reset_navigation_history(&self) {
        self.inner.borrow_mut().history_back_stop = true;
    }
    fn set_adblock_rules(&self, json: Option<&str>) {
        WebView::set_adblock_rules(self, json);
    }
}

fn is_local_doc_url(url: &str) -> bool {
    let suffix = format!(".{}", webhost::LOCAL_HOST);
    webhost::scheme_of(url) == "https"
        && crate::toolbelt::url_host(url).is_some_and(|h| h.ends_with(&suffix))
}

fn serve_local_doc(
    wv: Option<Retained<TermurionWebView>>,
    poster: Poster,
    view_id: ViewId,
    url: &str,
    answer: Answer,
) {
    let Some(wv) = wv else { return };
    match answer {
        Answer::Respond {
            status,
            mime,
            body,
            headers,
        } => {
            if body.len() > webhost::MAX_SCHEME_BODY {
                poster.post(Event::Navigated {
                    view: view_id,
                    ok: false,
                    status: -1,
                    http: 0,
                    url: url.to_string(),
                    nav: 0,
                });
                return;
            }
            let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(url)) else {
                return;
            };
            let header_dict = schemes::build_header_dict(&mime, &headers);
            let http_ver = NSString::from_str("HTTP/1.1");
            let Some(http_resp) = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
                <NSHTTPURLResponse as AnyThread>::alloc(),
                &ns_url,
                status as isize,
                Some(&http_ver),
                Some(&header_dict),
            ) else {
                return;
            };
            let req = NSURLRequest::requestWithURL(&ns_url);
            let url_resp: &NSURLResponse = http_resp.as_ref();
            let data = NSData::with_bytes(&body);
            unsafe {
                let _ = wv.loadSimulatedRequest_response_responseData(&req, url_resp, &data);
            }
        }
        Answer::Block | Answer::Continue => {
            poster.post(Event::Navigated {
                view: view_id,
                ok: false,
                status: 403,
                http: 403,
                url: url.to_string(),
                nav: 0,
            });
        }
    }
}

pub(crate) fn encode_snapshot(img: &NSImage, jpeg: bool) -> Result<String, String> {
    let Some(tiff) = img.TIFFRepresentation() else {
        return Err("snapshot produced no TIFF data".to_string());
    };
    let Some(rep) = NSBitmapImageRep::imageRepWithData(&tiff) else {
        return Err("snapshot produced no bitmap representation".to_string());
    };
    let file_type = if jpeg {
        NSBitmapImageFileType::JPEG
    } else {
        NSBitmapImageFileType::PNG
    };
    let props: Retained<NSDictionary<NSBitmapImageRepPropertyKey, AnyObject>> = NSDictionary::new();
    let Some(encoded) = (unsafe { rep.representationUsingType_properties(file_type, &props) })
    else {
        return Err("failed to encode snapshot".to_string());
    };
    let bytes = encoded.to_vec();
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("the capture is too large".to_string());
    }
    use base64::Engine as _;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;

    use super::*;
    use crate::webhost::Store;

    #[test]
    fn browser_store_follows_iterm2_and_suite() {
        assert_eq!(store::data_store(Store::Browser, None, (14, 0)), store::StoreChoice::Identified(store::BROWSER_STORE_ID));
        assert_eq!(store::data_store(Store::Browser, None, (13, 6)), store::StoreChoice::Default);
        assert_eq!(
            store::data_store(Store::Browser, Some("qa"), (14, 0)),
            store::StoreChoice::Identified(store::suite_store_id("qa"))
        );
        assert_eq!(store::data_store(Store::Browser, Some("qa"), (13, 6)), store::StoreChoice::NonPersistent);
        assert_eq!(store::data_store(Store::BrowserDevNull, None, (14, 0)), store::StoreChoice::NonPersistent);
        assert_eq!(store::data_store(Store::BrowserDevNull, Some("qa"), (14, 0)), store::StoreChoice::NonPersistent);
        assert_eq!(store::data_store(Store::Default, None, (14, 0)), store::StoreChoice::NonPersistent);
        assert_eq!(store::data_store(Store::Default, Some("qa"), (13, 6)), store::StoreChoice::NonPersistent);
    }

    #[test]
    fn suite_store_id_is_stable_and_v4() {
        let a = store::suite_store_id("work");
        let b = store::suite_store_id("work");
        assert_eq!(a, b);
        assert_eq!(a[6] >> 4, 4, "RFC 4122 version 4");
        assert_eq!(a[8] >> 6, 2, "RFC 4122 variant 1");
        assert_ne!(a, store::suite_store_id("personal"));
        assert_eq!(store::BROWSER_STORE_ID[6] >> 4, 4);
        assert_eq!(store::BROWSER_STORE_ID[8] >> 6, 2);
    }

    #[test]
    fn bounds_flip_and_scale() {
        let r = geometry::to_view_frame((10, 20, 300, 200), 2.0, 600.0);
        assert_eq!((r.origin.x, r.origin.y, r.size.width, r.size.height), (5.0, 500.0, 145.0, 90.0));
        let rf = geometry::to_view_frame_flipped((10, 20, 300, 200), 2.0, 600.0, true);
        assert_eq!((rf.origin.x, rf.origin.y, rf.size.width, rf.size.height), (5.0, 10.0, 145.0, 90.0));
    }

    #[test]
    fn held_decisions_are_answered_once_on_close() {
        let calls: Rc<RefCell<Vec<(&'static str, i32)>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let mut h = held::Held::new();
            for i in 1..=3 {
                let c = calls.clone();
                let t = h.insert(i, move |v| c.borrow_mut().push(("refuse", v)));
                assert_eq!(t, i as u64);
            }
        }
        let mut got = calls.borrow().clone();
        got.sort_by_key(|x| x.1);
        assert_eq!(got, vec![("refuse", 1), ("refuse", 2), ("refuse", 3)]);

        calls.borrow_mut().clear();
        {
            let mut h = held::Held::new();
            let c1 = calls.clone();
            let t1 = h.insert(10, move |v| c1.borrow_mut().push(("refuse", v)));
            let c2 = calls.clone();
            let _t2 = h.insert(20, move |v| c2.borrow_mut().push(("refuse", v)));
            let c_ans = calls.clone();
            assert!(h.answer(t1, |v| c_ans.borrow_mut().push(("answer", v))));
            assert!(!h.answer(t1, |_| {}));
        }
        assert_eq!(*calls.borrow(), vec![("answer", 10), ("refuse", 20)]);
    }

    #[test]
    fn never_blocks_the_main_thread() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform/macos/browser");
        let banned = [
            "runUntilDate",
            "CFRunLoopRun",
            "runModal",
            "runOperation]",
            "dispatch_semaphore_wait",
            ".recv()",
            "thread::sleep",
            "block_on",
            "waitUntilDone",
            "evaluateJavaScript:",
            "evaluateJavaScript_completionHandler",
        ];
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "rs") {
                let src = std::fs::read_to_string(&path).unwrap();
                let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
                for tok in banned {
                    assert!(!prod.contains(tok), "{}: found banned blocking token {tok}", path.display());
                }
            }
        }
    }

    #[test]
    fn delegates_only_post_to_the_sink() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform/macos/browser");
        let has_word = |haystack: &str, word: &str| {
            haystack.match_indices(word).any(|(idx, _)| {
                let before = haystack[..idx].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                let after = haystack[idx + word.len()..].chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                !before && !after
            })
        };
        for file in [
            "delegate.rs",
            "downloads.rs",
            "input.rs",
            "world.rs",
            "schemes.rs",
            "resources.rs",
            "perms.rs",
            "popover.rs",
            "raster.rs",
            "adblock.rs",
            "extensions.rs",
        ] {
            let path = dir.join(file);
            let src = std::fs::read_to_string(&path).unwrap();
            let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
            assert!(!has_word(prod, "App"), "{file} must never name App");
            for (i, line) in prod.lines().enumerate() {
                if line.contains("borrow_mut()") || line.contains(".borrow()") {
                    assert!(!line.contains("msg_send!"), "{file}:{}: RefCell borrow on same line as msg_send!", i + 1);
                }
            }
            let mut pos = 0;
            while let Some(fn_off) = prod[pos..].find("fn ") {
                let fn_start = pos + fn_off;
                let Some(brace_off) = prod[fn_start..].find('{') else { break };
                let mut depth = 0usize;
                let mut body_end = prod.len();
                for (rel, ch) in prod[fn_start + brace_off..].char_indices() {
                    match ch {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                body_end = fn_start + brace_off + rel + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                let body = &prod[fn_start..body_end];
                let mut open_depth: Option<usize> = None;
                let mut cur_depth = 0usize;
                for line in body.lines() {
                    let trimmed = line.trim();
                    for ch in trimmed.chars() {
                        if ch == '{' {
                            cur_depth += 1;
                        } else if ch == '}' {
                            cur_depth = cur_depth.saturating_sub(1);
                            if open_depth.is_some_and(|d| cur_depth < d) {
                                open_depth = None;
                            }
                        }
                    }
                    if !trimmed.starts_with("//") {
                        if trimmed.contains("borrow_mut()") || trimmed.contains(".borrow()") {
                            if !trimmed.ends_with(';') || trimmed.starts_with("let ") {
                                open_depth = Some(cur_depth);
                            }
                        } else if let Some(d) = open_depth {
                            let touches_webkit = trimmed.contains("msg_send!")
                                || (trimmed.contains("web_view.") && !trimmed.contains("i.web_view."))
                                || trimmed.contains("wv.")
                                || trimmed.contains("ucc.")
                                || trimmed.contains("frame_info.")
                                || trimmed.contains("decision_handler.")
                                || trimmed.contains("reply_handler.")
                                || trimmed.contains("navigation_action.")
                                || trimmed.contains("navigation_response.")
                                || trimmed.contains("callAsyncJavaScript")
                                || trimmed.contains("evaluateJavaScript")
                                || trimmed.contains("url_scheme_task.")
                                || trimmed.contains("task.");
                            assert!(!touches_webkit || cur_depth < d, "{file}: RefCell borrow still held at WebKit call in `{trimmed}`");
                        }
                    }
                }
                pos = body_end;
            }
        }
    }

    #[test]
    fn new_window_dedup_is_symmetric_and_handles_long_urls() {
        let make_inner = |setup: ViewSetup| {
            let (tx, _rx) = std::sync::mpsc::channel();
            Inner {
                id: 7,
                poster: Poster {
                    view: 7,
                    tx: tx.into(),
                    gate: ViewGate::new(),
                },
                setup,
                web_view: None,
                delegate: None,
                kvo: None,
                parent_flipped: false,
                last_bounds: None,
                visible: None,
                key_gate: webhost::KeyGate::default(),
                nav_counter: 0,
                pending_main: None,
                active_navs: HashMap::new(),
                current_main_nav: None,
                in_redirect: false,
                redirect_nav: None,
                main_response: None,
                termurion_uri: None,
                termurion_nav: None,
                model_load: None,
                model_nav: None,
                new_windows: webhost::NewWindowLimiter::default(),
                last_new_window: None,
                last_title: None,
                held_policy: Held::new(),
                held_schemes: Held::new(),
                held_menus: Held::new(),
                menu_probe: None,
                menu_probe_seq: 0,
                active_menu: None,
                scheme_tasks_by_ptr: HashMap::new(),
                scheme_handler: None,
                history_back_stop: false,
                msg_handler: None,
                world_open: false,
                world_opened: false,
                script_seq: 0,
                world_scripts: Vec::new(),
                frames: world::FrameTable::new(),
                page_frames: world::PageFrameTable::new(),
                perms: perms::PermsState::new(false),
                held_downloads: Held::new(),
                dl_starting: HashMap::new(),
                dl_active: HashMap::new(),
                dl_active_by_ptr: HashMap::new(),
                dl_limit: webhost::PermissionLimiter::default(),
                held_auths: Held::new(),
                held_trust: Held::new(),
                cert_failed: false,
                auth_cancelled: false,
                download_interrupted: false,
                local_doc_seq: 1 << 62,
                pending_local_docs: HashMap::new(),
                ext_store: None,
            }
        };

        // Both callbacks share `maybe_new_window`; a pair of calls for the same click dedups once
        // regardless of order, and does not waste a second NewWindowLimiter slot.
        let del_src = include_str!("delegate.rs");
        let del_prod = del_src.split("#[cfg(test)]").next().unwrap_or(del_src);
        assert_eq!(del_prod.matches("maybe_new_window(&uri, user)").count(), 2);
        let mut inner = make_inner(ViewSetup {
            new_windows: true,
            ..Default::default()
        });
        let long_url = format!("https://example.com/{}", "x".repeat(webhost::MAX_URL + 200));
        let first = inner.maybe_new_window(&long_url, true);
        let Some((_, Event::NewWindow { view, url })) = first else {
            panic!("first callback should post Event::NewWindow");
        };
        assert_eq!(view, 7);
        assert_eq!(url.len(), webhost::MAX_URL);
        assert!(inner.maybe_new_window(&long_url, true).is_none(), "second callback for same over-cap URL dedups");

        // Remaining 3 slots of NEW_WINDOWS_PER_SECOND (4) are still available after dedup.
        for n in 1..webhost::NEW_WINDOWS_PER_SECOND {
            let u = format!("https://example.com/p{n}");
            assert!(inner.maybe_new_window(&u, true).is_some(), "slot {n} still open");
            assert!(inner.maybe_new_window(&u, true).is_none(), "duplicate {n} deduped");
        }
        assert!(inner.maybe_new_window("https://example.com/over", true).is_none(), "5th distinct popup is rate-limited");

        // Disabled, suppressed, non-user, and non-web schemes are refused without recording.
        let suppressed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut inner_sup = make_inner(ViewSetup {
            new_windows: true,
            suppress_interruptions: Some(suppressed),
            ..Default::default()
        });
        assert!(inner_sup.maybe_new_window("https://example.com/a", true).is_none());
        assert!(inner.maybe_new_window("file:///etc/passwd", true).is_none());
        let mut inner_fresh = make_inner(ViewSetup {
            new_windows: true,
            ..Default::default()
        });
        assert!(inner_fresh.maybe_new_window("https://example.com/a", false).is_none());
        let mut inner_off = make_inner(ViewSetup::default());
        inner_off.setup.new_windows = false;
        assert!(inner_off.maybe_new_window("https://example.com/a", true).is_none());
    }

    #[test]
    fn a_failure_that_names_no_navigation_takes_the_current_one_and_its_url() {
        let rec = |nav, url: &str| NavRecord { nav, url: url.into() };
        let mut active = HashMap::from([(10, rec(1, "https://a.invalid/")), (20, rec(2, "https://b.invalid/"))]);
        let taken = delegate::take_failed_nav(&mut active, Some(2), 0, "https://shown.invalid/").expect("current");
        assert_eq!((taken.nav, taken.url.as_str(), active.len()), (2, "https://b.invalid/", 1));
        let taken = delegate::take_failed_nav(&mut active, Some(3), 0, "https://shown.invalid/").expect("unrecorded");
        assert_eq!((taken.nav, taken.url.as_str()), (3, "https://shown.invalid/"));
        assert!(delegate::take_failed_nav(&mut active, Some(1), 99, "").is_none(), "a named one is that one only");
        assert!(delegate::take_failed_nav(&mut active, None, 0, "").is_none());
    }

    #[test]
    fn a_frame_lists_as_many_resources_as_the_other_engines() {
        assert!(std::hint::black_box(resources::MAX_RESOURCES_PER_FRAME) >= 100_000);
    }

    #[test]
    fn frame_table_is_bounded() {
        let mut table = world::FrameTable::<u32>::new();
        assert_eq!(
            table.hello(true, None, String::new(), 0),
            vec![world::FrameChange::Alive(None)]
        );
        assert_eq!(
            table.hello(true, None, String::new(), 1),
            vec![world::FrameChange::Dead(None), world::FrameChange::Alive(None)]
        );
        let mut ids = Vec::new();
        for i in 1..=(crate::browser_world::MAX_FRAME_KEYS as u32) {
            let changes = table.hello(
                false,
                Some(format!("t{i}")),
                "https://sub.invalid".to_string(),
                i,
            );
            assert_eq!(changes.len(), 1);
            let world::FrameChange::Alive(Some(fid)) = changes[0] else {
                panic!("expected Alive subframe id for {i}");
            };
            ids.push(fid);
        }
        assert_eq!(table.list().len(), crate::browser_world::MAX_FRAME_KEYS);
        assert!(
            table
                .hello(
                    false,
                    Some("t99999".to_string()),
                    "https://sub.invalid".to_string(),
                    99_999
                )
                .is_empty(),
            "1025th distinct frame is dropped"
        );
        assert_eq!(table.list().len(), crate::browser_world::MAX_FRAME_KEYS);

        // Replacing an existing frame emits Dead(old) then Alive(new) without exceeding the cap.
        let replaced = table.hello(
            false,
            Some("t1".to_string()),
            "https://sub.invalid".to_string(),
            4242,
        );
        assert_eq!(replaced.len(), 2);
        assert_eq!(replaced[0], world::FrameChange::Dead(Some(ids[0])));
        let world::FrameChange::Alive(Some(new_id)) = replaced[1] else {
            panic!("expected Alive replacement");
        };
        assert_ne!(new_id, ids[0]);
        assert_eq!(table.get(new_id), Some(&4242));
        assert_eq!(table.list().len(), crate::browser_world::MAX_FRAME_KEYS);
        // Origin mismatch never looks up another origin's token.
        assert_eq!(
            table.lookup(false, Some("t1"), "https://evil.invalid", &4242),
            None
        );
        assert_eq!(
            table.lookup(false, Some("t1"), "https://sub.invalid", &4242),
            Some(Some(new_id))
        );

        table.reset();
        assert!(table.list().is_empty());
    }

    #[test]
    fn json_budget_rejects_oversized_deep_and_high_node_inputs() {
        use objc2::runtime::AnyObject;
        use objc2_foundation::{NSArray, NSMutableArray, NSNumber, NSString};

        let s_ok = NSString::from_str("hello");
        assert_eq!(world::object_to_json(&s_ok, 64), Ok("\"hello\"".to_string()));

        // Oversized NSString rejected by budget before serialization.
        let big = "a".repeat(200);
        let s_big = NSString::from_str(&big);
        assert!(world::object_to_json(&s_big, 128).is_err());

        // Deep nesting (> 128) rejected before NSJSONSerialization.
        let mut deep: Retained<NSArray<AnyObject>> = NSArray::array();
        for _ in 0..132 {
            let next: Retained<NSMutableArray<AnyObject>> = NSMutableArray::arrayWithCapacity(1);
            next.addObject(deep.as_ref());
            deep = Retained::into_super(next);
        }
        assert!(world::object_to_json(&deep, 1024 * 1024).is_err());

        // High node count (> MAX_JSON_NODES) rejected before NSJSONSerialization.
        let many: Retained<NSMutableArray<AnyObject>> =
            NSMutableArray::arrayWithCapacity(world::MAX_JSON_NODES + 5);
        let one = NSNumber::numberWithInt(1);
        for _ in 0..(world::MAX_JSON_NODES + 5) {
            many.addObject(one.as_ref());
        }
        assert!(world::object_to_json(&many, 10 * 1024 * 1024).is_err());
    }

    #[test]
    fn classify_js_distinguishes_expressions_statements_and_async_bodies() {
        assert_eq!(world::classify_js("  // c\n  1 + 1 "), world::JsKind::SingleExpr);
        assert_eq!(
            world::classify_js("(async () => { const a = 1; return await a; })()"),
            world::JsKind::SingleExpr
        );
        assert_eq!(
            world::classify_js("__termurionGate = Object.freeze({keys: []});"),
            world::JsKind::SingleExpr
        );
        assert_eq!(
            world::classify_js("const a = 1; let b = 2; a + b"),
            world::JsKind::SyncProgram
        );
        assert_eq!(
            world::classify_js("window.__forge(); 'ok'"),
            world::JsKind::SyncProgram
        );
        assert_eq!(
            world::classify_js("const a = 1; return await Promise.resolve(a);"),
            world::JsKind::AsyncBody
        );
    }

    #[test]
    fn wrap_eval_secret_nsstring_sets_async_call_flag() {
        let sync = crate::pwm::Secret::new("const x = 40; x + 2".to_string());
        let (sync_async, sync_ns) = world::wrap_eval_secret_nsstring(&sync).unwrap();
        assert!(!sync_async);
        assert_eq!(sync_ns.to_string(), "const x = 40; x + 2");

        let expr = crate::pwm::Secret::new("1 + 2".to_string());
        let (expr_async, expr_ns) = world::wrap_eval_secret_nsstring(&expr).unwrap();
        assert!(expr_async);
        assert_eq!(expr_ns.to_string(), "return 1 + 2");

        let async_body = crate::pwm::Secret::new(
            "const x = 21; return await Promise.resolve(x * 2);".to_string(),
        );
        let (body_async, body_ns) = world::wrap_eval_secret_nsstring(&async_body).unwrap();
        assert!(body_async);
        assert_eq!(
            body_ns.to_string(),
            "const x = 21; return await Promise.resolve(x * 2);"
        );
    }

    #[test]
    fn origin_of_frame_info_formats_ports() {
        assert_eq!(world::format_origin("https", "example.com", 0), "https://example.com");
        assert_eq!(world::format_origin("https", "example.com", 443), "https://example.com");
        assert_eq!(world::format_origin("http", "example.com", 80), "http://example.com");
        assert_eq!(world::format_origin("http", "example.com", 8080), "http://example.com:8080");
        assert_eq!(world::format_origin("https", "example.com", 8443), "https://example.com:8443");
        assert_eq!(world::format_origin("http", "127.0.0.1", 12345), "http://127.0.0.1:12345");
        assert_eq!(world::format_origin("http", "::1", 8080), "http://[::1]:8080");
        assert_eq!(world::format_origin("https", "[::1]", 443), "https://[::1]");
        assert_eq!(world::format_origin("", "", 0), "");
    }

    #[test]
    fn scheme_context_of_request() {
        assert_eq!(
            schemes::scheme_context_of_request("iterm2-about:settings", Some("iterm2-about:settings")),
            webhost::CONTEXT_DOCUMENT
        );
        assert_eq!(
            schemes::scheme_context_of_request("iterm2-about:settings#top", Some("iterm2-about:settings")),
            webhost::CONTEXT_DOCUMENT
        );
        assert_eq!(
            schemes::scheme_context_of_request("iterm2-about:settings", Some("https://example.com/")),
            webhost::CONTEXT_SUBRESOURCE
        );
        assert_eq!(
            schemes::scheme_context_of_request("iterm2-file:///etc/hosts", Some("https://example.com/")),
            webhost::CONTEXT_SUBRESOURCE
        );
        assert_eq!(
            schemes::scheme_context_of_request("iterm2-about:settings", None),
            webhost::CONTEXT_SUBRESOURCE
        );
    }

    #[test]
    fn archive_decode_rejects_non_dictionary() {
        use objc2_foundation::NSData;
        let array_plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><array><string>not-a-dict</string></array></plist>"#;
        let data = NSData::with_bytes(array_plist);
        assert!(resources::decode_web_archive(&data, "https://example.com/", 1024).is_err());

        let str_plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><string>hello</string></plist>"#;
        let data2 = NSData::with_bytes(str_plist);
        assert!(resources::decode_web_archive(&data2, "https://example.com/", 1024).is_err());

        let bad_bytes = NSData::with_bytes(b"not a plist at all");
        assert!(resources::decode_web_archive(&bad_bytes, "https://example.com/", 1024).is_err());
    }

    #[test]
    fn archive_decode_reads_main_subresource_miss_and_cap() {
        use base64::Engine as _;
        use objc2_foundation::NSData;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>WebMainResource</key>
  <dict>
    <key>WebResourceURL</key>
    <string>https://example.com/</string>
    <key>WebResourceData</key>
    <data>{}</data>
  </dict>
  <key>WebSubresources</key>
  <array>
    <dict>
      <key>WebResourceURL</key>
      <string>https://example.com/app.css</string>
      <key>WebResourceData</key>
      <data>{}</data>
    </dict>
    <dict>
      <key>WebResourceURL</key>
      <string>https://example.com/dot.png</string>
      <key>WebResourceData</key>
      <data>{}</data>
    </dict>
  </array>
</dict>
</plist>"#,
            b64(b"<html>main</html>"),
            b64(b"body{}"),
            b64(b"\x89PNG")
        );
        let data = NSData::with_bytes(xml.as_bytes());
        assert_eq!(
            resources::decode_web_archive(&data, "https://example.com/", 1024),
            Ok(Some(b"<html>main</html>".to_vec()))
        );
        assert_eq!(
            resources::decode_web_archive(&data, "https://example.com/#frag", 1024),
            Ok(Some(b"<html>main</html>".to_vec()))
        );
        assert_eq!(
            resources::decode_web_archive(&data, "https://example.com/app.css", 1024),
            Ok(Some(b"body{}".to_vec()))
        );
        assert_eq!(
            resources::decode_web_archive(&data, "https://example.com/dot.png", 1024),
            Ok(Some(b"\x89PNG".to_vec()))
        );
        assert_eq!(
            resources::decode_web_archive(&data, "https://example.com/missing.js", 1024),
            Ok(None)
        );
        assert_eq!(
            resources::decode_web_archive(&data, "https://example.com/", 4),
            Err(crate::devtools::TOO_LARGE.to_string())
        );
        assert_eq!(
            resources::decode_web_archive(&data, "https://example.com/app.css", 4),
            Err(crate::devtools::TOO_LARGE.to_string())
        );
    }

    #[test]
    fn shut_clears_stopped_scheme_tasks_without_double_failing() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let shut_fn = &prod[prod.find("fn shut(").unwrap()..prod.find("fn back_item_is_first_about_blank").unwrap()];
        let stop_pos = shut_fn.find("wv.stopLoading()").expect("stopLoading in shut");
        // Past the branch with no web view, nothing clears the map before `stopLoading`.
        let with_view = shut_fn.find("if let Some(kvo) = kvo").expect("web view path");
        assert!(!shut_fn[with_view..stop_pos].contains("scheme_tasks_by_ptr.clear()"));
        let refuse_pos = shut_fn.rfind("for refuse in scheme_refusals").expect("scheme_refusals loop in shut");
        let clear_pos = shut_fn.rfind("scheme_tasks_by_ptr.clear()").expect("clear after scheme_refusals");
        assert!(stop_pos < refuse_pos, "stopLoading must run before scheme_refusals");
        assert!(refuse_pos < clear_pos, "scheme_tasks_by_ptr.clear() must run after scheme_refusals");

        // Simulate stopURLSchemeTask: firing while refusals are drained (during stopLoading)
        // and verifying the stopped task is never failed twice.
        let mut held: Held<Rc<Cell<bool>>> = Held::new();
        let mut by_ptr: HashMap<usize, (u64, Rc<Cell<bool>>)> = HashMap::new();
        let failed: Rc<RefCell<Vec<usize>>> = Rc::new(RefCell::new(Vec::new()));

        let s1 = Rc::new(Cell::new(false));
        let s1_ref = s1.clone();
        let f1 = failed.clone();
        let t1 = held.insert(s1.clone(), move |stopped| {
            if !stopped.get() {
                stopped.set(true);
                f1.borrow_mut().push(1);
            }
        });
        by_ptr.insert(101, (t1, s1_ref));

        let s2 = Rc::new(Cell::new(false));
        let s2_ref = s2.clone();
        let f2 = failed.clone();
        let t2 = held.insert(s2.clone(), move |stopped| {
            if !stopped.get() {
                stopped.set(true);
                f2.borrow_mut().push(2);
            }
        });
        by_ptr.insert(202, (t2, s2_ref));

        let refusals = held.drain_refusals();
        // Simulated stopURLSchemeTask: for task 101 during stopLoading() while by_ptr is still populated.
        if let Some((tok, stopped)) = by_ptr.remove(&101) {
            stopped.set(true);
            held.answer(tok, |_| {});
        }
        for refuse in refusals {
            refuse();
        }
        by_ptr.clear();
        assert_eq!(*failed.borrow(), vec![2]);
        assert!(!held.answer(t1, |_| {}));
        assert!(!held.answer(t2, |_| {}));
    }

    #[test]
    fn gate_takes_a_shortcut_chord() {
        let gate = webhost::KeyGate(Rc::new(RefCell::new(webhost::KeyTable {
            take: Box::new(|vk, mods| vk == 0x54 && mods == crate::browser_keys::WIN),
        })));
        assert!(input::key_decision(&gate, 0x54, crate::browser_keys::WIN));
        assert!(!input::key_decision(&gate, 0x41, 0));
        assert!(!input::key_decision(&gate, 0x54, 0));
        assert_eq!(
            input::mods_from_flags(objc2_app_kit::NSEventModifierFlags::Command),
            crate::browser_keys::WIN
        );
    }

    #[test]
    fn css_view_coordinate_conversion() {
        let pt = input::css_to_view_point(100.0, 40.0, 1.5, 1.0, 600.0, true);
        assert_eq!((pt.x, pt.y), (150.0, 60.0));
        let back = input::view_to_css_point(pt, 1.5, 1.0, 600.0, true);
        assert!((back.0 - 100.0).abs() < 1e-9 && (back.1 - 40.0).abs() < 1e-9);

        let pt_unflipped = input::css_to_view_point(100.0, 40.0, 1.5, 1.0, 600.0, false);
        assert_eq!((pt_unflipped.x, pt_unflipped.y), (150.0, 540.0));
        let back_unflipped = input::view_to_css_point(pt_unflipped, 1.5, 1.0, 600.0, false);
        assert!((back_unflipped.0 - 100.0).abs() < 1e-9 && (back_unflipped.1 - 40.0).abs() < 1e-9);
    }

    #[test]
    fn context_menu_filtering_and_expiry() {
        use objc2_app_kit::{NSMenuItem, NSUserInterfaceItemIdentification};
        use objc2_foundation::NSString;

        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let make_item = |title: &str, id: Option<&str>| {
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    NSMenuItem::alloc(mtm),
                    &NSString::from_str(title),
                    None,
                    &NSString::from_str(""),
                )
            };
            if let Some(id_str) = id {
                let ns_id = NSString::from_str(id_str);
                item.setIdentifier(Some(&ns_id));
            }
            item
        };

        let native = vec![
            NSMenuItem::separatorItem(mtm),
            make_item("Save Page As", Some("saveAs")),
            make_item("Copy", Some("copy")),
            NSMenuItem::separatorItem(mtm),
            make_item("Print", Some("print")),
            NSMenuItem::separatorItem(mtm),
        ];
        let kept = input::filter_native_items(&native);
        let kept_titles: Vec<String> = kept.iter().map(|i| i.title().to_string()).collect();
        assert_eq!(kept_titles, vec!["Copy".to_string()]);

        let (tx, _rx) = std::sync::mpsc::channel();
        let inner = Rc::new(RefCell::new(Inner {
            id: 1,
            poster: Poster {
                view: 1,
                tx: tx.into(),
                gate: ViewGate::new(),
            },
            setup: ViewSetup::default(),
            web_view: None,
            delegate: None,
            kvo: None,
            parent_flipped: false,
            last_bounds: None,
            visible: None,
            key_gate: webhost::KeyGate::default(),
            nav_counter: 0,
            pending_main: None,
            active_navs: HashMap::new(),
            current_main_nav: None,
            in_redirect: false,
            redirect_nav: None,
            main_response: None,
            termurion_uri: None,
            termurion_nav: None,
            model_load: None,
            model_nav: None,
            new_windows: webhost::NewWindowLimiter::default(),
            last_new_window: None,
            last_title: None,
            held_policy: Held::new(),
            held_schemes: Held::new(),
            held_menus: Held::new(),
            menu_probe: None,
            menu_probe_seq: 0,
            active_menu: None,
            scheme_tasks_by_ptr: HashMap::new(),
            scheme_handler: None,
            history_back_stop: false,
            msg_handler: None,
            world_open: false,
            world_opened: false,
            script_seq: 0,
            world_scripts: Vec::new(),
            frames: world::FrameTable::new(),
            page_frames: world::PageFrameTable::new(),
            perms: perms::PermsState::new(false),
            held_downloads: Held::new(),
            dl_starting: HashMap::new(),
            dl_active: HashMap::new(),
            dl_active_by_ptr: HashMap::new(),
            dl_limit: webhost::PermissionLimiter::default(),
            held_auths: Held::new(),
            held_trust: Held::new(),
            cert_failed: false,
            auth_cancelled: false,
            download_interrupted: false,
            local_doc_seq: 1 << 62,
            pending_local_docs: HashMap::new(),
            ext_store: None,
        }));
        let target = input::MenuActionTarget::new(mtm, Rc::downgrade(&inner), 5);
        let menu = input::build_context_menu(
            mtm,
            &[
                webhost::MenuEntry::Custom {
                    id: 1,
                    label: "A && B".into(),
                    enabled: true,
                    icon_png: None,
                },
                webhost::MenuEntry::Separator,
                webhost::MenuEntry::Native,
            ],
            &native,
            &target,
        );
        let labels: Vec<String> = menu
            .itemArray()
            .iter()
            .map(|i| {
                if i.isSeparatorItem() {
                    "-".to_string()
                } else {
                    i.title().to_string()
                }
            })
            .collect();
        assert_eq!(labels, vec!["A & B", "-", "Copy"]);

        let old = input::HeldMenu {
            items: Vec::new(),
            location_in_view: NSPoint::new(0.0, 0.0),
            created_at: Instant::now() - Duration::from_secs(3),
            bounds_at_open: None,
            frame_at_open: NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(0.0, 0.0)),
            window_frame_at_open: None,
            parent_ptr_at_open: 0,
        };
        assert!(old.is_expired());
    }

    #[test]
    fn context_menu_gate_checks_setup_visibility_and_pending_cap() {
        assert!(!input::should_intercept_context_menu(false, Some(true), 0));
        assert!(!input::should_intercept_context_menu(false, None, 0));
        assert!(!input::should_intercept_context_menu(true, Some(false), 0));
        assert!(!input::should_intercept_context_menu(
            true,
            Some(true),
            webhost::MAX_PENDING_MENUS
        ));
        assert!(!input::should_intercept_context_menu(
            true,
            Some(true),
            webhost::MAX_PENDING_MENUS + 1
        ));
        assert!(input::should_intercept_context_menu(true, Some(true), 0));
        assert!(input::should_intercept_context_menu(
            true,
            None,
            webhost::MAX_PENDING_MENUS - 1
        ));
    }

    #[test]
    fn permission_kinds_match_webview2_numbers() {
        use crate::browser_perms::{KindRoute, PermissionType, from_kind, route_kind};
        use objc2_web_kit::WKMediaCaptureType;

        assert_eq!(perms::COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, 1);
        assert_eq!(perms::COREWEBVIEW2_PERMISSION_KIND_CAMERA, 2);
        assert_eq!(perms::COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION, 3);
        assert_eq!(perms::COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS, 4);

        assert_eq!(
            perms::media_capture_kinds(WKMediaCaptureType::Camera),
            &[2]
        );
        assert_eq!(
            perms::media_capture_kinds(WKMediaCaptureType::Microphone),
            &[1]
        );
        assert_eq!(
            perms::media_capture_kinds(WKMediaCaptureType::CameraAndMicrophone),
            &[2, 1]
        );
        assert_eq!(perms::media_capture_kinds(WKMediaCaptureType(99)), &[] as &[i32]);

        assert_eq!(from_kind(1), Some(PermissionType::Microphone));
        assert_eq!(from_kind(2), Some(PermissionType::Camera));
        assert_eq!(from_kind(3), Some(PermissionType::Geolocation));
        assert_eq!(from_kind(4), Some(PermissionType::Notification));
        assert_eq!(route_kind(1), KindRoute::Ask(PermissionType::Microphone));
        assert_eq!(route_kind(2), KindRoute::Ask(PermissionType::Camera));
        assert_eq!(route_kind(3), KindRoute::Ask(PermissionType::Geolocation));
        assert_eq!(route_kind(4), KindRoute::Ask(PermissionType::Notification));
    }

    #[test]
    fn download_progress_is_rate_limited() {
        let t0 = Instant::now();
        let mut throttle = downloads::ProgressThrottle::new(None);
        assert!(throttle.should_emit(t0), "first progress event emits immediately");
        assert!(!throttle.should_emit(t0 + Duration::from_millis(50)), "50ms is inside 250ms window");
        assert!(!throttle.should_emit(t0 + Duration::from_millis(249)), "249ms is inside 250ms window");
        assert!(throttle.should_emit(t0 + Duration::from_millis(250)), "250ms boundary emits");
        assert!(!throttle.should_emit(t0 + Duration::from_millis(300)), "50ms after second emit is rate-limited");
        throttle.stop();
        assert!(!throttle.should_emit(t0 + Duration::from_secs(5)), "stopped throttle never emits");
    }

    #[test]
    fn proxy_args_parse_and_strip_ipv6_brackets() {
        assert_eq!(store::parse_proxy_args(""), None);
        assert_eq!(
            store::parse_proxy_args("--proxy-server=http://127.0.0.1:8118"),
            Some(("127.0.0.1".to_string(), 8118))
        );
        assert_eq!(
            store::parse_proxy_args("--proxy-server=http://[::1]:3128"),
            Some(("::1".to_string(), 3128))
        );
        assert_eq!(
            store::parse_proxy_args("--proxy-server=http://proxy.local:8080"),
            Some(("proxy.local".to_string(), 8080))
        );
        assert_eq!(store::parse_proxy_args("--proxy-server=http://bad host:80"), None);
    }

    #[test]
    fn auth_challenge_and_uri_round_trip() {
        let ch = downloads::format_auth_challenge("Basic", Some(r#"My "Realm" \ 1"#), None);
        let (scheme, realm) = crate::browser_basic_auth::parse_challenge(&ch);
        assert_eq!(scheme, "Basic");
        assert_eq!(realm, r#"My "Realm" \ 1"#);

        let raw_ch = downloads::format_auth_challenge("Basic", Some("ignored"), Some("Digest realm=\"Server\""));
        assert_eq!(
            crate::browser_basic_auth::parse_challenge(&raw_ch),
            ("Digest".to_string(), "Server".to_string())
        );

        let uri = downloads::format_auth_uri(false, None, Some("https"), None, "Example.COM", 8443);
        assert_eq!(uri, "https://example.com:8443/");
        assert!(crate::browser_basic_auth::space_of(&uri, "Server").is_some());

        let proxy_uri = downloads::format_auth_uri(true, Some("https://site.test/"), None, Some("http"), "127.0.0.1", 8118);
        assert_eq!(proxy_uri, "http://127.0.0.1:8118/");
    }

    #[test]
    fn adblock_identifier_changes_with_the_list() {
        let a = adblock::identifier_for_list(r#"[{"trigger":{"url-filter":"ads\\.test"},"action":{"type":"block"}}]"#);
        let b = adblock::identifier_for_list(r#"[{"trigger":{"url-filter":"track\\.test"},"action":{"type":"block"}}]"#);
        assert!(a.starts_with("termurion-adblock-"), "{a}");
        assert!(b.starts_with("termurion-adblock-"), "{b}");
        assert_ne!(a, b);
        assert_eq!(a, adblock::identifier_for_list(r#"[{"trigger":{"url-filter":"ads\\.test"},"action":{"type":"block"}}]"#));
    }

    #[test]
    fn print_uses_the_sheet_form() {
        let src = include_str!("mod.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let at = prod.find("pub fn print_ui(").expect("print_ui exists");
        let body = &prod[at..at + prod[at..].find("\n    pub fn ").unwrap_or(prod.len() - at)];
        assert!(body.contains("runOperationModalForWindow"), "print_ui must run as a sheet: {body}");
        assert!(!body.contains("runOperation]"), "print_ui must never call blocking runOperation");
    }

    #[test]
    fn extension_support_by_version() {
        assert_eq!(
            extensions::support_for_version((15, 3)),
            webhost::ExtensionSupport::Unsupported("Extensions not supported on this macOS version")
        );
        assert_eq!(
            extensions::support_for_version((15, 4)),
            webhost::ExtensionSupport::Supported
        );
        assert_eq!(
            extensions::support_for_version((16, 0)),
            webhost::ExtensionSupport::Supported
        );
    }

    #[test]
    fn macos_browser_available() {
        assert!(available().is_ok());
        assert!(!default_view_in_private());
        assert!(runtime_version(None).is_ok());
        assert!(fixed_runtime_check("x").is_err());
        assert!(local_appdata().is_some());
    }

    #[test]
    fn auth_challenge_cancels_negotiate_client_cert_and_unknown_methods() {
        use downloads::AuthMethodAction;

        for basic_auth in [false, true] {
            for method in [
                "NSURLAuthenticationMethodNegotiate",
                "NSURLAuthenticationMethodClientCertificate",
                "NSURLAuthenticationMethodCustomUnknown",
                "",
            ] {
                assert_eq!(
                    downloads::auth_method_action(method, false, basic_auth),
                    AuthMethodAction::Cancel,
                    "method={method} basic_auth={basic_auth}"
                );
                assert_eq!(
                    downloads::auth_method_action(method, true, basic_auth),
                    AuthMethodAction::Cancel,
                    "method={method} basic_auth={basic_auth}"
                );
            }
        }

        assert_eq!(
            downloads::auth_method_action("NSURLAuthenticationMethodServerTrust", false, false),
            AuthMethodAction::ServerTrustDefaultHandling
        );
        assert_eq!(
            downloads::auth_method_action("NSURLAuthenticationMethodServerTrust", true, false),
            AuthMethodAction::ServerTrustEvaluate
        );

        for (method, word) in [
            ("NSURLAuthenticationMethodHTTPBasic", "Basic"),
            ("NSURLAuthenticationMethodHTTPDigest", "Digest"),
            ("NSURLAuthenticationMethodNTLM", "NTLM"),
        ] {
            assert_eq!(
                downloads::auth_method_action(method, false, false),
                AuthMethodAction::Cancel,
                "{method} must cancel when basic_auth=false"
            );
            assert_eq!(
                downloads::auth_method_action(method, false, true),
                AuthMethodAction::Prompt(word),
                "{method} must prompt when basic_auth=true"
            );
        }
    }

    #[test]
    fn active_menu_cancelled_on_close_hide_move_and_reparent() {
        let mod_src = include_str!("mod.rs").split("#[cfg(test)]").next().unwrap();
        for name in ["fn shut(", "fn set_bounds(", "fn set_visible("] {
            let body = &mod_src[mod_src.find(name).unwrap()..];
            let body = &body[..body.find("\n    }\n").or_else(|| body.find("\n}\n")).unwrap()];
            assert!(body.contains("cancel_active_menu("), "{name} must cancel active_menu");
        }
        let input_src = include_str!("input.rs");
        let drop_body = &input_src[input_src.find("pub fn drop_pending_menus(").unwrap()..];
        let drop_body = &drop_body[..drop_body.find("\n}\n").unwrap()];
        assert!(drop_body.contains("cancel_active_menu("), "drop_pending_menus must cancel active_menu");
    }
}
