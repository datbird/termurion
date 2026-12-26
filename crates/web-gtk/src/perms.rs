use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use glib::prelude::*;
use glib::translate::ToGlibPtr;
use glib::translate::ToGlibPtrMut;
use termurion_web_ipc::msg::{MAX_CHALLENGE, MAX_NOTE_BODY, MAX_NOTE_TITLE, MAX_URL};
use termurion_web_ipc::{EventWire, FromHelper, NoteReportWire};
use webkit2gtk::{
    AuthenticationRequest, AuthenticationRequestExt, AuthenticationScheme, Credential,
    CredentialPersistence, GeolocationPermissionRequest, Notification, NotificationExt,
    NotificationPermissionRequest, PermissionRequest, PermissionRequestExt,
    SecurityOrigin, UserMediaPermissionRequest, UserMediaPermissionRequestExt, WebContextExt,
    WebView, WebViewExt,
};

use crate::conn::Conn;
use crate::policy::PolicyState;
use crate::view::{truncate_bytes, truncate_chars};

pub const PERMISSION_KIND_MICROPHONE: i32 = 1;
pub const PERMISSION_KIND_CAMERA: i32 = 2;
pub const PERMISSION_KIND_GEOLOCATION: i32 = 3;
pub const PERMISSION_KIND_NOTIFICATIONS: i32 = 4;

const MAX_HELD_PERMS: usize = 64;
/// As `webhost::MAX_HELD_NOTES`.
const MAX_HELD_NOTES: usize = 108;
const MAX_HELD_AUTHS: usize = 64;

struct MediaJoin {
    remaining: u8,
    granted: bool,
    req: Option<PermissionRequest>,
}

enum HeldPerm {
    Single(PermissionRequest),
    Media(Rc<RefCell<MediaJoin>>),
}

impl HeldPerm {
    fn resolve(self, allow: bool) {
        match self {
            HeldPerm::Single(req) => {
                if allow {
                    req.allow();
                } else {
                    req.deny();
                }
            }
            HeldPerm::Media(join) => {
                let action = {
                    let mut j = join.borrow_mut();
                    if j.remaining == 0 || j.req.is_none() {
                        None
                    } else {
                        j.remaining -= 1;
                        if !allow {
                            j.granted = false;
                            j.req.take().map(|r| (r, false))
                        } else if j.remaining == 0 {
                            let granted = j.granted;
                            j.req.take().map(|r| (r, granted))
                        } else {
                            None
                        }
                    }
                };
                if let Some((req, ok)) = action {
                    if ok {
                        req.allow();
                    } else {
                        req.deny();
                    }
                }
            }
        }
    }
}

impl Drop for MediaJoin {
    fn drop(&mut self) {
        if let Some(req) = self.req.take() {
            req.deny();
        }
    }
}

pub struct PermsState {
    next_token: u64,
    held_perms: HashMap<u64, HeldPerm>,
    held_notes: HashMap<u64, Notification>,
    held_auths: HashMap<u64, AuthenticationRequest>,
}

impl PermsState {
    pub fn new() -> Self {
        Self {
            next_token: 1,
            held_perms: HashMap::new(),
            held_notes: HashMap::new(),
            held_auths: HashMap::new(),
        }
    }

    fn alloc_token(&mut self) -> u64 {
        let tok = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        tok
    }
}

fn format_auth_challenge(scheme: &str, realm: Option<&str>) -> String {
    match realm.filter(|r| !r.is_empty()) {
        Some(r) => {
            let escaped = r.replace('\\', "\\\\").replace('"', "\\\"");
            format!("{scheme} realm=\"{escaped}\"")
        }
        None => scheme.to_string(),
    }
}

fn scheme_from_url(url: &str) -> Option<&'static str> {
    if url.starts_with("https:") || url.starts_with("HTTPS:") {
        Some("https")
    } else if url.starts_with("http:") || url.starts_with("HTTP:") {
        Some("http")
    } else {
        None
    }
}

fn format_auth_uri(
    is_proxy: bool,
    view_uri: Option<&str>,
    pending_scheme: Option<&'static str>,
    host: &str,
    port: u32,
) -> String {
    if host.is_empty() {
        return view_uri.unwrap_or_default().to_string();
    }
    let scheme = if is_proxy {
        "http"
    } else {
        view_uri
            .and_then(scheme_from_url)
            .or(pending_scheme)
            .unwrap_or(if port == 443 { "https" } else { "http" })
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

pub fn connect_signals(
    view_id: u64,
    webview: &WebView,
    state: &Rc<RefCell<PermsState>>,
    policy: &Rc<RefCell<PolicyState>>,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    {
        let st_cb = state.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_permission_request(move |wv, req| {
            let mut kinds = Vec::new();
            if req.is::<GeolocationPermissionRequest>() {
                kinds.push(PERMISSION_KIND_GEOLOCATION);
            } else if req.is::<NotificationPermissionRequest>() {
                kinds.push(PERMISSION_KIND_NOTIFICATIONS);
            } else if let Some(um) = req.downcast_ref::<UserMediaPermissionRequest>() {
                if um.is_for_video_device() {
                    kinds.push(PERMISSION_KIND_CAMERA);
                }
                if um.is_for_audio_device() {
                    kinds.push(PERMISSION_KIND_MICROPHONE);
                }
            }

            if kinds.is_empty() {
                req.deny();
                return true;
            }

            let uri = truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
            let tokens: Vec<(u64, i32)> = {
                let mut st = st_cb.borrow_mut();
                if st.held_perms.len() + kinds.len() > MAX_HELD_PERMS {
                    Vec::new()
                } else if kinds.len() == 1 {
                    let tok = st.alloc_token();
                    st.held_perms.insert(tok, HeldPerm::Single(req.clone()));
                    vec![(tok, kinds[0])]
                } else {
                    let join = Rc::new(RefCell::new(MediaJoin {
                        remaining: kinds.len() as u8,
                        granted: true,
                        req: Some(req.clone()),
                    }));
                    let mut out = Vec::with_capacity(kinds.len());
                    for k in kinds {
                        let tok = st.alloc_token();
                        st.held_perms.insert(tok, HeldPerm::Media(join.clone()));
                        out.push((tok, k));
                    }
                    out
                }
            };

            if tokens.is_empty() {
                req.deny();
                return true;
            }

            for (token, kind) in tokens {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::Permission {
                            token,
                            kind,
                            uri: uri.clone(),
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
        webview.connect_show_notification(move |wv, note| {
            let origin =
                truncate_bytes(&wv.uri().map(|s| s.to_string()).unwrap_or_default(), MAX_URL);
            let title = truncate_chars(
                &note.title().map(|s| s.to_string()).unwrap_or_default(),
                MAX_NOTE_TITLE,
            );
            let body = truncate_chars(
                &note.body().map(|s| s.to_string()).unwrap_or_default(),
                MAX_NOTE_BODY,
            );

            let token = {
                let mut st = st_cb.borrow_mut();
                if st.held_notes.len() >= MAX_HELD_NOTES {
                    None
                } else {
                    let tok = st.alloc_token();
                    st.held_notes.insert(tok, note.clone());
                    Some(tok)
                }
            };

            let Some(token) = token else {
                return true;
            };

            {
                let st_weak = Rc::downgrade(&st_cb);
                let conn_closed = conn_cb.clone();
                let loop_closed = loop_cb.clone();
                note.connect_closed(move |_| {
                    let removed = st_weak
                        .upgrade()
                        .is_some_and(|st| st.borrow_mut().held_notes.remove(&token).is_some());
                    if removed {
                        crate::send_packet(
                            &conn_closed,
                            &loop_closed,
                            &FromHelper::Event {
                                view: view_id,
                                ev: EventWire::NotificationClosed { token },
                            },
                            None,
                        );
                    }
                });
            }

            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::NotificationShown {
                        token,
                        origin,
                        title,
                        body,
                    },
                },
                None,
            );
            true
        });
    }

    {
        let st_cb = state.clone();
        let pol_cb = policy.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_authenticate(move |wv, req| {
            let scheme_word = match req.scheme() {
                AuthenticationScheme::HttpBasic | AuthenticationScheme::Default => "Basic",
                AuthenticationScheme::HttpDigest => "Digest",
                AuthenticationScheme::Ntlm => "NTLM",
                AuthenticationScheme::Negotiate => "Negotiate",
                _ => {
                    req.cancel();
                    return true;
                }
            };

            let host = req.host().map(|s| s.to_string()).unwrap_or_default();
            let port = req.port();
            let is_proxy = req.is_for_proxy();
            let realm = req.realm().map(|s| s.to_string());
            let view_uri = wv.uri().map(|s| s.to_string());
            let pending_scheme = pol_cb.borrow().current_or_pending_scheme();

            let raw_uri = format_auth_uri(
                is_proxy,
                view_uri.as_deref(),
                pending_scheme,
                &host,
                port,
            );
            let uri = truncate_bytes(&raw_uri, MAX_URL);
            let challenge = truncate_chars(
                &format_auth_challenge(scheme_word, realm.as_deref()),
                MAX_CHALLENGE,
            );

            let token = {
                let mut st = st_cb.borrow_mut();
                if st.held_auths.len() >= MAX_HELD_AUTHS {
                    None
                } else {
                    let tok = st.alloc_token();
                    st.held_auths.insert(tok, req.clone());
                    Some(tok)
                }
            };

            let Some(token) = token else {
                req.cancel();
                return true;
            };

            {
                let st_weak = Rc::downgrade(&st_cb);
                req.connect_cancelled(move |_| {
                    if let Some(st) = st_weak.upgrade() {
                        st.borrow_mut().held_auths.remove(&token);
                    }
                });
            }

            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::BasicAuth {
                        token,
                        uri,
                        challenge,
                    },
                },
                None,
            );
            true
        });
    }

    {
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        webview.connect_is_playing_audio_notify(move |wv| {
            let playing = wv.is_playing_audio();
            crate::send_packet(
                &conn_cb,
                &loop_cb,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::AudioPlaying { playing },
                },
                None,
            );
        });
    }
}

pub fn answer_permission(state: &Rc<RefCell<PermsState>>, token: u64, allow: bool) {
    let held = state.borrow_mut().held_perms.remove(&token);
    if let Some(h) = held {
        h.resolve(allow);
    }
}

pub fn answer_basic_auth(
    state: &Rc<RefCell<PermsState>>,
    policy: &Rc<RefCell<PolicyState>>,
    token: u64,
    credentials: Option<(String, String)>,
) {
    let req = state.borrow_mut().held_auths.remove(&token);
    let Some(req) = req else {
        return;
    };
    match credentials {
        Some((user, pass)) if !user.contains('\0') && !pass.contains('\0') => {
            let mut cred = Credential::new(&user, &pass, CredentialPersistence::ForSession);
            unsafe {
                webkit2gtk::ffi::webkit_authentication_request_authenticate(
                    req.to_glib_none().0,
                    cred.to_glib_none_mut().0,
                );
            }
            // Our own copies of the answer do not linger.
            for s in [user, pass] {
                let mut bytes = s.into_bytes();
                bytes.fill(0);
                std::hint::black_box(&bytes);
            }
        }
        _ => {
            policy.borrow_mut().auth_cancelled = true;
            req.cancel();
        }
    }
}

pub fn notification_report(
    state: &Rc<RefCell<PermsState>>,
    report_token: u64,
    report: NoteReportWire,
) {
    match report {
        NoteReportWire::Shown => {}
        NoteReportWire::Clicked => {
            // Not under the borrow: the click runs the page's handler, which may close it.
            let note = state.borrow().held_notes.get(&report_token).cloned();
            if let Some(n) = note {
                n.clicked();
            }
        }
        NoteReportWire::Closed => {
            let note = state.borrow_mut().held_notes.remove(&report_token);
            if let Some(n) = note {
                n.close();
            }
        }
        NoteReportWire::Release => {
            let _ = state.borrow_mut().held_notes.remove(&report_token);
        }
    }
}

pub fn close_view(state: &Rc<RefCell<PermsState>>) {
    let (perms, auths, _notes): (Vec<HeldPerm>, Vec<AuthenticationRequest>, Vec<Notification>) = {
        let mut st = state.borrow_mut();
        (
            st.held_perms.drain().map(|(_, p)| p).collect(),
            st.held_auths.drain().map(|(_, a)| a).collect(),
            st.held_notes.drain().map(|(_, n)| n).collect(),
        )
    };
    for p in perms {
        p.resolve(false);
    }
    for a in auths {
        a.cancel();
    }
}

/// The saved notification answers of one web context, as Termurion's store has them
/// (`STATE_ALLOW` 1, `STATE_DENY` 2, anything else forgets the origin).
#[derive(Debug, Default, PartialEq)]
pub struct NoteGrants {
    pub allowed: BTreeSet<String>,
    pub denied: BTreeSet<String>,
}

impl NoteGrants {
    /// Records `state` for `origin`; true when the lists changed.
    pub fn set(&mut self, origin: &str, state: i32) -> bool {
        let (add, other) = match state {
            1 => (Some(&mut self.allowed), &mut self.denied),
            2 => (Some(&mut self.denied), &mut self.allowed),
            _ => (None, &mut self.allowed),
        };
        let mut changed = other.remove(origin);
        match add {
            Some(set) => changed |= set.insert(origin.to_string()),
            None => changed |= self.denied.remove(origin),
        }
        changed
    }
}

thread_local! {
    /// By web context: the store's grants, so a page reads `Notification.permission` as saved.
    static NOTE_GRANTS: RefCell<HashMap<usize, NoteGrants>> = RefCell::new(HashMap::new());
}

/// `SetPermissionState` for notifications: WebKitGTK keeps no permission store of its own, so
/// the web context gets every saved answer. WebKitGTK hands the lists only to web processes made
/// after the call (`webkit_web_context_initialize_notification_permissions`), so they are also
/// given at each process start (`initialize-notification-permissions`, `answer_initialize`).
/// Pages wait for the store's sync before they load, so the first process starts with them.
pub fn set_permission_state(webview: &WebView, kind: i32, origin: &str, state: i32) {
    if kind != PERMISSION_KIND_NOTIFICATIONS {
        return;
    }
    let Some(context) = webview.context() else { return };
    let changed = NOTE_GRANTS.with_borrow_mut(|m| m.entry(context.as_ptr() as usize).or_default().set(origin, state));
    if changed {
        answer_initialize(&context);
    }
}

/// Gives `context` the saved notification answers for the web processes it starts next.
pub fn answer_initialize(context: &webkit2gtk::WebContext) {
    let lists = NOTE_GRANTS.with_borrow(|m| m.get(&(context.as_ptr() as usize)).map(|g| (g.allowed.clone(), g.denied.clone())));
    let (allowed, denied) = lists.unwrap_or_default();
    let origins = |set: &BTreeSet<String>| set.iter().map(|o| SecurityOrigin::for_uri(o)).collect::<Vec<_>>();
    let (allowed, denied) = (origins(&allowed), origins(&denied));
    let allowed: Vec<&SecurityOrigin> = allowed.iter().collect();
    let denied: Vec<&SecurityOrigin> = denied.iter().collect();
    context.initialize_notification_permissions(&allowed, &denied);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// R-D7a: an answer moves between the lists, and forgetting takes it off both.
    #[test]
    fn saved_notification_answers_are_kept_per_origin() {
        let mut g = NoteGrants::default();
        assert!(g.set("https://a.test", 1));
        assert!(!g.set("https://a.test", 1), "no change");
        assert!(g.set("https://b.test", 2));
        assert_eq!((g.allowed.len(), g.denied.len()), (1, 1));
        assert!(g.set("https://a.test", 2));
        assert!(g.allowed.is_empty() && g.denied.contains("https://a.test"));
        assert!(g.set("https://a.test", 0));
        assert!(g.set("https://b.test", 0));
        assert_eq!(g, NoteGrants::default());
        assert!(!g.set("https://c.test", 0));
    }

    /// Review I1: every new web process of a context is handed the saved answers at its start.
    #[test]
    fn new_web_processes_get_the_saved_answers() {
        let env = include_str!("env.rs");
        assert!(env.contains("context.connect_initialize_notification_permissions(|ctx| crate::perms::answer_initialize(ctx));"));
    }
}
