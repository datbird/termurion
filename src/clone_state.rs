//! The shell state Clone Session collects (iTerm2's `iTermCloneStateRegistry`,
//! `CloneStateRegistry.swift`). Each shell gets a one-time token and reports
//! `OSC 1337;CloneState=TOKEN:KEY:STATE`: the token registers a key the shell made, and later
//! reports carry only the key. The state is a whole environment, so it lives in memory only and
//! is never logged. Not yet wired.

use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const TOKEN_VAR: &str = "ITERM2_CLONE_TOKEN";
pub const STATE_VAR: &str = "ITERM2_CLONE_STATE";
/// How long an unused token stays good.
pub const TOKEN_LIFETIME: Duration = Duration::from_secs(300);
/// The longest state kept: Linux limits one environment variable to 128 KiB.
pub const MAX_ENCODED_LEN: usize = 120 * 1024;
/// The longest saved form the session host keeps.
pub const MAX_SAVED_LEN: usize = 512 * 1024;
/// The most shells a saved form may hold.
const MAX_SAVED_SHELLS: usize = 64;

/// Who a token was given to: the session's own shell, or the login shell of the SSH
/// Integration connection at a depth.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Issuer {
    Local,
    Connection(i32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The first report, which registered a key.
    Registered,
    /// A later report, with the registered key.
    Updated,
    /// Another key came with the same token: reporting is off for that shell.
    Disabled,
    /// Discarded, for this reason.
    Rejected(&'static str),
}

#[derive(Default)]
struct Entry {
    /// None once restored: only the key can report.
    token: Option<String>,
    /// When the token was given out, while it is unused.
    unused_since: Option<Instant>,
    expired: bool,
    key: Option<String>,
    state: Option<String>,
    disabled: bool,
}

/// One session's tokens, keys and latest states.
pub struct Registry {
    now: fn() -> Instant,
    entries: HashMap<Issuer, Entry>,
}

/// Only how many shells: nothing they reported is printed.
impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Registry").field("issuers", &self.entries.len()).finish()
    }
}

fn is_key(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Non-empty base64url.
fn is_state(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// One entry of a saved form, or None when any part of it is wrong.
fn saved_entry(v: &serde_json::Value) -> Option<(Issuer, Entry)> {
    let item = v.as_object()?;
    let issuer = match item.get("depth") {
        None => Issuer::Local,
        Some(d) => Issuer::Connection(i32::try_from(d.as_u64()?).ok()?),
    };
    let mut entry = Entry { disabled: item.get("disabled")?.as_bool()?, ..Entry::default() };
    if !entry.disabled {
        entry.key = Some(item.get("key")?.as_str().filter(|k| is_key(k))?.to_string());
        if let Some(state) = item.get("state") {
            entry.state = Some(state.as_str().filter(|s| s.len() <= MAX_ENCODED_LEN && is_state(s))?.to_string());
        }
    }
    Some((issuer, entry))
}

impl Registry {
    pub fn new(now: fn() -> Instant) -> Registry {
        Registry { now, entries: HashMap::new() }
    }

    /// A new token for `issuer`, replacing whatever it had before.
    pub fn issue_token(&mut self, issuer: Issuer) -> String {
        let mut bytes = [0u8; crate::ssh_secret::SECRET_BYTES];
        getrandom::fill(&mut bytes).expect("the system random source failed");
        let token = crate::ssh_secret::hex(&bytes);
        self.entries.insert(issuer, Entry { token: Some(token.clone()), unused_since: Some((self.now)()), ..Entry::default() });
        token
    }

    /// The payload of a report, `TOKEN:KEY:STATE`, from `from`'s shell. It is program output:
    /// nothing of it is copied until it has been checked.
    pub fn handle_report(&mut self, payload: &str, from: Issuer) -> Outcome {
        let mut parts = payload.splitn(4, ':');
        let (Some(token), Some(key), Some(state), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Outcome::Rejected("malformed");
        };
        if !is_key(key) || !is_state(state) {
            return Outcome::Rejected("malformed");
        }
        let now = (self.now)();
        let Some(entry) = self.entries.get_mut(&from) else {
            return Outcome::Rejected(match from {
                Issuer::Local => "no token was given to local",
                Issuer::Connection(_) => "no token was given to a connection",
            });
        };
        if entry.disabled {
            return Outcome::Rejected("disabled");
        }
        // One too long to give a clone is kept as none: an older state would be wrong.
        let kept = || (state.len() <= MAX_ENCODED_LEN).then(|| state.to_string());
        let registered = entry.key.as_deref() == Some(key);
        if token.is_empty() {
            if !registered {
                return Outcome::Rejected("unregistered key");
            }
            entry.state = kept();
            return Outcome::Updated;
        }
        if entry.token.as_deref() != Some(token) {
            return Outcome::Rejected("wrong token");
        }
        if entry.unused_since.is_some_and(|at| now.saturating_duration_since(at) > TOKEN_LIFETIME) {
            entry.unused_since = None;
            entry.expired = true;
        }
        if entry.expired {
            return Outcome::Rejected("expired token");
        }
        if entry.unused_since.take().is_some() {
            entry.key = Some(key.to_string());
            entry.state = kept();
            return Outcome::Registered;
        }
        if registered {
            entry.state = kept();
            return Outcome::Updated;
        }
        // Two shells used one token, and which was first can't be told: neither is trusted.
        entry.disabled = true;
        entry.key = None;
        entry.state = None;
        Outcome::Disabled
    }

    /// The shell showed its first prompt: its token can no longer register.
    pub fn expire_token(&mut self, issuer: Issuer) {
        if let Some(e) = self.entries.get_mut(&issuer)
            && e.unused_since.take().is_some()
        {
            e.expired = true;
        }
    }

    pub fn expire_unused_tokens(&mut self) {
        for e in self.entries.values_mut() {
            if e.unused_since.take().is_some() {
                e.expired = true;
            }
        }
    }

    /// The latest state `issuer`'s shell reported.
    pub fn state(&self, issuer: Issuer) -> Option<&str> {
        self.entries.get(&issuer)?.state.as_deref()
    }

    pub fn discard(&mut self, issuer: Issuer) {
        self.entries.remove(&issuer);
    }

    /// The connection at `depth` ended, and so did any nested in it.
    pub fn discard_connections_at_or_deeper(&mut self, depth: i32) {
        self.entries.retain(|issuer, _| !matches!(issuer, Issuer::Connection(d) if *d >= depth));
    }

    /// The person turned tracking off.
    pub fn revoke_all(&mut self) {
        self.entries.clear();
    }

    /// What the session host keeps so that shells outliving a restart go on reporting: each
    /// registered or disabled shell, never a token. None when there is nothing to keep, or too
    /// much. It holds keys and states, so it goes to the host only.
    pub fn saved_form(&self) -> Option<String> {
        let mut saved: Vec<(Option<i32>, &Entry)> = self
            .entries
            .iter()
            .filter(|(_, e)| e.key.is_some() || e.disabled)
            .map(|(issuer, e)| match issuer {
                Issuer::Local => (None, e),
                Issuer::Connection(d) => (Some(*d), e),
            })
            .collect();
        if saved.is_empty() {
            return None;
        }
        saved.sort_by_key(|(depth, _)| *depth);
        let items: Vec<serde_json::Value> = saved
            .into_iter()
            .map(|(depth, e)| {
                let mut item = serde_json::Map::new();
                if let Some(d) = depth {
                    item.insert("depth".into(), d.into());
                }
                if let Some(k) = &e.key {
                    item.insert("key".into(), k.as_str().into());
                }
                if let Some(s) = &e.state {
                    item.insert("state".into(), s.as_str().into());
                }
                item.insert("disabled".into(), e.disabled.into());
                item.into()
            })
            .collect();
        let text = serde_json::Value::Array(items).to_string();
        (text.len() <= MAX_SAVED_LEN).then_some(text)
    }

    /// Takes back what `saved_form` gave. A string that can't be read changes nothing; an entry
    /// with anything wrong in it is left out.
    pub fn restore_saved(&mut self, s: &str) {
        if s.len() > MAX_SAVED_LEN {
            return;
        }
        let Ok(serde_json::Value::Array(items)) = serde_json::from_str(s) else { return };
        if items.len() > MAX_SAVED_SHELLS {
            return;
        }
        self.entries = items.iter().filter_map(saved_entry).collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::OnceLock;

    const LOCAL: Issuer = Issuer::Local;
    const C0: Issuer = Issuer::Connection(0);
    const C1: Issuer = Issuer::Connection(1);

    thread_local!(static LATER: Cell<Duration> = const { Cell::new(Duration::ZERO) });

    fn clock() -> Instant {
        static START: OnceLock<Instant> = OnceLock::new();
        *START.get_or_init(Instant::now) + LATER.get()
    }

    fn wait(d: Duration) {
        LATER.set(LATER.get() + d);
    }

    fn registry() -> Registry {
        Registry::new(clock)
    }

    fn key(c: char) -> String {
        std::iter::repeat_n(c, 32).collect()
    }

    fn report(r: &mut Registry, who: Issuer, token: &str, k: char, state: &str) -> Outcome {
        r.handle_report(&format!("{token}:{}:{state}", key(k)), who)
    }

    /// A registry whose local shell registered key `a` with state `AAA`, and its token.
    fn registered() -> (Registry, String) {
        let mut r = registry();
        let t = r.issue_token(LOCAL);
        assert_eq!(report(&mut r, LOCAL, &t, 'a', "AAA"), Outcome::Registered);
        (r, t)
    }

    #[test]
    fn tokens_are_fresh_32_lowercase_hex() {
        let mut r = registry();
        let (a, b) = (r.issue_token(LOCAL), r.issue_token(C0));
        assert!(a != b);
        for t in [a, b] {
            assert!(t.len() == 32 && t.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')));
        }
    }

    #[test]
    fn first_report_needs_the_token() {
        let mut r = registry();
        assert_eq!(report(&mut r, LOCAL, "", 'a', "AAA"), Outcome::Rejected("no token was given to local"));
        assert_eq!(report(&mut r, C0, "", 'a', "AAA"), Outcome::Rejected("no token was given to a connection"));
        let t = r.issue_token(LOCAL);
        assert_eq!(report(&mut r, LOCAL, &key('b'), 'a', "AAA"), Outcome::Rejected("wrong token"));
        assert_eq!(report(&mut r, LOCAL, &t[..31], 'a', "AAA"), Outcome::Rejected("wrong token"));
        assert_eq!(report(&mut r, LOCAL, "", 'a', "AAA"), Outcome::Rejected("unregistered key"));
        assert_eq!(r.state(LOCAL), None);
        assert_eq!(report(&mut r, LOCAL, &t, 'a', "AAA"), Outcome::Registered);
        assert_eq!(r.state(LOCAL), Some("AAA"));
    }

    #[test]
    fn later_reports_need_the_key() {
        let (mut r, t) = registered();
        assert_eq!(report(&mut r, LOCAL, "", 'b', "EVIL"), Outcome::Rejected("unregistered key"));
        assert_eq!(report(&mut r, LOCAL, &key('b'), 'a', "EVIL"), Outcome::Rejected("wrong token"));
        assert_eq!(r.state(LOCAL), Some("AAA"));
        assert_eq!(report(&mut r, LOCAL, "", 'a', "BBB"), Outcome::Updated);
        assert_eq!(r.state(LOCAL), Some("BBB"));
        // The same shell using its token again is an update.
        assert_eq!(report(&mut r, LOCAL, &t, 'a', "CCC"), Outcome::Updated);
        assert_eq!(r.state(LOCAL), Some("CCC"));
    }

    #[test]
    fn each_shell_has_its_own_token() {
        let mut r = registry();
        let t = r.issue_token(LOCAL);
        r.issue_token(C0);
        assert_eq!(report(&mut r, C0, &t, 'a', "AAA"), Outcome::Rejected("wrong token"));
        assert_eq!(report(&mut r, C1, &t, 'a', "AAA"), Outcome::Rejected("no token was given to a connection"));
        assert_eq!(r.state(C0), None);
        assert_eq!(report(&mut r, LOCAL, &t, 'a', "AAA"), Outcome::Registered);
    }

    #[test]
    fn a_new_token_replaces_the_old_one() {
        let (mut r, _) = registered();
        let t = r.issue_token(LOCAL);
        assert_eq!(r.state(LOCAL), None);
        assert_eq!(report(&mut r, LOCAL, "", 'a', "BBB"), Outcome::Rejected("unregistered key"));
        assert_eq!(report(&mut r, LOCAL, &t, 'b', "CCC"), Outcome::Registered);
    }

    #[test]
    fn second_key_on_one_token_disables() {
        let (mut r, t) = registered();
        assert_eq!(report(&mut r, LOCAL, &t, 'b', "EVIL"), Outcome::Disabled);
        assert_eq!(r.state(LOCAL), None);
        for (token, k) in [("", 'a'), ("", 'b'), (t.as_str(), 'a')] {
            assert_eq!(report(&mut r, LOCAL, token, k, "AAA"), Outcome::Rejected("disabled"));
        }
        assert_eq!(r.state(LOCAL), None);
    }

    #[test]
    fn token_expires_after_five_minutes() {
        let mut r = registry();
        let t = r.issue_token(LOCAL);
        wait(TOKEN_LIFETIME);
        assert_eq!(report(&mut r, LOCAL, &t, 'a', "AAA"), Outcome::Registered);
        let t = r.issue_token(LOCAL);
        wait(TOKEN_LIFETIME + Duration::from_nanos(1));
        assert_eq!(report(&mut r, LOCAL, &t, 'a', "AAA"), Outcome::Rejected("expired token"));
        assert_eq!(r.state(LOCAL), None);
    }

    #[test]
    fn token_expires_at_the_first_prompt() {
        let mut r = registry();
        let t = r.issue_token(LOCAL);
        r.expire_token(LOCAL);
        assert_eq!(report(&mut r, LOCAL, &t, 'a', "AAA"), Outcome::Rejected("expired token"));
        // For every shell; a registered one keeps its key.
        let (mut r, t) = registered();
        let remote = r.issue_token(C0);
        r.expire_unused_tokens();
        assert_eq!(report(&mut r, C0, &remote, 'a', "RRR"), Outcome::Rejected("expired token"));
        assert_eq!(report(&mut r, LOCAL, "", 'a', "BBB"), Outcome::Updated);
        r.expire_token(LOCAL);
        assert_eq!(report(&mut r, LOCAL, &t, 'b', "EVIL"), Outcome::Disabled);
    }

    #[test]
    fn malformed_reports_are_rejected() {
        let mut r = registry();
        let t = r.issue_token(LOCAL);
        let (k, big) = (key('a'), "a".repeat(1 << 20));
        let bad = [
            String::new(),
            t.clone(),
            format!("{t}:{k}"),
            format!("{t}:{k}:"),
            format!("{t}:short:AAA"),
            format!("{t}:{k}0:AAA"),
            format!("{t}:{big}:AAA"),
            format!("{t}:{}:AAA", key('g')),
            format!("{t}:{}\u{e9}:AAA", &k[..30]),
            format!("{t}:{k}:A+A"),
            format!("{t}:{k}:A="),
            format!("{t}:{k}:A A"),
            format!("{t}:{k}:AA:A"),
            format!("{t}:{k}:AA\u{e9}"),
            ":".repeat(1 << 20),
        ];
        for (i, payload) in bad.iter().enumerate() {
            assert_eq!(r.handle_report(payload, LOCAL), Outcome::Rejected("malformed"), "case {i}");
        }
        assert_eq!(r.handle_report(&format!("{big}:{k}:AAA"), LOCAL), Outcome::Rejected("wrong token"));
        // None of those spent the token. Upper case hex is a key, as upstream.
        assert_eq!(report(&mut r, LOCAL, &t, 'A', "a-_9"), Outcome::Registered);
        assert_eq!(r.state(LOCAL), Some("a-_9"));
    }

    #[test]
    fn oversized_state_is_kept_as_none() {
        let mut r = registry();
        let t = r.issue_token(LOCAL);
        let (most, over) = ("A".repeat(MAX_ENCODED_LEN), "A".repeat(MAX_ENCODED_LEN + 1));
        assert_eq!(report(&mut r, LOCAL, &t, 'a', &over), Outcome::Registered);
        assert_eq!(r.state(LOCAL), None);
        assert_eq!(report(&mut r, LOCAL, "", 'a', &most), Outcome::Updated);
        assert_eq!(r.state(LOCAL).map(str::len), Some(MAX_ENCODED_LEN));
        assert_eq!(report(&mut r, LOCAL, "", 'a', &over), Outcome::Updated);
        assert_eq!(r.state(LOCAL), None);
    }

    #[test]
    fn turning_tracking_off_forgets_everything() {
        let (mut r, _) = registered();
        let remote = r.issue_token(C0);
        assert_eq!(r.state(LOCAL), Some("AAA"));
        r.revoke_all();
        assert_eq!(r.state(LOCAL), None);
        assert_eq!(report(&mut r, LOCAL, "", 'a', "BBB"), Outcome::Rejected("no token was given to local"));
        assert_eq!(report(&mut r, C0, &remote, 'a', "BBB"), Outcome::Rejected("no token was given to a connection"));
        assert_eq!(r.saved_form(), None);
    }

    fn three_shells() -> Registry {
        let (mut r, _) = registered();
        for (who, state) in [(C0, "OOO"), (C1, "III")] {
            let t = r.issue_token(who);
            assert_eq!(report(&mut r, who, &t, 'a', state), Outcome::Registered);
        }
        r
    }

    #[test]
    fn connection_end_discards_deeper_issuers() {
        let mut r = three_shells();
        r.discard_connections_at_or_deeper(1);
        assert_eq!((r.state(LOCAL), r.state(C0), r.state(C1)), (Some("AAA"), Some("OOO"), None));
        let mut r = three_shells();
        r.discard_connections_at_or_deeper(0);
        assert_eq!((r.state(LOCAL), r.state(C0), r.state(C1)), (Some("AAA"), None, None));
        r.discard(LOCAL);
        assert_eq!(r.state(LOCAL), None);
        assert_eq!(report(&mut r, LOCAL, "", 'a', "B"), Outcome::Rejected("no token was given to local"));
    }

    #[test]
    fn saved_form_has_no_tokens() {
        let mut r = registry();
        assert_eq!(r.saved_form(), None);
        let unused_local = r.issue_token(LOCAL);
        assert_eq!(r.saved_form(), None, "nothing registered");
        let local = r.issue_token(LOCAL);
        assert_eq!(report(&mut r, LOCAL, &local, 'a', "AAA"), Outcome::Registered);
        let remote = r.issue_token(C0);
        assert_eq!(report(&mut r, C0, &remote, 'a', "RRR"), Outcome::Registered);
        assert_eq!(report(&mut r, C0, &remote, 'b', "XXX"), Outcome::Disabled);
        let unused = r.issue_token(C1);
        let saved = r.saved_form().unwrap();
        for t in [&unused_local, &local, &remote, &unused] {
            assert!(!saved.contains(t.as_str()), "a token was saved");
        }

        let mut back = registry();
        back.restore_saved(&saved);
        assert_eq!(back.state(LOCAL), Some("AAA"));
        assert_eq!(report(&mut back, LOCAL, "", 'a', "BBB"), Outcome::Updated);
        assert_eq!(report(&mut back, LOCAL, &local, 'b', "CCC"), Outcome::Rejected("wrong token"));
        assert_eq!(report(&mut back, LOCAL, "", 'b', "CCC"), Outcome::Rejected("unregistered key"));
        assert_eq!(report(&mut back, C0, "", 'a', "RRR"), Outcome::Rejected("disabled"));
        assert_eq!(report(&mut back, C1, &unused, 'a', "NEW"), Outcome::Rejected("no token was given to a connection"));
    }

    #[test]
    fn restore_takes_nothing_from_a_bad_entry() {
        let k = key('a');
        let good = format!(r#"{{"depth":1,"key":"{k}","state":"OK","disabled":false}}"#);
        let long = "A".repeat(MAX_ENCODED_LEN + 1);
        let bad = [
            r#"{"key":"short","state":"AAA","disabled":false}"#.to_string(),
            format!(r#"{{"key":"{k}","state":"a b","disabled":false}}"#),
            format!(r#"{{"key":"{k}","state":"","disabled":false}}"#),
            format!(r#"{{"key":"{k}","state":"{long}","disabled":false}}"#),
            format!(r#"{{"key":"{k}","state":7,"disabled":false}}"#),
            format!(r#"{{"key":"{k}","state":"AAA"}}"#),
            format!(r#"{{"state":"AAA","disabled":false}}"#),
            format!(r#"{{"depth":"0","key":"{k}","disabled":false}}"#),
            format!(r#"{{"depth":-1,"key":"{k}","disabled":false}}"#),
            format!(r#"{{"depth":4294967296,"key":"{k}","disabled":false}}"#),
            "7".to_string(),
        ];
        for (i, entry) in bad.iter().enumerate() {
            let mut r = registry();
            r.restore_saved(&format!("[{entry},{good}]"));
            assert_eq!(r.state(C1), Some("OK"), "the good entry, case {i}");
            assert_eq!(r.saved_form().unwrap().matches("disabled").count(), 1, "case {i}");
        }
        // A key with no state is a shell whose state was too long.
        let mut r = registry();
        r.restore_saved(&format!(r#"[{{"key":"{k}","disabled":false}}]"#));
        assert_eq!(report(&mut r, LOCAL, "", 'a', "B"), Outcome::Updated);
    }

    #[test]
    fn restore_takes_nothing_from_a_damaged_string() {
        let (mut r, _) = registered();
        let saved = r.saved_form().unwrap();
        let padded = format!("{saved}{}", " ".repeat(MAX_SAVED_LEN));
        let many = format!("[{}]", vec![r#"{"disabled":true}"#; 1000].join(","));
        for bad in ["", "not json", "{}", "[", &saved[..saved.len() - 1], &padded, &many, &"[".repeat(100_000)] {
            let mut back = registry();
            back.restore_saved(bad);
            assert_eq!(back.saved_form(), None);
            r.restore_saved(bad);
            assert_eq!(r.state(LOCAL), Some("AAA"), "what was there stays");
        }
        let mut back = registry();
        back.restore_saved(&saved);
        assert_eq!(back.state(LOCAL), Some("AAA"));
    }

    #[test]
    fn saved_form_over_512_kib_keeps_nothing() {
        let mut r = registry();
        let long = "A".repeat(MAX_ENCODED_LEN);
        for depth in 0..5 {
            let t = r.issue_token(Issuer::Connection(depth));
            assert_eq!(report(&mut r, Issuer::Connection(depth), &t, 'a', &long), Outcome::Registered);
            let saved = r.saved_form();
            if depth < 4 {
                assert!(saved.is_some_and(|s| s.len() <= MAX_SAVED_LEN), "{depth}");
            } else {
                assert!(saved.is_none());
            }
        }
    }

    #[test]
    fn registry_debug_shows_no_state() {
        let mut r = registry();
        let t = r.issue_token(LOCAL);
        let out = report(&mut r, LOCAL, &t, 'c', "SECRETSTATE");
        r.issue_token(C0);
        let text = format!("{r:?} {r:#?} {out:?}");
        for hidden in [t.as_str(), &key('c'), "SECRETSTATE"] {
            assert!(!text.contains(hidden), "a secret in Debug");
        }
        assert!(format!("{r:?}") == "Registry { issuers: 2 }", "only the count");
    }
}
