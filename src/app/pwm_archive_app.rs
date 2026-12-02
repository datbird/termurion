//! The password manager's Export Passwords and Import Passwords in the app
//! (`PasswordArchiveController.swift`). Each one asks the person to authenticate first, every
//! time, whatever the manager's own setting says: an export hands every saved password to whoever
//! chooses the passphrase, and an import replaces them. The slow parts (reading the store,
//! 600,000 rounds of key derivation, writing) run on a thread of their own and answer through
//! `ArchiveMsg`; a question the thread has (a conflict) blocks it until the window answers.
//!
//! Secrets: entries and passphrases are `Secret`s in the alert, the job and the thread; nothing
//! here logs, prints or shows one.

use std::sync::mpsc::{self, Receiver, Sender};

use super::*;
use crate::pwm_archive::{self as pa, ArchiveEntry, ArchiveError, ArchiveScope, Authorized, ConflictDecision, SystemStore};

/// Where an export or import stands while it waits for the person (a gate, a file, a passphrase).
pub(super) enum ArchiveOp {
    Export(ArchiveScope),
    /// The file's bytes, read and checked, and the scopes whose password manager is the system store.
    Import { file: Vec<u8>, uses: Vec<ArchiveScope> },
}

impl ArchiveOp {
    pub(super) fn scope(&self) -> Scope {
        match self {
            ArchiveOp::Export(s) => s.scope(),
            ArchiveOp::Import { .. } => Scope::Terminal,
        }
    }
}

/// What a worker thread reports.
pub(super) enum ArchiveMsg {
    Entries(Result<Vec<ArchiveEntry>, ArchiveError>),
    Written(Result<(), ArchiveError>),
    Decrypted(Result<Vec<ArchiveEntry>, ArchiveError>),
    /// A conflict (account name, user name); the thread waits for the answer.
    Ask { account: String, user: String, answer: Sender<ConflictDecision> },
    Imported(Result<pa::Summary, ArchiveError>),
}

/// An import between the passphrase prompt and the end.
pub(super) struct ImportJob {
    file: Vec<u8>,
    uses: Vec<ArchiveScope>,
    proof: Option<Authorized>,
    /// The explanation the first prompt had, shown again under a wrong passphrase.
    initial: Option<String>,
}

pub(super) struct ArchiveJobs {
    tx: Sender<ArchiveMsg>,
    rx: Receiver<ArchiveMsg>,
    import: Option<ImportJob>,
    /// An export between the file and the passphrase.
    export: Option<(Vec<ArchiveEntry>, crate::localfs::LocalPath)>,
    /// A passwords file opened from outside, waiting for a manager window to ask its questions in.
    pending: Option<crate::localfs::LocalPath>,
}

impl Default for ArchiveJobs {
    fn default() -> ArchiveJobs {
        let (tx, rx) = mpsc::channel();
        ArchiveJobs { tx, rx, import: None, export: None, pending: None }
    }
}

/// What the passphrase alerts do with their answer.
pub(super) enum PassphraseFor {
    /// Export: the two fields must match.
    New,
    /// Import: opens the file.
    Open,
}

fn passphrase_alert(heading: &str, detail: Option<&str>, confirm: bool) -> Alert {
    let mut fields = vec![(field("passphrase", "Passphrase", true), Secret::new(String::new()))];
    if confirm {
        fields.push((field("confirm", "Confirm passphrase", true), Secret::new(String::new())));
    }
    Alert { serial: pwm::next_alert_serial(), heading: heading.to_string(), text: detail.unwrap_or_default().to_string(), secret: None, fields, buttons: vec![pwm::TITLE_OK.to_string(), pwm::TITLE_CANCEL.to_string()] }
}

impl App {
    /// Export Passwords\u{2026}: only while unlocked and the system store is the source.
    pub(super) fn pwm_export_passwords(&mut self) {
        let scope = self.cur_scope();
        if !self.pwm.auth_of(scope).authenticated || self.pwm_kind() != Kind::CredentialManager {
            return;
        }
        self.archive_authenticate(ArchiveOp::Export(scope.into()));
    }

    /// Import Passwords\u{2026}: asks for the file first, checks it, and only then authenticates, so
    /// nobody authenticates and types a passphrase for a file that cannot be imported.
    pub(super) fn pwm_import_passwords(&mut self) {
        let scope = self.cur_scope();
        if !self.pwm.auth_of(scope).authenticated || self.pwm_kind() != Kind::CredentialManager {
            return;
        }
        let dialog = rfd::FileDialog::new().add_filter("Passwords", &[pa::FILE_EXTENSION]);
        if let Some(path) = crate::localfs::pick_file(dialog) {
            self.archive_import_file(&path);
        }
    }

    /// A passwords file the person chose or opened.
    pub(in crate::app) fn archive_import_file(&mut self, path: &crate::localfs::LocalPath) {
        let file = match pa::read_file(path).and_then(|f| pa::check(&f).map(|()| f)) {
            Ok(f) => f,
            Err(e) => return self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text()),
        };
        let uses: Vec<ArchiveScope> = ArchiveScope::ALL.into_iter().filter(|s| self.pwm_kind_for(s.scope()) == Kind::CredentialManager).collect();
        match pa::scopes_for_import(&uses) {
            Ok(uses) => self.archive_authenticate(ArchiveOp::Import { file, uses }),
            Err(e) => self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text()),
        }
    }

    /// Always asks, even when the password manager is open or does not require authentication.
    pub(super) fn archive_authenticate(&mut self, op: ArchiveOp) {
        if crate::platform::user_auth::GATE_IN_APP {
            self.begin_gate(GateThen::Archive(op), None, false);
            return;
        }
        let owner = self.hwnd().unwrap_or(0);
        let answer = crate::platform::user_auth::hello(owner).unwrap_or_else(|| crate::platform::user_auth::prompt(owner));
        self.archive_answered(op, answer);
    }

    /// The prompt's answer. A refusal ends the flow without touching the manager's own
    /// authentication: only a failed prompt of the manager itself revokes that.
    pub(super) fn archive_answered(&mut self, op: ArchiveOp, answer: crate::platform::user_auth::Answer) {
        use crate::platform::user_auth::Answer;
        match answer {
            Answer::Granted => {
                if let Some(proof) = Authorized::after(true) {
                    self.archive_authorized(op, proof);
                }
            }
            Answer::Canceled if crate::platform::user_auth::SILENT_CANCEL => {}
            Answer::Canceled => self.archive_message(pa::AUTH_FAILED_HEADING, "Authentication failed because password entry was cancelled."),
            Answer::Failed(reason) => self.archive_message(pa::AUTH_FAILED_HEADING, &format!("Authentication failed because {reason}")),
        }
    }

    fn archive_authorized(&mut self, op: ArchiveOp, proof: Authorized) {
        match op {
            ArchiveOp::Export(scope) => {
                let (tx, notify) = (self.pwm.archive.tx.clone(), self.notify.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(ArchiveMsg::Entries(pa::export_entries(proof, &[scope], &mut SystemStore::new())));
                    notify();
                });
            }
            ArchiveOp::Import { file, uses } => {
                self.pwm.archive.import = Some(ImportJob { file, uses, proof: Some(proof), initial: None });
                self.archive_ask_passphrase(None);
            }
        }
    }

    /// The import's passphrase prompt.
    fn archive_ask_passphrase(&mut self, detail: Option<String>) {
        if let Some(w) = self.pwm_window.as_mut() {
            w.push_alert(passphrase_alert(pa::PASSPHRASE_PROMPT, detail.as_deref(), false), AlertFor::Passphrase(PassphraseFor::Open));
        } else {
            self.pwm.archive.import = None;
        }
    }

    /// An alert with OK, in the manager's window, or the app's own when there is none.
    fn archive_message(&mut self, heading: &str, text: &str) {
        match self.pwm_window.as_mut() {
            Some(w) => w.push_alert(Alert::message(heading, text), AlertFor::Plain),
            None => self.pwm_warning(heading, text),
        }
    }

    /// The answer to a passphrase alert (`values` is `None` for Cancel).
    pub(super) fn archive_passphrase_answered(&mut self, what: PassphraseFor, values: Option<Vec<(String, Secret)>>) {
        let get = |values: &[(String, Secret)], key: &str| values.iter().find(|(k, _)| k == key).map(|(_, v)| v.duplicate()).unwrap_or_else(|| Secret::new(String::new()));
        match what {
            PassphraseFor::New => {
                let Some((entries, path)) = self.pwm.archive.export.take() else { return };
                let Some(values) = values else { return };
                let (first, confirm) = (get(&values, "passphrase"), get(&values, "confirm"));
                if let Err(detail) = pa::check_new_passphrase(&first, &confirm) {
                    self.pwm.archive.export = Some((entries, path));
                    if let Some(w) = self.pwm_window.as_mut() {
                        w.push_alert(passphrase_alert(pa::NEW_PASSPHRASE_PROMPT, Some(detail), true), AlertFor::Passphrase(PassphraseFor::New));
                    }
                    return;
                }
                let (tx, notify) = (self.pwm.archive.tx.clone(), self.notify.clone());
                std::thread::spawn(move || {
                    let sealed = pa::write(&entries, &first, crate::sigarchive::DEFAULT_ITERATIONS);
                    let _ = tx.send(ArchiveMsg::Written(sealed.and_then(|bytes| pa::write_file(&path, &bytes))));
                    notify();
                });
            }
            PassphraseFor::Open => {
                let Some(values) = values else {
                    self.pwm.archive.import = None;
                    return;
                };
                let Some(job) = self.pwm.archive.import.as_ref() else { return };
                let (file, passphrase) = (job.file.clone(), get(&values, "passphrase"));
                let (tx, notify) = (self.pwm.archive.tx.clone(), self.notify.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(ArchiveMsg::Decrypted(pa::read(&file, &passphrase, None)));
                    notify();
                });
            }
        }
    }

    /// The answer to a conflict question (button number; `None` is Escape, which cancels).
    pub(super) fn archive_conflict_answered(&mut self, answer: Sender<ConflictDecision>, button: Option<usize>) {
        let _ = answer.send(button.map_or(ConflictDecision::Cancel, ConflictDecision::from_button));
    }

    /// A `.iterm2passwords` file opened from outside (double-click, the command line): the manager
    /// opens, and the import asks its questions in it once it is there.
    pub(in crate::app) fn archive_open_file(&mut self, path: &std::path::Path) {
        let Some(path) = crate::localfs::judge(path) else { return };
        self.pwm.archive.pending = Some(path);
        self.open_password_manager(None, None);
    }

    /// Handles what the threads reported; cheap when there is nothing.
    pub(super) fn pwm_archive_tick(&mut self) {
        if self.pwm.archive.pending.is_some()
            && self.pwm_window.as_ref().is_some_and(|w| self.pwm.auth_of(w.scope).authenticated)
            && let Some(path) = self.pwm.archive.pending.take()
        {
            self.archive_import_file(&path);
        }
        while let Ok(msg) = self.pwm.archive.rx.try_recv() {
            self.archive_msg(msg);
        }
    }

    fn archive_msg(&mut self, msg: ArchiveMsg) {
        match msg {
            ArchiveMsg::Entries(Err(e)) => self.archive_message(pa::EXPORT_PROBLEM_HEADING, &e.text()),
            ArchiveMsg::Entries(Ok(entries)) if entries.is_empty() => self.archive_message(pa::EXPORT_HEADING, pa::NOTHING_TO_EXPORT),
            ArchiveMsg::Entries(Ok(entries)) => {
                let dialog = rfd::FileDialog::new().set_title(pa::EXPORT_HEADING).set_file_name(pa::DEFAULT_FILE_NAME).add_filter("Passwords", &[pa::FILE_EXTENSION]);
                let Some(path) = crate::localfs::save_file(dialog) else { return };
                let Some(w) = self.pwm_window.as_mut() else { return };
                self.pwm.archive.export = Some((entries, path));
                w.push_alert(passphrase_alert(pa::NEW_PASSPHRASE_PROMPT, Some(pa::NEW_PASSPHRASE_DETAIL), true), AlertFor::Passphrase(PassphraseFor::New));
            }
            ArchiveMsg::Written(Err(e)) => self.archive_message(pa::EXPORT_PROBLEM_HEADING, &e.text()),
            ArchiveMsg::Written(Ok(())) => {}
            ArchiveMsg::Decrypted(Err(ArchiveError::WrongPassphraseOrDamaged)) => {
                let detail = pa::wrong_passphrase_detail(self.pwm.archive.import.as_ref().and_then(|j| j.initial.as_deref()));
                self.archive_ask_passphrase(Some(detail));
            }
            ArchiveMsg::Decrypted(Err(e)) => {
                self.pwm.archive.import = None;
                self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text());
            }
            ArchiveMsg::Decrypted(Ok(entries)) => {
                let Some(ImportJob { uses, proof: Some(proof), .. }) = self.pwm.archive.import.take() else { return };
                let (tx, notify) = (self.pwm.archive.tx.clone(), self.notify.clone());
                std::thread::spawn(move || {
                    let ask = |entry: &ArchiveEntry| {
                        let (answer, wait) = mpsc::channel();
                        if tx.send(ArchiveMsg::Ask { account: entry.account_name.clone(), user: entry.user_name.clone(), answer }).is_err() {
                            return ConflictDecision::Cancel;
                        }
                        notify();
                        // A window closed with the question open drops the sender: that cancels.
                        wait.recv().unwrap_or(ConflictDecision::Cancel)
                    };
                    let mut ask = ask;
                    let done = pa::import_entries(proof, &entries, &uses, &mut SystemStore::new(), &mut ask);
                    let _ = tx.send(ArchiveMsg::Imported(done));
                    notify();
                });
            }
            ArchiveMsg::Ask { account, user, answer } => match self.pwm_window.as_mut() {
                Some(w) => {
                    let alert = Alert { serial: pwm::next_alert_serial(), heading: pa::CONFLICT_HEADING.to_string(), text: pa::conflict_text(&account, &user), secret: None, fields: Vec::new(), buttons: pa::CONFLICT_BUTTONS.map(str::to_string).to_vec() };
                    w.push_alert(alert, AlertFor::Conflict(answer));
                }
                None => drop(answer),
            },
            ArchiveMsg::Imported(Err(e)) => self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text()),
            ArchiveMsg::Imported(Ok(summary)) => {
                // Even a failed or cancelled import may have changed some entries.
                self.pwm_passwords_changed(true);
                let (heading, text) = summary.report();
                self.archive_message(heading, &text);
            }
        }
    }
}
