//! `TermurionWebView` (`WKWebView` subclass), `BrowserDelegate` (`WKNavigationDelegate` +
//! `WKUIDelegate`), and `KvoObserver`. Delegate methods never touch the app; they only update
//! local backend state and post semantic events to the view's `Sink`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Weak;
use std::sync::atomic::Ordering;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSEvent, NSMenu};
use objc2_foundation::{
    NSDictionary, NSError, NSHTTPURLResponse, NSKeyValueChangeKey, NSRect, NSString,
    NSURLAuthenticationChallenge, NSURLCredential, NSURLSessionAuthChallengeDisposition,
};
use objc2_web_kit::{
    WKDownload, WKFrameInfo, WKMediaCaptureType, WKNavigation, WKNavigationAction,
    WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKNavigationType, WKPermissionDecision, WKSecurityOrigin,
    WKUIDelegate, WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};

use super::{Inner, NavRecord, PendingNav, Poster};
use crate::webhost::{self, Event};

pub struct DelegateIvars {
    pub inner: Weak<RefCell<Inner>>,
}

define_class!(
    #[unsafe(super(WKWebView))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionWebView"]
    #[ivars = DelegateIvars]
    pub struct TermurionWebView;

    impl TermurionWebView {
        #[unsafe(method(performKeyEquivalent:))]
        unsafe fn perform_key_equivalent(&self, event: &NSEvent) -> Bool {
            if super::input::handle_key_event(&self.ivars().inner, event) {
                return Bool::YES;
            }
            unsafe { msg_send![super(self), performKeyEquivalent: event] }
        }

        #[unsafe(method(keyDown:))]
        unsafe fn key_down(&self, event: &NSEvent) {
            if super::input::handle_key_event(&self.ivars().inner, event) {
                return;
            }
            let _: () = unsafe { msg_send![super(self), keyDown: event] };
        }

        #[unsafe(method(rightMouseDown:))]
        unsafe fn right_mouse_down(&self, event: &NSEvent) {
            super::input::on_right_mouse_down(&self.ivars().inner, self, event);
            let _: () = unsafe { msg_send![super(self), rightMouseDown: event] };
        }

        #[unsafe(method(becomeFirstResponder))]
        unsafe fn become_first_responder(&self) -> Bool {
            let ok: Bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if ok.as_bool() {
                super::input::handle_focus_change(&self.ivars().inner, true);
            }
            ok
        }

        #[unsafe(method(resignFirstResponder))]
        unsafe fn resign_first_responder(&self) -> Bool {
            let ok: Bool = unsafe { msg_send![super(self), resignFirstResponder] };
            if ok.as_bool() {
                super::input::handle_focus_change(&self.ivars().inner, false);
            }
            ok
        }

        #[unsafe(method(willOpenMenu:withEvent:))]
        unsafe fn will_open_menu_with_event(&self, menu: &NSMenu, event: &NSEvent) {
            if super::input::is_own_active_menu(&self.ivars().inner, menu) {
                return;
            }
            let _: () = unsafe { msg_send![super(self), willOpenMenu: menu, withEvent: event] };
            super::input::will_open_menu(&self.ivars().inner, self, menu, event);
        }
    }
);

impl TermurionWebView {
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        config: &WKWebViewConfiguration,
        inner: Weak<RefCell<Inner>>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { inner });
        unsafe { msg_send![super(this), initWithFrame: frame, configuration: config] }
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionWebDelegate"]
    #[ivars = DelegateIvars]
    pub struct BrowserDelegate;

    unsafe impl NSObjectProtocol for BrowserDelegate {}

    unsafe impl WKNavigationDelegate for BrowserDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        unsafe fn decide_policy_for_navigation_action(
            &self,
            web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                decision_handler.call((WKNavigationActionPolicy::Cancel,));
                return;
            };

            let target_frame = unsafe { navigation_action.targetFrame() };
            let req = unsafe { navigation_action.request() };
            let uri = req
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let nav_type = unsafe { navigation_action.navigationType() };
            let source_url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());

            let user = matches!(
                nav_type,
                WKNavigationType::LinkActivated
                    | WKNavigationType::FormSubmitted
                    | WKNavigationType::FormResubmitted
                    | WKNavigationType::BackForward
            );
            let kind = if nav_type == WKNavigationType::BackForward {
                webhost::NAV_KIND_HISTORY
            } else {
                0
            };

            if target_frame.is_none() {
                let to_post = {
                    let mut i = inner_rc.borrow_mut();
                    i.maybe_new_window(&uri, user)
                };
                if let Some((poster, ev)) = to_post {
                    poster.post(ev);
                }
                decision_handler.call((WKNavigationActionPolicy::Cancel,));
                return;
            }

            let is_main = target_frame.as_ref().is_some_and(|f| unsafe { f.isMainFrame() });
            let should_download = unsafe {
                navigation_action.respondsToSelector(sel!(shouldPerformDownload))
                    && navigation_action.shouldPerformDownload()
            };
            if !is_main {
                let cancel_sub = {
                    let i = inner_rc.borrow();
                    let by_model = i.current_main_nav.is_some_and(|n| i.model_nav == Some(n));
                    webhost::frame_nav_cancelled(&uri) || (by_model && webhost::private_host(&uri))
                };
                let policy = if cancel_sub {
                    WKNavigationActionPolicy::Cancel
                } else if should_download {
                    subframe_download_policy(&inner_rc)
                } else {
                    WKNavigationActionPolicy::Allow
                };
                decision_handler.call((policy,));
                return;
            }

            enum Outcome {
                Cancel(Option<(Poster, Event)>),
                Download,
                Allow(Poster, Vec<Event>),
            }

            let outcome = {
                let mut i = inner_rc.borrow_mut();
                let redirect = std::mem::take(&mut i.in_redirect);
                let nav_id = if redirect {
                    i.redirect_nav
                        .or(i.current_main_nav)
                        .unwrap_or_else(|| {
                            i.nav_counter += 1;
                            i.nav_counter
                        })
                } else {
                    i.nav_counter += 1;
                    i.nav_counter
                };

                let mut by_termurion = false;
                if let Some((t_url, at)) = i.termurion_uri.clone() {
                    if at.elapsed() > Duration::from_secs(30) {
                        i.termurion_uri = None;
                    } else if webhost::same_navigation_uri(&t_url, &uri) {
                        i.termurion_uri = None;
                        by_termurion = true;
                    }
                }
                if by_termurion {
                    i.termurion_nav = Some(nav_id);
                } else if !redirect {
                    i.termurion_nav = None;
                }
                let termurion_chain = redirect && i.termurion_nav == Some(nav_id);

                if !redirect {
                    let model = !by_termurion
                        && i.model_load
                            .take()
                            .is_some_and(|at| at.elapsed() <= Duration::from_secs(30));
                    i.model_nav = model.then_some(nav_id);
                }
                let by_model = i.model_nav == Some(nav_id);

                let suppressed = i
                    .setup
                    .suppress_interruptions
                    .as_ref()
                    .is_some_and(|f| f.load(Ordering::SeqCst));
                let hover_allowlist = if suppressed {
                    i.setup.hover_allowlist.clone()
                } else {
                    None
                };
                let policy = webhost::NavPolicy {
                    guard_local_schemes: i.setup.guard_local_schemes,
                    allowed_schemes: i.setup.allowed_schemes.clone(),
                    local_root: i.poster.gate.local_root(),
                    hover_allowlist,
                };
                let info = webhost::NavInfo {
                    target: &uri,
                    source: webhost::redirect_source(source_url.as_deref(), termurion_chain),
                    user,
                    redirect,
                    by_termurion,
                    by_model,
                };
                let allowed = !webhost::history_refused(kind, &uri)
                    && webhost::nav_verdict(&info, &policy, &super::macos_file_url_local);
                let (capped, over) = webhost::cap_url(&uri);

                if !allowed {
                    let ev = (!suppressed && webhost::refused_click(&info, allowed)).then(|| {
                        (
                            i.poster.clone(),
                            Event::Refused {
                                view: i.id,
                                url: capped,
                                user,
                            },
                        )
                    });
                    Outcome::Cancel(ev)
                } else {
                    let gate = i
                        .setup
                        .nav_gate
                        .as_ref()
                        .map(|g| g.load(Ordering::SeqCst));
                    match webhost::nav_gate(gate, &uri, by_termurion, over) {
                        webhost::GateAct::Cancel => Outcome::Cancel(None),
                        webhost::GateAct::Park => Outcome::Cancel(Some((
                            i.poster.clone(),
                            Event::Parked {
                                view: i.id,
                                url: capped,
                                user,
                                redirect,
                                by_termurion,
                                history: kind == webhost::NAV_KIND_HISTORY,
                                source: source_url,
                            },
                        ))),
                        webhost::GateAct::Open => {
                            if i.setup.redirect_file_urls && webhost::scheme_of(&uri) == "file" {
                                let ev = (!over
                                    && webhost::file_redirect_allowed(
                                        source_url.as_deref(),
                                        by_termurion,
                                    ))
                                .then(|| {
                                    (
                                        i.poster.clone(),
                                        Event::FileRedirect {
                                            view: i.id,
                                            uri: capped,
                                        },
                                    )
                                });
                                Outcome::Cancel(ev)
                            } else if should_download {
                                if !i.setup.downloads {
                                    Outcome::Cancel(None)
                                } else if super::store::macos_version() < (11, 3) {
                                    Outcome::Cancel(Some((
                                        i.poster.clone(),
                                        Event::DownloadRefused { view: i.id },
                                    )))
                                } else {
                                    Outcome::Download
                                }
                            } else {
                                if redirect {
                                    if let Some(rec) = i
                                        .active_navs
                                        .values_mut()
                                        .find(|r| r.nav == nav_id)
                                    {
                                        rec.url = capped.clone();
                                    }
                                } else {
                                    i.pending_main = Some(PendingNav {
                                        nav: nav_id,
                                        url: capped.clone(),
                                    });
                                }
                                let poster = i.poster.clone();
                                let view = i.id;
                                Outcome::Allow(
                                    poster,
                                    vec![
                                        Event::Starting {
                                            view,
                                            url: capped,
                                            kind,
                                            user,
                                            redirect,
                                            nav: nav_id,
                                        },
                                        Event::Loading(view, true),
                                    ],
                                )
                            }
                        }
                    }
                }
            };

            match outcome {
                Outcome::Cancel(ev) => {
                    if let Some((poster, event)) = ev {
                        poster.post(event);
                    }
                    decision_handler.call((WKNavigationActionPolicy::Cancel,));
                }
                Outcome::Download => {
                    decision_handler.call((WKNavigationActionPolicy::Download,));
                }
                Outcome::Allow(poster, events) => {
                    for event in events {
                        poster.post(event);
                    }
                    decision_handler.call((WKNavigationActionPolicy::Allow,));
                }
            }
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        unsafe fn decide_policy_for_navigation_response(
            &self,
            _web_view: &WKWebView,
            navigation_response: &WKNavigationResponse,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            let is_main = unsafe { navigation_response.isForMainFrame() };
            let can_show = unsafe { navigation_response.canShowMIMEType() };
            let resp = unsafe { navigation_response.response() };
            let http = resp.downcast_ref::<NSHTTPURLResponse>();
            let http_status = http.map(|h| h.statusCode() as i32).unwrap_or(0);
            let is_attachment = http
                .and_then(|h| h.valueForHTTPHeaderField(&NSString::from_str("Content-Disposition")))
                .is_some_and(|cd| cd.to_string().to_ascii_lowercase().contains("attachment"));
            let should_download =
                is_attachment || (!can_show && (http_status == 0 || http_status < 400));

            enum RespOutcome {
                Allow,
                Cancel,
                Refuse(Poster, Event),
                Download,
            }

            let outcome = if let Some(inner_rc) = self.ivars().inner.upgrade() {
                let mut i = inner_rc.borrow_mut();
                if should_download {
                    if !i.setup.downloads {
                        RespOutcome::Cancel
                    } else if super::store::macos_version() < (11, 3) {
                        RespOutcome::Refuse(i.poster.clone(), Event::DownloadRefused { view: i.id })
                    } else {
                        if is_main {
                            i.download_interrupted = true;
                        }
                        RespOutcome::Download
                    }
                } else {
                    if is_main && let Some(nav) = i.current_main_nav {
                        i.main_response = Some((nav, http_status));
                    }
                    RespOutcome::Allow
                }
            } else if should_download {
                RespOutcome::Cancel
            } else {
                RespOutcome::Allow
            };

            match outcome {
                RespOutcome::Allow => decision_handler.call((WKNavigationResponsePolicy::Allow,)),
                RespOutcome::Cancel => decision_handler.call((WKNavigationResponsePolicy::Cancel,)),
                RespOutcome::Refuse(poster, ev) => {
                    poster.post(ev);
                    decision_handler.call((WKNavigationResponsePolicy::Cancel,));
                }
                RespOutcome::Download => {
                    decision_handler.call((WKNavigationResponsePolicy::Download,));
                }
            }
        }

        #[unsafe(method(webView:didStartProvisionalNavigation:))]
        unsafe fn did_start_provisional_navigation(
            &self,
            _web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let key = navigation.map(|n| n as *const WKNavigation as usize).unwrap_or(0);
            let mut i = inner_rc.borrow_mut();
            i.cert_failed = false;
            i.auth_cancelled = false;
            i.download_interrupted = false;
            let pending = i.pending_main.take();
            let (nav, url) = match pending {
                Some(p) => (p.nav, p.url),
                None => {
                    i.nav_counter += 1;
                    (i.nav_counter, String::new())
                }
            };
            i.current_main_nav = Some(nav);
            if key != 0 {
                i.active_navs.insert(key, NavRecord { nav, url });
            }
        }

        #[unsafe(method(webView:didReceiveServerRedirectForProvisionalNavigation:))]
        unsafe fn did_receive_server_redirect_for_provisional_navigation(
            &self,
            _web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let key = navigation.map(|n| n as *const WKNavigation as usize).unwrap_or(0);
            let mut i = inner_rc.borrow_mut();
            i.in_redirect = true;
            i.redirect_nav = if key != 0 {
                i.active_navs.get(&key).map(|r| r.nav).or(i.current_main_nav)
            } else {
                i.current_main_nav
            };
        }

        #[unsafe(method(webView:didCommitNavigation:))]
        unsafe fn did_commit_navigation(
            &self,
            web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let current_url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            let key = navigation.map(|n| n as *const WKNavigation as usize).unwrap_or(0);
            let to_post = {
                let mut i = inner_rc.borrow_mut();
                i.in_redirect = false;
                i.redirect_nav = None;
                i.frames.reset();
                i.page_frames.reset();
                let mut evs = vec![Event::WorldReset { view: i.id }];
                let nav = if key != 0 {
                    i.active_navs
                        .get(&key)
                        .map(|r| r.nav)
                        .or(i.current_main_nav)
                } else {
                    i.current_main_nav
                };
                if let Some(nav_id) = nav {
                    evs.push(Event::Committed {
                        view: i.id,
                        nav: nav_id,
                    });
                    if let Some(ref u) = current_url {
                        evs.push(Event::Source(i.id, webhost::cap_url(u).0));
                    }
                }
                (i.poster.clone(), evs)
            };
            for ev in to_post.1 {
                to_post.0.post(ev);
            }
            super::perms::on_commit(&inner_rc, current_url.as_deref());
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        unsafe fn did_finish_navigation(
            &self,
            web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let fallback_url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString())
                .map(|s| webhost::cap_url(&s.to_string()).0)
                .unwrap_or_default();
            let key = navigation.map(|n| n as *const WKNavigation as usize).unwrap_or(0);
            let to_post = {
                let mut i = inner_rc.borrow_mut();
                let rec = if key != 0 {
                    i.active_navs.remove(&key)
                } else {
                    i.current_main_nav.map(|nav| NavRecord {
                        nav,
                        url: fallback_url.clone(),
                    })
                };
                rec.map(|r| {
                    if i.current_main_nav == Some(r.nav) {
                        i.current_main_nav = None;
                    }
                    if i.redirect_nav == Some(r.nav) {
                        i.redirect_nav = None;
                        i.in_redirect = false;
                    }
                    let http = webhost::completed_http(0, i.main_response, r.nav);
                    if i.main_response.is_some_and(|(n, _)| n == r.nav) {
                        i.main_response = None;
                    }
                    let ok = http == 0 || http < 400;
                    let url = if r.url.is_empty() { fallback_url } else { r.url };
                    (
                        i.poster.clone(),
                        i.id,
                        Event::Navigated {
                            view: i.id,
                            ok,
                            status: http,
                            http,
                            url,
                            nav: r.nav,
                        },
                    )
                })
            };
            // A page shown again from the back-forward cache ran no script: it gets the mute now.
            if let Some(mtm) = MainThreadMarker::new() {
                super::perms::apply_main_audio(&inner_rc, web_view, mtm);
            }
            if let Some((poster, view, ev)) = to_post {
                poster.post(ev);
                poster.post(Event::Loading(view, false));
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        unsafe fn did_fail_navigation(
            &self,
            web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            post_nav_failure(&self.ivars().inner, web_view, navigation, error);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        unsafe fn did_fail_provisional_navigation(
            &self,
            web_view: &WKWebView,
            navigation: Option<&WKNavigation>,
            error: &NSError,
        ) {
            post_nav_failure(&self.ivars().inner, web_view, navigation, error);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        unsafe fn web_view_web_content_process_did_terminate(&self, _web_view: &WKWebView) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let (poster, view) = {
                let mut i = inner_rc.borrow_mut();
                i.active_navs.clear();
                i.pending_main = None;
                i.current_main_nav = None;
                i.in_redirect = false;
                i.redirect_nav = None;
                i.frames.reset();
                i.page_frames.reset();
                (i.poster.clone(), i.id)
            };
            poster.post(Event::WorldReset { view });
            poster.post(Event::ProcessFailed {
                view,
                kind: webhost::PROCESS_RENDER_EXITED,
            });
        }

        #[unsafe(method(webView:didReceiveAuthenticationChallenge:completionHandler:))]
        unsafe fn did_receive_authentication_challenge(
            &self,
            _web_view: &WKWebView,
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
            super::downloads::handle_auth_challenge(&inner_rc, challenge, completion_handler, true);
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        unsafe fn navigation_action_did_become_download(
            &self,
            web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            download: &WKDownload,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                unsafe { download.cancel(None) };
                return;
            };
            let source_url = unsafe { navigation_action.request() }
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            let page_url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            super::downloads::handle_became_download(&inner_rc, download, source_url, page_url);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        unsafe fn navigation_response_did_become_download(
            &self,
            web_view: &WKWebView,
            navigation_response: &WKNavigationResponse,
            download: &WKDownload,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                unsafe { download.cancel(None) };
                return;
            };
            let source_url = unsafe { navigation_response.response() }
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            let page_url = unsafe { web_view.URL() }
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            super::downloads::handle_became_download(&inner_rc, download, source_url, page_url);
        }
    }

    unsafe impl WKUIDelegate for BrowserDelegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        unsafe fn create_web_view_with_configuration(
            &self,
            _web_view: &WKWebView,
            _configuration: &WKWebViewConfiguration,
            navigation_action: &WKNavigationAction,
            _window_features: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            if let Some(inner_rc) = self.ivars().inner.upgrade() {
                let req = unsafe { navigation_action.request() };
                let uri = req
                    .URL()
                    .and_then(|u| u.absoluteString())
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                let nav_type = unsafe { navigation_action.navigationType() };
                let user = matches!(
                    nav_type,
                    WKNavigationType::LinkActivated
                        | WKNavigationType::FormSubmitted
                        | WKNavigationType::FormResubmitted
                );

                let to_post = {
                    let mut i = inner_rc.borrow_mut();
                    i.maybe_new_window(&uri, user)
                };
                if let Some((poster, ev)) = to_post {
                    poster.post(ev);
                }
            }
            None
        }

        #[unsafe(method(webView:requestMediaCapturePermissionForOrigin:initiatedByFrame:type:decisionHandler:))]
        unsafe fn request_media_capture_permission(
            &self,
            _web_view: &WKWebView,
            origin: &WKSecurityOrigin,
            _frame: &WKFrameInfo,
            capture_type: WKMediaCaptureType,
            decision_handler: &block2::DynBlock<dyn Fn(WKPermissionDecision)>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                decision_handler.call((WKPermissionDecision::Deny,));
                return;
            };
            super::perms::request_media_capture(&inner_rc, origin, capture_type, decision_handler);
        }
    }
);

fn map_nav_error(
    code: i32,
    domain: &str,
    cert_failed: bool,
    auth_cancelled: bool,
    download_interrupted: bool,
) -> i32 {
    if download_interrupted || (domain == "WebKitErrorDomain" && code == 102) {
        return 14;
    }
    if cert_failed {
        return 5;
    }
    if auth_cancelled {
        return 17;
    }
    match code {
        -999 => 14,
        -1001 => 7,
        -1003 | -1006 => 13,
        -1004 => 12,
        -1005 => 10,
        -1007 => 15,
        -1009 => 11,
        -1012 | -1013 => 17,
        -1201 => 2,
        -1200 | -1202 | -1203 | -1204 => 5,
        _ => code,
    }
}

/// A subframe's `<a download>` follows the same rule as the page's.
fn subframe_download_policy(inner: &std::rc::Rc<RefCell<Inner>>) -> WKNavigationActionPolicy {
    let downloads = inner.borrow().setup.downloads;
    if downloads && super::store::macos_version() >= (11, 3) {
        WKNavigationActionPolicy::Download
    } else {
        WKNavigationActionPolicy::Cancel
    }
}

/// The record of the navigation that failed: the one WebKit names (`key`), or with no name (0) the
/// current one, with `shown` as its url when none was recorded.
pub(crate) fn take_failed_nav(
    active: &mut std::collections::HashMap<usize, NavRecord>,
    current: Option<u64>,
    key: usize,
    shown: &str,
) -> Option<NavRecord> {
    if key != 0 {
        return active.remove(&key);
    }
    let nav = current?;
    let found = active.iter().find(|(_, r)| r.nav == nav).map(|(k, _)| *k);
    found.and_then(|k| active.remove(&k)).or_else(|| Some(NavRecord { nav, url: shown.to_string() }))
}

fn post_nav_failure(
    weak: &Weak<RefCell<Inner>>,
    web_view: &WKWebView,
    navigation: Option<&WKNavigation>,
    error: &NSError,
) {
    let Some(inner_rc) = weak.upgrade() else {
        return;
    };
    let code = error.code() as i32;
    let domain = error.domain().to_string();
    let key = navigation.map(|n| n as *const WKNavigation as usize).unwrap_or(0);
    let shown = unsafe { web_view.URL() }
        .and_then(|u| u.absoluteString())
        .map(|s| webhost::cap_url(&s.to_string()).0)
        .unwrap_or_default();
    let to_post = {
        let mut i = inner_rc.borrow_mut();
        let current = i.current_main_nav;
        let rec = take_failed_nav(&mut i.active_navs, current, key, &shown);
        let cert_failed = std::mem::take(&mut i.cert_failed);
        let auth_cancelled = std::mem::take(&mut i.auth_cancelled);
        let download_interrupted = std::mem::take(&mut i.download_interrupted);
        rec.map(|r| {
            if i.current_main_nav == Some(r.nav) {
                i.current_main_nav = None;
            }
            if i.redirect_nav == Some(r.nav) {
                i.redirect_nav = None;
                i.in_redirect = false;
            }
            let http = webhost::completed_http(0, i.main_response, r.nav);
            if i.main_response.is_some_and(|(n, _)| n == r.nav) {
                i.main_response = None;
            }
            let status = map_nav_error(
                code,
                &domain,
                cert_failed,
                auth_cancelled,
                download_interrupted,
            );
            (
                i.poster.clone(),
                i.id,
                Event::Navigated {
                    view: i.id,
                    ok: false,
                    status,
                    http,
                    url: r.url,
                    nav: r.nav,
                },
            )
        })
    };
    if let Some((poster, view, ev)) = to_post {
        poster.post(ev);
        poster.post(Event::Loading(view, false));
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionWebKvoObserver"]
    #[ivars = DelegateIvars]
    pub struct KvoObserver;

    unsafe impl NSObjectProtocol for KvoObserver {}

    impl KvoObserver {
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        unsafe fn observe_value(
            &self,
            key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            _change: Option<&NSDictionary<NSKeyValueChangeKey, AnyObject>>,
            _context: *mut c_void,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let Some(kp) = key_path.map(|s| s.to_string()) else {
                return;
            };
            let Some(wv) = object.and_then(|o| o.downcast_ref::<WKWebView>()) else {
                return;
            };

            let (poster, view) = {
                let i = inner_rc.borrow();
                (i.poster.clone(), i.id)
            };

            match kp.as_str() {
                "title" => {
                    let raw = unsafe { wv.title() }.map(|s| s.to_string()).unwrap_or_default();
                    let clean = webhost::clean_title(&raw);
                    let changed = {
                        let mut i = inner_rc.borrow_mut();
                        if i.last_title.as_deref() == Some(clean.as_str()) {
                            false
                        } else {
                            i.last_title = Some(clean.clone());
                            true
                        }
                    };
                    if changed {
                        poster.post(Event::Title(view, clean));
                    }
                }
                "URL" => {
                    if let Some(u) = unsafe { wv.URL() }.and_then(|u| u.absoluteString()) {
                        let capped = webhost::cap_url(&u.to_string()).0;
                        poster.post(Event::Source(view, capped));
                    }
                }
                "canGoBack" | "canGoForward" => {
                    let back = unsafe { wv.canGoBack() };
                    let forward = unsafe { wv.canGoForward() };
                    poster.post(Event::History {
                        view,
                        back,
                        forward,
                    });
                }
                _ => {}
            }
        }
    }
);

impl BrowserDelegate {
    pub fn new(mtm: objc2::MainThreadMarker, inner: Weak<RefCell<Inner>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { inner });
        unsafe { objc2::msg_send![super(this), init] }
    }
}

impl KvoObserver {
    pub fn new(mtm: objc2::MainThreadMarker, inner: Weak<RefCell<Inner>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { inner });
        unsafe { objc2::msg_send![super(this), init] }
    }
}
