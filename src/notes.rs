//! The Notes tool's store, pure rules: its two modes and when a change to the global note is
//! written (iTerm2's `Toolbelt/ToolNotes.m`, `TN`), and the global note's file with iTerm2's
//! rules for never losing it (`GlobalNote`, plain `std::fs`). The editor is `text_edit`; the app
//! owns the path under `%APPDATA%\Termurion`, the session note on the Pane and the drawing.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// Which note the tool edits (`TN:91-99`): the one global note, or the current session's note
/// (the one Edit Session Note shows). Global first; the choice is not saved.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Global,
    Session,
}

/// The mode control's segments, in order (`TN:94`).
pub const MODES: [(Mode, &str); 2] = [(Mode::Global, "Global"), (Mode::Session, "Session")];

/// The global note's file, plain UTF-8 text beside Termurion's other files (iTerm2 keeps
/// `notes.rtfd`; ruling: Termurion's editor is plain text only).
pub const FILE_NAME: &str = "notes.txt";

/// A global note this long or longer is written on a trailing debounce instead of on every
/// change (`TN:554`, `100 * 1024` characters).
pub const LARGE: usize = 100 * 1024;

/// The trailing debounce for a large global note (`TN:598`, 2.0 s after the last change).
pub const DEBOUNCE: Duration = Duration::from_secs(2);

/// When the global note is written: at once for a note under `LARGE`, else `DEBOUNCE` after
/// the last change (`TN:554-598`). `dirty` marks an armed write not yet made, which closing the
/// tool or switching its mode flushes.
#[derive(Clone, Debug, Default)]
pub struct Saver {
    due: Option<Instant>,
    dirty: bool,
}

impl Saver {
    /// The global note changed and is now `chars` long (`length`). True: write it now (this
    /// also disarms a pending write, the note shrank). False: a write is armed for
    /// `DEBOUNCE` from `now`, replacing any earlier one.
    pub fn changed(&mut self, chars: usize, now: Instant) -> bool {
        if chars < LARGE {
            self.due = None;
            self.dirty = false;
            true
        } else {
            self.due = Some(now + DEBOUNCE);
            self.dirty = true;
            false
        }
    }

    /// When the armed write is due, for the app's wake-up timer.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    /// True once, when the armed write is due at `now`: write the note.
    pub fn take_due(&mut self, now: Instant) -> bool {
        match self.due {
            Some(d) if now >= d => {
                self.due = None;
                self.dirty = false;
                true
            }
            _ => false,
        }
    }

    /// True when an armed write was still pending (the tool is closing or leaving Global
    /// mode): write the note now. Disarms it.
    pub fn flush(&mut self) -> bool {
        let dirty = self.dirty;
        self.due = None;
        self.dirty = false;
        dirty
    }
}

/// A note's length as `LARGE` counts it: `NSString` length, UTF-16 units (`TN:554` reads
/// `textStorage.length`).
pub fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The global note's text from its file's bytes: UTF-8, invalid bytes replaced, a leading
/// byte order mark dropped.
pub fn read_note(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

/// The debounced large-note write retries while the file stays unreadable, at most this many
/// times (`TN` `kMaxLargeNoteWriteRetries`).
pub const NOTE_RETRIES: u32 = 60;

/// What a write of the global note did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wrote {
    Written,
    /// Nothing new to write, or an empty note with no file (a deleted note stays deleted).
    Nothing,
    /// The file is there but could not be read: its content is unknown, so it is left alone
    /// and the write retried later.
    Deferred,
    /// The file could be read again and holds the note now (the typing over the unread,
    /// emptied view was backed up and dropped).
    Adopted,
}

/// The file's size and modification time: a cheap fingerprint of the notes file, to tell
/// whether someone else wrote it since this note read or wrote it (`notesFileStatToken`).
fn stat_token(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    std::fs::metadata(path).ok().map(|m| (m.len(), m.modified().ok()))
}

/// The global note (one for every window) and its file, kept with iTerm2's rules for never
/// losing a note (`TN:161-280,500-548`): a file that exists but cannot be read is never
/// overwritten by the empty view that failed read left, unless the file is gone by the time
/// the user typed; typing over such a view is dropped (backed up) if the file becomes readable;
/// a file changed by someone else is backed up before it is overwritten; an empty note never
/// recreates a missing file; every write goes through a temporary file and a rename.
#[derive(Default)]
pub struct GlobalNote {
    path: PathBuf,
    loaded: bool,
    pub text: String,
    /// A read failed: the file may hold a note the view does not (`needsReloadBeforeSave_`).
    needs_reload: bool,
    /// The view is empty because that read failed (`viewEmptiedByFailedLoad_`).
    emptied: bool,
    /// The user typed since the failed read (`editedSinceFailedReload_`).
    edited_since_failed: bool,
    /// The note holds a change not yet on disk (`globalNoteDirty_`).
    dirty: bool,
    token: Option<(u64, Option<SystemTime>)>,
    saver: Saver,
    retries: u32,
    retry_at: Option<Instant>,
}

impl GlobalNote {
    pub fn new(path: PathBuf) -> GlobalNote {
        GlobalNote { path, ..GlobalNote::default() }
    }

    /// Reads the file the first time the note is wanted. Some error when it exists but
    /// could not be read (the note then shows empty and the file is protected).
    pub fn ensure_loaded(&mut self) -> Option<String> {
        if self.loaded {
            return None;
        }
        self.loaded = true;
        self.edited_since_failed = false;
        self.dirty = false;
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                self.text = read_note(&bytes);
                self.needs_reload = false;
                self.emptied = false;
                self.token = stat_token(&self.path);
                None
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.text.clear();
                self.needs_reload = false;
                self.emptied = false;
                self.token = None;
                None
            }
            Err(e) => {
                self.text.clear();
                self.needs_reload = true;
                self.emptied = true;
                self.token = None;
                Some(format!("Could not read the notes in {}: {e}", self.path.display()))
            }
        }
    }

    /// The file exists (an error other than not found counts as there: never overwrite what
    /// cannot be looked at).
    fn file_exists(&self) -> bool {
        match std::fs::metadata(&self.path) {
            Ok(_) => true,
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    fn clear_stale(&mut self) {
        self.needs_reload = false;
        self.emptied = false;
        self.edited_since_failed = false;
    }

    /// The user changed the note to `text` at `now`: written at once while short, else on the
    /// 2 s trailing debounce (`Saver`).
    pub fn edited(&mut self, text: String, now: Instant) -> Result<Wrote, String> {
        self.text = text;
        self.dirty = true;
        if self.needs_reload {
            self.edited_since_failed = true;
        }
        self.retries = 0;
        self.retry_at = None;
        if self.saver.changed(length(&self.text), now) { self.write_retrying(now) } else { Ok(Wrote::Nothing) }
    }

    /// When the debounced write or a retry is due.
    pub fn due(&self) -> Option<Instant> {
        [self.saver.due(), self.retry_at].into_iter().flatten().min()
    }

    /// Makes a write that is due at `now`.
    pub fn tick(&mut self, now: Instant) -> Result<Wrote, String> {
        let retry = self.retry_at.is_some_and(|t| now >= t);
        if !self.saver.take_due(now) && !retry {
            return Ok(Wrote::Nothing);
        }
        self.retry_at = None;
        self.write_retrying(now)
    }

    /// Writes a pending change now (Termurion is quitting). A file that still cannot be read is
    /// left alone, and typing over its emptied view is kept aside in `notes-discarded.txt`, as
    /// an adopting write keeps it: no later retry will save it.
    pub fn flush(&mut self) -> Result<Wrote, String> {
        self.saver.flush();
        self.retry_at = None;
        if !self.dirty {
            return Ok(Wrote::Nothing);
        }
        let r = self.write();
        if r == Ok(Wrote::Deferred) && self.edited_since_failed && !self.text.is_empty() {
            std::fs::write(self.beside("notes-discarded.txt"), self.text.as_bytes()).map_err(|e| format!("Could not keep the unsaved notes: {e}"))?;
        }
        r
    }

    /// `write`, retried after `DEBOUNCE` (at most `NOTE_RETRIES` times) while the file
    /// cannot be read.
    fn write_retrying(&mut self, now: Instant) -> Result<Wrote, String> {
        let r = self.write();
        if r == Ok(Wrote::Deferred) && self.retries < NOTE_RETRIES {
            self.retries += 1;
            self.retry_at = Some(now + DEBOUNCE);
        }
        r
    }

    /// A sibling of the notes file for a recovery copy.
    fn beside(&self, name: &str) -> PathBuf {
        self.path.with_file_name(name)
    }

    fn write(&mut self) -> Result<Wrote, String> {
        let exists = self.file_exists();
        if self.needs_reload {
            if !exists {
                if self.edited_since_failed {
                    // The note went away and the user typed a new one: nothing to clobber.
                    self.clear_stale();
                } else {
                    // Unedited and gone: the stale view must not recreate it.
                    self.text.clear();
                    self.clear_stale();
                }
            } else if self.edited_since_failed && !self.emptied {
                self.clear_stale();
            } else {
                match std::fs::read(&self.path) {
                    Ok(bytes) => {
                        if self.edited_since_failed && !self.text.is_empty() {
                            let _ = std::fs::write(self.beside("notes-discarded.txt"), self.text.as_bytes());
                        }
                        self.text = read_note(&bytes);
                        self.clear_stale();
                        self.dirty = false;
                        self.token = stat_token(&self.path);
                        return Ok(Wrote::Adopted);
                    }
                    Err(_) => return Ok(Wrote::Deferred),
                }
            }
        }
        if self.text.is_empty() && !exists {
            return Ok(Wrote::Nothing);
        }
        if !self.dirty {
            return Ok(Wrote::Nothing);
        }
        if exists && (self.token.is_none() || self.token != stat_token(&self.path)) {
            // Someone else wrote it since this note read it: keep their copy.
            let _ = std::fs::copy(&self.path, self.beside("notes-backup.txt"));
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("Could not save the notes: {e}"))?;
        }
        let tmp = self.beside("notes.txt.tmp");
        if let Err(e) = std::fs::write(&tmp, self.text.as_bytes()).and_then(|()| std::fs::rename(&tmp, &self.path)) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("Could not save the notes: {e}"));
        }
        self.token = stat_token(&self.path);
        self.dirty = false;
        Ok(Wrote::Written)
    }
}

/// A session note's state beyond its text (iTerm2's `SessionNoteModel` and the note view): shown
/// at all, and collapsed. Termurion's note is a small window: expanded is the window open, and
/// collapsed keeps the note shown but closed until Show Session Note expands it again.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub visible: bool,
    pub collapsed: bool,
}

impl State {
    /// The window is open.
    pub fn expanded(self) -> bool {
        self.visible && !self.collapsed
    }
}

/// What the app keeps about session notes, by pane. Pane ids are unique across windows.
#[derive(Debug, Default)]
pub struct Sessions {
    states: std::collections::HashMap<u64, State>,
    /// Panes restored with an expanded note whose window is not open yet.
    pub reopen: Vec<u64>,
    /// The note window has the keyboard.
    pub focused: bool,
}

impl Sessions {
    pub fn get(&self, pane: u64) -> State {
        self.states.get(&pane).copied().unwrap_or_default()
    }

    pub fn set(&mut self, pane: u64, state: State) {
        if state == State::default() {
            self.states.remove(&pane);
        } else {
            self.states.insert(pane, state);
        }
    }

    pub fn forget(&mut self, pane: u64) {
        self.states.remove(&pane);
        self.reopen.retain(|p| *p != pane);
    }
}

/// A `session_note` SetProperty value: any of the three keys, the others kept
/// (`SessionNoteAPIUpdate`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub text: Option<String>,
    pub visible: Option<bool>,
    pub collapsed: Option<bool>,
}

/// The update `value` asks for: an object with at least one key, only `text`, `visible` and
/// `collapsed`, the text a string and the others real booleans (a number is refused). None
/// answers INVALID_VALUE.
pub fn parse_update(value: &serde_json::Value) -> Option<Update> {
    use serde_json::Value;
    let object = value.as_object().filter(|o| !o.is_empty())?;
    if object.keys().any(|k| !matches!(k.as_str(), "text" | "visible" | "collapsed")) {
        return None;
    }
    let text = match object.get("text") {
        None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
    };
    let flag = |key: &str| match object.get(key) {
        None => Some(None),
        Some(Value::Bool(b)) => Some(Some(*b)),
        Some(_) => None,
    };
    Some(Update { text, visible: flag("visible")?, collapsed: flag("collapsed")? })
}

/// Why an update is refused, as SetProperty's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    InvalidValue,
    Impossible,
}

/// What an accepted update leaves: the note's text (empty means the note is removed) and state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub text: String,
    pub state: State,
}

/// `iTermAPIHelper setSessionNote` and `applySessionNoteAPIUpdate`: an empty note cannot be shown
/// or collapsed; a note in a session with no window (`has_view` false) cannot be shown; an empty
/// text removes the note; omitted keys keep what the note has.
pub fn plan(text: &str, state: State, has_view: bool, update: &Update) -> Result<Plan, Refused> {
    let resulting = update.text.as_deref().unwrap_or(text);
    if resulting.is_empty() && (update.visible == Some(true) || update.collapsed == Some(true)) {
        return Err(Refused::InvalidValue);
    }
    if update.visible == Some(true) && !has_view {
        return Err(Refused::Impossible);
    }
    if resulting.is_empty() {
        return Ok(Plan { text: String::new(), state: State::default() });
    }
    let next = State { visible: update.visible.unwrap_or(state.visible), collapsed: update.collapsed.unwrap_or(state.collapsed) };
    if next.visible && !has_view {
        return Err(Refused::InvalidValue);
    }
    Ok(Plan { text: resulting.to_string(), state: next })
}

/// A `session_note` GetProperty answer.
pub fn state_json(text: &str, state: State) -> String {
    serde_json::json!({"text": text, "visible": state.visible, "collapsed": state.collapsed}).to_string()
}

/// What a key in the note's editor does (`SessionNoteView`): Escape collapses the note and gives
/// the terminal the keyboard; Return, with or without Shift, is a newline, as in chat and prompt
/// inputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorKey {
    Collapse,
    Newline,
    Pass,
}

pub fn editor_key(escape: bool, enter: bool) -> EditorKey {
    if escape {
        EditorKey::Collapse
    } else if enter {
        EditorKey::Newline
    } else {
        EditorKey::Pass
    }
}

/// The arrangement key a session's note is saved under (iTerm2's own).
pub const ARRANGEMENT_KEY: &str = "Session Note";

/// The note as an arrangement keeps it, None for no note.
pub fn arrangement_value(text: &str, state: State) -> Option<toml::Value> {
    if text.is_empty() {
        return None;
    }
    let mut t = toml::Table::new();
    t.insert("text".into(), toml::Value::String(text.to_string()));
    t.insert("collapsed".into(), toml::Value::Boolean(state.collapsed));
    t.insert("visible".into(), toml::Value::Boolean(state.visible));
    Some(toml::Value::Table(t))
}

/// A saved note: its text and state. An arrangement from before visibility was saved always
/// brought the note back showing, so a missing key means visible.
pub fn from_arrangement(session: &toml::Value) -> Option<(String, State)> {
    let t = session.get(ARRANGEMENT_KEY)?.as_table()?;
    let text = t.get("text")?.as_str().filter(|s| !s.is_empty())?.to_string();
    let flag = |k: &str, default: bool| t.get(k).and_then(toml::Value::as_bool).unwrap_or(default);
    Some((text, State { visible: flag("visible", true), collapsed: flag("collapsed", false) }))
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;

    #[test]
    fn notes_save_like_iterm2() {
        assert_eq!(MODES.map(|(_, name)| name), ["Global", "Session"]);
        assert_eq!(MODES[0].0, Mode::default());
        assert_eq!((FILE_NAME, LARGE, DEBOUNCE), ("notes.txt", 102_400, Duration::from_secs(2)));

        // Under LARGE characters every change writes at once and arms nothing.
        let t0 = Instant::now();
        let mut s = Saver::default();
        assert!(s.changed(LARGE - 1, t0));
        assert_eq!(s.due(), None);
        assert!(!s.take_due(t0 + Duration::from_secs(10)));
        assert!(!s.flush());

        // At LARGE or more: a trailing debounce, 2 s after the last change.
        assert!(!s.changed(LARGE, t0));
        assert_eq!(s.due(), Some(t0 + DEBOUNCE));
        let t1 = t0 + Duration::from_millis(1500);
        assert!(!s.changed(LARGE + 5, t1));
        assert_eq!(s.due(), Some(t1 + DEBOUNCE));
        assert!(!s.take_due(t0 + DEBOUNCE));
        assert!(s.take_due(t1 + DEBOUNCE));
        assert_eq!(s.due(), None);
        assert!(!s.take_due(t1 + DEBOUNCE * 2));

        // Shrinking under LARGE while a write is armed writes now and disarms it.
        assert!(!s.changed(LARGE, t0));
        assert!(s.changed(10, t1));
        assert_eq!(s.due(), None);

        // Closing or switching mode flushes an armed write once.
        assert!(!s.changed(LARGE, t0));
        assert!(s.flush());
        assert_eq!(s.due(), None);
        assert!(!s.flush());

        // Length counts like NSString: UTF-16 units, not bytes.
        assert_eq!(length("a\u{e9}"), 2);
        assert_eq!(length("\u{1F600}"), 2);
    }

    /// Losing a note is the worst failure: a file that could not be read is never written
    /// over by the empty view that read left, the typing over it is backed up when the file
    /// reads again, an empty note never creates a file, a file changed elsewhere is backed up,
    /// and writes leave no temporary file.
    #[test]
    fn global_note_never_loses_the_file() {
        let _td = TempDir::new("notes");
        let dir = _td.to_path_buf();
        let path = dir.join("Termurion").join(FILE_NAME);
        let now = Instant::now();

        // No file: empty, and an empty note writes nothing.
        let mut g = GlobalNote::new(path.clone());
        assert_eq!(g.ensure_loaded(), None);
        assert_eq!(g.edited(String::new(), now), Ok(Wrote::Nothing));
        assert!(!path.exists());
        // A first note is written, through a temporary file that does not stay.
        assert_eq!(g.edited("hello".into(), now), Ok(Wrote::Written));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello");
        assert!(!path.with_file_name("notes.txt.tmp").exists());

        // Someone else rewrote it: their copy is kept aside before it is overwritten.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(&path, "theirs, longer").unwrap();
        assert_eq!(g.edited("mine".into(), now), Ok(Wrote::Written));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
        assert_eq!(std::fs::read_to_string(path.with_file_name("notes-backup.txt")).unwrap(), "theirs, longer");

        // A file that exists but cannot be read (a directory stands in for a locked file).
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut g = GlobalNote::new(path.clone());
        assert!(g.ensure_loaded().is_some(), "the failed read is reported");
        assert_eq!(g.text, "");
        // Typing over the emptied view never writes over the unread file; it retries.
        assert_eq!(g.edited("typed".into(), now), Ok(Wrote::Deferred));
        assert!(path.is_dir());
        assert!(g.due().is_some(), "a retry is armed");
        // The file reads again: it wins, and the typing is kept aside.
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "the real note").unwrap();
        assert_eq!(g.tick(now + DEBOUNCE), Ok(Wrote::Adopted));
        assert_eq!(g.text, "the real note");
        assert_eq!(std::fs::read_to_string(path.with_file_name("notes-discarded.txt")).unwrap(), "typed");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "the real note");

        // Unreadable, then gone before the user typed: the typing is a new note.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let mut g = GlobalNote::new(path.clone());
        assert!(g.ensure_loaded().is_some());
        std::fs::remove_dir(&path).unwrap();
        assert_eq!(g.edited("new".into(), now), Ok(Wrote::Written));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");

        // A large note waits for the debounce, and a flush writes it.
        let big = "x".repeat(LARGE);
        assert_eq!(g.edited(big.clone(), now), Ok(Wrote::Nothing));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(g.tick(now), Ok(Wrote::Nothing));
        assert_eq!(g.flush(), Ok(Wrote::Written));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), big);

        // Still unreadable at quit: the flush leaves the file and keeps the typing aside.
        std::fs::remove_file(&path).unwrap();
        let _ = std::fs::remove_file(path.with_file_name("notes-discarded.txt"));
        std::fs::create_dir(&path).unwrap();
        let mut g = GlobalNote::new(path.clone());
        assert!(g.ensure_loaded().is_some());
        assert_eq!(g.flush(), Ok(Wrote::Nothing), "nothing typed, nothing kept");
        assert!(!path.with_file_name("notes-discarded.txt").exists());
        assert_eq!(g.edited("typed at quit".into(), now), Ok(Wrote::Deferred));
        assert_eq!(g.flush(), Ok(Wrote::Deferred));
        assert!(path.is_dir());
        assert_eq!(std::fs::read_to_string(path.with_file_name("notes-discarded.txt")).unwrap(), "typed at quit");
    }

    fn upd(json: &str) -> Update {
        parse_update(&serde_json::from_str(json).unwrap()).unwrap()
    }

    const SHOWN: State = State { visible: true, collapsed: false };

    #[test]
    fn escape_collapses_and_returns_to_the_terminal() {
        assert_eq!(editor_key(true, false), EditorKey::Collapse);
        assert_eq!(editor_key(true, true), EditorKey::Collapse);
        // Collapsing keeps the note shown and its text; the window closes.
        let collapsed = State { collapsed: true, ..SHOWN };
        assert!(SHOWN.expanded() && !collapsed.expanded());
        let p = plan("keep", SHOWN, true, &upd(r#"{"collapsed": true}"#)).unwrap();
        assert_eq!((p.text.as_str(), p.state), ("keep", collapsed));
        // The window's Escape is a collapse, an annotation's a plain close, and focus goes to the pane.
        let ui = include_str!("note_ui.rs");
        assert!(ui.contains("NoteEvent::Collapse") && ui.contains("editor_key("));
        let app = include_str!("app/annotations_ui.rs");
        let handler = &app[app.find("NoteEvent::Collapse =>").unwrap()..];
        assert!(handler[..handler.find("NoteEvent::Changed").unwrap()].contains("self.note_return_focus("));
    }

    #[test]
    fn shift_return_inserts_a_newline() {
        assert_eq!(editor_key(false, true), EditorKey::Newline);
        assert_eq!(editor_key(false, false), EditorKey::Pass);
        // Shift-Return no longer collapses: nothing but Escape does.
        assert!(!include_str!("note_ui.rs").contains("Key::Enter"), "the editor leaves Return to the text field");
    }

    #[test]
    fn the_note_stays_above_clippings() {
        // The note is a window of its own, never a panel in the pane's right gutter where
        // Clippings and the chat sit, so nothing added there can land on top of it. It was this
        // way before the change; the test keeps it so.
        let ui = include_str!("note_ui.rs");
        assert!(ui.contains("EguiHost::open("), "its own window");
        assert!(!include_str!("clippings.rs").contains("NoteWindow") && !include_str!("note_ui.rs").contains("clip_panels"));
    }

    #[test]
    fn open_quickly_shows_the_note_and_keeps_it() {
        // The palette's "Show Session Note" row opens the note and leaves the keyboard in it:
        // Open Quickly does not first raise the terminal window over it.
        assert!(crate::open_quickly::menu_item_takes_the_keyboard("View > Show Session Note"));
        assert!(!crate::open_quickly::menu_item_takes_the_keyboard("View > Show Timestamps"));
        let app = include_str!("app/open_quickly_app.rs");
        let arm = &app[app.find("ItemKind::MenuItem(id) =>").unwrap()..];
        assert!(arm.contains("menu_item_takes_the_keyboard(id)"));
        // Showing sets the state; losing the keyboard never hides it, empty or not.
        let mut s = Sessions::default();
        s.set(7, SHOWN);
        assert!(s.get(7).expanded());
        assert!(!include_str!("app/annotations_ui.rs").contains("Focused(false)"), "no hide on blur");
    }

    #[test]
    fn hiding_a_focused_note_returns_focus() {
        // A hide or a collapse from outside (the API, the menu) gives the terminal the keyboard
        // when the note had it, and never takes it when the note did not.
        let app = include_str!("app/annotations_ui.rs");
        let f = &app[app.find("fn note_return_focus").unwrap()..];
        let f = &f[..f.find("\n    }\n").unwrap()];
        assert!(f.contains("self.session_notes.focused") && f.contains("reveal_pane("), "{f}");
        let w = &app[app.find("fn sync_session_note").unwrap()..];
        let w = &w[..w.find("\n    }\n").unwrap()];
        assert!(w.contains("note_return_focus("), "a hide closes through the one path");
        let p = plan("t", SHOWN, true, &upd(r#"{"visible": false}"#)).unwrap();
        assert_eq!(p.state, State { visible: false, collapsed: false });
    }

    #[test]
    fn a_floating_note_reappears_after_restore() {
        let v = arrangement_value("remember", SHOWN).unwrap();
        let mut session = toml::Table::new();
        session.insert(ARRANGEMENT_KEY.into(), v);
        let session = toml::Value::Table(session);
        assert_eq!(from_arrangement(&session), Some(("remember".to_string(), SHOWN)));
        // A hidden note stays hidden, a collapsed one stays collapsed.
        for state in [State::default(), State { visible: true, collapsed: true }] {
            let mut t = toml::Table::new();
            t.insert(ARRANGEMENT_KEY.into(), arrangement_value("x", state).unwrap());
            assert_eq!(from_arrangement(&toml::Value::Table(t)).unwrap().1, state);
        }
        // An older arrangement has no visibility and came back showing.
        let old: toml::Value = toml::from_str("[\"Session Note\"]\ntext = \"old\"\ncollapsed = false").unwrap();
        assert_eq!(from_arrangement(&old), Some(("old".to_string(), SHOWN)));
        // No text, no note.
        assert_eq!(arrangement_value("", SHOWN), None);
        assert_eq!(from_arrangement(&toml::from_str::<toml::Value>("[\"Session Note\"]\ntext = \"\"").unwrap()), None);
        // Saved with the session and given back by restoring it.
        let save = include_str!("app/arrange_ui.rs");
        assert!(save.contains("notes::arrangement_value(") && save.contains("self.restore_session_note("));
    }

    #[test]
    fn note_api_reads_and_writes_the_note() {
        assert_eq!(state_json("hi", SHOWN), r#"{"text":"hi","visible":true,"collapsed":false}"#);
        // Strict, atomic parse: only the three keys, real booleans, at least one key.
        for bad in ["{}", "[]", "5", "null", r#"{"text": 5}"#, r#"{"visible": 1}"#, r#"{"collapsed": "true"}"#, r#"{"text": "a", "extra": true}"#] {
            assert_eq!(parse_update(&serde_json::from_str(bad).unwrap()), None, "{bad}");
        }
        assert_eq!(upd(r#"{"text": "a"}"#), Update { text: Some("a".into()), visible: None, collapsed: None });
        // A partial patch keeps the rest.
        let p = plan("old", State { visible: true, collapsed: true }, true, &upd(r#"{"text": "new"}"#)).unwrap();
        assert_eq!((p.text.as_str(), p.state), ("new", State { visible: true, collapsed: true }));
        // A new note is not shown until asked.
        let p = plan("", State::default(), true, &upd(r#"{"text": "a"}"#)).unwrap();
        assert_eq!(p.state, State::default());
        let p = plan("", State::default(), true, &upd(r#"{"text": "a", "visible": true}"#)).unwrap();
        assert_eq!(p.state, SHOWN);
        // An empty text removes the note, and cannot also show or collapse it.
        let p = plan("old", SHOWN, true, &upd(r#"{"text": ""}"#)).unwrap();
        assert_eq!((p.text.as_str(), p.state), ("", State::default()));
        assert_eq!(plan("old", SHOWN, true, &upd(r#"{"text": "", "visible": true}"#)), Err(Refused::InvalidValue));
        assert_eq!(plan("old", SHOWN, true, &upd(r#"{"text": "", "collapsed": true}"#)), Err(Refused::InvalidValue));
        // No text to show or collapse; hiding a note whose text is gone is fine.
        assert_eq!(plan("", State::default(), true, &upd(r#"{"visible": true}"#)), Err(Refused::InvalidValue));
        assert_eq!(plan("", State::default(), true, &upd(r#"{"collapsed": true}"#)), Err(Refused::InvalidValue));
        assert!(plan("", SHOWN, true, &upd(r#"{"visible": false}"#)).is_ok());
        // A session in no window cannot show it, but can hold it hidden.
        assert_eq!(plan("a", State::default(), false, &upd(r#"{"visible": true}"#)), Err(Refused::Impossible));
        assert!(plan("a", State::default(), false, &upd(r#"{"collapsed": true}"#)).is_ok());
        // The property is documented in the vendored protocol and answered by both requests.
        let proto = include_str!("../proto/api.proto");
        assert_eq!(proto.matches("\"session_note\" -> { \"text\": string, \"visible\": boolean, \"collapsed\": boolean }").count(), 2);
        let props = include_str!("api_props.rs");
        assert!(props.contains("\"session_note\" => Some(Prop::SessionNote)"));
        assert_eq!(crate::api_proto::PROTOCOL_VERSION, "1.20");
        let api = include_str!("app/api_requests.rs");
        assert!(api.matches("Prop::SessionNote").count() >= 2, "got and set");
    }
}
