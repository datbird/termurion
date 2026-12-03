//! Password Manager export and import (iTerm2's `PasswordArchive.swift` and the flow rules of
//! `PasswordArchiveController.swift`): the saved passwords of the system store, as a
//! passphrase-encrypted `.iterm2passwords` file (`sigarchive::encrypt`, byte-compatible with
//! iTerm2's). The payload is JSON; the archive provides the encryption. Other password managers
//! are never exported: they have their own sync and export.
//!
//! Secrets: a password is a `Secret` from the store until it is written into the archive, and the
//! JSON that holds it is wiped as soon as it is encrypted or parsed. A passphrase is a `Secret`
//! too. Nothing here logs or prints either.

use serde::{Deserialize, Serialize};

use crate::pwm::{Account, Secret};
use crate::pwm_source::{Scope, Source};
use crate::sigarchive::{self, EncError};

/// The file's extension, kept from iTerm2 so a file moves between the two apps unchanged.
pub const FILE_EXTENSION: &str = "iterm2passwords";
pub const DEFAULT_FILE_NAME: &str = "Termurion Passwords.iterm2passwords";
/// The file inside an Export All Settings and Data archive (`KeychainPasswordsImporterExporter`).
pub const SETTINGS_FILE_NAME: &str = "Passwords.iterm2passwords";
/// The most a passwords file may weigh (untrusted input).
pub const MAX_FILE: u64 = 64 << 20;
const PAYLOAD_VERSION: u32 = 1;

pub const EXPORT_HEADING: &str = "Export Passwords";
pub const EXPORT_PROBLEM_HEADING: &str = "Problem Exporting Passwords";
/// Import All found another passwords export or import running: its passwords wait for it.
pub const QUEUED_HEADING: &str = "Import Passwords";
pub const QUEUED_TEXT: &str = "Another passwords export or import is still running. The saved passwords from this import will be asked about when it finishes, and Termurion restarts after that.";
pub const IMPORT_PROBLEM_HEADING: &str = "Problem Importing Passwords";
pub const IMPORT_COMPLETE_HEADING: &str = "Passwords Imported";
pub const NOTHING_TO_EXPORT: &str = "There are no saved passwords to export.";
pub const NEW_PASSPHRASE_PROMPT: &str = "Choose a passphrase";
pub const NEW_PASSPHRASE_DETAIL: &str = "The exported passwords will be encrypted. You will need this passphrase to import them.";
pub const EMPTY_PASSPHRASE: &str = "The passphrase can\u{2019}t be empty.";
pub const PASSPHRASE_MISMATCH: &str = "The passphrases don\u{2019}t match. Try again.";
pub const PASSPHRASE_PROMPT: &str = "Enter the passphrase for the passwords file";
pub const SETTINGS_IMPORT_DETAIL: &str = "This export includes saved passwords. Enter the passphrase that was used to export them, or cancel to import everything else without them.";
pub const CONFLICT_HEADING: &str = "Password Already Saved";
pub const AUTH_FAILED_HEADING: &str = "Authentication Failed";
/// The buttons of the conflict question, in `ConflictDecision` order (Cancel last).
pub const CONFLICT_BUTTONS: [&str; 5] = ["Replace", "Don\u{2019}t Replace", "Always Replace", "Never Replace", "Cancel"];
pub const INCLUDE_PASSWORDS_CHECKBOX: &str = "Include saved passwords (encrypted with a passphrase)";

/// Which password manager a saved password belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArchiveScope {
    Terminal,
    Browser,
}

impl ArchiveScope {
    pub const ALL: [ArchiveScope; 2] = [ArchiveScope::Terminal, ArchiveScope::Browser];

    pub fn scope(self) -> Scope {
        match self {
            ArchiveScope::Terminal => Scope::Terminal,
            ArchiveScope::Browser => Scope::Browser,
        }
    }
}

impl From<Scope> for ArchiveScope {
    fn from(s: Scope) -> ArchiveScope {
        match s {
            Scope::Terminal => ArchiveScope::Terminal,
            Scope::Browser => ArchiveScope::Browser,
        }
    }
}

/// One saved password.
#[derive(Debug)]
pub struct ArchiveEntry {
    pub scope: ArchiveScope,
    pub account_name: String,
    pub user_name: String,
    pub password: Secret,
}

impl Clone for ArchiveEntry {
    fn clone(&self) -> ArchiveEntry {
        ArchiveEntry { scope: self.scope, account_name: self.account_name.clone(), user_name: self.user_name.clone(), password: self.password.duplicate() }
    }
}

/// Compares two secrets without stopping at the first difference.
pub fn same_secret(a: &Secret, b: &Secret) -> bool {
    let (a, b) = (a.expose().as_bytes(), b.expose().as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

impl PartialEq for ArchiveEntry {
    fn eq(&self, o: &ArchiveEntry) -> bool {
        self.scope == o.scope && self.account_name == o.account_name && self.user_name == o.user_name && same_secret(&self.password, &o.password)
    }
}

/// What can go wrong, each with iTerm2's text ("Termurion" for "iTerm2").
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArchiveError {
    NotAnArchive,
    WrongPassphraseOrDamaged,
    UnsupportedVersion,
    Malformed,
    ReadFailed(String),
    WriteFailed(String),
    Store(String),
    ReadPassword { account_name: String, user_name: String, reason: String },
    /// No password manager uses the system store, so nothing could be imported.
    NoStoreScope,
}

/// The store's name in a sentence: iTerm2's "keychain" on a Mac.
fn store_word() -> String {
    let name = crate::platform::credentials::STORE_QUERY_NAME;
    if name == "Keychain" { "keychain".to_string() } else { name.to_string() }
}

impl ArchiveError {
    pub fn text(&self) -> String {
        match self {
            ArchiveError::NotAnArchive => "This is not a Termurion passwords file.".to_string(),
            ArchiveError::WrongPassphraseOrDamaged => "The passphrase is incorrect, or the file is damaged.".to_string(),
            ArchiveError::UnsupportedVersion => "This passwords file was made by a newer version of Termurion. Upgrade Termurion and try again.".to_string(),
            ArchiveError::Malformed => "The passwords file is damaged.".to_string(),
            ArchiveError::ReadFailed(reason) => format!("The passwords file could not be read: {reason}"),
            ArchiveError::WriteFailed(reason) => format!("The passwords file could not be saved: {reason}"),
            ArchiveError::Store(reason) => format!("The {} reported an error: {reason}", store_word()),
            ArchiveError::ReadPassword { account_name, user_name, reason } if user_name.is_empty() => {
                format!("The saved password for \u{201c}{account_name}\u{201d} could not be read. {reason}")
            }
            ArchiveError::ReadPassword { account_name, user_name, reason } => {
                format!("The saved password for \u{201c}{account_name}\u{201d} with user name \u{201c}{user_name}\u{201d} could not be read. {reason}")
            }
            ArchiveError::NoStoreScope => format!(
                "Passwords can be imported only into the {} password manager. To import them, open the password manager, choose {} from its gear menu, and then open this file again.",
                crate::platform::credentials::STORE_MENU_TITLE,
                crate::platform::credentials::STORE_MENU_TITLE
            ),
        }
    }
}

// --- The file ---

// Fields in alphabetical order, as Swift's sorted-keys encoder writes them.
#[derive(Serialize)]
struct EntryOut<'a> {
    #[serde(rename = "accountName")]
    account_name: &'a str,
    password: &'a str,
    scope: ArchiveScope,
    #[serde(rename = "userName")]
    user_name: &'a str,
}

#[derive(Serialize)]
struct PayloadOut<'a> {
    entries: Vec<EntryOut<'a>>,
    version: u32,
}

#[derive(Deserialize)]
struct EntryIn {
    #[serde(rename = "accountName")]
    account_name: String,
    #[serde(rename = "userName")]
    user_name: String,
    password: String,
    scope: ArchiveScope,
}

#[derive(Deserialize)]
struct PayloadIn {
    version: u32,
    entries: Vec<EntryIn>,
}

/// Seals `entries` under `passphrase`. `iterations` is lowered only by tests.
pub fn write(entries: &[ArchiveEntry], passphrase: &Secret, iterations: u32) -> Result<sigarchive::Sealed, ArchiveError> {
    let out = PayloadOut {
        entries: entries.iter().map(|e| EntryOut { account_name: &e.account_name, password: e.password.expose(), scope: e.scope, user_name: &e.user_name }).collect(),
        version: PAYLOAD_VERSION,
    };
    let mut json = serde_json::to_vec(&out).map_err(|e| ArchiveError::WriteFailed(e.to_string()))?;
    let sealed = sigarchive::encrypt(&json, passphrase.expose(), iterations);
    sigarchive::wipe(&mut json);
    Ok(sealed)
}

/// Throws if the file obviously is not a passwords file, so the person is not asked for a
/// passphrase first. Passing this does not mean `read` will succeed.
pub fn check(file: &[u8]) -> Result<(), ArchiveError> {
    if sigarchive::is_encrypted(file) { Ok(()) } else { Err(ArchiveError::NotAnArchive) }
}

/// Opens the file. `minimum_iterations` is lowered only by tests.
pub fn read(file: &[u8], passphrase: &Secret, minimum_iterations: Option<u32>) -> Result<Vec<ArchiveEntry>, ArchiveError> {
    check(file)?;
    let opened = sigarchive::decrypt_with_minimum(file, passphrase.expose(), minimum_iterations.unwrap_or(sigarchive::MINIMUM_ITERATIONS));
    let mut json = opened.map_err(|e| match e {
        EncError::DecryptionFailed => ArchiveError::WrongPassphraseOrDamaged,
        EncError::Archive(crate::sigarchive::SigError::VersionTooNew) | EncError::Unsupported(_) => ArchiveError::UnsupportedVersion,
        EncError::BadParameters => ArchiveError::Malformed,
        EncError::Archive(crate::sigarchive::SigError::IoRead) | EncError::EncryptionFailed => ArchiveError::ReadFailed(e.text()),
        EncError::Archive(_) | EncError::NotEncrypted => ArchiveError::NotAnArchive,
    })?;
    let parsed: Result<PayloadIn, _> = serde_json::from_slice(&json);
    let result = match parsed {
        Ok(p) if p.version > PAYLOAD_VERSION => Err(ArchiveError::UnsupportedVersion),
        Ok(p) => Ok(p
            .entries
            .into_iter()
            .map(|e| ArchiveEntry { scope: e.scope, account_name: e.account_name, user_name: e.user_name, password: Secret::new(e.password) })
            .collect()),
        // A newer version might change the payload's shape: check its version before blaming the file.
        Err(_) => match serde_json::from_slice::<serde_json::Value>(&json).ok().and_then(|v| v.get("version").and_then(|v| v.as_u64())) {
            Some(v) if v > u64::from(PAYLOAD_VERSION) => Err(ArchiveError::UnsupportedVersion),
            _ => Err(ArchiveError::Malformed),
        },
    };
    sigarchive::wipe(&mut json);
    result
}

/// Reads a passwords file from disk, under `MAX_FILE`. The path went through the local judge.
pub fn read_file(path: &crate::localfs::LocalPath) -> Result<Vec<u8>, ArchiveError> {
    use std::io::Read;
    let mut file = crate::localfs::open(path).map_err(|e| ArchiveError::ReadFailed(e.to_string()))?;
    let mut bytes = Vec::new();
    file.by_ref().take(MAX_FILE + 1).read_to_end(&mut bytes).map_err(|e| ArchiveError::ReadFailed(e.to_string()))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(ArchiveError::NotAnArchive);
    }
    Ok(bytes)
}

/// Writes the sealed file. The path went through the local judge.
pub fn write_file(path: &crate::localfs::LocalPath, sealed: &sigarchive::Sealed) -> Result<(), ArchiveError> {
    crate::localfs::write(path, sealed.as_slice()).map_err(|e| ArchiveError::WriteFailed(e.to_string()))
}

// --- Authentication ---

/// Proof that the person was just authenticated for one export or one import. Reading every saved
/// password, or replacing them, needs a fresh one each time: an export hands every password to
/// whoever chooses the passphrase, so the password manager being open (or not requiring
/// authentication) never stands in for it. Consumed by value, so it cannot be reused.
#[derive(Debug)]
pub struct Authorized(());

impl Authorized {
    /// `None` when the prompt failed or was cancelled.
    pub fn after(granted: bool) -> Option<Authorized> {
        granted.then_some(Authorized(()))
    }
}

// --- Storage ---

/// What import and export need from the saved passwords, so the logic is tested without a store.
pub trait ArchiveStore {
    fn accounts(&mut self, scope: ArchiveScope) -> Result<Vec<Account>, String>;
    fn password(&mut self, scope: ArchiveScope, account: &Account) -> Result<Secret, String>;
    fn set_password(&mut self, scope: ArchiveScope, account: &Account, password: Secret) -> Result<(), String>;
    fn add(&mut self, entry: &ArchiveEntry) -> Result<(), String>;
}

/// The system store of each scope (`CredentialManager`), read and written directly so one
/// authentication covers both scopes.
pub struct SystemStore {
    terminal: Box<dyn Source>,
    browser: Box<dyn Source>,
}

impl SystemStore {
    pub fn new() -> SystemStore {
        SystemStore {
            terminal: Box::new(crate::platform::credentials::CredentialManager::for_scope(Scope::Terminal)),
            browser: Box::new(crate::platform::credentials::CredentialManager::for_scope(Scope::Browser)),
        }
    }

    fn source(&mut self, scope: ArchiveScope) -> &mut dyn Source {
        match scope {
            ArchiveScope::Terminal => self.terminal.as_mut(),
            ArchiveScope::Browser => self.browser.as_mut(),
        }
    }
}

impl Default for SystemStore {
    fn default() -> SystemStore {
        SystemStore::new()
    }
}

impl ArchiveStore for SystemStore {
    fn accounts(&mut self, scope: ArchiveScope) -> Result<Vec<Account>, String> {
        self.source(scope).accounts()
    }

    fn password(&mut self, scope: ArchiveScope, account: &Account) -> Result<Secret, String> {
        self.source(scope).password(account).map(|(p, _)| p)
    }

    fn set_password(&mut self, scope: ArchiveScope, account: &Account, password: Secret) -> Result<(), String> {
        self.source(scope).set_password(account, password)
    }

    fn add(&mut self, entry: &ArchiveEntry) -> Result<(), String> {
        self.source(entry.scope).add(&entry.account_name, &entry.user_name, entry.password.duplicate(), &[]).map(|_| ())
    }
}

// --- Export and import logic ---

/// Every saved password of `scopes`. An unreadable one names its entry so the person can find it.
pub fn export_entries(_proof: Authorized, scopes: &[ArchiveScope], store: &mut dyn ArchiveStore) -> Result<Vec<ArchiveEntry>, ArchiveError> {
    let mut out = Vec::new();
    for &scope in scopes {
        for account in store.accounts(scope).map_err(ArchiveError::Store)? {
            let password = store.password(scope, &account).map_err(|reason| ArchiveError::ReadPassword {
                account_name: account.account_name.clone(),
                user_name: account.user_name.clone(),
                reason,
            })?;
            out.push(ArchiveEntry { scope, account_name: account.account_name.clone(), user_name: account.user_name.clone(), password });
        }
    }
    Ok(out)
}

/// What to do with an imported password that matches a saved one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictDecision {
    Replace,
    Skip,
    AlwaysReplace,
    NeverReplace,
    Cancel,
}

impl ConflictDecision {
    /// The decision of the conflict question's button number (`CONFLICT_BUTTONS`).
    pub fn from_button(i: usize) -> ConflictDecision {
        [ConflictDecision::Replace, ConflictDecision::Skip, ConflictDecision::AlwaysReplace, ConflictDecision::NeverReplace, ConflictDecision::Cancel].get(i).copied().unwrap_or(ConflictDecision::Cancel)
    }
}

/// The question asked when an imported password matches a saved one.
pub fn conflict_text(account_name: &str, user_name: &str) -> String {
    if user_name.is_empty() {
        format!("A saved password for \u{201c}{account_name}\u{201d} already exists. Replace it with the imported one?")
    } else {
        format!("A saved password for \u{201c}{account_name}\u{201d} with user name \u{201c}{user_name}\u{201d} already exists. Replace it with the imported one?")
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub added: usize,
    pub replaced: usize,
    pub skipped: usize,
    /// Entries whose saved password already matched. These are not conflicts.
    pub unchanged: usize,
    /// Entries for a scope whose password manager is not the system store. Writing them to a store
    /// nothing shows would be confusing.
    pub not_imported: usize,
    pub cancelled: bool,
    /// Why the import stopped early, if it failed after possibly changing some entries.
    pub failure: Option<String>,
}

impl Summary {
    fn counts(&self) -> String {
        let mut text = format!("Added: {}\nReplaced: {}\nKept existing: {}", self.added, self.replaced, self.skipped);
        if self.unchanged > 0 {
            text += &format!("\nAlready saved: {}", self.unchanged);
        }
        if self.not_imported > 0 {
            text += &format!("\nNot imported because that password manager doesn\u{2019}t use the {}: {}", store_word(), self.not_imported);
        }
        text
    }

    /// The summary alert: its heading and its text.
    pub fn report(&self) -> (&'static str, String) {
        let counts = self.counts();
        if let Some(failure) = &self.failure {
            return (IMPORT_PROBLEM_HEADING, format!("The import stopped because of an error. Passwords imported before the error were kept.\n\n{failure}\n\n{counts}"));
        }
        if self.cancelled {
            return (IMPORT_COMPLETE_HEADING, format!("The import was canceled. Passwords imported before canceling were kept.\n\n{counts}"));
        }
        (IMPORT_COMPLETE_HEADING, counts)
    }
}

type Key = (ArchiveScope, String, String);

fn key_of(e: &ArchiveEntry) -> Key {
    (e.scope, e.account_name.clone(), e.user_name.clone())
}

/// Applies `all` to the store, asking `decide` once per conflict until it answers Always or Never
/// Replace, which then apply to every later conflict. Errors only if it fails before changing
/// anything; a later failure stops the import and is reported in the summary with the counts so
/// far. `uses_store` are the scopes whose password manager is the system store.
pub fn import_entries(_proof: Authorized, all: &[ArchiveEntry], uses_store: &[ArchiveScope], store: &mut dyn ArchiveStore, decide: &mut dyn FnMut(&ArchiveEntry) -> ConflictDecision) -> Result<Summary, ArchiveError> {
    import_entries_until(_proof, all, uses_store, store, decide, &|| false)
}

/// `import_entries` that stops before touching the next entry once `stop` says so (the flow was
/// abandoned: a screen lock or a revoked authentication). What was done stays, and the summary
/// says cancelled.
pub fn import_entries_until(_proof: Authorized, all: &[ArchiveEntry], uses_store: &[ArchiveScope], store: &mut dyn ArchiveStore, decide: &mut dyn FnMut(&ArchiveEntry) -> ConflictDecision, stop: &dyn Fn() -> bool) -> Result<Summary, ArchiveError> {
    let entries: Vec<&ArchiveEntry> = all.iter().filter(|e| uses_store.contains(&e.scope)).collect();
    let mut existing: std::collections::HashMap<Key, Account> = std::collections::HashMap::new();
    for scope in ArchiveScope::ALL.into_iter().filter(|s| entries.iter().any(|e| e.scope == *s)) {
        for account in store.accounts(scope).map_err(ArchiveError::Store)? {
            existing.insert((scope, account.account_name.clone(), account.user_name.clone()), account);
        }
    }
    let mut summary = Summary { not_imported: all.len() - entries.len(), ..Summary::default() };
    let mut standing: Option<ConflictDecision> = None;
    let mut added: std::collections::HashSet<Key> = std::collections::HashSet::new();
    let mut step = || -> Result<bool, String> {
        for entry in &entries {
            if stop() {
                summary.cancelled = true;
                return Ok(false);
            }
            let key = key_of(entry);
            if !existing.contains_key(&key) && added.contains(&key) {
                // The file holds the same account twice. Treat the second like any other conflict.
                let found = store.accounts(entry.scope)?.into_iter().find(|a| a.account_name == entry.account_name && a.user_name == entry.user_name);
                if let Some(a) = found {
                    existing.insert(key.clone(), a);
                }
            }
            let Some(account) = existing.get(&key) else {
                store.add(entry)?;
                summary.added += 1;
                added.insert(key);
                continue;
            };
            if same_secret(&store.password(entry.scope, account)?, &entry.password) {
                summary.unchanged += 1;
                continue;
            }
            let decision = standing.unwrap_or_else(|| decide(entry));
            match decision {
                ConflictDecision::Replace | ConflictDecision::AlwaysReplace => {
                    store.set_password(entry.scope, account, entry.password.duplicate())?;
                    summary.replaced += 1;
                }
                ConflictDecision::Skip | ConflictDecision::NeverReplace => summary.skipped += 1,
                ConflictDecision::Cancel => {
                    summary.cancelled = true;
                    return Ok(false);
                }
            }
            if matches!(decision, ConflictDecision::AlwaysReplace | ConflictDecision::NeverReplace) {
                standing = Some(decision);
            }
        }
        Ok(true)
    };
    if let Err(reason) = step() {
        summary.failure = Some(ArchiveError::Store(reason).text());
    }
    Ok(summary)
}

/// Passwords can be imported only into scopes whose password manager is the system store: the
/// scopes to use, or why there are none (so nobody authenticates and types a passphrase to import
/// nothing).
pub fn scopes_for_import(uses_store: &[ArchiveScope]) -> Result<Vec<ArchiveScope>, ArchiveError> {
    if uses_store.is_empty() { Err(ArchiveError::NoStoreScope) } else { Ok(uses_store.to_vec()) }
}

/// What the export asks for next after the passphrase was typed twice: the passphrase, or the
/// detail to show when asking again.
pub fn check_new_passphrase(first: &Secret, confirm: &Secret) -> Result<(), &'static str> {
    if first.is_empty() {
        Err(EMPTY_PASSPHRASE)
    } else if !same_secret(first, confirm) {
        Err(PASSPHRASE_MISMATCH)
    } else {
        Ok(())
    }
}

/// The detail under the passphrase prompt after a wrong one: the error, then the first
/// explanation again, which may say what Cancel does.
pub fn wrong_passphrase_detail(initial: Option<&str>) -> String {
    [Some(ArchiveError::WrongPassphraseOrDamaged.text()), initial.map(str::to_string)].into_iter().flatten().collect::<Vec<_>>().join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Far below the production minimum so the tests stay fast.
    const FAST: u32 = 1000;

    fn entry(account: &str, user: &str, password: &str, scope: ArchiveScope) -> ArchiveEntry {
        ArchiveEntry { scope, account_name: account.to_string(), user_name: user.to_string(), password: Secret::new(password.to_string()) }
    }

    fn pass(s: &str) -> Secret {
        Secret::new(s.to_string())
    }

    fn proof() -> Authorized {
        Authorized::after(true).unwrap()
    }

    #[test]
    fn the_file_round_trips_and_reads_upstream_s_bytes() {
        let entries = vec![
            entry("github", "george", "s3cret", ArchiveScope::Terminal),
            entry("example.com", "", "", ArchiveScope::Browser),
            // The system store separates account and user names with an en space, em dash, en space.
            entry("weird\u{2002}\u{2014}\u{2002}name \u{2713}", "ユーザー", "pässwörd", ArchiveScope::Terminal),
        ];
        let file = write(&entries, &pass("correct horse"), FAST).unwrap();
        assert_eq!(read(&file, &pass("correct horse"), Some(FAST)).unwrap(), entries);
        assert_eq!(read(&write(&[], &pass("x"), FAST).unwrap(), &pass("x"), Some(FAST)).unwrap(), []);
        assert_eq!(read(&file, &pass("nope"), Some(FAST)), Err(ArchiveError::WrongPassphraseOrDamaged));
        assert_eq!(read(b"hello", &pass("x"), Some(FAST)), Err(ArchiveError::NotAnArchive));
        // The file made with Python's crypto from upstream's rules reads, with its Unicode intact.
        let upstream = include_bytes!("../tests/fixtures/pwm/upstream.iterm2passwords");
        assert_eq!(check(upstream), Ok(()));
        assert_eq!(read(upstream, &pass("correct horse"), None).unwrap(), entries);
        // The payload is written the way Swift's sorted-keys encoder writes it.
        let json = sigarchive::decrypt_with_minimum(&file, "correct horse", FAST).unwrap();
        assert!(json.starts_with(br#"{"entries":[{"accountName":"github","password":"s3cret","scope":"terminal","userName":"george"}"#));
    }

    #[test]
    fn a_newer_payload_and_a_damaged_one_are_told_apart() {
        let seal = |json: &str| sigarchive::encrypt(json.as_bytes(), "correct horse", FAST);
        assert_eq!(read(&seal(r#"{"version": 2, "entries": [], "somethingNew": true}"#), &pass("correct horse"), Some(FAST)), Err(ArchiveError::UnsupportedVersion));
        assert_eq!(read(&seal(r#"{"version": 2, "entries": [{"shape": "new"}]}"#), &pass("correct horse"), Some(FAST)), Err(ArchiveError::UnsupportedVersion));
        assert_eq!(read(&seal(r#"{"version": 1, "entries": [{"shape": "bad"}]}"#), &pass("correct horse"), Some(FAST)), Err(ArchiveError::Malformed));
        assert_eq!(read(&seal("not json"), &pass("correct horse"), Some(FAST)), Err(ArchiveError::Malformed));
        assert_eq!(ArchiveError::NotAnArchive.text(), "This is not a Termurion passwords file.");
        assert_eq!(ArchiveError::UnsupportedVersion.text(), "This passwords file was made by a newer version of Termurion. Upgrade Termurion and try again.");
    }

    /// A store in memory: accounts by scope, with the calls that mattered recorded.
    #[derive(Default)]
    struct Memory {
        accounts: HashMap<(ArchiveScope, String, String), String>,
        calls: Vec<String>,
        fail_add_after: Option<usize>,
        fail_read_of: Option<String>,
    }

    impl Memory {
        fn with(mut self, scope: ArchiveScope, account: &str, user: &str, password: &str) -> Memory {
            self.accounts.insert((scope, account.to_string(), user.to_string()), password.to_string());
            self
        }
    }

    fn id_of(a: &Account) -> (String, String) {
        (a.account_name.clone(), a.user_name.clone())
    }

    impl ArchiveStore for Memory {
        fn accounts(&mut self, scope: ArchiveScope) -> Result<Vec<Account>, String> {
            self.calls.push("accounts".to_string());
            let mut v: Vec<Account> = self
                .accounts
                .keys()
                .filter(|(s, _, _)| *s == scope)
                .map(|(_, a, u)| Account { id: format!("{a}|{u}"), account_name: a.clone(), user_name: u.clone(), display: a.clone(), has_otp: false, send_otp: false, source_label: None })
                .collect();
            v.sort_by(|a, b| a.id.cmp(&b.id));
            Ok(v)
        }

        fn password(&mut self, scope: ArchiveScope, a: &Account) -> Result<Secret, String> {
            self.calls.push("password".to_string());
            if self.fail_read_of.as_deref() == Some(a.account_name.as_str()) {
                return Err("boom".to_string());
            }
            let (n, u) = id_of(a);
            Ok(Secret::new(self.accounts[&(scope, n, u)].clone()))
        }

        fn set_password(&mut self, scope: ArchiveScope, a: &Account, p: Secret) -> Result<(), String> {
            self.calls.push(format!("set {}", a.account_name));
            let (n, u) = id_of(a);
            self.accounts.insert((scope, n, u), p.expose().to_string());
            Ok(())
        }

        fn add(&mut self, e: &ArchiveEntry) -> Result<(), String> {
            self.calls.push(format!("add {}", e.account_name));
            if let Some(n) = self.fail_add_after.as_mut() {
                if *n == 0 {
                    return Err("disk full".to_string());
                }
                *n -= 1;
            }
            self.accounts.insert(key_of(e), e.password.expose().to_string());
            Ok(())
        }
    }

    const T: ArchiveScope = ArchiveScope::Terminal;
    const B: ArchiveScope = ArchiveScope::Browser;

    #[test]
    fn export_and_import_authenticate_first() {
        // A refused prompt hands out nothing to read or write with: the store cannot be reached.
        assert!(Authorized::after(false).is_none());
        // With the proof, the export reads; it is consumed, so the next export asks again.
        let mut store = Memory::default().with(T, "a", "u", "pw");
        let entries = export_entries(proof(), &[T], &mut store).unwrap();
        assert_eq!(entries, [entry("a", "u", "pw", T)]);
        // An import reads nothing unless it was authorized, and the file's passphrase alone is not
        // authorization: the signature of `import_entries` takes the proof by value.
        let src = include_str!("pwm_archive.rs");
        let prod = &src[..src.find("#[cfg(test)]").unwrap()];
        assert!(prod.contains("pub fn export_entries(_proof: Authorized") && prod.contains("pub fn import_entries(_proof: Authorized"));
        // The app asks every time, whether or not the password manager requires it or is open.
        let app = include_str!("app/pwm_archive_app.rs");
        assert!(app.contains("fn archive_authenticate") && !app.contains("auth.authenticated"), "the manager's own authentication never stands in");
    }

    #[test]
    fn an_unreadable_password_names_its_entry() {
        let mut store = Memory { fail_read_of: Some("example.com".to_string()), ..Memory::default() }.with(T, "example.com", "alice", "x");
        let err = export_entries(proof(), &[T], &mut store).unwrap_err();
        assert_eq!(err, ArchiveError::ReadPassword { account_name: "example.com".into(), user_name: "alice".into(), reason: "boom".into() });
        assert_eq!(err.text(), "The saved password for \u{201c}example.com\u{201d} with user name \u{201c}alice\u{201d} could not be read. boom");
        let bare = ArchiveError::ReadPassword { account_name: "a".into(), user_name: String::new(), reason: "r".into() };
        assert_eq!(bare.text(), "The saved password for \u{201c}a\u{201d} could not be read. r");
    }

    /// An abandoned flow (a lock) stops the import thread before its next entry: nothing more is
    /// added after the stop, and what was done stays.
    #[test]
    fn an_abandoned_import_adds_nothing_more() {
        use std::cell::Cell;
        let mut store = Memory::default();
        let file = [entry("a", "", "1", T), entry("b", "", "2", T), entry("c", "", "3", T)];
        let seen = Cell::new(0);
        // The stop flag goes up while the first entry is being added.
        let stop = || {
            seen.set(seen.get() + 1);
            seen.get() > 1
        };
        let s = import_entries_until(proof(), &file, &[T], &mut store, &mut |_| ConflictDecision::Replace, &stop).unwrap();
        assert!(s.cancelled && s.added == 1, "{s:?}");
        assert!(store.accounts.contains_key(&(T, "a".to_string(), String::new())));
        assert!(!store.accounts.contains_key(&(T, "b".to_string(), String::new())) && !store.accounts.contains_key(&(T, "c".to_string(), String::new())));
    }

    #[test]
    fn import_asks_per_conflict_and_skips_identical() {
        let mut store = Memory::default().with(T, "same", "u", "pw").with(T, "old", "u", "old").with(T, "old2", "", "old2").with(T, "old3", "", "old3");
        let file = [
            entry("same", "u", "pw", T),
            entry("new", "u", "n", T),
            entry("old", "u", "fresh", T),
            entry("old2", "", "fresh2", T),
            entry("old3", "", "fresh3", T),
            entry("other-scope", "", "p", B),
        ];
        let mut asked = Vec::new();
        let mut answers = vec![ConflictDecision::Replace, ConflictDecision::NeverReplace];
        let summary = import_entries(proof(), &file, &[T], &mut store, &mut |e| {
            asked.push(e.account_name.clone());
            answers.remove(0)
        })
        .unwrap();
        // Identical entries are not conflicts; each conflict is asked until Never Replace sticks.
        assert_eq!(asked, ["old", "old2"], "identical skipped, and the standing answer stops the questions");
        assert_eq!(summary, Summary { added: 1, replaced: 1, skipped: 2, unchanged: 1, not_imported: 1, cancelled: false, failure: None });
        assert_eq!(store.accounts[&(T, "old".to_string(), "u".to_string())], "fresh");
        assert_eq!(store.accounts[&(T, "old3".to_string(), String::new())], "old3");
        assert!(!store.accounts.contains_key(&(B, "other-scope".to_string(), String::new())), "a scope that does not use the store is left alone");
        // Always Replace replaces every later conflict without asking.
        let mut store = Memory::default().with(T, "a", "", "1").with(T, "b", "", "2");
        let file = [entry("a", "", "x", T), entry("b", "", "y", T)];
        let mut n = 0;
        let s = import_entries(proof(), &file, &[T], &mut store, &mut |_| {
            n += 1;
            ConflictDecision::AlwaysReplace
        })
        .unwrap();
        assert_eq!((n, s.replaced), (1, 2));
        // Cancel stops there and keeps what was done.
        let mut store = Memory::default().with(T, "b", "", "2");
        let file = [entry("a", "", "x", T), entry("b", "", "y", T), entry("c", "", "z", T)];
        let s = import_entries(proof(), &file, &[T], &mut store, &mut |_| ConflictDecision::Cancel).unwrap();
        assert!(s.cancelled && s.added == 1 && !store.accounts.contains_key(&(T, "c".to_string(), String::new())));
        // The same account twice in a file: the second is a conflict like any other.
        let mut store = Memory::default();
        let file = [entry("dup", "", "one", T), entry("dup", "", "two", T)];
        let mut asked = 0;
        let s = import_entries(proof(), &file, &[T], &mut store, &mut |_| {
            asked += 1;
            ConflictDecision::Skip
        })
        .unwrap();
        assert_eq!((asked, s.added, s.skipped), (1, 1, 1));
    }

    #[test]
    fn a_failure_part_way_reports_the_progress_so_far() {
        let mut store = Memory { fail_add_after: Some(1), ..Memory::default() };
        let file = [entry("a", "", "1", T), entry("b", "", "2", T), entry("c", "", "3", T)];
        let s = import_entries(proof(), &file, &[T], &mut store, &mut |_| ConflictDecision::Skip).unwrap();
        assert_eq!(s.added, 1);
        let failure = s.failure.clone().unwrap();
        assert!(failure.contains("disk full"), "{failure}");
        let (heading, text) = s.report();
        assert_eq!(heading, "Problem Importing Passwords");
        assert!(text.starts_with("The import stopped because of an error. Passwords imported before the error were kept.\n\n"));
        assert!(text.ends_with("Added: 1\nReplaced: 0\nKept existing: 0"));
        let ok = Summary { added: 2, replaced: 1, skipped: 3, unchanged: 4, not_imported: 5, ..Summary::default() };
        let (heading, text) = ok.report();
        assert_eq!(heading, "Passwords Imported");
        assert!(text.starts_with("Added: 2\nReplaced: 1\nKept existing: 3\nAlready saved: 4\nNot imported because that password manager doesn\u{2019}t use the "));
        let cancelled = Summary { cancelled: true, ..Summary::default() };
        assert!(cancelled.report().1.starts_with("The import was canceled. Passwords imported before canceling were kept.\n\n"));
    }

    #[test]
    fn the_flow_texts_and_checks_follow_iterm2() {
        assert_eq!(scopes_for_import(&[]), Err(ArchiveError::NoStoreScope));
        assert_eq!(scopes_for_import(&[B]), Ok(vec![B]));
        assert!(ArchiveError::NoStoreScope.text().starts_with("Passwords can be imported only into the "));
        assert_eq!(check_new_passphrase(&pass(""), &pass("")), Err("The passphrase can\u{2019}t be empty."));
        assert_eq!(check_new_passphrase(&pass("a"), &pass("b")), Err("The passphrases don\u{2019}t match. Try again."));
        assert_eq!(check_new_passphrase(&pass("a"), &pass("a")), Ok(()));
        assert_eq!(wrong_passphrase_detail(None), "The passphrase is incorrect, or the file is damaged.");
        assert_eq!(wrong_passphrase_detail(Some("Cancel skips it.")), "The passphrase is incorrect, or the file is damaged.\n\nCancel skips it.");
        assert_eq!(conflict_text("a", ""), "A saved password for \u{201c}a\u{201d} already exists. Replace it with the imported one?");
        assert_eq!(conflict_text("a", "u"), "A saved password for \u{201c}a\u{201d} with user name \u{201c}u\u{201d} already exists. Replace it with the imported one?");
        assert_eq!(ConflictDecision::from_button(2), ConflictDecision::AlwaysReplace);
        assert_eq!(ConflictDecision::from_button(9), ConflictDecision::Cancel);
        assert_eq!(CONFLICT_BUTTONS[4], "Cancel");
        assert!(same_secret(&pass("a"), &pass("a")) && !same_secret(&pass("a"), &pass("ab")) && !same_secret(&pass(""), &pass("a")));
    }
}
