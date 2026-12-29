//! The hooks (DCS 2000p) a screen's conductor.sh may print (iTerm2 254b69486,
//! `SSHHookExpectations`). Printed text can make a hook, so each SendConductor gets a nonce,
//! which conductor.sh prints in place of it2ssh's token; the rest of the line is what was sent.

use std::collections::VecDeque;

use crate::ssh_secret::Claim;

/// The most hooks expected at once: an ssh that never connects never hooks.
pub const MAX_EXPECTED: usize = 8;

#[derive(Default)]
pub struct HookExpectations {
    /// The lines expected after DCS 2000p, oldest first, each starting with its nonce.
    expected: VecDeque<String>,
    /// What the origin token claimed for a nonce, until its hook takes it.
    local: VecDeque<(String, Claim)>,
    /// Tests of the hook's mechanics, which make their own lines.
    #[cfg(test)]
    any: bool,
}

impl std::fmt::Debug for HookExpectations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookExpectations").field("len", &self.expected.len()).finish()
    }
}

/// A hook's first field, or its whole line: `Debug` gives only the length.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for Secret {
    fn from(s: &str) -> Self {
        Secret(s.to_string())
    }
}

impl PartialEq<&str> for Secret {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl std::ops::Deref for Secret {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret({} bytes)", self.0.len())
    }
}

impl HookExpectations {
    /// The nonce for conductor.sh to print; the other three are it2ssh's, which it prints back.
    pub fn make_nonce(&mut self, unique_id: &str, encoded_ba: &str, ssh_args: &str) -> String {
        self.make_nonce_for(&format!("{unique_id} {encoded_ba} - {ssh_args}"))
    }

    /// `hook_arguments` is what the line holds after the nonce and a space.
    pub fn make_nonce_for(&mut self, hook_arguments: &str) -> String {
        // A v4 UUID without dashes, as iTerm2's: 32 lowercase hex characters.
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        if let Some(old) = push_capped(&mut self.expected, format!("{nonce} {hook_arguments}")) {
            self.drop_local(first_word(&old));
        }
        nonce
    }

    /// Whether a hook was expected: `hook_parameters` is its init line, a space and the parser's
    /// id. A known nonce is used up even when the rest differs, so a hook that changed the ssh
    /// arguments gets no second try.
    pub fn take(&mut self, hook_parameters: &str) -> bool {
        #[cfg(test)]
        if self.any {
            return true;
        }
        let Some((line, _id)) = hook_parameters.rsplit_once(' ') else { return false };
        let nonce = first_word(line);
        let Some(i) = self.expected.iter().position(|l| !nonce.is_empty() && first_word(l) == nonce) else { return false };
        let same = self.expected.remove(i).is_some_and(|l| l == line);
        if !same {
            self.drop_local(nonce);
        }
        same
    }

    /// What the hook that repeats `nonce` may have.
    pub fn mark_claim(&mut self, nonce: &str, claim: Claim) {
        if claim != Claim::Invalid {
            push_capped(&mut self.local, (nonce.to_string(), claim));
        }
    }

    fn drop_local(&mut self, nonce: &str) {
        self.local.retain(|(n, _)| n != nonce);
    }

    /// The claim marked for `nonce`, which is forgotten; `Invalid` when there is none.
    pub fn take_claim(&mut self, nonce: &str) -> Claim {
        let found = self.local.iter().position(|(n, _)| n == nonce);
        found.and_then(|i| self.local.remove(i)).map_or(Claim::Invalid, |(_, claim)| claim)
    }

    /// The nonce made last.
    #[cfg(test)]
    pub fn last_nonce(&self) -> String {
        self.expected.back().and_then(|l| l.split(' ').next()).unwrap_or_default().to_string()
    }

    #[cfg(test)]
    pub fn accept_any() -> Self {
        Self { any: true, ..Default::default() }
    }
}

fn first_word(line: &str) -> &str {
    line.split(' ').next().unwrap_or_default()
}

/// Adds `item`, giving back what fell off.
fn push_capped<T>(list: &mut VecDeque<T>, item: T) -> Option<T> {
    list.push_back(item);
    if list.len() > MAX_EXPECTED { list.pop_front() } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parameters(nonce: &str, id: &str) -> String {
        format!("{nonce} {id} YmE= - aG9zdA== D1")
    }

    fn made(e: &mut HookExpectations, id: &str) -> String {
        e.make_nonce(id, "YmE=", "aG9zdA==")
    }

    #[test]
    fn hook_with_hook_arguments_of_its_own_is_taken() {
        let mut e = HookExpectations::default();
        let nonce = e.make_nonce_for("1 x - y");
        assert!(!e.take(&format!("{nonce} 1 x - z D1")));
        let nonce = e.make_nonce_for("1 x - y");
        assert!(e.take(&format!("{nonce} 1 x - y D1")), "control");
    }

    #[test]
    fn hook_with_the_nonce_and_same_fields_is_taken_once() {
        let mut e = HookExpectations::default();
        let nonce = made(&mut e, "777");
        assert_eq!(nonce.len(), 32, "{}", nonce.len());
        assert!(nonce.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_ne!(nonce, made(&mut HookExpectations::default(), "777"));
        assert!(e.take(&parameters(&nonce, "777")));
        assert!(!e.take(&parameters(&nonce, "777")));
    }

    #[test]
    fn unknown_nonce_is_refused() {
        let mut e = HookExpectations::default();
        let nonce = made(&mut e, "777");
        for p in [parameters("none", "777"), parameters("", "777"), String::new(), nonce.clone()] {
            assert!(!e.take(&p), "{}", p.len());
        }
        assert!(!HookExpectations::default().take(&parameters("none", "777")));
        assert!(e.take(&parameters(&nonce, "777")), "control: the refusals used nothing up");
    }

    #[test]
    fn hook_with_a_known_nonce_but_other_fields_is_refused_and_uses_it_up() {
        for changed in [
            "N 778 YmE= - aG9zdA== D1",
            "N 777 YmI= - aG9zdA== D1",
            "N 777 YmE= - ZXZpbA== D1",
            "N 777 YmE= x - aG9zdA== D1",
            "N 777 YmE= - aG9zdA== more D1",
            "N 777 YmE= D1",
        ] {
            let mut e = HookExpectations::default();
            let nonce = made(&mut e, "777");
            assert!(!e.take(&changed.replacen('N', &nonce, 1)), "{changed}");
            assert!(!e.take(&parameters(&nonce, "777")), "no second try after {changed}");
        }
    }

    #[test]
    fn only_the_last_eight_nonces_are_kept() {
        let mut e = HookExpectations::default();
        let nonces: Vec<String> = (0..=MAX_EXPECTED).map(|_| made(&mut e, "777")).collect();
        assert_eq!(MAX_EXPECTED, 8);
        assert!(!e.take(&parameters(&nonces[0], "777")));
        assert!(e.take(&parameters(&nonces[1], "777")));
        assert!(e.take(&parameters(&nonces[8], "777")));
    }

    #[test]
    fn hook_with_a_local_nonce_is_local_once_and_no_other_is() {
        let mut e = HookExpectations::default();
        let (a, b) = (made(&mut e, "1"), made(&mut e, "2"));
        e.mark_claim(&a, Claim::ClaimedWithBoundArguments);
        assert!(e.take_claim(&b) == Claim::Invalid);
        assert!(e.take_claim("none") == Claim::Invalid);
        assert!(e.take_claim(&a) != Claim::Invalid, "control");
        assert!(e.take_claim(&a) == Claim::Invalid);
        for _ in 0..=MAX_EXPECTED {
            let n = made(&mut e, "3");
            e.mark_claim(&n, Claim::ClaimedWithBoundArguments);
        }
        assert_eq!(e.local.len(), MAX_EXPECTED);
    }

    /// A nonce that can no longer be taken keeps no local mark.
    #[test]
    fn hook_with_a_mismatched_or_evicted_nonce_keeps_no_mark() {
        let mut e = HookExpectations::default();
        let (changed, kept) = (made(&mut e, "1"), made(&mut e, "2"));
        e.mark_claim(&changed, Claim::ClaimedWithBoundArguments);
        e.mark_claim(&kept, Claim::ClaimedWithBoundArguments);
        assert!(!e.take(&parameters(&changed, "9")));
        assert!(e.take_claim(&changed) == Claim::Invalid, "mismatch");
        assert!(e.take_claim(&kept) != Claim::Invalid, "control");
        let first = made(&mut e, "3");
        e.mark_claim(&first, Claim::ClaimedWithBoundArguments);
        for _ in 1..MAX_EXPECTED {
            made(&mut e, "4");
        }
        assert!(e.local.iter().any(|(n, _)| *n == first), "control: still expected");
        made(&mut e, "4");
        assert!(e.take_claim(&first) == Claim::Invalid, "evicted");
    }

    #[test]
    fn hook_with_nonces_in_debug_shows_only_the_count() {
        let mut e = HookExpectations::default();
        let nonce = made(&mut e, "777");
        e.mark_claim(&nonce, Claim::ClaimedWithBoundArguments);
        assert_eq!(format!("{e:?}"), "HookExpectations { len: 1 }");
        let secret = Secret::from("s3cr3t");
        assert_eq!(format!("{secret:?}"), "Secret(6 bytes)");
    }
}
