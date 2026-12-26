use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, OwnedFd};
use std::rc::Rc;

use glib::prelude::*;
use termurion_web_ipc::msg::MAX_URL;
use termurion_web_ipc::{AnswerWire, BytesWire, EventWire, FromHelper, Mapping, map_ro};
use webkit2gtk::{
    NetworkError, URISchemeRequest, URISchemeRequestExt, URISchemeResponse, URISchemeResponseExt,
    WebContext, WebContextExt, WebViewExt, gio,
};

use crate::conn::Conn;
use crate::policy::PolicyState;
use crate::view::truncate_bytes;

pub const SCHEMES: [&str; 3] = ["iterm2-about", "iterm2-file", "iterm2-ssh"];
pub const CONTEXT_DOCUMENT: i32 = 1;
pub const CONTEXT_SUBRESOURCE: i32 = 16;
const MAX_HELD_SCHEMES: usize = 256;

struct MappingBytes(Mapping);

impl AsRef<[u8]> for MappingBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

fn scheme_of(url: &str) -> String {
    let end = url.find(':').unwrap_or(0);
    let s = &url[..end];
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
    {
        s.to_ascii_lowercase()
    } else {
        String::new()
    }
}

pub fn enabled_schemes(resource_filters: &[String]) -> Vec<&'static str> {
    SCHEMES
        .iter()
        .copied()
        .filter(|scheme| {
            resource_filters.iter().any(|f| {
                let s = scheme_of(f);
                s == *scheme || f.eq_ignore_ascii_case(scheme)
            })
        })
        .collect()
}

fn header_clean(s: &str) -> bool {
    !s.bytes().any(|b| b.is_ascii_control())
}

fn finish_err(req: &URISchemeRequest, msg: &str) {
    let safe = if msg.contains('\0') { "scheme request failed" } else { msg };
    let mut err = glib::Error::new(NetworkError::Failed, safe);
    req.finish_error(&mut err);
}

struct ViewSchemeEntry {
    view_id: u64,
    policy: Rc<RefCell<PolicyState>>,
}

struct HeldScheme {
    view_id: u64,
    req: URISchemeRequest,
}

pub struct SchemeRegistry {
    registered: HashSet<&'static str>,
    views: HashMap<usize, ViewSchemeEntry>,
    next_token: u64,
    held: HashMap<u64, HeldScheme>,
}

impl SchemeRegistry {
    pub fn new() -> Self {
        Self {
            registered: HashSet::new(),
            views: HashMap::new(),
            next_token: 1,
            held: HashMap::new(),
        }
    }

    fn alloc_token(&mut self) -> u64 {
        let tok = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        tok
    }
}

pub fn register_view(
    registry: &Rc<RefCell<SchemeRegistry>>,
    wv_ptr: usize,
    view_id: u64,
    policy: Rc<RefCell<PolicyState>>,
) {
    registry
        .borrow_mut()
        .views
        .insert(wv_ptr, ViewSchemeEntry { view_id, policy });
}

pub fn ensure_registered(
    context: &WebContext,
    registry: &Rc<RefCell<SchemeRegistry>>,
    resource_filters: &[String],
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let schemes = enabled_schemes(resource_filters);
    for scheme in schemes {
        let should_register = {
            let mut reg = registry.borrow_mut();
            reg.registered.insert(scheme)
        };
        if !should_register {
            continue;
        }
        let reg_cb = registry.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        context.register_uri_scheme(scheme, move |req| {
            let Some(wv) = req.web_view() else {
                finish_err(req, "missing web view");
                return;
            };
            let wv_ptr = wv.as_ptr() as usize;
            let url = req.uri().map(|s| s.to_string()).unwrap_or_default();
            if url.is_empty() {
                finish_err(req, "invalid URL");
                return;
            }
            let top_url = wv.uri().map(|s| s.to_string()).unwrap_or_default();

            let (view_id, policy) = {
                let reg = reg_cb.borrow();
                let Some(entry) = reg.views.get(&wv_ptr) else {
                    drop(reg);
                    finish_err(req, "view closed");
                    return;
                };
                (entry.view_id, entry.policy.clone())
            };

            let req_ctx = if policy.borrow_mut().take_matching_doc_url(&url) {
                CONTEXT_DOCUMENT
            } else {
                CONTEXT_SUBRESOURCE
            };

            let token = {
                let mut reg = reg_cb.borrow_mut();
                if reg.held.len() >= MAX_HELD_SCHEMES {
                    None
                } else {
                    let tok = reg.alloc_token();
                    reg.held.insert(
                        tok,
                        HeldScheme {
                            view_id,
                            req: req.clone(),
                        },
                    );
                    Some(tok)
                }
            };

            let Some(token) = token else {
                finish_err(req, "too many scheme requests");
                return;
            };

            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::Request {
                        token,
                        url: truncate_bytes(&url, MAX_URL),
                        context: req_ctx,
                        top_url: truncate_bytes(&top_url, MAX_URL),
                    },
                },
                None,
            );
        });
    }
}

pub fn answer_scheme(
    registry: &Rc<RefCell<SchemeRegistry>>,
    view_id: u64,
    token: u64,
    answer: AnswerWire,
    fd: Option<OwnedFd>,
) {
    let held = {
        let mut reg = registry.borrow_mut();
        if reg.held.get(&token).is_some_and(|h| h.view_id == view_id) {
            reg.held.remove(&token)
        } else {
            None
        }
    };
    let Some(h) = held else {
        return;
    };
    let req = h.req;

    match answer {
        AnswerWire::RequestBlock => {
            finish_err(&req, "Blocked");
        }
        AnswerWire::RequestContinue => {
            finish_err(&req, "No network fallback for custom scheme");
        }
        AnswerWire::RequestRespond {
            status,
            mime,
            body,
            headers,
        } => {
            let gbytes = match body {
                BytesWire::Inline { data } => glib::Bytes::from_owned(data),
                BytesWire::Blob { len } => {
                    let Some(mfd) = fd else {
                        finish_err(&req, "missing response memfd");
                        return;
                    };
                    match map_ro(mfd.as_fd(), len) {
                        Ok(mapping) => glib::Bytes::from_owned(MappingBytes(mapping)),
                        Err(_) => {
                            finish_err(&req, "invalid response memfd");
                            return;
                        }
                    }
                }
            };
            let safe_mime = if header_clean(&mime) && !mime.is_empty() {
                mime.as_str()
            } else {
                "application/octet-stream"
            };
            let stream = gio::MemoryInputStream::from_bytes(&gbytes);
            let resp = URISchemeResponse::new(&stream, gbytes.len() as i64);
            resp.set_status(u32::from(status), None);
            resp.set_content_type(safe_mime);

            let msg_headers = soup::MessageHeaders::new(soup::MessageHeadersType::Response);
            msg_headers.append("Content-Type", safe_mime);
            for (name, value) in &headers {
                if header_clean(name)
                    && header_clean(value)
                    && !name.is_empty()
                    && !name.contains(':')
                    && !name.contains(' ')
                    && !name.eq_ignore_ascii_case("content-type")
                {
                    msg_headers.append(name, value);
                }
            }
            resp.set_http_headers(msg_headers);
            req.finish_with_response(&resp);
        }
        _ => {
            finish_err(&req, "unexpected scheme answer");
        }
    }
}

pub fn close_view(registry: &Rc<RefCell<SchemeRegistry>>, wv_ptr: usize, view_id: u64) {
    let drained: Vec<URISchemeRequest> = {
        let mut reg = registry.borrow_mut();
        reg.views.remove(&wv_ptr);
        let keys: Vec<u64> = reg
            .held
            .iter()
            .filter_map(|(&tok, h)| (h.view_id == view_id).then_some(tok))
            .collect();
        keys.into_iter()
            .filter_map(|tok| reg.held.remove(&tok).map(|h| h.req))
            .collect()
    };
    for req in drained {
        finish_err(&req, "view closed");
    }
}
