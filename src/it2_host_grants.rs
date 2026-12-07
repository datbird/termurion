//! Persistent per-host grants for remote `it2` commands (`IT2HostGrants.swift`):
//! when the user answers "Always Allow This Host", a random secret token is written
//! on the remote host at `~/.iterm2/it2-grants/<id>` (directory mode 0700, file mode
//! 0600 via mkstemp + os.replace) and only its SHA-256 hash is stored locally under
//! `NoSyncIT2HostGrants`, keyed by `(hostname, port)` via `Identity::string_identifier`.

use crate::globals::Globals;
use crate::ssh_args::Identity;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Global settings key (`NoSync` so shared preference folders are not dirtied).
pub const GRANTS_KEY: &str = "NoSyncIT2HostGrants";

/// Relative directory under `$HOME` on the remote host.
pub const REMOTE_DIRECTORY_REL: &str = ".iterm2/it2-grants";

/// Constant-time byte-slice comparison (never short-circuits on mismatched bytes).
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// Lowercase SHA-256 hex digest of `value`.
pub fn sha256_hex(value: &[u8]) -> String {
    Sha256::digest(value).iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase hex validation so grant IDs and secrets cannot escape directories or embed quotes.
pub fn is_hex(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Strict validation of a grant ID before building a remote path.
pub fn is_valid_grant_id(value: &str) -> bool {
    (16..=64).contains(&value.len()) && is_hex(value)
}

fn random_hex(byte_count: usize) -> String {
    let mut buf = vec![0u8; byte_count];
    getrandom::fill(&mut buf).expect("system random source failed");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// Persisted local record for an always-allowed SSH host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IT2HostGrant {
    pub host: String,
    pub id: String,
    #[serde(rename = "secretSHA256")]
    pub secret_sha256: String,
    pub granted: f64,
}

impl IT2HostGrant {
    pub fn remote_path(&self) -> Option<String> {
        is_valid_grant_id(&self.id).then(|| format!("{REMOTE_DIRECTORY_REL}/{}", self.id))
    }

    pub fn is_valid(&self) -> bool {
        !self.host.is_empty() && is_valid_grant_id(&self.id) && self.secret_sha256.len() == 64 && is_hex(&self.secret_sha256) && self.granted.is_finite()
    }
}

/// Freshly minted grant token whose secret is sent to the remote host and discarded locally.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IT2GrantToken {
    pub id: String,
    pub secret: String,
    pub hash: String,
}

impl IT2GrantToken {
    pub fn mint() -> Self {
        let id = random_hex(16);
        let secret = random_hex(32);
        let hash = sha256_hex(secret.as_bytes());
        Self { id, secret, hash }
    }

    pub fn remote_path(&self) -> String {
        format!("{REMOTE_DIRECTORY_REL}/{}", self.id)
    }

    pub fn into_grant(&self, host: &str, granted_epoch_secs: f64) -> IT2HostGrant {
        IT2HostGrant {
            host: host.to_string(),
            id: self.id.clone(),
            secret_sha256: self.hash.clone(),
            granted: granted_epoch_secs,
        }
    }

    /// Python statements executed on the remote host to store the secret atomically at mode 0600
    /// inside a 0700 directory under `~/.iterm2/it2-grants`, optionally removing `replacing`.
    pub fn remote_write_statements(&self, replacing: Option<&str>) -> Result<String, &'static str> {
        if !is_valid_grant_id(&self.id) || !is_hex(&self.secret) || self.secret.len() < 32 {
            return Err("token must be valid hex");
        }
        let removal = match replacing {
            Some(old) if old != self.id => {
                if !is_valid_grant_id(old) {
                    return Err("replacing grant id must be valid hex");
                }
                format!("\ntry:\n    os.remove(os.path.join(d, \"{old}\"))\nexcept OSError:\n    pass\n")
            }
            _ => String::new(),
        };
        Ok(format!(
            "import os, tempfile\nd = os.path.expanduser(\"~/{REMOTE_DIRECTORY_REL}\")\nos.makedirs(d, mode=0o700, exist_ok=True)\nos.chmod(d, 0o700)\nfd, tmp = tempfile.mkstemp(dir=d, prefix=\".new.\")\ntry:\n    os.fchmod(fd, 0o600)\n    os.write(fd, b\"{}:{}\\n\")\nfinally:\n    os.close(fd)\nos.replace(tmp, os.path.join(d, \"{}\")){removal}",
            self.id, self.secret, self.id
        ))
    }
}

/// Verifies remote `~/.iterm2/it2-grants/<id>` contents against a locally stored grant.
/// Uses constant-time equality on both grant ID and SHA-256 secret digest.
pub fn verify_grant_file(file_contents: &str, grant: &IT2HostGrant) -> bool {
    if !grant.is_valid() {
        return false;
    }
    let line = file_contents.trim();
    let Some((id, secret)) = line.split_once(':') else {
        return false;
    };
    if id.is_empty() || secret.is_empty() || secret.contains(':') {
        return false;
    }
    let id_ok = constant_time_eq(id.as_bytes(), grant.id.as_bytes());
    let candidate_hash = sha256_hex(secret.as_bytes());
    let hash_ok = constant_time_eq(candidate_hash.as_bytes(), grant.secret_sha256.as_bytes());
    id_ok && hash_ok
}

/// Backing storage abstraction so unit tests stay in memory.
pub trait GrantBacking {
    fn load(&self) -> Option<String>;
    fn save(&mut self, data: Option<String>);
}

#[derive(Default)]
pub struct MemoryBacking {
    pub data: Option<String>,
}

impl GrantBacking for MemoryBacking {
    fn load(&self) -> Option<String> {
        self.data.clone()
    }

    fn save(&mut self, data: Option<String>) {
        self.data = data;
    }
}

/// Loads all valid host grants from `Globals`, ignoring corrupt or malformed records.
pub fn load_from_globals(g: &Globals) -> Vec<IT2HostGrant> {
    let Some(toml::Value::String(json)) = g.raw(GRANTS_KEY) else {
        return Vec::new();
    };
    decode_grants(json)
}

/// Persists `grants` to `Globals`, removing `NoSyncIT2HostGrants` when empty.
pub fn save_to_globals(g: &mut Globals, grants: &[IT2HostGrant]) {
    let valid: Vec<&IT2HostGrant> = grants.iter().filter(|gr| gr.is_valid()).collect();
    if valid.is_empty() {
        g.unset(GRANTS_KEY);
    } else if let Ok(json) = serde_json::to_string(&valid) {
        g.set(GRANTS_KEY, toml::Value::String(json));
    }
}

fn decode_grants(json: &str) -> Vec<IT2HostGrant> {
    serde_json::from_str::<Vec<IT2HostGrant>>(json)
        .unwrap_or_default()
        .into_iter()
        .filter(IT2HostGrant::is_valid)
        .collect()
}

/// Persistent grant store (`IT2HostGrantStore`).
pub struct IT2HostGrantStore<B: GrantBacking = MemoryBacking> {
    pub backing: B,
}

impl<B: GrantBacking> IT2HostGrantStore<B> {
    pub fn new(backing: B) -> Self {
        Self { backing }
    }

    pub fn all(&self) -> Vec<IT2HostGrant> {
        self.backing.load().as_deref().map(decode_grants).unwrap_or_default()
    }

    pub fn grant_for_host(&self, host: &str) -> Option<IT2HostGrant> {
        self.all().into_iter().find(|g| g.host == host)
    }

    /// Returns candidate grants for `identity`, best match first: exact `string_identifier`,
    /// followed by pre-Include/Match keys matching `may_have_had_string_identifier`.
    pub fn grants_for_identity(&self, identity: &Identity, local_user: &str) -> Vec<IT2HostGrant> {
        let grants = self.all();
        let key = identity.string_identifier(local_user);
        let mut out: Vec<IT2HostGrant> = grants.iter().filter(|g| g.host == key).cloned().collect();
        out.extend(grants.into_iter().filter(|g| g.host != key && identity.may_have_had_string_identifier(&g.host, local_user)));
        out
    }

    pub fn grant_for_identity(&self, identity: &Identity, local_user: &str) -> Option<IT2HostGrant> {
        self.grants_for_identity(identity, local_user).into_iter().next()
    }

    pub fn rekey(&mut self, grant: &IT2HostGrant, to_host: &str) {
        if grant.host == to_host || to_host.is_empty() {
            return;
        }
        let moved = IT2HostGrant {
            host: to_host.to_string(),
            id: grant.id.clone(),
            secret_sha256: grant.secret_sha256.clone(),
            granted: grant.granted,
        };
        let mut list: Vec<IT2HostGrant> = self.all().into_iter().filter(|g| g.host != grant.host && g.host != to_host).collect();
        list.push(moved);
        self.save(&list);
    }

    pub fn add(&mut self, grant: IT2HostGrant) {
        if !grant.is_valid() {
            return;
        }
        let mut list: Vec<IT2HostGrant> = self.all().into_iter().filter(|g| g.host != grant.host).collect();
        list.push(grant);
        self.save(&list);
    }

    pub fn remove_host(&mut self, host: &str) {
        let list: Vec<IT2HostGrant> = self.all().into_iter().filter(|g| g.host != host).collect();
        self.save(&list);
    }

    fn save(&mut self, grants: &[IT2HostGrant]) {
        if grants.is_empty() {
            self.backing.save(None);
        } else {
            self.backing.save(serde_json::to_string(grants).ok());
        }
    }
}

/// Lookup/rekey helpers directly over `Globals` (used by `App`).
pub fn grants_for_identity(g: &Globals, identity: &Identity, local_user: &str) -> Vec<IT2HostGrant> {
    let grants = load_from_globals(g);
    let key = identity.string_identifier(local_user);
    let mut out: Vec<IT2HostGrant> = grants.iter().filter(|gr| gr.host == key).cloned().collect();
    out.extend(grants.into_iter().filter(|gr| gr.host != key && identity.may_have_had_string_identifier(&gr.host, local_user)));
    out
}

pub fn grant_for_identity(g: &Globals, identity: &Identity, local_user: &str) -> Option<IT2HostGrant> {
    grants_for_identity(g, identity, local_user).into_iter().next()
}

pub fn add_grant(g: &mut Globals, grant: IT2HostGrant) {
    if !grant.is_valid() {
        return;
    }
    let mut list: Vec<IT2HostGrant> = load_from_globals(g).into_iter().filter(|gr| gr.host != grant.host).collect();
    list.push(grant);
    save_to_globals(g, &list);
}

pub fn rekey_grant(g: &mut Globals, grant: &IT2HostGrant, to_host: &str) {
    if grant.host == to_host || to_host.is_empty() {
        return;
    }
    let moved = IT2HostGrant {
        host: to_host.to_string(),
        id: grant.id.clone(),
        secret_sha256: grant.secret_sha256.clone(),
        granted: grant.granted,
    };
    let mut list: Vec<IT2HostGrant> = load_from_globals(g).into_iter().filter(|gr| gr.host != grant.host && gr.host != to_host).collect();
    list.push(moved);
    save_to_globals(g, &list);
}

pub fn remove_grant_host(g: &mut Globals, host: &str) {
    let list: Vec<IT2HostGrant> = load_from_globals(g).into_iter().filter(|gr| gr.host != host).collect();
    save_to_globals(g, &list);
}

pub fn grant_still_present(g: &Globals, grant: &IT2HostGrant) -> bool {
    load_from_globals(g).iter().any(|gr| gr.host == grant.host && gr.id == grant.id)
}

/// Button order for the remote-host `it2` authorization banner.
pub const ALLOW_INDEX: usize = 0;
pub const ALWAYS_ALLOW_INDEX: usize = 1;
pub const DENY_INDEX: usize = 2;

pub const PROMPT_ALLOW: &str = "Allow";
pub const PROMPT_ALWAYS_ALLOW: &str = "Always Allow This Host";
pub const PROMPT_DENY: &str = "Deny";

pub fn prompt_buttons() -> [&'static str; 3] {
    [PROMPT_ALLOW, PROMPT_ALWAYS_ALLOW, PROMPT_DENY]
}

pub fn prompt_text(host_display: &str) -> String {
    let clean = crate::inert_files::shown_name(host_display);
    format!("Allow \"{clean}\" to use the it2 command to control Termurion?")
}

/// Outcome of the user's answer to the remote `it2` authorization bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IT2AuthorizationOutcome {
    pub granted: bool,
    pub remember: bool,
    pub always_for_host: bool,
}

impl IT2AuthorizationOutcome {
    pub fn from_selection(selection: Option<usize>) -> Self {
        match selection {
            Some(ALLOW_INDEX) => Self { granted: true, remember: true, always_for_host: false },
            Some(ALWAYS_ALLOW_INDEX) => Self { granted: true, remember: true, always_for_host: true },
            Some(DENY_INDEX) => Self { granted: false, remember: true, always_for_host: false },
            // Closed or dismissed without choosing: deny this command, do not cache.
            _ => Self { granted: false, remember: false, always_for_host: false },
        }
    }

    pub fn from_button(button: Option<&str>) -> Self {
        let idx = button.and_then(|b| prompt_buttons().iter().position(|&label| label == b));
        Self::from_selection(idx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(host: &str, hostname: &str, user: Option<&str>, port: u16) -> Identity {
        Identity {
            host: host.to_string(),
            hostname: hostname.to_string(),
            username: user.map(str::to_string),
            port,
        }
    }

    #[test]
    fn mint_and_constant_time_verify() {
        let token = IT2GrantToken::mint();
        assert!(is_valid_grant_id(&token.id));
        assert!(is_hex(&token.secret));
        let grant = token.into_grant("host-a.example", 1234.0);
        assert!(verify_grant_file(&format!("{}:{}\n", token.id, token.secret), &grant));
        assert!(!verify_grant_file(&format!("{}:wrong\n", token.id), &grant));
        assert!(!verify_grant_file(&format!("deadbeefdeadbeef:{}\n", token.secret), &grant));
        assert!(!verify_grant_file(&format!("{}:{}:extra\n", token.id, token.secret), &grant));
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
    }

    #[test]
    fn remote_write_script_uses_private_dir_and_atomic_replace() {
        let token = IT2GrantToken::mint();
        let py = token.remote_write_statements(Some("0123456789abcdef0123456789abcdef")).unwrap();
        assert!(py.contains("mode=0o700"));
        assert!(py.contains("os.fchmod(fd, 0o600)"));
        assert!(py.contains("tempfile.mkstemp(dir=d"));
        assert!(py.contains("os.replace("));
        assert!(py.contains("os.remove(os.path.join(d, \"0123456789abcdef0123456789abcdef\"))"));

        let mut bad = token.clone();
        bad.id = "../etc/passwd".to_string();
        assert!(bad.remote_write_statements(None).is_err());
        assert!(token.remote_write_statements(Some("../bad")).is_err());
    }

    #[test]
    fn always_allow_skips_later_prompts() {
        let mut store = IT2HostGrantStore::new(MemoryBacking::default());
        let host = id("web", "web.example", Some("alice"), 22);
        let key = host.string_identifier("local");

        // Pressing "Always Allow This Host" mints a grant and remembers it.
        let outcome = IT2AuthorizationOutcome::from_button(Some(PROMPT_ALWAYS_ALLOW));
        assert!(outcome.granted && outcome.remember && outcome.always_for_host);

        let token = IT2GrantToken::mint();
        let grant = token.into_grant(&key, 100.0);
        store.add(grant);

        // On a subsequent connection to the same host, the grant is found and verifies.
        let found = store.grant_for_identity(&host, "local").expect("stored grant must be found");
        let remote_contents = format!("{}:{}\n", token.id, token.secret);
        assert!(verify_grant_file(&remote_contents, &found));

        // Corrupt or mismatched remote secret does not verify.
        assert!(!verify_grant_file(&format!("{}:0000\n", token.id), &found));

        // Revoking removes the grant so later connections prompt again.
        store.remove_host(&key);
        assert!(store.grant_for_identity(&host, "local").is_none());
    }

    #[test]
    fn hosts_sharing_a_hostname_differ_by_port() {
        let mut store = IT2HostGrantStore::new(MemoryBacking::default());
        let port22 = id("shared", "shared.example", Some("alice"), 22);
        let port2222 = id("shared", "shared.example", Some("alice"), 2222);
        let port2223 = id("shared", "shared.example", Some("alice"), 2223);
        assert_ne!(port22.string_identifier("local"), port2222.string_identifier("local"));
        assert_ne!(port2222.string_identifier("local"), port2223.string_identifier("local"));

        let token2222 = IT2GrantToken::mint();
        store.add(token2222.clone().into_grant(&port2222.string_identifier("local"), 20.0));

        assert!(store.grant_for_identity(&port2222, "local").is_some());
        assert!(store.grant_for_identity(&port2223, "local").is_none());
        assert!(store.grant_for_identity(&port22, "local").is_none());

        let token2223 = IT2GrantToken::mint();
        store.add(token2223.clone().into_grant(&port2223.string_identifier("local"), 30.0));
        let g2222 = store.grant_for_host(&port2222.string_identifier("local")).unwrap();
        let g2223 = store.grant_for_host(&port2223.string_identifier("local")).unwrap();
        assert!(!verify_grant_file(&format!("{}:{}\n", g2222.id, token2223.secret), &g2222));
        assert!(verify_grant_file(&format!("{}:{}\n", g2223.id, token2223.secret), &g2223));

        let token22 = IT2GrantToken::mint();
        store.add(token22.into_grant(&port22.string_identifier("local"), 10.0));
        let token2222 = IT2GrantToken::mint();
        store.add(token2222.into_grant(&port2222.string_identifier("local"), 20.0));
        let g22 = store.grant_for_identity(&port22, "local").unwrap();
        let g2222 = store.grant_for_identity(&port2222, "local").unwrap();
        assert_ne!(g22.id, g2222.id);

        // Removing port 22 leaves port 2222 intact.
        store.remove_host(&port22.string_identifier("local"));
        assert!(store.grant_for_identity(&port22, "local").is_none());
        assert!(store.grant_for_identity(&port2222, "local").is_some());
    }

    #[test]
    fn grants_from_before_include_and_match_are_kept() {
        let mut store = IT2HostGrantStore::new(MemoryBacking::default());
        // Old grant recorded before Include/Match when host was unresolved, uppercase HostName,
        // no config user, and default port 22.
        let old_token = IT2GrantToken::mint();
        let old_key = "devbox";
        store.add(old_token.into_grant(old_key, 10.0));

        let resolved = id("devbox", "devbox.internal.example", Some("deploy"), 2222);
        let candidates = store.grants_for_identity(&resolved, "local");
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].host, old_key);
        assert!(verify_grant_file(&format!("{}:{}\n", old_token.id, old_token.secret), &candidates[0]));

        // After remote verification succeeds, rekey to the resolved string_identifier.
        let new_key = resolved.string_identifier("local");
        store.rekey(&candidates[0], &new_key);
        assert!(store.grant_for_host(old_key).is_none());
        let rekeyed = store.grant_for_identity(&resolved, "local").unwrap();
        assert_eq!(rekeyed.host, new_key);
        assert_eq!(rekeyed.id, old_token.id);
    }

    #[test]
    fn authorization_outcome_indices_match_buttons() {
        let btns = prompt_buttons();
        assert_eq!(btns, ["Allow", "Always Allow This Host", "Deny"]);
        assert_eq!(IT2AuthorizationOutcome::from_selection(Some(ALLOW_INDEX)), IT2AuthorizationOutcome { granted: true, remember: true, always_for_host: false });
        assert_eq!(IT2AuthorizationOutcome::from_selection(Some(ALWAYS_ALLOW_INDEX)), IT2AuthorizationOutcome { granted: true, remember: true, always_for_host: true });
        assert_eq!(IT2AuthorizationOutcome::from_selection(Some(DENY_INDEX)), IT2AuthorizationOutcome { granted: false, remember: true, always_for_host: false });
        assert_eq!(IT2AuthorizationOutcome::from_selection(None), IT2AuthorizationOutcome { granted: false, remember: false, always_for_host: false });
    }

    #[test]
    fn prompt_text_strips_control_and_bidi_characters() {
        let dirty = "ssh user\nFake\u{202E}evil.example";
        let shown = prompt_text(dirty);
        assert!(!shown.contains('\n') && !shown.contains('\u{202E}'), "{shown:?}");
        assert!(shown.contains("ssh userFakeevil.example"));
    }
}
