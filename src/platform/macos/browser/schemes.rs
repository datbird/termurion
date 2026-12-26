//! Custom URL scheme handlers (`iterm2-about`, `iterm2-file`, `iterm2-ssh`) for macOS `WKWebView`.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send};
use objc2_foundation::{
    NSData, NSDictionary, NSError, NSErrorUserInfoKey, NSHTTPURLResponse, NSLocalizedDescriptionKey,
    NSString, NSURLResponse,
};
use objc2_web_kit::{
    WKURLSchemeHandler, WKURLSchemeTask, WKWebView, WKWebViewConfiguration,
};

use super::Inner;
use super::delegate::DelegateIvars;
use crate::webhost::{self, Answer, Event};

pub const SCHEMES: [&str; 3] = ["iterm2-about", "iterm2-file", "iterm2-ssh"];
const SCHEME_CHUNK_BYTES: usize = 1024 * 1024;
const SCHEME_ERROR_DOMAIN: &str = "TermurionWebScheme";

pub(crate) struct SchemeTask {
    pub task: Retained<ProtocolObject<dyn WKURLSchemeTask>>,
    pub stopped: Rc<Cell<bool>>,
    pub ptr: usize,
}

/// Returns which of Termurion's custom schemes `resource_filters` names (ignoring ad-block `*`).
pub fn enabled_schemes(resource_filters: &[String]) -> Vec<&'static str> {
    SCHEMES
        .iter()
        .copied()
        .filter(|scheme| {
            resource_filters.iter().any(|f| {
                let s = webhost::scheme_of(f);
                s == *scheme || f.eq_ignore_ascii_case(scheme)
            })
        })
        .collect()
}

fn strip_frag(s: &str) -> &str {
    s.split('#').next().unwrap_or(s)
}

/// Maps a `WKURLSchemeTask` request to `webhost::CONTEXT_DOCUMENT` when its URL matches
/// `request.mainDocumentURL` (ignoring fragments), and `webhost::CONTEXT_SUBRESOURCE` otherwise.
pub fn scheme_context_of_request(url: &str, main_document_url: Option<&str>) -> i32 {
    let Some(main_url) = main_document_url else {
        return webhost::CONTEXT_SUBRESOURCE;
    };
    if !url.is_empty() && strip_frag(url) == strip_frag(main_url) {
        webhost::CONTEXT_DOCUMENT
    } else {
        webhost::CONTEXT_SUBRESOURCE
    }
}

fn make_error(code: isize, message: &str) -> Retained<NSError> {
    let domain = NSString::from_str(SCHEME_ERROR_DOMAIN);
    let msg = NSString::from_str(message);
    let key: &NSErrorUserInfoKey = unsafe { NSLocalizedDescriptionKey };
    let val: &AnyObject = msg.as_ref();
    let info = NSDictionary::from_slices(&[key], &[val]);
    unsafe { NSError::errorWithDomain_code_userInfo(&domain, code, Some(&info)) }
}

fn fail_task(url_scheme_task: &ProtocolObject<dyn WKURLSchemeTask>, code: isize, message: &str) {
    let err = make_error(code, message);
    unsafe {
        url_scheme_task.didFailWithError(&err);
    }
}

fn parse_response_headers(mime: &str, headers: &[(String, String)]) -> Vec<(String, String)> {
    let block = webhost::response_headers(mime, headers);
    let mut out = Vec::new();
    for line in block.split("\r\n") {
        if let Some((name, value)) = line.split_once(": ") {
            out.push((name.to_string(), value.to_string()));
        }
    }
    out
}

pub(crate) fn build_header_dict(
    mime: &str,
    headers: &[(String, String)],
) -> Retained<NSDictionary<NSString, NSString>> {
    let pairs = parse_response_headers(mime, headers);
    let owned: Vec<(Retained<NSString>, Retained<NSString>)> = pairs
        .into_iter()
        .map(|(n, v)| (NSString::from_str(&n), NSString::from_str(&v)))
        .collect();
    let keys: Vec<&NSString> = owned.iter().map(|(k, _)| &**k).collect();
    let vals: Vec<&NSString> = owned.iter().map(|(_, v)| &**v).collect();
    NSDictionary::from_slices(&keys, &vals)
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionWebSchemeHandler"]
    #[ivars = DelegateIvars]
    pub struct SchemeHandler;

    unsafe impl NSObjectProtocol for SchemeHandler {}

    unsafe impl WKURLSchemeHandler for SchemeHandler {
        #[unsafe(method(webView:startURLSchemeTask:))]
        unsafe fn web_view_start_url_scheme_task(
            &self,
            _web_view: &WKWebView,
            url_scheme_task: &ProtocolObject<dyn WKURLSchemeTask>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                fail_task(url_scheme_task, -1, "view closed");
                return;
            };
            let req = unsafe { url_scheme_task.request() };
            let raw_url = req
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string())
                .unwrap_or_default();
            if raw_url.is_empty() {
                fail_task(url_scheme_task, -1, "invalid URL");
                return;
            }
            let main_doc = req
                .mainDocumentURL()
                .and_then(|u| u.absoluteString())
                .map(|s| s.to_string());
            let context = scheme_context_of_request(&raw_url, main_doc.as_deref());
            let url = webhost::cap_url(&raw_url).0;
            let top_url = main_doc
                .as_deref()
                .map(|u| webhost::cap_url(u).0)
                .unwrap_or_default();

            let retained = url_scheme_task.retain();
            let ptr = Retained::as_ptr(&retained) as usize;
            let stopped = Rc::new(Cell::new(false));
            let stopped_flag = stopped.clone();

            let (poster, view, token) = {
                let mut i = inner_rc.borrow_mut();
                let token = i.held_schemes.insert(
                    SchemeTask {
                        task: retained,
                        stopped: stopped.clone(),
                        ptr,
                    },
                    move |st| {
                        if !st.stopped.get() {
                            st.stopped.set(true);
                            fail_task(&st.task, -1, "view closed");
                        }
                    },
                );
                i.scheme_tasks_by_ptr.insert(ptr, (token, stopped_flag));
                (i.poster.clone(), i.id, token)
            };

            poster.post(Event::Request {
                view,
                token,
                url,
                context,
                top_url,
            });
        }

        #[unsafe(method(webView:stopURLSchemeTask:))]
        unsafe fn web_view_stop_url_scheme_task(
            &self,
            _web_view: &WKWebView,
            url_scheme_task: &ProtocolObject<dyn WKURLSchemeTask>,
        ) {
            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };
            let ptr = url_scheme_task as *const ProtocolObject<dyn WKURLSchemeTask> as usize;
            // The task is released after the borrow: its drop may call back in.
            let mut held = None;
            {
                let mut i = inner_rc.borrow_mut();
                if let Some((token, stopped)) = i.scheme_tasks_by_ptr.remove(&ptr) {
                    stopped.set(true);
                    i.held_schemes.answer(token, |h| held = Some(h));
                }
            }
            drop(held);
        }
    }
);

impl SchemeHandler {
    pub(crate) fn new(mtm: MainThreadMarker, inner: Weak<RefCell<Inner>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { inner });
        unsafe { msg_send![super(this), init] }
    }
}

/// Registers `handler` for every custom scheme named in `resource_filters` (none when empty or `*`).
pub fn install_scheme_handlers(
    config: &WKWebViewConfiguration,
    handler: &SchemeHandler,
    resource_filters: &[String],
) {
    let schemes = enabled_schemes(resource_filters);
    if schemes.is_empty() {
        return;
    }
    let proto: &ProtocolObject<dyn WKURLSchemeHandler> = ProtocolObject::from_ref(handler);
    for scheme in schemes {
        let ns_scheme = NSString::from_str(scheme);
        if unsafe { config.urlSchemeHandlerForURLScheme(&ns_scheme) }.is_none() {
            unsafe {
                config.setURLSchemeHandler_forURLScheme(Some(proto), &ns_scheme);
            }
        }
    }
}

/// Completes a held `WKURLSchemeTask` for `token`; a stopped or unknown task is a silent no-op.
pub(crate) fn answer_request(inner: &Rc<RefCell<Inner>>, token: u64, answer: Answer) {
    let mut taken: Option<SchemeTask> = None;
    {
        let mut i = inner.borrow_mut();
        i.held_schemes.answer(token, |st| {
            taken = Some(st);
        });
    }
    let Some(st) = taken else { return };

    if !st.stopped.get() {
        deliver_answer(&st, answer);
    }

    if let Ok(mut i) = inner.try_borrow_mut()
        && i.scheme_tasks_by_ptr
            .get(&st.ptr)
            .is_some_and(|(t, _)| *t == token)
    {
        i.scheme_tasks_by_ptr.remove(&st.ptr);
    }
}

fn deliver_answer(st: &SchemeTask, answer: Answer) {
    match answer {
        Answer::Continue => {
            fail_task(&st.task, -1, "No network fallback for custom scheme");
        }
        Answer::Block => {
            fail_task(&st.task, 403, "Blocked");
        }
        Answer::Respond {
            status,
            mime,
            body,
            headers,
        } => {
            if body.len() > webhost::MAX_SCHEME_BODY {
                fail_task(&st.task, -1, "Response body exceeds maximum scheme size");
                return;
            }
            let req = unsafe { st.task.request() };
            let Some(ns_url) = req.URL() else {
                fail_task(&st.task, -1, "Missing request URL");
                return;
            };
            let header_dict = build_header_dict(&mime, &headers);
            let http_ver = NSString::from_str("HTTP/1.1");
            let Some(resp) = NSHTTPURLResponse::initWithURL_statusCode_HTTPVersion_headerFields(
                NSHTTPURLResponse::alloc(),
                &ns_url,
                status as isize,
                Some(&http_ver),
                Some(&header_dict),
            ) else {
                fail_task(&st.task, -1, "Failed to build HTTP response");
                return;
            };
            if st.stopped.get() {
                return;
            }
            let url_resp: &NSURLResponse = resp.as_ref();
            unsafe {
                st.task.didReceiveResponse(url_resp);
            }
            for chunk in body.chunks(SCHEME_CHUNK_BYTES) {
                if st.stopped.get() {
                    return;
                }
                let data = NSData::with_bytes(chunk);
                unsafe {
                    st.task.didReceiveData(&data);
                }
            }
            if !st.stopped.get() {
                unsafe {
                    st.task.didFinish();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_schemes_filters_correctly() {
        assert_eq!(
            enabled_schemes(&[
                "iterm2-about:*".into(),
                "iterm2-file:*".into(),
                "iterm2-ssh:*".into(),
                "*".into(),
            ]),
            vec!["iterm2-about", "iterm2-file", "iterm2-ssh"]
        );
        assert!(enabled_schemes(&["*".into()]).is_empty());
        assert!(enabled_schemes(&[]).is_empty());
        assert_eq!(enabled_schemes(&["iterm2-about".into()]), vec!["iterm2-about"]);
    }

    #[test]
    fn parse_response_headers_drops_injection() {
        let pairs = parse_response_headers(
            "text/html; charset=utf-8",
            &[
                ("X-Good".into(), "ok".into()),
                ("X-Bad\r\nSet-Cookie".into(), "evil".into()),
                ("X-Also-Bad".into(), "a\nb".into()),
            ],
        );
        assert_eq!(
            pairs,
            vec![
                ("Content-Type".to_string(), "text/html; charset=utf-8".to_string()),
                ("X-Good".to_string(), "ok".to_string()),
            ]
        );
    }
}
