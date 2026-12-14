//! Offscreen SVG icon rasterizer on macOS using a never-ordered-front `NSWindow` and
//! `WKWebView` (following iTerm2's `SVGSizeEstimator`).

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSImage, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSNumber, NSPoint, NSRect, NSSize, NSString, NSURL,
    NSURLRequest, NSURLResponse,
};
use objc2_web_kit::{
    WKContentWorld, WKNavigation, WKNavigationAction, WKNavigationActionPolicy,
    WKNavigationDelegate, WKPreferences, WKSnapshotConfiguration, WKWebView,
    WKWebViewConfiguration, WKWebsiteDataStore,
};

use super::{Env, Poster, schemes};
use crate::svg_icon;
use crate::webhost::{self, Answer, Event, Sink, ViewGate, ViewId};

const CAPTURE_TOKEN: u64 = 1;

const CHECK_IMG_JS: &str = "\
const img = document.getElementById('i');\n\
if (!img) return false;\n\
if (img.decode) {\n\
  try { await img.decode(); } catch (_e) { return false; }\n\
}\n\
return img.naturalWidth > 0;";

struct RasterState {
    id: ViewId,
    poster: Poster,
    doc_url: String,
    started_nav: bool,
    snapshotting: bool,
    done: bool,
    view: Option<Retained<WKWebView>>,
}

struct RasterDelegateIvars {
    state: Weak<RefCell<RasterState>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionSvgRasterDelegate"]
    #[ivars = RasterDelegateIvars]
    struct RasterDelegate;

    unsafe impl NSObjectProtocol for RasterDelegate {}

    unsafe impl WKNavigationDelegate for RasterDelegate {
        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        unsafe fn decide_policy(
            &self,
            _web_view: &WKWebView,
            navigation_action: &WKNavigationAction,
            decision_handler: &block2::DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            let req = unsafe { navigation_action.request() };
            let uri = req
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();
            let allow = self.ivars().state.upgrade().is_some_and(|st| {
                let mut s = st.borrow_mut();
                if !s.done && !s.started_nav && uri == s.doc_url {
                    s.started_nav = true;
                    true
                } else {
                    false
                }
            });
            let policy = if allow {
                WKNavigationActionPolicy::Allow
            } else {
                WKNavigationActionPolicy::Cancel
            };
            decision_handler.call((policy,));
        }

        #[unsafe(method(webView:didFinishNavigation:))]
        unsafe fn did_finish(
            &self,
            web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
        ) {
            let Some(st) = self.ivars().state.upgrade() else {
                return;
            };
            let (poster, id) = {
                let mut s = st.borrow_mut();
                if s.done || s.snapshotting {
                    return;
                }
                s.snapshotting = true;
                (s.poster.clone(), s.id)
            };
            let Some(mtm) = MainThreadMarker::new() else {
                poster.post(Event::ScriptDone {
                    view: id,
                    token: CAPTURE_TOKEN,
                    json: Err("main thread required".to_string()),
                });
                return;
            };

            let wv_retained: Retained<WKWebView> = Retained::from(web_view);
            let weak = Rc::downgrade(&st);
            let js_block = RcBlock::new(move |val: *mut AnyObject, err: *mut NSError| {
                let Some(st_cb) = weak.upgrade() else {
                    return;
                };
                let (done_already, poster_cb, id_cb) = {
                    let s = st_cb.borrow();
                    (s.done, s.poster.clone(), s.id)
                };
                if done_already {
                    return;
                }
                if !err.is_null() || val.is_null() {
                    poster_cb.post(Event::ScriptDone {
                        view: id_cb,
                        token: CAPTURE_TOKEN,
                        json: Err("svg image failed to decode".to_string()),
                    });
                    return;
                }
                let ok = unsafe { &*val }
                    .downcast_ref::<NSNumber>()
                    .is_some_and(|n| n.boolValue());
                if !ok {
                    poster_cb.post(Event::ScriptDone {
                        view: id_cb,
                        token: CAPTURE_TOKEN,
                        json: Err("svg image had zero width".to_string()),
                    });
                    return;
                }
                let Some(mtm_cb) = MainThreadMarker::new() else {
                    return;
                };
                let cfg = unsafe { WKSnapshotConfiguration::new(mtm_cb) };
                let weak_snap = Rc::downgrade(&st_cb);
                let snap_block = RcBlock::new(move |image: *mut NSImage, snap_err: *mut NSError| {
                    let Some(st_s) = weak_snap.upgrade() else {
                        return;
                    };
                    let (done_s, poster_s, id_s) = {
                        let s = st_s.borrow();
                        (s.done, s.poster.clone(), s.id)
                    };
                    if done_s {
                        return;
                    }
                    let json = if !snap_err.is_null() {
                        Err("snapshot failed".to_string())
                    } else if image.is_null() {
                        Err("snapshot produced no image".to_string())
                    } else {
                        super::encode_snapshot(unsafe { &*image }, false)
                    };
                    poster_s.post(Event::ScriptDone {
                        view: id_s,
                        token: CAPTURE_TOKEN,
                        json,
                    });
                });
                unsafe {
                    wv_retained.takeSnapshotWithConfiguration_completionHandler(
                        Some(&cfg),
                        &snap_block,
                    );
                }
            });

            let body = NSString::from_str(CHECK_IMG_JS);
            let client_world = unsafe { WKContentWorld::defaultClientWorld(mtm) };
            unsafe {
                web_view.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &body,
                    None,
                    None,
                    &client_world,
                    Some(&js_block),
                );
            }
        }

        #[unsafe(method(webView:didFailNavigation:withError:))]
        unsafe fn did_fail(
            &self,
            _web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            _error: &NSError,
        ) {
            post_fail(&self.ivars().state);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        unsafe fn did_fail_provisional(
            &self,
            _web_view: &WKWebView,
            _navigation: Option<&WKNavigation>,
            _error: &NSError,
        ) {
            post_fail(&self.ivars().state);
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        unsafe fn process_terminated(&self, _web_view: &WKWebView) {
            let Some(st) = self.ivars().state.upgrade() else {
                return;
            };
            let (done, poster, id) = {
                let s = st.borrow();
                (s.done, s.poster.clone(), s.id)
            };
            if !done {
                poster.post(Event::ProcessFailed {
                    view: id,
                    kind: webhost::PROCESS_RENDER_EXITED,
                });
            }
        }
    }
);

impl RasterDelegate {
    fn new(mtm: MainThreadMarker, state: Weak<RefCell<RasterState>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(RasterDelegateIvars { state });
        unsafe { msg_send![super(this), init] }
    }
}

fn post_fail(weak: &Weak<RefCell<RasterState>>) {
    let Some(st) = weak.upgrade() else {
        return;
    };
    let (done, poster, id) = {
        let s = st.borrow();
        (s.done, s.poster.clone(), s.id)
    };
    if !done {
        poster.post(Event::Navigated {
            view: id,
            ok: false,
            status: -1,
            http: 0,
            url: String::new(),
            nav: 0,
        });
    }
}

/// One candidate SVG being rendered offscreen on macOS.
pub struct Rasterizer {
    state: Rc<RefCell<RasterState>>,
    delegate: Option<Retained<RasterDelegate>>,
    window: Option<Retained<NSWindow>>,
    id: ViewId,
    started: Instant,
    done: bool,
}

impl Rasterizer {
    pub fn start(_env: &Env, svg: &str, id: ViewId, sink: impl Into<Sink>) -> Result<Rasterizer, String> {
        svg_icon::check(svg).map_err(|why| format!("the SVG was not rendered ({why:?})"))?;
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| "icon rasterizer must run on the main thread".to_string())?;

        let side = f64::from(svg_icon::SIDE);
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(side, side));
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                NSWindowStyleMask::Borderless,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        window.setOpaque(false);
        window.setBackgroundColor(Some(&NSColor::clearColor()));

        let content = window
            .contentView()
            .ok_or_else(|| "offscreen raster window has no content view".to_string())?;

        let config = unsafe { WKWebViewConfiguration::new(mtm) };
        let prefs = unsafe { WKPreferences::new(mtm) };
        unsafe {
            prefs.setJavaScriptCanOpenWindowsAutomatically(false);
            config.setPreferences(&prefs);
            let page_prefs = config.defaultWebpagePreferences();
            page_prefs.setAllowsContentJavaScript(false);
            let data_store = WKWebsiteDataStore::nonPersistentDataStore(mtm);
            config.setWebsiteDataStore(&data_store);
        }

        let web_view = unsafe { WKWebView::initWithFrame_configuration(WKWebView::alloc(mtm), rect, &config) };
        unsafe {
            web_view.setUnderPageBackgroundColor(Some(&NSColor::clearColor()));
        }

        let doc = svg_icon::wrapper_doc(svg);
        let doc_url = doc.url().to_string();
        let Answer::Respond {
            status,
            mime,
            body,
            headers,
        } = doc.answer(&doc_url)
        else {
            return Err("wrapper_doc did not answer".to_string());
        };
        let Some(ns_url) = NSURL::URLWithString(&NSString::from_str(&doc_url)) else {
            return Err("invalid wrapper_doc URL".to_string());
        };
        let header_dict = schemes::build_header_dict(&mime, &headers);
        let http_ver = NSString::from_str("HTTP/1.1");
        let Some(http_resp) = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
            NSHTTPURLResponse::alloc(),
            &ns_url,
            status as isize,
            Some(&http_ver),
            Some(&header_dict),
        ) else {
            return Err("failed to build wrapper response".to_string());
        };

        let poster = Poster {
            view: id,
            tx: sink.into(),
            gate: ViewGate::new(),
        };
        let state = Rc::new(RefCell::new(RasterState {
            id,
            poster,
            doc_url,
            started_nav: false,
            snapshotting: false,
            done: false,
            view: Some(web_view.clone()),
        }));

        let delegate = RasterDelegate::new(mtm, Rc::downgrade(&state));
        unsafe {
            let nav_del: &ProtocolObject<dyn WKNavigationDelegate> =
                ProtocolObject::from_ref(&*delegate);
            web_view.setNavigationDelegate(Some(nav_del));
        }
        content.addSubview(&web_view);

        let req = NSURLRequest::requestWithURL(&ns_url);
        let url_resp: &NSURLResponse = http_resp.as_ref();
        let data = NSData::with_bytes(&body);
        unsafe {
            let _ = web_view.loadSimulatedRequest_response_responseData(&req, url_resp, &data);
        }

        Ok(Rasterizer {
            state,
            delegate: Some(delegate),
            window: Some(window),
            id,
            started: Instant::now(),
            done: false,
        })
    }

    pub fn id(&self) -> ViewId {
        self.id
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn expired(&self) -> bool {
        self.started.elapsed() >= svg_icon::RENDER_TIMEOUT
    }

    pub fn on_event(&mut self, e: &Event) -> Option<Result<Vec<u8>, ()>> {
        if self.done {
            return None;
        }
        if e.view() != self.id {
            return self.limit();
        }
        match e {
            Event::ScriptDone {
                token: CAPTURE_TOKEN,
                json,
                ..
            } => return self.end(capture_result(json)),
            Event::Failed(..) | Event::Navigated { ok: false, .. } => return self.end(Err(())),
            Event::ProcessFailed { kind, .. }
                if webhost::failure_action(*kind) != webhost::FailAction::Log =>
            {
                return self.end(Err(()));
            }
            _ => {}
        }
        self.limit()
    }

    pub fn limit(&mut self) -> Option<Result<Vec<u8>, ()>> {
        if !self.done && self.expired() {
            self.end(Err(()))
        } else {
            None
        }
    }

    fn end(&mut self, r: Result<Vec<u8>, ()>) -> Option<Result<Vec<u8>, ()>> {
        self.done = true;
        self.shutdown();
        Some(r)
    }

    fn shutdown(&mut self) {
        let wv = {
            let mut s = self.state.borrow_mut();
            s.done = true;
            s.view.take()
        };
        if let Some(wv) = wv {
            unsafe {
                wv.setNavigationDelegate(None);
                wv.stopLoading();
            }
            wv.removeFromSuperview();
        }
        self.delegate = None;
        self.window = None;
    }
}

fn capture_result(json: &Result<String, String>) -> Result<Vec<u8>, ()> {
    use base64::Engine as _;
    let b64 = json.as_ref().map_err(|_| ())?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim_matches('"'))
        .map_err(|_| ())?;
    svg_icon::normalize_png(&bytes).map_err(|_| ())
}

impl Drop for Rasterizer {
    fn drop(&mut self) {
        self.shutdown();
    }
}
