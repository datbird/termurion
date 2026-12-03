//! The password manager's Export Passwords and Import Passwords, and the saved passwords in Export
//! and Import All Settings and Data, in the app (`PasswordArchiveController.swift`,
//! `ImportExport.swift`). None of it needs a manager window. Each flow asks the person to
//! authenticate first, every time, whatever the manager's own setting says: an export hands every
//! saved password to whoever chooses the passphrase, and an import replaces them. The slow parts
//! (reading the store, 600,000 rounds of key derivation, writing) run on a thread of their own and
//! answer through `ArchiveMsg`, tagged with the flow they belong to; a reply for a flow that ended
//! (a screen lock, a refused prompt) is dropped. A conflict blocks the importing thread until the
//! person answers.
//!
//! Secrets: entries, the proof of authentication and the passphrases live only in `ArchiveJobs`, a
//! thread and the passphrase window; `archive_end` and `archive_abandon` drop them all, and
//! `Secret` wipes itself. Nothing here logs, prints or shows one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use super::*;
use crate::pwm_archive::{self as pa, ArchiveEntry, ArchiveError, ArchiveScope, Authorized, ConflictDecision, SystemStore};
use crate::pwm_ui::{PassphraseResult, PassphraseWindow};
use crate::sigarchive::Sealed;

/// Names the flow a gate was opened for (the state itself is in `ArchiveJobs`).
pub(super) struct ArchiveOp(u64);

impl ArchiveOp {
    pub(super) fn scope(&self) -> Scope {
        Scope::Terminal
    }
}

/// What a worker thread reports.
pub(super) enum ArchiveMsg {
    Entries(Result<Vec<ArchiveEntry>, ArchiveError>),
    /// The sealed passwords for a settings export.
    Sealed(Result<Sealed, ArchiveError>),
    Written(Result<(), ArchiveError>),
    Decrypted(Result<Vec<ArchiveEntry>, ArchiveError>),
    /// A conflict (account name, user name); the thread waits for the answer.
    Ask { account: String, user: String, answer: Sender<ConflictDecision> },
    Imported(Result<pa::Summary, ArchiveError>),
}

/// What the flow in progress is for.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Purpose {
    /// Export Passwords in the manager's gear menu: one scope, to a file the person picks.
    Export(ArchiveScope),
    /// Export All Settings and Data with the passwords opted in: every scope using the store, sealed
    /// and handed to the export of `out`.
    SettingsExport(std::path::PathBuf),
    /// Import Passwords, or a passwords file opened from outside.
    Import,
    /// The passwords of an Import All Settings and Data, whose restart waits for the end of this.
    SettingsImport,
}

/// An import between the passphrase prompt and the end.
struct ImportJob {
    file: Vec<u8>,
    uses: Vec<ArchiveScope>,
    proof: Option<Authorized>,
    /// The explanation the first prompt had, shown again under a wrong passphrase.
    initial: Option<String>,
}

/// The passphrase window that is wanted: its prompt, its explanation, and whether it asks twice.
struct Want {
    prompt: &'static str,
    detail: String,
    twice: bool,
}

pub(super) struct ArchiveJobs {
    tx: Sender<(u64, ArchiveMsg)>,
    rx: Receiver<(u64, ArchiveMsg)>,
    /// The live flow's number; 0 when none.
    flow: u64,
    last: u64,
    purpose: Option<Purpose>,
    /// An export between the store and the passphrase: the passwords in the clear, and the file.
    export: Option<(Vec<ArchiveEntry>, Option<crate::localfs::LocalPath>)>,
    import: Option<ImportJob>,
    conflict: Option<Sender<ConflictDecision>>,
    want: Option<Want>,
    window: Option<PassphraseWindow>,
    /// The restart of an Import All waits for this flow, whichever way it ends.
    relaunch: bool,
    /// Raised when the flow that started the import thread ends: the thread adds nothing more.
    stop: Arc<AtomicBool>,
    /// Flows whose import thread has not reported its end yet. A restart never fires while one
    /// still writes to the store.
    importing: Vec<u64>,
    /// The restart that waits for the threads in `importing`.
    relaunch_held: bool,
    /// An Import All whose passwords wait for the flow that is live now (the staged file).
    queued: Option<std::path::PathBuf>,
}

/// What follows the end of a flow.
#[derive(Debug, PartialEq)]
pub(super) enum After {
    Nothing,
    Relaunch,
    /// The queued Import All's passwords start now.
    Start(std::path::PathBuf),
}

impl Default for ArchiveJobs {
    fn default() -> ArchiveJobs {
        let (tx, rx) = mpsc::channel();
        ArchiveJobs { tx, rx, flow: 0, last: 0, purpose: None, export: None, import: None, conflict: None, want: None, window: None, relaunch: false, stop: Arc::default(), importing: Vec::new(), relaunch_held: false, queued: None }
    }
}

impl ArchiveJobs {
    /// Starts a flow; false (and nothing changes) while another is live.
    fn begin(&mut self, purpose: Purpose) -> bool {
        if self.flow != 0 {
            return false;
        }
        self.last += 1;
        self.flow = self.last;
        self.purpose = Some(purpose);
        self.stop = Arc::default();
        true
    }

    /// Drops everything a flow holds: the passwords in the clear, the proof of authentication, the
    /// question's sender (which answers Cancel) and the window, and tells an import thread to stop.
    /// Returns whether a restart waited and may go ahead: one that waits for an import thread
    /// is held until `import_finished`.
    fn clear(&mut self) -> bool {
        self.stop.store(true, Ordering::SeqCst);
        self.flow = 0;
        self.purpose = None;
        self.export = None;
        self.import = None;
        self.conflict = None;
        self.want = None;
        self.window = None;
        let relaunch = std::mem::take(&mut self.relaunch);
        if relaunch && !self.importing.is_empty() {
            self.relaunch_held = true;
            return false;
        }
        relaunch
    }

    /// The flow ended: what it held goes, then what waited for it (a queued Import All, or the
    /// restart) goes ahead.
    fn end(&mut self) -> After {
        let relaunch = self.clear();
        match self.queued.take() {
            Some(file) => After::Start(file),
            None if relaunch => After::Relaunch,
            None => After::Nothing,
        }
    }

    /// Whether a restart may happen now: no import thread is still writing to the store.
    pub(in crate::app) fn may_restart(&self) -> bool {
        self.importing.is_empty()
    }

    /// The import thread of `flow` reported its end. True when that was the last one and a
    /// restart was held for it.
    fn import_finished(&mut self, flow: u64) -> bool {
        self.importing.retain(|f| *f != flow);
        self.importing.is_empty() && std::mem::take(&mut self.relaunch_held)
    }

    /// The answer to the conflict question of `flow`: delivered only while that flow is the live
    /// one, so a question left over from an abandoned flow cannot answer a new import.
    fn answer_conflict(&mut self, flow: u64, button: usize) -> bool {
        if !self.live(flow) {
            return false;
        }
        match self.conflict.take() {
            Some(answer) => {
                let _ = answer.send(ConflictDecision::from_button(button));
                true
            }
            None => false,
        }
    }

    /// Whether a reply tagged `flow` belongs to the flow that is live now.
    fn live(&self, flow: u64) -> bool {
        flow != 0 && flow == self.flow
    }

    /// Whether any secret is held (for tests).
    #[cfg(test)]
    fn holds_secrets(&self) -> bool {
        self.export.is_some() || self.import.is_some() || self.window.is_some() || self.conflict.is_some()
    }
}

/// The text when the system cannot confirm who is asking (`PasswordArchive.AuthUnavailable`).
pub(super) fn auth_unavailable_text(reason: &str) -> String {
    format!("Termurion can\u{2019}t export or import passwords because the computer couldn\u{2019}t confirm your identity. {reason}")
}

impl App {
    /// Export Passwords\u{2026} in the gear menu: only while unlocked and the system store is the source.
    pub(super) fn pwm_export_passwords(&mut self) {
        let scope = self.cur_scope();
        if !self.pwm.auth_of(scope).authenticated || self.pwm_kind() != Kind::CredentialManager {
            return;
        }
        self.archive_start(Purpose::Export(scope.into()));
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
            self.archive_import_file(&path, false);
        }
    }

    /// A `.iterm2passwords` file opened from outside (double-click, the command line). Checked
    /// first, then one authentication, then the passphrase: no manager window.
    pub(in crate::app) fn archive_open_file(&mut self, path: &std::path::Path) {
        if let Some(path) = crate::localfs::judge(path) {
            self.archive_import_file(&path, false);
        }
    }

    /// Export All Settings and Data with the passwords opted in: the passwords are read, sealed
    /// under a passphrase, and then the export of `out` is written with them. Cancelling or failing
    /// any step exports nothing, rather than quietly leaving out what was asked for.
    pub(in crate::app) fn archive_settings_export(&mut self, out: std::path::PathBuf) {
        self.archive_start(Purpose::SettingsExport(out));
    }

    /// The passwords of an extracted Import All, if it carries any, then the restart. Failing or
    /// cancelling any step skips the passwords but not the rest of the import.
    pub(in crate::app) fn archive_settings_import(&mut self, staging: &std::path::Path) {
        let file = staging.join(crate::settings_export::Entity::KeychainPasswords.key()).join(crate::settings_export::PASSWORDS_FILE);
        match crate::localfs::judge(&file).filter(|f| crate::localfs::is_file(f)) {
            Some(file) if self.pwm.archive.flow == 0 => {
                self.pwm.archive.relaunch = true;
                self.archive_import_file(&file, true);
            }
            // Another passwords flow is live: these wait for it, and the restart with them.
            Some(file) => {
                self.pwm.archive.queued = Some(file.path().to_path_buf());
                self.archive_message(pa::QUEUED_HEADING, pa::QUEUED_TEXT);
            }
            None => self.relaunch_due = true,
        }
    }

    /// The scopes whose password manager is the system store.
    pub(in crate::app) fn archive_scopes_using_store(&self) -> Vec<ArchiveScope> {
        ArchiveScope::ALL.into_iter().filter(|s| self.pwm_kind_for(s.scope()) == Kind::CredentialManager).collect()
    }

    fn archive_start(&mut self, purpose: Purpose) {
        if self.pwm.archive.begin(purpose) {
            self.archive_authenticate();
        }
    }

    /// The flow ended: everything it held goes, and an Import All's restart goes ahead.
    fn archive_end(&mut self) {
        self.archive_close_conflict_alerts();
        match self.pwm.archive.end() {
            After::Nothing => {}
            After::Relaunch => self.relaunch_due = true,
            After::Start(file) => {
                self.pwm.archive.relaunch = true;
                match crate::localfs::judge(&file) {
                    Some(file) => self.archive_import_file(&file, true),
                    None => self.archive_import_over(true),
                }
            }
        }
    }

    /// Whether the app may restart now (no password import thread still writes).
    pub(in crate::app) fn archive_may_restart(&self) -> bool {
        self.pwm.archive.may_restart()
    }

    /// A revocation or a screen lock: the flow in progress is dropped with the plaintext passwords
    /// and the proof it held, and any reply that is still coming finds no flow. Passwords that
    /// waited behind it are skipped (as a cancel does) and the restart goes ahead.
    pub(super) fn archive_abandon(&mut self) {
        // The restart goes through `clear()`'s hold, so it waits for an import thread still writing.
        if self.pwm.archive.queued.take().is_some() {
            self.pwm.archive.relaunch = true;
        }
        self.archive_end();
    }

    /// A conflict question of a flow that ended names an account and a user: it closes with the
    /// flow, queued or showing, and answers nothing.
    fn archive_close_conflict_alerts(&mut self) {
        let is = |t: &super::scripts_alerts::Then| matches!(t, super::scripts_alerts::Then::ArchiveConflict(_));
        self.alert_drop_queued(is);
        if self.scripts_alert.as_ref().is_some_and(|(_, a)| is(&a.then)) {
            self.scripts_alert = None;
        }
    }

    /// An alert with OK, in the app's own question window.
    fn archive_message(&mut self, heading: &str, text: &str) {
        self.ask_scripts(super::super::scripts_alerts::ask(heading, text, &[crate::api_auth::OK], None, crate::warnings::Kind::Persistent, super::super::scripts_alerts::Then::Nothing));
    }

    /// A passwords file: checked, then the scopes it could go to, then authentication.
    fn archive_import_file(&mut self, path: &crate::localfs::LocalPath, settings: bool) {
        let file = match pa::read_file(path).and_then(|f| pa::check(&f).map(|()| f)) {
            Ok(f) => f,
            Err(e) => {
                self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text());
                return self.archive_import_over(settings);
            }
        };
        // Import All takes every scope in the file: the export holds only scopes that used the
        // store on the machine that made it, and the settings imported next select it for them.
        let uses = if settings { ArchiveScope::ALL.to_vec() } else { self.archive_scopes_using_store() };
        let uses = match pa::scopes_for_import(&uses) {
            Ok(u) => u,
            Err(e) => {
                self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text());
                return self.archive_import_over(settings);
            }
        };
        let purpose = if settings { Purpose::SettingsImport } else { Purpose::Import };
        if !self.pwm.archive.begin(purpose) {
            return self.archive_import_over(settings);
        }
        let initial = settings.then(|| pa::SETTINGS_IMPORT_DETAIL.to_string());
        self.pwm.archive.import = Some(ImportJob { file, uses, proof: None, initial });
        self.archive_authenticate();
    }

    /// An import that never started (a bad file): an Import All goes on to its restart.
    fn archive_import_over(&mut self, settings: bool) {
        if settings && self.pwm.archive.flow == 0 {
            self.pwm.archive.relaunch = false;
            self.relaunch_due = true;
        }
    }

    /// Always asks, even when the password manager is open or does not require authentication.
    fn archive_authenticate(&mut self) {
        let op = ArchiveOp(self.pwm.archive.flow);
        if crate::platform::user_auth::GATE_IN_APP {
            self.begin_gate(GateThen::Archive(op), None, false);
            return;
        }
        let owner = self.hwnd().unwrap_or(0);
        let answer = crate::platform::user_auth::hello(owner).unwrap_or_else(|| crate::platform::user_auth::prompt(owner));
        self.archive_answered(op, answer);
    }

    /// The prompt's answer. A refusal ends the flow without touching the manager's own
    /// authentication, and says nothing: upstream stays silent for a failed or cancelled prompt and
    /// speaks only when the system cannot confirm who is asking.
    pub(super) fn archive_answered(&mut self, op: ArchiveOp, answer: crate::platform::user_auth::Answer) {
        use crate::platform::user_auth::Answer;
        if op.0 != self.pwm.archive.flow {
            return;
        }
        match answer {
            Answer::Granted => {
                if let Some(proof) = Authorized::after(true) {
                    self.archive_authorized(proof);
                }
            }
            Answer::Failed(reason) if crate::platform::user_auth::ready().is_err() => {
                self.archive_message(pa::AUTH_FAILED_HEADING, &auth_unavailable_text(&reason));
                self.archive_end();
            }
            Answer::Canceled | Answer::Failed(_) => self.archive_end(),
        }
    }

    fn archive_authorized(&mut self, proof: Authorized) {
        let flow = self.pwm.archive.flow;
        match self.pwm.archive.purpose.clone() {
            Some(Purpose::Export(scope)) => self.archive_read_entries(proof, vec![scope], flow),
            Some(Purpose::SettingsExport(_)) => {
                let scopes = self.archive_scopes_using_store();
                self.archive_read_entries(proof, scopes, flow);
            }
            Some(Purpose::Import | Purpose::SettingsImport) => {
                let Some(job) = self.pwm.archive.import.as_mut() else { return self.archive_end() };
                job.proof = Some(proof);
                let detail = job.initial.clone().unwrap_or_default();
                self.pwm.archive.want = Some(Want { prompt: pa::PASSPHRASE_PROMPT, detail, twice: false });
                self.redraw();
            }
            None => {}
        }
    }

    fn archive_read_entries(&mut self, proof: Authorized, scopes: Vec<ArchiveScope>, flow: u64) {
        let (tx, notify) = (self.pwm.archive.tx.clone(), self.notify.clone());
        std::thread::spawn(move || {
            let _ = tx.send((flow, ArchiveMsg::Entries(pa::export_entries(proof, &scopes, &mut SystemStore::new()))));
            notify();
        });
    }

    /// Opens the passphrase window a flow wants (it needs the event loop).
    pub(super) fn open_passphrase_window(&mut self, event_loop: &ActiveEventLoop) {
        let Some(want) = self.pwm.archive.want.take() else { return };
        let opened = match self.gpu.as_ref() {
            Some(gpu) => PassphraseWindow::open(event_loop, &gpu.shared(), want.prompt, &want.detail, want.twice),
            None => Err("there is no window to ask in.".to_string()),
        };
        match opened {
            Ok(w) => self.pwm.archive.window = Some(w),
            Err(e) => {
                let heading = if self.pwm.archive.import.is_some() { pa::IMPORT_PROBLEM_HEADING } else { pa::EXPORT_PROBLEM_HEADING };
                self.archive_message(heading, &format!("The passphrase could not be asked for: {e}"));
                self.archive_end();
            }
        }
    }

    /// Events for the passphrase window. False for other windows.
    pub(in crate::app) fn pwm_passphrase_event(&mut self, id: WindowId, event: &WindowEvent) -> bool {
        let Some(w) = self.pwm.archive.window.as_mut().filter(|w| w.id() == id) else { return false };
        let result = match event {
            WindowEvent::CloseRequested => PassphraseResult::Cancel,
            WindowEvent::RedrawRequested => w.redraw(),
            other => {
                w.event(other);
                return true;
            }
        };
        match result {
            PassphraseResult::Open => {}
            PassphraseResult::Cancel => self.archive_end(),
            PassphraseResult::Ok(first, confirm) => self.archive_passphrase(first, confirm),
        }
        true
    }

    /// OK in the passphrase window.
    fn archive_passphrase(&mut self, first: Secret, confirm: Secret) {
        let flow = self.pwm.archive.flow;
        let (tx, notify) = (self.pwm.archive.tx.clone(), self.notify.clone());
        if let Some((entries, file)) = self.pwm.archive.export.take() {
            if let Err(detail) = pa::check_new_passphrase(&first, &confirm) {
                self.pwm.archive.export = Some((entries, file));
                if let Some(w) = self.pwm.archive.window.as_mut() {
                    w.retry(detail);
                }
                return;
            }
            self.pwm.archive.window = None;
            let settings = matches!(self.pwm.archive.purpose, Some(Purpose::SettingsExport(_)));
            std::thread::spawn(move || {
                let sealed = pa::write(&entries, &first, crate::sigarchive::DEFAULT_ITERATIONS);
                let msg = match (settings, file) {
                    (false, Some(path)) => ArchiveMsg::Written(sealed.and_then(|s| pa::write_file(&path, &s))),
                    _ => ArchiveMsg::Sealed(sealed),
                };
                let _ = tx.send((flow, msg));
                notify();
            });
        } else if let Some(job) = self.pwm.archive.import.as_ref() {
            self.pwm.archive.window = None;
            let file = job.file.clone();
            std::thread::spawn(move || {
                let _ = tx.send((flow, ArchiveMsg::Decrypted(pa::read(&file, &first, None))));
                notify();
            });
        }
    }

    /// The answer to a conflict question (button number; closing it cancels).
    pub(in crate::app) fn archive_conflict_answered(&mut self, flow: u64, button: usize) {
        self.pwm.archive.answer_conflict(flow, button);
    }

    /// Handles what the threads reported; cheap when there is nothing.
    pub(super) fn pwm_archive_tick(&mut self) {
        while let Ok((flow, msg)) = self.pwm.archive.rx.try_recv() {
            // The end of an import thread, whether or not its flow still lives: a restart held for
            // it goes ahead once the last one is done.
            let held = matches!(msg, ArchiveMsg::Imported(_)) && self.pwm.archive.import_finished(flow);
            // A restart already due may have waited only for this thread: wake the loop to take it.
            if matches!(msg, ArchiveMsg::Imported(_)) && self.relaunch_due {
                self.redraw();
            }
            // A reply for a flow that ended is dropped, with what it carries.
            if self.pwm.archive.live(flow) {
                self.archive_msg(msg);
            } else if held {
                self.relaunch_due = true;
            }
        }
    }

    fn archive_msg(&mut self, msg: ArchiveMsg) {
        let flow = self.pwm.archive.flow;
        match msg {
            ArchiveMsg::Entries(Err(e)) => {
                self.archive_message(pa::EXPORT_PROBLEM_HEADING, &e.text());
                self.archive_end();
            }
            ArchiveMsg::Entries(Ok(entries)) => {
                let manager = matches!(self.pwm.archive.purpose, Some(Purpose::Export(_)));
                if manager && entries.is_empty() {
                    self.archive_message(pa::EXPORT_HEADING, pa::NOTHING_TO_EXPORT);
                    return self.archive_end();
                }
                let mut file = None;
                if manager {
                    let dialog = rfd::FileDialog::new().set_title(pa::EXPORT_HEADING).set_file_name(pa::DEFAULT_FILE_NAME).add_filter("Passwords", &[pa::FILE_EXTENSION]);
                    match crate::localfs::save_file(dialog) {
                        Some(path) => file = Some(path),
                        None => return self.archive_end(),
                    }
                }
                // A new flow could not have started while this one lived.
                if flow == self.pwm.archive.flow {
                    self.pwm.archive.export = Some((entries, file));
                    self.pwm.archive.want = Some(Want { prompt: pa::NEW_PASSPHRASE_PROMPT, detail: pa::NEW_PASSPHRASE_DETAIL.to_string(), twice: true });
                    self.redraw();
                }
            }
            ArchiveMsg::Written(Err(e)) => {
                self.archive_message(pa::EXPORT_PROBLEM_HEADING, &e.text());
                self.archive_end();
            }
            ArchiveMsg::Written(Ok(())) => self.archive_end(),
            ArchiveMsg::Sealed(Err(e)) => {
                self.archive_message(pa::EXPORT_PROBLEM_HEADING, &e.text());
                self.archive_end();
            }
            ArchiveMsg::Sealed(Ok(sealed)) => {
                let Some(Purpose::SettingsExport(out)) = self.pwm.archive.purpose.clone() else { return };
                self.archive_end();
                self.export_finish(&out, Some(&sealed), crate::settings_export::PROBLEM_EXPORTING);
            }
            ArchiveMsg::Decrypted(Err(ArchiveError::WrongPassphraseOrDamaged)) => {
                let initial = self.pwm.archive.import.as_ref().and_then(|j| j.initial.clone());
                let detail = pa::wrong_passphrase_detail(initial.as_deref());
                self.pwm.archive.want = Some(Want { prompt: pa::PASSPHRASE_PROMPT, detail, twice: false });
                self.redraw();
            }
            ArchiveMsg::Decrypted(Err(e)) => {
                self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text());
                self.archive_end();
            }
            ArchiveMsg::Decrypted(Ok(entries)) => {
                let Some(ImportJob { uses, proof: Some(proof), .. }) = self.pwm.archive.import.take() else { return self.archive_end() };
                let (tx, notify) = (self.pwm.archive.tx.clone(), self.notify.clone());
                let stop = self.pwm.archive.stop.clone();
                self.pwm.archive.importing.push(flow);
                std::thread::spawn(move || {
                    let mut ask = |entry: &ArchiveEntry| {
                        let (answer, wait) = mpsc::channel();
                        if tx.send((flow, ArchiveMsg::Ask { account: entry.account_name.clone(), user: entry.user_name.clone(), answer })).is_err() {
                            return ConflictDecision::Cancel;
                        }
                        notify();
                        // A flow that ended drops the sender: that cancels.
                        wait.recv().unwrap_or(ConflictDecision::Cancel)
                    };
                    // A panic still reports the end, or a held restart would never go ahead.
                    let work = std::panic::AssertUnwindSafe(|| pa::import_entries_until(proof, &entries, &uses, &mut SystemStore::new(), &mut ask, &|| stop.load(Ordering::SeqCst)));
                    let done = std::panic::catch_unwind(work).unwrap_or_else(|_| Err(ArchiveError::Store("the import stopped unexpectedly".to_string())));
                    let _ = tx.send((flow, ArchiveMsg::Imported(done)));
                    notify();
                });
            }
            ArchiveMsg::Ask { account, user, answer } => {
                self.pwm.archive.conflict = Some(answer);
                let text = pa::conflict_text(&account, &user);
                self.ask_scripts(super::super::scripts_alerts::ask(pa::CONFLICT_HEADING, &text, &pa::CONFLICT_BUTTONS, None, crate::warnings::Kind::Persistent, super::super::scripts_alerts::Then::ArchiveConflict(flow)));
            }
            ArchiveMsg::Imported(Err(e)) => {
                self.archive_message(pa::IMPORT_PROBLEM_HEADING, &e.text());
                self.archive_end();
            }
            ArchiveMsg::Imported(Ok(summary)) => {
                // Even a failed or cancelled import may have changed some entries.
                self.pwm_passwords_changed(true);
                let (heading, text) = summary.report();
                self.archive_message(heading, &text);
                self.archive_end();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret_entry() -> ArchiveEntry {
        ArchiveEntry { scope: ArchiveScope::Terminal, account_name: "a".into(), user_name: "u".into(), password: Secret::new("pw".into()) }
    }

    #[test]
    fn a_flow_runs_one_at_a_time_and_clear_drops_every_secret() {
        let mut jobs = ArchiveJobs::default();
        assert!(jobs.begin(Purpose::Import));
        assert!(!jobs.begin(Purpose::Export(ArchiveScope::Terminal)), "a second flow waits for the first");
        jobs.export = Some((vec![secret_entry()], None));
        jobs.import = Some(ImportJob { file: vec![1], uses: vec![], proof: Authorized::after(true), initial: None });
        let (tx, _rx) = mpsc::channel();
        jobs.conflict = Some(tx);
        jobs.relaunch = true;
        assert!(jobs.holds_secrets());
        assert!(jobs.clear(), "an Import All's restart waits for this and is handed back");
        assert!(!jobs.holds_secrets() && jobs.flow == 0 && jobs.purpose.is_none());
        assert!(jobs.begin(Purpose::Import), "the next flow gets a new number");
        assert_eq!(jobs.flow, 2);
    }

    /// N1: an abandoned flow tells its import thread to stop adding, and an Import All's restart
    /// waits for that thread instead of firing mid-write.
    #[test]
    fn the_restart_waits_for_the_import_thread_and_a_lock_stops_it() {
        let mut jobs = ArchiveJobs::default();
        assert!(jobs.begin(Purpose::SettingsImport));
        let stop = jobs.stop.clone();
        jobs.relaunch = true;
        jobs.importing.push(jobs.flow);
        let flow = jobs.flow;
        assert!(!jobs.clear(), "the restart is held while the thread still writes");
        assert!(stop.load(Ordering::SeqCst), "the thread is told to stop adding");
        assert!(jobs.import_finished(flow), "the last thread's end lets the held restart go");
        assert!(!jobs.import_finished(flow), "once");
        assert!(jobs.begin(Purpose::Import));
        assert!(!jobs.stop.load(Ordering::SeqCst), "the next flow is not stopped");
        // The thread reports through the tick, whether or not its flow lives.
        let src = include_str!("pwm_archive_app.rs");
        let prod = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(prod.contains("self.pwm.archive.import_finished(flow)") && prod.contains("self.pwm.archive.importing.push(flow)"));
        assert!(prod.contains("pa::import_entries_until("), "the thread checks the stop flag");
    }

    /// N2: a conflict question of a flow that ended answers nothing, and closes with the flow.
    #[test]
    fn a_stale_conflict_question_cannot_answer_a_new_import() {
        let mut jobs = ArchiveJobs::default();
        jobs.begin(Purpose::Import);
        let first = jobs.flow;
        let (tx, rx) = mpsc::channel();
        jobs.conflict = Some(tx);
        jobs.clear();
        assert!(!jobs.answer_conflict(first, 0), "the flow is gone");
        jobs.begin(Purpose::Import);
        let (tx, rx2) = mpsc::channel();
        jobs.conflict = Some(tx);
        assert!(!jobs.answer_conflict(first, 0), "an old question's answer is for an old flow");
        assert!(jobs.conflict.is_some() && rx2.try_recv().is_err(), "the new flow's question is still waiting");
        assert!(jobs.answer_conflict(jobs.flow, 1));
        assert_eq!(rx2.try_recv().unwrap(), ConflictDecision::from_button(1));
        assert!(rx.try_recv().is_err());
        let src = include_str!("pwm_archive_app.rs");
        let prod = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(prod.contains("Then::ArchiveConflict(flow)"), "the question carries its flow");
        let end = &prod[prod.find("fn archive_end").unwrap()..prod.find("pub(super) fn archive_abandon").unwrap()];
        assert!(end.contains("self.archive_close_conflict_alerts()"), "a flow's end closes its questions");
    }

    /// A restart is queued (an Import All's), a plain import thread is still writing, and the screen
    /// locks: nothing restarts until that thread has reported.
    #[test]
    fn no_restart_while_an_import_thread_writes_after_a_lock() {
        let mut jobs = ArchiveJobs::default();
        assert!(jobs.begin(Purpose::Import));
        let flow = jobs.flow;
        jobs.importing.push(flow);
        jobs.queued = Some(std::path::PathBuf::from("staged/passwords"));
        // abandon: the queued passwords are skipped and the restart is wanted.
        assert!(jobs.queued.take().is_some());
        jobs.relaunch = true;
        assert_eq!(jobs.end(), After::Nothing, "held while the thread writes");
        assert!(!jobs.may_restart(), "the app's restart is blocked too");
        assert!(jobs.import_finished(flow), "the thread's end releases it");
        assert!(jobs.may_restart());
    }

    /// N3: an Import All that finds another passwords flow running keeps its passwords for after
    /// that flow, rather than skipping them without a word.
    #[test]
    fn an_import_all_queues_its_passwords_behind_a_live_flow() {
        let mut jobs = ArchiveJobs::default();
        assert!(jobs.begin(Purpose::Export(ArchiveScope::Terminal)));
        jobs.queued = Some(std::path::PathBuf::from("staged/passwords"));
        assert_eq!(jobs.end(), After::Start(std::path::PathBuf::from("staged/passwords")));
        assert!(jobs.queued.is_none());
        assert_eq!(jobs.end(), After::Nothing);
        jobs.begin(Purpose::SettingsImport);
        jobs.relaunch = true;
        assert_eq!(jobs.end(), After::Relaunch);
        let src = include_str!("pwm_archive_app.rs");
        let prod = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        let import = &prod[prod.find("pub(in crate::app) fn archive_settings_import").unwrap()..prod.find("pub(in crate::app) fn archive_scopes_using_store").unwrap()];
        assert!(import.contains("self.pwm.archive.queued = Some(") && import.contains("pa::QUEUED_HEADING"), "queued and announced, not dropped");
        let abandon = &prod[prod.find("pub(super) fn archive_abandon").unwrap()..prod.find("fn archive_close_conflict_alerts").unwrap()];
        assert!(abandon.contains("queued.take()") && abandon.contains("self.pwm.archive.relaunch = true") && !abandon.contains("relaunch_due"), "a lock skips them and the restart goes through the hold");
        let tick = include_str!("mod.rs");
        assert!(tick.contains("self.relaunch_due && self.archive_may_restart()"), "the one place the app restarts waits for the import threads");
    }

    /// A reply for a flow that was abandoned (a screen lock, a revoked authentication) is dropped,
    /// never imported or written: it carries the passwords in the clear.
    #[test]
    fn a_revocation_abandons_the_flow_and_its_late_replies_do_nothing() {
        let src = include_str!("pwm_archive_app.rs");
        let prod = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        let tick = &prod[prod.find("pub(super) fn pwm_archive_tick").unwrap()..prod.find("fn archive_msg").unwrap()];
        assert!(tick.contains("self.pwm.archive.live(flow)"), "a reply of an ended flow is dropped");
        let app = include_str!("pwm_app.rs");
        let lock = &app[app.find("pub(super) fn pwm_screen_locked").unwrap()..];
        assert!(lock[..lock.find("fn pwm_reply").unwrap()].contains("self.archive_abandon()"), "a screen lock abandons the flow");
        let revoked = &app[app.find("fn pwm_close_revoked").unwrap()..];
        assert!(revoked[..revoked.find("fn probe_duration").unwrap()].contains("self.archive_abandon()"), "a revocation abandons the flow");
        // The decrypted entries of an abandoned flow find no job to import with.
        let msg = &prod[prod.find("ArchiveMsg::Decrypted(Ok(entries))").unwrap()..];
        assert!(msg[..msg.find("ArchiveMsg::Ask").unwrap()].contains("proof: Some(proof)"));
        // The model: after clear, a reply tagged with the old flow number is not the live one.
        let mut jobs = ArchiveJobs::default();
        jobs.begin(Purpose::Import);
        let old = jobs.flow;
        assert!(jobs.live(old));
        jobs.import = Some(ImportJob { file: vec![1], uses: vec![], proof: Authorized::after(true), initial: None });
        jobs.clear();
        assert!(!jobs.live(old), "the decrypted entries of the abandoned flow are dropped, not imported");
        assert!(jobs.import.is_none(), "and the proof of the authentication went with it");
        jobs.begin(Purpose::Import);
        assert!(!jobs.live(old) && jobs.live(jobs.flow));
    }

    #[test]
    fn a_refused_prompt_is_silent_and_an_unavailable_one_says_so() {
        assert_eq!(auth_unavailable_text("No login service."), "Termurion can\u{2019}t export or import passwords because the computer couldn\u{2019}t confirm your identity. No login service.");
        let src = include_str!("pwm_archive_app.rs");
        let prod = &src[..src.find("#[cfg(test)]\nmod tests").unwrap()];
        let answered = &prod[prod.find("pub(super) fn archive_answered").unwrap()..prod.find("fn archive_authorized").unwrap()];
        assert!(answered.contains("Answer::Canceled | Answer::Failed(_) => self.archive_end()"));
        assert!(!answered.contains("Authentication failed because"), "no alert for a failed or cancelled prompt");
    }
}
