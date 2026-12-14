use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use glib::prelude::*;
use termurion_web_ipc::msg::MAX_URL;
use termurion_web_ipc::{EventWire, FromHelper, NavInfoWire, PolicyActWire};
use webkit2gtk::{
    LoadEvent, NavigationPolicyDecision, NavigationPolicyDecisionExt, NavigationType,
    NetworkError, PolicyDecision, PolicyDecisionExt, PolicyDecisionType, PolicyError,
    ResponsePolicyDecision, ResponsePolicyDecisionExt, URIRequestExt, URIResponseExt, WebView,
    WebViewExt,
};

use crate::conn::Conn;
use crate::view::truncate_bytes;

const MAX_HELD_POLICY: usize = 64;
pub const PROCESS_RENDER_EXITED: i32 = 1;

pub struct HeldPolicy {
    pub decision: PolicyDecision,
    pub target: String,
    pub user: bool,
    pub redirect: bool,
    pub nav: u64,
    pub new_window: bool,
    pub is_history: bool,
    pub is_main_frame: bool,
}

#[derive(Clone)]
pub struct ApprovedNav {
    pub target: String,
    pub user: bool,
    pub nav: u64,
    pub is_history: bool,
}

pub struct PolicyState {
    next_token: u64,
    next_nav: u64,
    pub current_nav: Option<u64>,
    pub in_main_provisional: bool,
    pub approved_navs: VecDeque<ApprovedNav>,
    pub pending_app_uris: VecDeque<String>,
    pub pending_app_bf_reload: usize,
    pub pending_doc_url: Option<String>,
    pub last_http_status: Option<i32>,
    pub load_failed: bool,
    pub cert_failed: bool,
    pub auth_cancelled: bool,
    pub last_loading: Option<bool>,
    pub last_history: Option<(bool, bool)>,
    pub held: HashMap<u64, HeldPolicy>,
}

pub fn canonical_nav_uri(raw: &str, strip_fragment: bool) -> String {
    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    fn norm_pct(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                let v = (hi << 4) | lo;
                if v.is_ascii_alphanumeric() || matches!(v, b'-' | b'.' | b'_' | b'~') {
                    out.push(v as char);
                } else {
                    use std::fmt::Write;
                    let _ = write!(out, "%{v:02X}");
                }
                i += 3;
            } else if b == b' ' || b < 0x20 || b >= 0x80 || matches!(b, b'"' | b'<' | b'>' | b'`')
            {
                use std::fmt::Write;
                let _ = write!(out, "%{b:02X}");
                i += 1;
            } else {
                out.push(b as char);
                i += 1;
            }
        }
        out
    }

    let trimmed = raw.trim();
    let trimmed = if strip_fragment {
        trimmed.split('#').next().unwrap_or(trimmed)
    } else {
        trimmed
    };
    let (scheme, rest) = match trimmed.find(':') {
        Some(colon)
            if colon > 0
                && trimmed[..colon]
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) =>
        {
            (
                Some(trimmed[..colon].to_ascii_lowercase()),
                &trimmed[colon + 1..],
            )
        }
        _ => (None, trimmed),
    };
    if let Some(after_slashes) = rest.strip_prefix("//") {
        let auth_end = after_slashes.find(['/', '?', '#']).unwrap_or(after_slashes.len());
        let auth = &after_slashes[..auth_end];
        let tail = &after_slashes[auth_end..];
        let norm_auth = match auth.rfind('@') {
            Some(at) => format!("{}@{}", &auth[..at], auth[at + 1..].to_ascii_lowercase()),
            None => auth.to_ascii_lowercase(),
        };
        let norm_tail = if tail.is_empty() || tail.starts_with(['?', '#']) {
            format!("/{}", norm_pct(tail))
        } else {
            norm_pct(tail)
        };
        match scheme {
            Some(s) => format!("{s}://{norm_auth}{norm_tail}"),
            None => format!("//{norm_auth}{norm_tail}"),
        }
    } else {
        match scheme {
            Some(s) => format!("{s}:{}", norm_pct(rest)),
            None => norm_pct(rest),
        }
    }
}

fn decide_is_main_frame(
    dest_sub: bool,
    is_app_nav: bool,
    user: bool,
    nav_type: NavigationType,
    target: &str,
    source: Option<&str>,
) -> bool {
    let scheme_prefix = target
        .split(':')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let internal_or_file = matches!(
        scheme_prefix.as_str(),
        "iterm2-about" | "iterm2-file" | "iterm2-ssh" | "file"
    );
    let source_is_about =
        source.is_some_and(|s| s.len() >= 13 && s[..13].eq_ignore_ascii_case("iterm2-about:"));
    let implicit_subframe = !is_app_nav
        && !user
        && nav_type == NavigationType::Other
        && internal_or_file
        && !source_is_about;
    !(dest_sub || implicit_subframe)
}

impl PolicyState {
    pub fn new() -> Self {
        Self {
            next_token: 1,
            next_nav: 1,
            current_nav: None,
            in_main_provisional: false,
            approved_navs: VecDeque::new(),
            pending_app_uris: VecDeque::new(),
            pending_app_bf_reload: 0,
            pending_doc_url: None,
            last_http_status: None,
            load_failed: false,
            cert_failed: false,
            auth_cancelled: false,
            last_loading: None,
            last_history: None,
            held: HashMap::new(),
        }
    }

    pub fn note_app_navigate(&mut self, url: &str) {
        if self.pending_app_uris.len() >= MAX_HELD_POLICY {
            self.pending_app_uris.pop_front();
        }
        self.pending_app_uris.push_back(url.to_string());
    }

    pub fn note_app_bf_or_reload(&mut self) {
        self.pending_app_bf_reload = (self.pending_app_bf_reload + 1).min(MAX_HELD_POLICY);
    }

    fn take_app_nav(&mut self, target: &str, nav_type: NavigationType) -> bool {
        let want = canonical_nav_uri(target, true);
        if let Some(pos) = self
            .pending_app_uris
            .iter()
            .position(|u| canonical_nav_uri(u, true) == want)
        {
            self.pending_app_uris.remove(pos);
            return true;
        }
        if matches!(
            nav_type,
            NavigationType::BackForward | NavigationType::Reload
        ) && self.pending_app_bf_reload > 0
        {
            self.pending_app_bf_reload -= 1;
            return true;
        }
        false
    }

    fn alloc_nav(&mut self) -> u64 {
        let nav = self.next_nav;
        self.next_nav = self.next_nav.wrapping_add(1).max(1);
        nav
    }

    fn alloc_token(&mut self) -> u64 {
        let tok = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        tok
    }

    /// Consumes `pending_doc_url` if it matches `request_url` (ignoring `#fragment`), returning
    /// `true` when this scheme request is the main-frame document load approved by policy.
    pub fn take_matching_doc_url(&mut self, request_url: &str) -> bool {
        let Some(ref pending) = self.pending_doc_url else {
            return false;
        };
        fn bare(s: &str) -> &str {
            s.split('#').next().unwrap_or(s)
        }
        if !request_url.is_empty() && bare(pending) == bare(request_url) {
            self.pending_doc_url = None;
            true
        } else {
            false
        }
    }

    pub fn current_or_pending_scheme(&self) -> Option<&'static str> {
        let u = self.pending_doc_url.as_deref()?;
        if u.starts_with("https:") || u.starts_with("HTTPS:") {
            Some("https")
        } else if u.starts_with("http:") || u.starts_with("HTTP:") {
            Some("http")
        } else {
            None
        }
    }
}

pub fn connect_signals(
    view_id: u64,
    webview: &WebView,
    state: &Rc<RefCell<PolicyState>>,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    {
        let st_cb = state.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_decide_policy(move |wv, decision, dtype| match dtype {
            PolicyDecisionType::NavigationAction | PolicyDecisionType::NewWindowAction => {
                let new_window = dtype == PolicyDecisionType::NewWindowAction;
                let source = wv.uri().map(|s| truncate_bytes(&s, MAX_URL));
                let (target, user, redirect, is_history, nav_type, dest_sub) =
                    if let Some(nav_dec) = decision.downcast_ref::<NavigationPolicyDecision>()
                        && let Some(mut action) = nav_dec.navigation_action()
                    {
                        let req = action.request();
                        let target = req
                            .as_ref()
                            .and_then(|r| r.uri())
                            .map(|s| s.to_string())
                            .unwrap_or_default();
                        let user = action.is_user_gesture();
                        let redirect = !new_window && action.is_redirect();
                        let nav_type = action.navigation_type();
                        let is_history = !new_window && nav_type == NavigationType::BackForward;
                        let dest_sub = req
                            .as_ref()
                            .and_then(|r| r.http_headers())
                            .and_then(|h| h.one("Sec-Fetch-Dest"))
                            .is_some_and(|d| matches!(d.as_str(), "iframe" | "frame"));
                        (target, user, redirect, is_history, nav_type, dest_sub)
                    } else {
                        (
                            String::new(),
                            false,
                            false,
                            false,
                            NavigationType::Other,
                            false,
                        )
                    };

                let held_entry = {
                    let mut st = st_cb.borrow_mut();
                    if st.held.len() >= MAX_HELD_POLICY {
                        None
                    } else {
                        let is_app_nav = !new_window && st.take_app_nav(&target, nav_type);
                        let is_main_frame = if new_window {
                            true
                        } else {
                            decide_is_main_frame(
                                dest_sub,
                                is_app_nav,
                                user,
                                nav_type,
                                &target,
                                source.as_deref(),
                            )
                        };
                        let nav = if new_window || !is_main_frame {
                            0
                        } else if redirect && st.in_main_provisional {
                            st.current_nav.unwrap_or_else(|| st.alloc_nav())
                        } else {
                            st.alloc_nav()
                        };
                        let token = st.alloc_token();
                        st.held.insert(
                            token,
                            HeldPolicy {
                                decision: decision.clone(),
                                target: target.clone(),
                                user,
                                redirect,
                                nav,
                                new_window,
                                is_history,
                                is_main_frame,
                            },
                        );
                        Some((token, nav, is_main_frame))
                    }
                };

                let Some((token, nav, is_main_frame)) = held_entry else {
                    decision.ignore();
                    return true;
                };

                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Policy {
                            token,
                            info: NavInfoWire {
                                target: truncate_bytes(&target, MAX_URL),
                                source,
                                user,
                                redirect,
                                nav,
                                new_window,
                                is_history,
                                is_main_frame,
                            },
                        },
                    },
                    None,
                );
                true
            }
            PolicyDecisionType::Response => {
                if let Some(resp_dec) = decision.downcast_ref::<ResponsePolicyDecision>()
                    && resp_dec.is_main_frame_main_resource()
                    && let Some(resp) = resp_dec.response()
                {
                    let status = resp.status_code() as i32;
                    if status > 0 {
                        let nav = {
                            let mut st = st_cb.borrow_mut();
                            st.last_http_status = Some(status);
                            st.current_nav.unwrap_or(0)
                        };
                        crate::send_packet(
                            &conn_cb,
                            &loop_cb,
                            &FromHelper::Event {
                                view: view_id,
                                ev: EventWire::Response { nav, status },
                            },
                            None,
                        );
                    }
                }
                false
            }
            _ => false,
        });
    }

    {
        let st_cb = state.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_load_changed(move |wv, ev| match ev {
            LoadEvent::Started => {
                let (starting, emit_loading) = {
                    let mut st = st_cb.borrow_mut();
                    let approved = st.approved_navs.pop_back();
                    st.approved_navs.clear();
                    st.in_main_provisional = true;
                    let (nav, starting) = match approved {
                        Some(a) => {
                            let url = truncate_bytes(&a.target, MAX_URL);
                            st.pending_doc_url = Some(a.target);
                            let kind = if a.is_history { 1 } else { 0 };
                            (a.nav, Some((url, kind, a.user, a.nav)))
                        }
                        None => {
                            let nav = st.alloc_nav();
                            let url = wv
                                .uri()
                                .map(|s| truncate_bytes(&s, MAX_URL))
                                .filter(|s| !s.is_empty());
                            st.pending_doc_url = url.clone();
                            (nav, url.map(|u| (u, 0, false, nav)))
                        }
                    };
                    st.current_nav = Some(nav);
                    st.last_http_status = None;
                    st.load_failed = false;
                    st.cert_failed = false;
                    st.auth_cancelled = false;
                    let changed = st.last_loading != Some(true);
                    st.last_loading = Some(true);
                    (starting, changed)
                };
                if let Some((url, kind, user, nav)) = starting {
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: view_id,
                            ev: EventWire::Starting {
                                url,
                                kind,
                                user,
                                redirect: false,
                                nav,
                            },
                        },
                        None,
                    );
                }
                if emit_loading {
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: view_id,
                            ev: EventWire::Loading { loading: true },
                        },
                        None,
                    );
                }
            }
            LoadEvent::Redirected => {
                let url = truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Source { url },
                    },
                    None,
                );
            }
            LoadEvent::Committed => {
                let url = truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
                let back = wv.can_go_back();
                let forward = wv.can_go_forward();
                let (nav, hist_changed) = {
                    let mut st = st_cb.borrow_mut();
                    st.in_main_provisional = false;
                    st.pending_doc_url = None;
                    st.approved_navs.clear();
                    let changed = st.last_history != Some((back, forward));
                    st.last_history = Some((back, forward));
                    (st.current_nav.unwrap_or(0), changed)
                };
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Committed { nav },
                    },
                    None,
                );
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Source { url },
                    },
                    None,
                );
                if hist_changed {
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: view_id,
                            ev: EventWire::History { back, forward },
                        },
                        None,
                    );
                }
            }
            LoadEvent::Finished => {
                let finish = {
                    let mut st = st_cb.borrow_mut();
                    st.in_main_provisional = false;
                    st.pending_doc_url = None;
                    st.approved_navs.clear();
                    if st.load_failed {
                        None
                    } else {
                        st.last_loading = Some(false);
                        let nav = st.current_nav.unwrap_or(0);
                        let http = st.last_http_status.unwrap_or(0);
                        Some((nav, http))
                    }
                };
                if let Some((nav, http)) = finish {
                    let url =
                        truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
                    let ok = http == 0 || http < 400;
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: view_id,
                            ev: EventWire::Loading { loading: false },
                        },
                        None,
                    );
                    crate::send_packet(
                        &conn_cb,
                        &loop_cb,
                        &FromHelper::Event {
                            view: view_id,
                            ev: EventWire::Navigated {
                                ok,
                                status: http,
                                http,
                                url,
                                nav,
                            },
                        },
                        None,
                    );
                }
            }
            _ => {}
        });
    }

    {
        let st_cb = state.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_load_failed(move |_wv, _ev, failing_uri, err| {
            let emit = {
                let mut st = st_cb.borrow_mut();
                st.in_main_provisional = false;
                st.pending_doc_url = None;
                st.approved_navs.clear();
                if st.load_failed {
                    None
                } else {
                    st.load_failed = true;
                    st.last_loading = Some(false);
                    let status = if st.cert_failed {
                        5
                    } else if st.auth_cancelled {
                        17
                    } else if err.matches(NetworkError::Cancelled)
                        || err.matches(PolicyError::FrameLoadInterruptedByPolicyChange)
                    {
                        14
                    } else {
                        12
                    };
                    let http = st.last_http_status.unwrap_or(0);
                    let nav = st.current_nav.unwrap_or(0);
                    Some((status, http, nav))
                }
            };
            if let Some((status, http, nav)) = emit {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Loading { loading: false },
                    },
                    None,
                );
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Navigated {
                            ok: false,
                            status,
                            http,
                            url: truncate_bytes(failing_uri, MAX_URL),
                            nav,
                        },
                    },
                    None,
                );
            }
            true
        });
    }

    {
        let st_cb = state.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_load_failed_with_tls_errors(move |_wv, failing_uri, _cert, _flags| {
            let nav = {
                let mut st = st_cb.borrow_mut();
                st.in_main_provisional = false;
                st.pending_doc_url = None;
                st.approved_navs.clear();
                st.cert_failed = true;
                st.load_failed = true;
                st.last_loading = Some(false);
                st.current_nav.unwrap_or(0)
            };
            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::Loading { loading: false },
                },
                None,
            );
            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::Navigated {
                        ok: false,
                        status: 5,
                        http: 0,
                        url: truncate_bytes(failing_uri, MAX_URL),
                        nav,
                    },
                },
                None,
            );
            true
        });
    }

    {
        let st_cb = state.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_is_loading_notify(move |wv| {
            let loading = wv.is_loading();
            let changed = {
                let mut st = st_cb.borrow_mut();
                if st.last_loading != Some(loading) {
                    st.last_loading = Some(loading);
                    true
                } else {
                    false
                }
            };
            if changed {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Loading { loading },
                    },
                    None,
                );
            }
        });
    }

    if let Some(bf_list) = webview.back_forward_list() {
        let wv_weak = webview.downgrade();
        let st_weak = Rc::downgrade(state);
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        bf_list.connect_local("changed", false, move |_args| {
            let (Some(wv), Some(st_rc)) = (wv_weak.upgrade(), st_weak.upgrade()) else {
                return None;
            };
            let back = wv.can_go_back();
            let forward = wv.can_go_forward();
            let changed = {
                let mut st = st_rc.borrow_mut();
                if st.last_history != Some((back, forward)) {
                    st.last_history = Some((back, forward));
                    true
                } else {
                    false
                }
            };
            if changed {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::History { back, forward },
                    },
                    None,
                );
            }
            None
        });
    }

    {
        let st_cb = state.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_web_process_terminated(move |_wv, _reason| {
            {
                let mut st = st_cb.borrow_mut();
                st.in_main_provisional = false;
                st.pending_doc_url = None;
                st.approved_navs.clear();
            }
            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::WorldReset,
                },
                None,
            );
            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::ProcessFailed {
                        kind: PROCESS_RENDER_EXITED,
                    },
                },
                None,
            );
        });
    }

    {
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_create(move |_wv, action| {
            let url = action
                .request()
                .and_then(|r| r.uri())
                .map(|s| truncate_bytes(&s, MAX_URL))
                .unwrap_or_default();
            if !url.is_empty() {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::NewWindow { url },
                    },
                    None,
                );
            }
            None
        });
    }
}

pub fn answer_policy(
    view_id: u64,
    state: &Rc<RefCell<PolicyState>>,
    token: u64,
    act: PolicyActWire,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let (held, redirect_starting) = {
        let mut st = state.borrow_mut();
        let removed = st.held.remove(&token);
        let mut redir_ev = None;
        if let Some(ref h) = removed
            && act == PolicyActWire::Use
            && !h.new_window
            && h.is_main_frame
        {
            if h.redirect {
                if st.in_main_provisional {
                    st.pending_doc_url = Some(h.target.clone());
                    redir_ev = Some((
                        truncate_bytes(&h.target, MAX_URL),
                        h.user,
                        h.nav,
                        h.is_history,
                    ));
                }
            } else {
                if st.approved_navs.len() >= MAX_HELD_POLICY {
                    st.approved_navs.pop_front();
                }
                st.approved_navs.push_back(ApprovedNav {
                    target: h.target.clone(),
                    user: h.user,
                    nav: h.nav,
                    is_history: h.is_history,
                });
            }
        }
        (removed, redir_ev)
    };
    let Some(h) = held else {
        return;
    };
    if let Some((url, user, nav, is_history)) = redirect_starting {
        crate::send_packet(
            conn,
            main_loop,
            &FromHelper::Event {
                view: view_id,
                ev: EventWire::Starting {
                    url,
                    kind: if is_history { 1 } else { 0 },
                    user,
                    redirect: true,
                    nav,
                },
            },
            None,
        );
    }
    match act {
        PolicyActWire::Use => h.decision.use_(),
        PolicyActWire::Ignore | PolicyActWire::Park => h.decision.ignore(),
    }
}

pub fn close_view(state: &Rc<RefCell<PolicyState>>) {
    let drained: Vec<HeldPolicy> = {
        let mut st = state.borrow_mut();
        st.in_main_provisional = false;
        st.pending_doc_url = None;
        st.approved_navs.clear();
        st.pending_app_uris.clear();
        st.pending_app_bf_reload = 0;
        st.held.drain().map(|(_, h)| h).collect()
    };
    for h in drained {
        h.decision.ignore();
    }
}

#[cfg(test)]
mod tests {
    use super::{PolicyState, canonical_nav_uri, decide_is_main_frame};
    use webkit2gtk::NavigationType;

    #[test]
    fn canonical_uri_normalizes_scheme_host_and_percent_spaces() {
        assert_eq!(
            canonical_nav_uri("file:///tmp/my file.txt", true),
            canonical_nav_uri("FILE:///tmp/my%20file.txt#top", true)
        );
        assert_eq!(
            canonical_nav_uri("iterm2-ssh://MyHost/path", false),
            canonical_nav_uri("ITERM2-SSH://myhost/path", false)
        );
        assert_eq!(
            canonical_nav_uri("https://Example.COM", false),
            "https://example.com/"
        );
    }

    #[test]
    fn take_app_nav_matches_canonicalized_file_and_ssh_uris() {
        let mut st = PolicyState::new();
        st.note_app_navigate("file:///tmp/my file.txt");
        st.note_app_navigate("iterm2-ssh://MyHost/path");
        assert!(st.take_app_nav("file:///tmp/my%20file.txt", NavigationType::Other));
        assert!(st.take_app_nav("iterm2-ssh://myhost/path", NavigationType::Other));
        assert!(!st.take_app_nav("https://evil.test/", NavigationType::Other));
    }

    #[test]
    fn decide_is_main_frame_never_downgrades_main_nav_by_name_or_redirect() {
        // Post-load redirect or named target (e.g. window.name = "x"; <a target="x">) still hits
        // decide_is_main_frame without any named_sub/redirect downgrade: must remain true.
        assert!(decide_is_main_frame(
            false,
            false,
            true,
            NavigationType::LinkClicked,
            "https://evil.test/exfil",
            Some("iterm2-file:///tmp/a.html"),
        ));
        assert!(decide_is_main_frame(
            false,
            false,
            false,
            NavigationType::Other,
            "https://evil.test/redir",
            Some("https://example.com/"),
        ));
        // Subframe signals still flag subframes.
        assert!(!decide_is_main_frame(
            true,
            false,
            true,
            NavigationType::LinkClicked,
            "https://example.com/sub",
            Some("https://example.com/"),
        ));
        assert!(!decide_is_main_frame(
            false,
            false,
            false,
            NavigationType::Other,
            "iterm2-about:history",
            Some("https://example.com/"),
        ));
    }
}
