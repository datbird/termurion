//! Output for a tmux pane that has no session yet (its window is still opening) is dropped,
//! because capture-pane recovers what it did to the screen. A few OSC 1337 sequences change state
//! only Termurion keeps (iTerm2's TmuxDroppedOutputScanner and tracker): SetUserVar, RemoteHost,
//! CurrentDir and ShellIntegrationVersion. The last one of each, per variable, is remembered here
//! and handed to the pane once it exists.

use std::collections::HashMap;

/// OSC 1337 keys whose last value is safe to run late, at the prompt of a fresh pane.
const KEYS: [&str; 4] = ["SetUserVar", "RemoteHost", "CurrentDir", "ShellIntegrationVersion"];
const START: &[u8] = b"\x1b]1337;";
/// A sequence longer than this is not one of ours; a partial one is never kept past it.
const MAX_BODY: usize = 4096;
/// Distinct entries kept per pane, so a program cycling variable names cannot grow it.
const MAX_KEPT: usize = 128;

#[derive(Default)]
struct Scanner {
    /// The tail of the last read that may be the start of a sequence.
    carry: Vec<u8>,
    /// (coalescing key, body) in the order each one's last copy arrived.
    kept: Vec<(String, String)>,
}

impl Scanner {
    fn consume(&mut self, data: &[u8]) {
        if self.carry.is_empty() && !data.contains(&0x1b) {
            return;
        }
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(data);
        let mut i = 0;
        while let Some(at) = memchr::memmem::find(&buf[i..], START) {
            let body_at = i + at + START.len();
            let end = buf[body_at..].iter().position(|b| *b == 0x07 || *b == 0x1b);
            let Some(end) = end else {
                // No end yet: wait for the next read, unless it is already too long to be ours.
                if buf.len() - (i + at) <= MAX_BODY {
                    self.carry = buf[i + at..].to_vec();
                }
                return;
            };
            // ESC must be followed by a backslash to end it; a lone ESC at the very end waits.
            if buf[body_at + end] == 0x1b && body_at + end + 1 >= buf.len() {
                if buf.len() - (i + at) <= MAX_BODY {
                    self.carry = buf[i + at..].to_vec();
                }
                return;
            }
            let body = &buf[body_at..body_at + end];
            if body.len() <= MAX_BODY && let Ok(body) = std::str::from_utf8(body) {
                self.keep(body);
            }
            // BEL or ESC \ ends it; a bare ESC begins whatever comes next.
            i = match (buf[body_at + end], buf.get(body_at + end + 1)) {
                (0x07, _) => body_at + end + 1,
                (_, Some(b'\\')) => body_at + end + 2,
                _ => body_at + end,
            };
        }
        // A start split across reads: keep what may begin one.
        if let Some(k) = (1..START.len()).rev().find(|n| buf[i..].ends_with(&START[..*n])) {
            self.carry = buf[buf.len() - k..].to_vec();
        }
    }

    fn keep(&mut self, body: &str) {
        let Some((key, value)) = body.split_once('=') else { return };
        if !KEYS.contains(&key) {
            return;
        }
        // Each user variable is its own entry; the payload is name=base64, or just name to unset.
        let slot = if key == "SetUserVar" { format!("{key}={}", value.split('=').next().unwrap_or("")) } else { key.to_string() };
        self.kept.retain(|(k, _)| *k != slot);
        if self.kept.len() >= MAX_KEPT {
            self.kept.remove(0);
        }
        self.kept.push((slot, body.to_string()));
    }
}

/// What was kept for one pane.
#[derive(Debug, Default, PartialEq)]
pub struct Kept {
    /// The sequences again, in order, ready to feed the pane.
    pub bytes: Vec<u8>,
    /// SetUserVar entries as (`user.name`, value; None unsets it).
    pub user_vars: Vec<(String, Option<String>)>,
}

/// Decides which panes' dropped output is worth scanning and owns their scanners. Only panes
/// about to get a session count; output of a pane in a hidden window is ignored.
#[derive(Default)]
pub struct Tracker {
    scanners: HashMap<u32, Scanner>,
    /// Panes whose state is being fetched (a pane may be in more than one opener).
    opening: HashMap<u32, u32>,
    /// Windows %window-add announced whose layout has not been read.
    awaiting: HashMap<u32, u32>,
    /// The largest pane id in any layout seen (not counting windows awaiting theirs).
    max_known: Option<u32>,
}

impl Tracker {
    fn wanted(&self, pane: u32) -> bool {
        self.opening.contains_key(&pane) || (!self.awaiting.is_empty() && self.max_known.is_none_or(|m| pane > m))
    }

    /// Output dropped for `pane`. Free when nothing is opening.
    pub fn dropped(&mut self, pane: u32, data: &[u8]) {
        if self.opening.is_empty() && self.awaiting.is_empty() {
            return;
        }
        if !self.wanted(pane) {
            return;
        }
        match self.scanners.get_mut(&pane) {
            Some(s) => s.consume(data),
            None if data.contains(&0x1b) => self.scanners.entry(pane).or_default().consume(data),
            None => {}
        }
    }

    /// The pane's kept sequences, forgotten, skipping `SetUserVar` keys listed in `skip_vars`.
    pub fn take_except_user_vars(
        &mut self,
        pane: u32,
        skip_vars: &std::collections::BTreeMap<String, Option<String>>,
    ) -> Kept {
        let Some(s) = self.scanners.remove(&pane) else { return Kept::default() };
        let mut out = Kept::default();
        for (_, body) in &s.kept {
            if let Some(v) = body.strip_prefix("SetUserVar=") {
                if let Some((key, val)) = user_var(v) {
                    if skip_vars.contains_key(&key) {
                        continue;
                    }
                    out.user_vars.push((key, val));
                }
            }
            out.bytes.extend_from_slice(START);
            out.bytes.extend_from_slice(body.as_bytes());
            out.bytes.extend_from_slice(b"\x1b\\");
        }
        out
    }

    /// The pane's kept sequences, forgotten.
    pub fn take(&mut self, pane: u32) -> Kept {
        self.take_except_user_vars(pane, &Default::default())
    }

    pub fn forget(&mut self, pane: u32) {
        self.scanners.remove(&pane);
    }

    pub fn will_open(&mut self, pane: u32) {
        *self.opening.entry(pane).or_default() += 1;
    }

    pub fn finished(&mut self, panes: &[u32]) {
        for p in panes {
            if let Some(n) = self.opening.get_mut(p) {
                *n -= 1;
                if *n == 0 {
                    self.opening.remove(p);
                }
            }
        }
        self.discard_unneeded();
    }

    pub fn awaiting_layout(&mut self, window: u32) {
        *self.awaiting.entry(window).or_default() += 1;
    }

    pub fn is_awaiting(&self, window: u32) -> bool {
        self.awaiting.contains_key(&window)
    }

    pub fn stopped_awaiting(&mut self, window: u32) {
        if let Some(n) = self.awaiting.get_mut(&window) {
            *n -= 1;
            if *n == 0 {
                self.awaiting.remove(&window);
            }
        }
        self.discard_unneeded();
    }

    /// Every layout received, including a hidden window's.
    pub fn learned(&mut self, window: u32, panes: &[u32]) {
        if self.awaiting.contains_key(&window) {
            return;
        }
        for p in panes {
            self.max_known = Some(self.max_known.map_or(*p, |m| m.max(*p)));
        }
        self.discard_unneeded();
    }

    pub fn reset(&mut self) {
        *self = Tracker::default();
    }

    fn discard_unneeded(&mut self) {
        if self.scanners.is_empty() {
            return;
        }
        let keep: Vec<u32> = self.scanners.keys().copied().filter(|p| self.wanted(*p)).collect();
        self.scanners.retain(|p, _| keep.contains(p));
    }

    #[cfg(test)]
    fn kept_panes(&self) -> std::collections::BTreeMap<u32, usize> {
        self.scanners.iter().map(|(p, s)| (*p, s.kept.len())).collect()
    }
}

/// A SetUserVar payload: `name=base64`, or `name` to unset. A name with a dot is refused.
pub fn user_var(payload: &str) -> Option<(String, Option<String>)> {
    use base64::Engine;
    let (name, value) = match payload.split_once('=') {
        Some((n, v)) => (n, Some(String::from_utf8_lossy(&base64::engine::general_purpose::STANDARD.decode(v).ok()?).into_owned())),
        None => (payload, None),
    };
    if name.contains('.') {
        return None;
    }
    Some((format!("user.{name}"), value))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opening(pane: u32) -> Tracker {
        let mut t = Tracker::default();
        t.will_open(pane);
        t
    }

    #[test]
    fn the_last_value_of_each_variable_is_kept_in_order() {
        let mut t = opening(3);
        t.dropped(3, b"\x1b]1337;SetUserVar=host=b2xk\x07text\x1b]1337;SetUserVar=a=MQ==\x07\x1b]1337;SetUserVar=host=bmV3\x1b\\");
        let k = t.take(3);
        assert_eq!(k.user_vars, vec![("user.a".to_string(), Some("1".to_string())), ("user.host".to_string(), Some("new".to_string()))]);
        assert_eq!(k.bytes, b"\x1b]1337;SetUserVar=a=MQ==\x1b\\\x1b]1337;SetUserVar=host=bmV3\x1b\\");
    }

    #[test]
    fn host_directory_and_integration_version_are_kept_and_the_rest_ignored() {
        let mut t = opening(1);
        t.dropped(1, b"\x1b]1337;RemoteHost=me@box\x07\x1b]1337;CurrentDir=/a\x07\x1b]1337;CurrentDir=/b\x07\x1b]1337;ShellIntegrationVersion=18;shell=zsh\x07\x1b]1337;SetBadgeFormat=x\x07\x1b]0;title\x07");
        let k = t.take(1);
        assert_eq!(k.bytes, b"\x1b]1337;RemoteHost=me@box\x1b\\\x1b]1337;CurrentDir=/b\x1b\\\x1b]1337;ShellIntegrationVersion=18;shell=zsh\x1b\\");
        assert!(k.user_vars.is_empty());
    }

    #[test]
    fn a_sequence_split_across_reads_is_whole() {
        let mut t = opening(1);
        t.dropped(1, b"abc\x1b]13");
        t.dropped(1, b"37;SetUserVar=x=");
        t.dropped(1, b"eQ==\x07");
        assert_eq!(t.take(1).user_vars, vec![("user.x".to_string(), Some("y".to_string()))]);
        // A lone ESC at the end of a read may be the start of the terminator.
        t.will_open(2);
        t.dropped(2, b"\x1b]1337;SetUserVar=x=eQ==\x1b");
        t.dropped(2, b"\\");
        assert_eq!(t.take(2).user_vars.len(), 1);
    }

    #[test]
    fn an_unset_and_a_dotted_name() {
        let mut t = opening(1);
        t.dropped(1, b"\x1b]1337;SetUserVar=x=eQ==\x07\x1b]1337;SetUserVar=x\x07\x1b]1337;SetUserVar=a.b=eQ==\x07");
        assert_eq!(t.take(1).user_vars, vec![("user.x".to_string(), None)]);
    }

    #[test]
    fn only_panes_about_to_open_are_scanned() {
        let mut t = Tracker::default();
        t.dropped(5, b"\x1b]1337;SetUserVar=x=eQ==\x07");
        assert!(t.kept_panes().is_empty(), "nothing is opening");
        t.will_open(1);
        t.dropped(9, b"\x1b]1337;SetUserVar=x=eQ==\x07");
        assert!(t.kept_panes().is_empty(), "a pane in a hidden window");
        t.dropped(1, b"\x1b]1337;SetUserVar=x=eQ==\x07");
        assert_eq!(t.kept_panes(), std::collections::BTreeMap::from([(1, 1)]));
        t.finished(&[1]);
        assert!(t.kept_panes().is_empty(), "done opening: forgotten");
    }

    #[test]
    fn a_new_window_awaiting_its_layout_scans_panes_newer_than_any_known() {
        let mut t = Tracker::default();
        t.learned(0, &[0, 1]);
        t.awaiting_layout(4);
        t.dropped(1, b"\x1b]1337;SetUserVar=x=eQ==\x07");
        t.dropped(2, b"\x1b]1337;SetUserVar=x=eQ==\x07");
        assert_eq!(t.kept_panes(), std::collections::BTreeMap::from([(2, 1)]));
        t.stopped_awaiting(4);
        assert!(t.kept_panes().is_empty());
    }

    #[test]
    fn a_flood_of_names_stays_bounded() {
        let mut t = opening(1);
        for i in 0..1000 {
            t.dropped(1, format!("\x1b]1337;SetUserVar=v{i}=eQ==\x07").as_bytes());
        }
        assert_eq!(t.kept_panes()[&1], MAX_KEPT);
        let mut t = opening(1);
        t.dropped(1, b"\x1b]1337;SetUserVar=x=");
        t.dropped(1, &vec![b'A'; 10_000]);
        assert!(t.scanners[&1].carry.is_empty(), "a body that is too long is not kept");
    }
}
