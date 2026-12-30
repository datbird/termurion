//! Session restoration's saved state: every window as an arrangement with contents, the
//! host a session ran in, when to save, and the "Session Contents Restored" banner.

use std::path::Path;
use std::time::{Duration, Instant};

use alacritty_terminal::vte::ansi::Rgb;
use toml::Value;

/// The state file's format. A file with another version is not read.
pub const VERSION: i64 = 1;

/// The state's list of closes that Undo Close can still bring back from their archives.
pub const UNDO_KEY: &str = "Undo Close Archives";

/// Per session: the host session it ran in (`{Id, Pid, Offset}`), iTerm2's `Server Dict`; the
/// host instance is the state's `Host Instance`.
pub const HOST_KEY: &str = "Host Session";
/// Beside it, `true` when the shell's last reported host was another computer (iTerm2 saves
/// its host's `Locality`). Never written for any other verdict.
pub const REMOTE_KEY: &str = "Remote Host";

/// Quiet time after the last change before a save, and the least time between saves.
pub const QUIET: Duration = Duration::from_secs(5);
pub const FLOOR: Duration = Duration::from_secs(30);
/// The longest a change waits when output never goes quiet.
pub const MAX_WAIT: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    /// The host process instance the sessions ran in, when they ran in one.
    pub host: Option<String>,
    pub windows: Vec<Value>,
    /// The closes whose shells ended but whose sessions are in archive files, oldest first: Undo
    /// Close still brings them back after a launch (iTerm2 4acdd013c keeps the 20 newest).
    pub undo_archives: Vec<Value>,
}

pub fn encode(s: &State) -> Result<Vec<u8>, String> {
    let mut d = plist::Dictionary::new();
    d.insert("Version".into(), plist::Value::Integer(VERSION.into()));
    if let Some(h) = &s.host {
        d.insert("Host Instance".into(), plist::Value::String(h.clone()));
    }
    d.insert("Windows".into(), plist::Value::Array(s.windows.iter().map(crate::arrangement::to_plist_value).collect()));
    if !s.undo_archives.is_empty() {
        d.insert(UNDO_KEY.into(), plist::Value::Array(s.undo_archives.iter().map(crate::arrangement::to_plist_value).collect()));
    }
    let mut out = Vec::new();
    plist::Value::Dictionary(d).to_writer_binary(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

pub fn decode(bytes: &[u8]) -> Result<State, String> {
    let root = plist::Value::from_reader(std::io::Cursor::new(bytes)).map_err(|e| format!("the saved state cannot be read: {e}"))?;
    let d = root.as_dictionary().ok_or("the saved state is not a state file")?;
    let version = d.get("Version").and_then(|v| v.as_signed_integer()).ok_or("the saved state has no version")?;
    if version != VERSION {
        return Err(format!("the saved state has version {version}; this Termurion reads version {VERSION}"));
    }
    let windows = d.get("Windows").and_then(|w| w.as_array()).ok_or("the saved state has no list of windows")?;
    Ok(State {
        host: d.get("Host Instance").and_then(|h| h.as_string()).map(str::to_string),
        windows: windows.iter().filter_map(crate::import::from_plist).collect(),
        undo_archives: d.get(UNDO_KEY).and_then(|a| a.as_array()).map(|a| a.iter().filter_map(crate::import::from_plist).collect()).unwrap_or_default(),
    })
}

/// Writes `bytes` to a temporary file beside `path`, then moves it over `path`, so a crash
/// mid-write never leaves half a state file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        // On Windows a rename replaces the target (MoveFileExW with REPLACE_EXISTING).
        std::fs::rename(&tmp, path)
    })();
    result.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("could not write {}: {e}", path.display())
    })
}

/// When to save: `QUIET` after the last change (or `MAX_WAIT` after the first one, when
/// output never stops), and never twice within `FLOOR`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Debounce {
    dirty_at: Option<Instant>,
    /// The first change since the last save.
    first_dirty: Option<Instant>,
    last_write: Option<Instant>,
}

impl Debounce {
    pub fn mark(&mut self, now: Instant) {
        self.dirty_at = Some(now);
        self.first_dirty.get_or_insert(now);
    }

    pub fn dirty(&self) -> bool {
        self.dirty_at.is_some()
    }

    pub fn due(&self, now: Instant) -> bool {
        let (Some(at), Some(first)) = (self.dirty_at, self.first_dirty) else { return false };
        let waited = now.saturating_duration_since(at) >= QUIET || now.saturating_duration_since(first) >= MAX_WAIT;
        waited && self.last_write.is_none_or(|w| now.saturating_duration_since(w) >= FLOOR)
    }

    pub fn written(&mut self, now: Instant) {
        self.dirty_at = None;
        self.first_dirty = None;
        self.last_write = Some(now);
    }
}

/// Whether the loop ending should save the windows now: only when nothing saved them already.
pub fn exit_saves(quitting: bool, frozen: bool) -> bool {
    !quitting && !frozen
}

/// Saved contents as they may come back: text, CR, LF, TAB, and SGR sequences
/// (`ESC [ digits ; : m`). Every other control character and sequence goes.
pub fn sgr_safe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\x1b' {
            if !c.is_control() || matches!(c, '\r' | '\n' | '\t') {
                out.push(c);
            }
            continue;
        }
        match it.next() {
            Some('[') => {
                let mut seq = String::from("\x1b[");
                let mut sgr = true;
                let mut done = false;
                for d in it.by_ref() {
                    if ('\x40'..='\x7e').contains(&d) {
                        sgr &= d == 'm';
                        seq.push(d);
                        done = true;
                        break;
                    }
                    sgr &= d.is_ascii_digit() || d == ';' || d == ':';
                    seq.push(d);
                }
                if done && sgr {
                    out.push_str(&seq);
                }
            }
            // OSC ends at BEL or ST; DCS, SOS, PM, and APC end at ST.
            Some(k @ (']' | 'P' | 'X' | '^' | '_')) => {
                while let Some(d) = it.next() {
                    if d == '\x07' && k == ']' {
                        break;
                    }
                    if d == '\x1b' && it.peek() == Some(&'\\') {
                        it.next();
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The last `n` lines of `text`.
pub fn cap_lines(text: &str, n: usize) -> &str {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let mut end = body.len();
    for _ in 0..n {
        match body[..end].rfind('\n') {
            Some(i) => end = i,
            None => return text,
        }
    }
    &text[end + 1..]
}

/// The count of restorations begun and not finished (`iTermRestorableStateDriver.m:16`), and the
/// question after a failed one (`:91-96`; Persistent, so always asked, with OK and Cancel).
pub const COUNT_KEY: &str = "NoSyncRestoreWindowsCount";
pub const TROUBLE_ID: &str = "RestoreWindows";
pub const TROUBLE_HEADING: &str = "Restore Windows?";
pub const TROUBLE_TEXT: &str = "Some windows had trouble restoring last time Termurion launched. Try again?";

pub fn banner_text(date: &str) -> String {
    format!("Session Contents Restored on {date}")
}

/// BDSM and SCP terminal state keys (`kTerminalStateBidiSupportModeKey` / `kTerminalStateBidiDirectionHintKey`).
pub const BIDI_SUPPORT_MODE_KEY: &str = "Bidi Support Mode";
pub const BIDI_DIRECTION_HINT_KEY: &str = "Bidi Direction Hint";

/// Saves both BDSM (`!bidi_explicit`, matching iTerm2's `bidiSupportMode`) and SCP (`LineDir`).
pub fn save_bidi_state(session: &mut toml::Table, bidi_explicit: bool, dir: crate::bidi::LineDir) {
    session.insert(BIDI_SUPPORT_MODE_KEY.into(), Value::Boolean(!bidi_explicit));
    session.insert(BIDI_DIRECTION_HINT_KEY.into(), Value::Integer(dir as i64));
}

/// Loads `(bidi_explicit, dir)` from a saved session table; older states lack the keys and
/// default to implicit mode (`bidi_explicit = false`) and `LineDir::Default`.
pub fn load_bidi_state(session: &Value) -> (bool, crate::bidi::LineDir) {
    let support = session.get(BIDI_SUPPORT_MODE_KEY).and_then(Value::as_bool).unwrap_or(true);
    let dir_raw = session.get(BIDI_DIRECTION_HINT_KEY).and_then(Value::as_integer).unwrap_or(0);
    let dir = u8::try_from(dir_raw).map(crate::bidi::LineDir::from_raw).unwrap_or(crate::bidi::LineDir::Default);
    (!support, dir)
}

/// Saved OSC 9;4 progress bar state (`kScreenStateProgressKey`).
pub const PROGRESS_KEY: &str = "Progress";

/// Saves a visible progress bar (`VT100ScreenProgress` integer encoding); removes the key when
/// stopped so untouched sessions stay compact.
pub fn save_progress(session: &mut toml::Table, p: crate::progress::Progress) {
    use crate::progress::Progress;
    let raw = match p {
        Progress::Stopped => {
            session.remove(PROGRESS_KEY);
            return;
        }
        Progress::Error => -1,
        Progress::Indeterminate => -2,
        Progress::PausedIndeterminate => -3,
        Progress::Success(n) => 1000 + i64::from(n.min(100)),
        Progress::ErrorAt(n) => 2000 + i64::from(n.min(100)),
        Progress::Warning(n) => 3000 + i64::from(n.min(100)),
    };
    session.insert(PROGRESS_KEY.into(), Value::Integer(raw));
}

/// Loads saved OSC 9;4 progress bar state; absent or unrecognized values read `Stopped`.
pub fn load_progress(session: &Value) -> crate::progress::Progress {
    use crate::progress::Progress;
    let Some(raw) = session.get(PROGRESS_KEY).and_then(Value::as_integer) else {
        return Progress::Stopped;
    };
    match raw {
        -1 => Progress::Error,
        -2 => Progress::Indeterminate,
        -3 => Progress::PausedIndeterminate,
        1000..=1100 => Progress::Success((raw - 1000) as u8),
        2000..=2100 => Progress::ErrorAt((raw - 2000) as u8),
        3000..=3100 => Progress::Warning((raw - 3000) as u8),
        _ => Progress::Stopped,
    }
}

/// A program's Kitty drag-and-drop registration (iTerm2 8cdafc0e9): a program still running
/// when Termurion restarts registered once at startup and will not again.
pub const KITTY_DND_KEY: &str = "Kitty DnD Registration";

/// Saves the registration; removes the key when the program registered for nothing.
pub fn save_dnd(session: &mut toml::Table, r: Option<crate::kitty_dnd::Registration>) {
    let Some(r) = r else {
        session.remove(KITTY_DND_KEY);
        return;
    };
    let mut t = toml::Table::new();
    t.insert("accepting drops".into(), Value::Boolean(r.accepting));
    t.insert("offering drags".into(), Value::Boolean(r.offering));
    if let Some(peer) = r.peer {
        t.insert("peer machine ID".into(), Value::String(peer));
    }
    if let Some(id) = r.id {
        t.insert("multiplexer ID".into(), Value::Integer(i64::from(id)));
    }
    session.insert(KITTY_DND_KEY.into(), Value::Table(t));
}

/// The saved registration; anything absent or malformed is none.
pub fn load_dnd(session: &Value) -> Option<crate::kitty_dnd::Registration> {
    let t = session.get(KITTY_DND_KEY)?.as_table()?;
    let flag = |key: &str| t.get(key).and_then(Value::as_bool) == Some(true);
    let (accepting, offering) = (flag("accepting drops"), flag("offering drags"));
    if !accepting && !offering {
        return None;
    }
    let id = t.get("multiplexer ID").and_then(Value::as_integer).and_then(|i| u32::try_from(i).ok());
    // A machine id is short and printable; anything else is dropped.
    let peer = t.get("peer machine ID").and_then(Value::as_str).filter(|p| p.len() <= 256 && p.chars().all(|c| c.is_ascii_graphic())).map(str::to_string);
    Some(crate::kitty_dnd::Registration { id, accepting, offering, peer })
}

/// Saved session tab status (`SESSION_ARRANGEMENT_TAB_STATUS`, `iTermSessionTabStatus.arrangementDictionary`).
pub const TAB_STATUS_KEY: &str = "Tab Status";
/// Saved session snooze (`SESSION_ARRANGEMENT_SNOOZE`, next to `"Tab Status"`).
pub const SNOOZE_KEY: &str = "Snooze";

/// Saves a session's snooze in iTerm2's arrangement dictionary form (`{}` or `{"Deadline": f64}`);
/// removes `"Snooze"` when not snoozed.
pub fn save_snooze(session: &mut toml::Table, snooze: Option<Value>) {
    match snooze {
        Some(v) => {
            session.insert(SNOOZE_KEY.into(), v);
        }
        None => {
            session.remove(SNOOZE_KEY);
        }
    }
}

/// Loads a saved `"Snooze"` dictionary value from a session arrangement, if present.
pub fn load_snooze(session: &Value) -> Option<&Value> {
    session.get(SNOOZE_KEY)
}

/// Saves an active tab status in iTerm2's arrangement dictionary form; omits inactive statuses
/// and RAM-only bookkeeping (`background_tasks`, `expires_on`).
pub fn save_tab_status(session: &mut toml::Table, st: &crate::tabstatus::Status) {
    if !st.is_active() {
        session.remove(TAB_STATUS_KEY);
        return;
    }
    let mut t = toml::Table::new();
    if let Some(c) = st.indicator.as_deref().and_then(crate::tabstatus::xterm_color) {
        t.insert("Indicator Color".into(), crate::arrangement::color_dict(c));
    }
    if let Some(text) = &st.status {
        t.insert("Status Text".into(), Value::String(text.clone()));
    }
    if let Some(c) = st.status_color.as_deref().and_then(crate::tabstatus::xterm_color) {
        t.insert("Status Text Color".into(), crate::arrangement::color_dict(c));
    }
    if let Some(detail) = &st.detail {
        t.insert("Detail Text".into(), Value::String(detail.clone()));
    }
    session.insert(TAB_STATUS_KEY.into(), Value::Table(t));
}

/// Loads a saved tab status (`iTermSessionTabStatus.fromArrangementDictionary`); returns `None`
/// when absent or inactive.
pub fn load_tab_status(session: &Value) -> Option<crate::tabstatus::Status> {
    let t = session.get(TAB_STATUS_KEY)?.as_table()?;
    let hex = |k: &str| t.get(k).and_then(crate::arrangement::color_of_dict).map(|c| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b));
    let text = |k: &str| t.get(k).and_then(Value::as_str).map(crate::inert_files::shown_name).filter(|s| !s.is_empty());
    let st = crate::tabstatus::Status {
        indicator: hex("Indicator Color"),
        status: text("Status Text"),
        status_color: hex("Status Text Color"),
        detail: text("Detail Text"),
        background_tasks: 0,
        turn_open: None,
        expires_on: None,
    };
    st.is_active().then_some(st)
}

/// Saved Captured Output entries, with their checkmarks (`kCapturedOutputStateKey`).
pub const CAPTURED_KEY: &str = "Captured Output";

/// Saves the session's Capture Output hits; removes the key when there are none.
pub fn save_captured(session: &mut toml::Table, saved: &[crate::captured::Saved]) {
    if saved.is_empty() {
        session.remove(CAPTURED_KEY);
        return;
    }
    let groups = saved
        .iter()
        .map(|g| {
            let entries = g
                .entries
                .iter()
                .map(|c| {
                    let mut t = toml::Table::new();
                    t.insert("Line".into(), Value::String(c.line.clone()));
                    t.insert("Values".into(), Value::Array(c.values.iter().cloned().map(Value::String).collect()));
                    if let Some(cmd) = &c.command {
                        t.insert("Command".into(), Value::String(cmd.clone()));
                    }
                    t.insert("State".into(), Value::Boolean(c.state));
                    t.insert("Rows Above".into(), Value::Integer(c.abs_line));
                    Value::Table(t)
                })
                .collect();
            let mut t = toml::Table::new();
            t.insert("Rows Above".into(), Value::Integer(g.above));
            t.insert("Entries".into(), Value::Array(entries));
            Value::Table(t)
        })
        .collect();
    session.insert(CAPTURED_KEY.into(), Value::Array(groups));
}

/// Loads them; older states have none, and a malformed entry is skipped.
pub fn load_captured(session: &Value) -> Vec<crate::captured::Saved> {
    let Some(groups) = session.get(CAPTURED_KEY).and_then(Value::as_array) else { return Vec::new() };
    let mut left = crate::captured::MAX_SAVED;
    let mut out = Vec::new();
    for g in groups {
        let (Some(above), Some(entries)) = (g.get("Rows Above").and_then(Value::as_integer), g.get("Entries").and_then(Value::as_array)) else { continue };
        let entries: Vec<_> = entries
            .iter()
            .take(left)
            .filter_map(|e| {
                Some(crate::captured::Captured {
                    line: e.get("Line")?.as_str()?.to_string(),
                    values: e.get("Values").and_then(Value::as_array).map(|v| v.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default(),
                    command: e.get("Command").and_then(Value::as_str).map(str::to_string),
                    state: e.get("State").and_then(Value::as_bool).unwrap_or(false),
                    abs_line: e.get("Rows Above")?.as_integer()?,
                    mark: 0,
                })
            })
            .collect();
        left -= entries.len();
        if !entries.is_empty() {
            out.push(crate::captured::Saved { above, entries });
        }
    }
    out
}

// ---- the agent conversation a session runs (iTerm2 3b08436fa)

/// A saved session's agent conversation (`iTermAgentConversationRecord`), only with contents: a
/// saved arrangement or a duplicate is a new session, which must not offer to resume a conversation
/// another session is still running.
pub const AGENT_CONVERSATION_KEY: &str = "Agent Conversation";
/// The foreground job's ancestry when the session was saved (lowercased names, deepest first), so a
/// restore can tell whether the agent was running then.
pub const FOREGROUND_ANCESTORS_KEY: &str = "Foreground Job Ancestors";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResumeAgent {
    Claude,
    Codex,
}

impl ResumeAgent {
    pub fn as_str(self) -> &'static str {
        match self {
            ResumeAgent::Claude => "claude",
            ResumeAgent::Codex => "codex",
        }
    }
}

/// Which agent conversation was last reported running in a session. The values come through the
/// scripting API, which any program the person runs can reach, and they end up typed into a shell, so
/// this accepts only what the command needs: a known agent, a UUID, and an absolute directory and
/// transcript without control characters. The command itself is built here, never taken from the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentConversation {
    pub agent: ResumeAgent,
    /// Lowercase canonical UUID.
    pub conversation_id: String,
    /// The folder the agent ran in; None when unknown.
    pub directory: Option<String>,
    /// The file the agent keeps the conversation in; None when unknown. The agent writes it only once
    /// the conversation has a message; until then there is nothing to resume.
    pub transcript: Option<String>,
}

impl AgentConversation {
    pub fn new(agent: &str, conversation_id: &str, directory: Option<&str>, transcript: Option<&str>) -> Option<AgentConversation> {
        let agent = match agent {
            "claude" => ResumeAgent::Claude,
            "codex" => ResumeAgent::Codex,
            _ => return None,
        };
        let id = uuid::Uuid::parse_str(conversation_id).ok()?.hyphenated().to_string().to_lowercase();
        Some(AgentConversation { agent, conversation_id: id, directory: usable_path(directory), transcript: usable_path(transcript) })
    }

    /// The command that resumes the conversation, typed into a shell that starts in `launch_dir`. It
    /// changes folder first when the agent ran somewhere else, since an agent looks for the
    /// conversation among those of the folder it starts in.
    pub fn command(&self, launch_dir: Option<&str>, shell: crate::pathnav::Shell) -> String {
        use crate::pathnav::Shell;
        let resume = match self.agent {
            ResumeAgent::Claude => format!("claude --resume {}", self.conversation_id),
            ResumeAgent::Codex => format!("codex resume {}", self.conversation_id),
        };
        let Some(dir) = self.directory.as_deref().filter(|d| !same_directory(d, launch_dir)) else { return resume };
        // A folder the shell could read as something else is not typed: the resume then fails
        // loudly in the wrong folder, which beats running a line the path could rewrite.
        let Ok(quoted) = crate::pathnav::quote_for(dir, shell) else { return resume };
        match shell {
            Shell::PowerShell => format!("cd {quoted}; {resume}"),
            Shell::Cmd => format!("cd /d {quoted} && {resume}"),
            Shell::Posix | Shell::Unknown => format!("cd {quoted} && {resume}"),
        }
    }

    /// Whether the agent was running in the session when its state was saved, judging by the foreground
    /// job's ancestry then. Without this, a conversation that ended in a way the hook could not see (a
    /// crash, an exit mid-turn) would be offered after every later restart. The agent's own name must
    /// appear: npm installs of both agents run a native binary (claude, or codex with a platform suffix
    /// such as codex-x86_64-pc-windows-msvc) rather than running inside node, so a node process in the
    /// ancestry is some other program, such as a dev server started after the agent ended.
    pub fn was_running(&self, ancestors: &[String]) -> bool {
        let name = self.agent.as_str();
        ancestors.iter().any(|a| {
            let base = a.rsplit(['/', '\\']).next().unwrap_or(a).to_ascii_lowercase();
            let base = crate::proctree::strip_exe(&base);
            base == name || base.starts_with(&format!("{name}-")) || base.starts_with(&format!("{name}."))
        })
    }

    /// Whether resuming makes sense here: the agent's folder must still be there (a network folder is
    /// no folder: it is never probed).
    pub fn directory_exists(&self) -> bool {
        self.directory.as_deref().is_none_or(|d| crate::localfs::is_local_dir(std::path::Path::new(d)))
    }

    /// Whether there is a conversation to resume: the agent has written its transcript. True when the
    /// transcript is unknown.
    pub fn transcript_exists(&self) -> bool {
        self.transcript.as_deref().is_none_or(|t| crate::localfs::is_local_file(std::path::Path::new(t)))
    }

    pub fn to_value(&self) -> Value {
        let mut t = toml::Table::new();
        t.insert("agent".into(), Value::String(self.agent.as_str().into()));
        t.insert("conversation id".into(), Value::String(self.conversation_id.clone()));
        if let Some(d) = &self.directory {
            t.insert("directory".into(), Value::String(d.clone()));
        }
        if let Some(x) = &self.transcript {
            t.insert("transcript".into(), Value::String(x.clone()));
        }
        Value::Table(t)
    }

    pub fn from_value(v: &Value) -> Option<AgentConversation> {
        let text = |k: &str| v.get(k).and_then(Value::as_str);
        AgentConversation::new(text("agent")?, text("conversation id")?, text("directory"), text("transcript"))
    }
}

/// `path` when it is absolute and free of control characters.
fn usable_path(path: Option<&str>) -> Option<String> {
    let p = path?;
    (crate::claude_code::hook_command::is_absolute(p) && !p.chars().any(char::is_control)).then(|| p.to_string())
}

fn same_directory(a: &str, b: Option<&str>) -> bool {
    let Some(b) = b else { return false };
    let norm = |p: &str| {
        let t = p.replace('\\', "/");
        let t = t.trim_end_matches('/');
        if crate::platform::IS_WINDOWS { t.to_lowercase() } else { t.to_string() }
    };
    norm(a) == norm(b)
}

/// Writes the session's conversation and the foreground ancestry into its saved table.
pub fn save_agent_conversation(session: &mut toml::Table, conversation: Option<&AgentConversation>, ancestors: &[String]) {
    if let Some(c) = conversation {
        session.insert(AGENT_CONVERSATION_KEY.into(), c.to_value());
    }
    if !ancestors.is_empty() {
        session.insert(FOREGROUND_ANCESTORS_KEY.into(), Value::Array(ancestors.iter().take(64).map(|a| Value::String(a.clone())).collect()));
    }
}

pub fn load_agent_conversation(session: &Value) -> Option<AgentConversation> {
    session.get(AGENT_CONVERSATION_KEY).and_then(AgentConversation::from_value)
}

/// The saved ancestry; entries that are not text are dropped.
pub fn load_foreground_ancestors(session: &Value) -> Vec<String> {
    session.get(FOREGROUND_ANCESTORS_KEY).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).take(64).collect()).unwrap_or_default()
}

/// Saved Kitty graphics images and placements (`Kitty Graphics`).
pub const KITTY_GRAPHICS_KEY: &str = "Kitty Graphics";

fn encode_saved_store(store: &crate::kitty::SavedStore) -> toml::Table {
    use base64::Engine;
    let b64 = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let images: Vec<Value> = store
        .images
        .iter()
        .map(|img| {
            let mut t = toml::Table::new();
            t.insert("Id".into(), Value::Integer(i64::from(img.id)));
            if let Some(n) = img.number {
                t.insert("Number".into(), Value::Integer(i64::from(n)));
            }
            t.insert("Seq".into(), Value::Integer(img.seq as i64));
            t.insert("Idless".into(), Value::Boolean(img.idless));
            t.insert("Width".into(), Value::Integer(i64::from(img.width)));
            t.insert("Height".into(), Value::Integer(i64::from(img.height)));
            if let Some((ref z, has_alpha)) = img.indexed {
                t.insert("Indexed".into(), Value::String(b64(z)));
                t.insert("Has Alpha".into(), Value::Boolean(has_alpha));
            } else {
                t.insert("Pixels".into(), Value::String(b64(&img.pixels_zlib)));
            }
            Value::Table(t)
        })
        .collect();
    let direct: Vec<Value> = store
        .direct_placements
        .iter()
        .map(|pl| {
            let mut t = toml::Table::new();
            t.insert("Ref Id".into(), Value::Integer(i64::from(pl.ref_id)));
            t.insert("Image Id".into(), Value::Integer(i64::from(pl.image_id)));
            t.insert("Placement Id".into(), Value::Integer(i64::from(pl.placement_id)));
            t.insert("Image Seq".into(), Value::Integer(pl.image_seq as i64));
            t.insert("Z".into(), Value::Integer(i64::from(pl.z_index)));
            t.insert(
                "Pixel Offset".into(),
                Value::Array(vec![Value::Integer(i64::from(pl.pixel_offset.0)), Value::Integer(i64::from(pl.pixel_offset.1))]),
            );
            t.insert("Clamped".into(), Value::Boolean(pl.clamped_at_put));
            t.insert(
                "Source".into(),
                Value::Array(vec![
                    Value::Integer(i64::from(pl.source_rect.0)),
                    Value::Integer(i64::from(pl.source_rect.1)),
                    Value::Integer(i64::from(pl.source_rect.2)),
                    Value::Integer(i64::from(pl.source_rect.3)),
                ]),
            );
            if let Some(c) = pl.columns {
                t.insert("Cols".into(), Value::Integer(i64::from(c)));
            }
            if let Some(r) = pl.rows {
                t.insert("Rows".into(), Value::Integer(i64::from(r)));
            }
            t.insert(
                "Covered".into(),
                Value::Array(vec![Value::Integer(i64::from(pl.covered_cols)), Value::Integer(i64::from(pl.covered_rows))]),
            );
            t.insert(
                "Cursor At Put".into(),
                Value::Array(vec![Value::Integer(pl.cursor_at_put.0), Value::Integer(i64::from(pl.cursor_at_put.1))]),
            );
            match pl.origin {
                crate::kitty::PlacementOrigin::Absolute { abs_line, col } => {
                    t.insert("Origin".into(), Value::String("abs".into()));
                    t.insert("Abs Line".into(), Value::Integer(abs_line));
                    t.insert("Col".into(), Value::Integer(i64::from(col)));
                }
                crate::kitty::PlacementOrigin::Relative { parent_ref_id, dx, dy } => {
                    t.insert("Origin".into(), Value::String("rel".into()));
                    t.insert("Parent Ref Id".into(), Value::Integer(i64::from(parent_ref_id)));
                    t.insert("Dx".into(), Value::Integer(i64::from(dx)));
                    t.insert("Dy".into(), Value::Integer(i64::from(dy)));
                }
            }
            t.insert("Rows Clipped Top".into(), Value::Integer(pl.rows_clipped_at_region_top as i64));
            if let Some(vis) = &pl.visible_rows {
                t.insert(
                    "Visible Rows".into(),
                    Value::Array(vec![Value::Integer(vis.start as i64), Value::Integer(vis.end as i64)]),
                );
            }
            t.insert("Alt Screen".into(), Value::Boolean(pl.alt_screen));
            t.insert("Alt Epoch".into(), Value::Integer(pl.alt_epoch as i64));
            t.insert("In Primary History".into(), Value::Boolean(pl.in_primary_history));
            Value::Table(t)
        })
        .collect();
    let virtuals: Vec<Value> = store
        .virtual_placements
        .iter()
        .map(|vp| {
            let mut t = toml::Table::new();
            t.insert("Ref Id".into(), Value::Integer(i64::from(vp.ref_id)));
            t.insert("Image Id".into(), Value::Integer(i64::from(vp.image_id)));
            t.insert("Placement Id".into(), Value::Integer(i64::from(vp.placement_id)));
            t.insert(
                "Source".into(),
                Value::Array(vec![
                    Value::Integer(i64::from(vp.source.0)),
                    Value::Integer(i64::from(vp.source.1)),
                    Value::Integer(i64::from(vp.source.2)),
                    Value::Integer(i64::from(vp.source.3)),
                ]),
            );
            t.insert("Cols".into(), Value::Integer(vp.cols as i64));
            t.insert("Rows".into(), Value::Integer(vp.rows as i64));
            if let Some(c) = vp.columns_req {
                t.insert("Cols Req".into(), Value::Integer(i64::from(c)));
            }
            if let Some(r) = vp.rows_req {
                t.insert("Rows Req".into(), Value::Integer(i64::from(r)));
            }
            t.insert("Z".into(), Value::Integer(i64::from(vp.z_index)));
            Value::Table(t)
        })
        .collect();
    let mut t = toml::Table::new();
    t.insert("Images".into(), Value::Array(images));
    t.insert("Direct Placements".into(), Value::Array(direct));
    t.insert("Virtual Placements".into(), Value::Array(virtuals));
    t.insert("Next Id".into(), Value::Integer(i64::from(store.next_id)));
    t.insert("Next Ref Id".into(), Value::Integer(i64::from(store.next_ref_id)));
    t.insert("Next Seq".into(), Value::Integer(store.next_seq as i64));
    t
}

const MAX_RESTORE_IMAGES: usize = 4096;
const MAX_RESTORE_PLACEMENTS: usize = 16_384;

fn decode_saved_store(v: &Value) -> Option<crate::kitty::SavedStore> {
    use base64::Engine;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.decode(s).ok();
    let u32_of = |v: &Value| u32::try_from(v.as_integer()?).ok();
    let usize_of = |v: &Value| usize::try_from(v.as_integer()?).ok();
    let i32_of = |v: &Value| i32::try_from(v.as_integer()?).ok();
    let u64_of = |v: &Value| u64::try_from(v.as_integer()?).ok();

    let arr = v.get("Images").and_then(Value::as_array)?;
    let mut images = Vec::new();
    for entry in arr.iter().take(MAX_RESTORE_IMAGES) {
        let Some(img) = (|| -> Option<crate::kitty::SavedImage> {
            let id = entry.get("Id").and_then(u32_of)?;
            let number = entry.get("Number").and_then(u32_of);
            let seq = entry.get("Seq").and_then(u64_of).unwrap_or(0);
            let idless = entry.get("Idless").and_then(Value::as_bool).unwrap_or(false);
            let width = entry.get("Width").and_then(u32_of)?;
            let height = entry.get("Height").and_then(u32_of)?;
            if id == 0 || width == 0 || height == 0 || width > 10_000 || height > 10_000 {
                return None;
            }
            let (pixels_zlib, indexed) = if let Some(s) = entry.get("Indexed").and_then(Value::as_str) {
                let z = b64(s)?;
                let has_alpha = entry.get("Has Alpha").and_then(Value::as_bool).unwrap_or(false);
                (crate::kitty::Zlib::from(Vec::new()), Some((z.into(), has_alpha)))
            } else if let Some(s) = entry.get("Pixels").and_then(Value::as_str) {
                let z = b64(s)?;
                (z.into(), None)
            } else {
                return None;
            };
            Some(crate::kitty::SavedImage { id, number, seq, idless, width, height, pixels_zlib, indexed })
        })() else {
            continue;
        };
        images.push(img);
    }

    let mut direct_placements = Vec::new();
    if let Some(arr) = v.get("Direct Placements").and_then(Value::as_array) {
        for entry in arr.iter().take(MAX_RESTORE_PLACEMENTS) {
            let Some(pl) = (|| -> Option<crate::kitty::DirectPlacement> {
                let ref_id = entry.get("Ref Id").and_then(u32_of)?;
                let image_id = entry.get("Image Id").and_then(u32_of)?;
                if ref_id == 0 || image_id == 0 {
                    return None;
                }
                let placement_id = entry.get("Placement Id").and_then(u32_of).unwrap_or(0);
                let image_seq = entry.get("Image Seq").and_then(u64_of).unwrap_or(0);
                let z_index = entry.get("Z").and_then(i32_of).unwrap_or(0);
                let po = entry.get("Pixel Offset").and_then(Value::as_array);
                let pixel_offset = po
                    .and_then(|a| Some((a.first().and_then(u32_of)?, a.get(1).and_then(u32_of)?)))
                    .unwrap_or((0, 0));
                let clamped_at_put = entry.get("Clamped").and_then(Value::as_bool).unwrap_or(true);
                let src = entry.get("Source").and_then(Value::as_array)?;
                let source_rect = (
                    src.first().and_then(u32_of)?,
                    src.get(1).and_then(u32_of)?,
                    src.get(2).and_then(u32_of)?,
                    src.get(3).and_then(u32_of)?,
                );
                let columns = entry.get("Cols").and_then(u32_of);
                let rows = entry.get("Rows").and_then(u32_of);
                let cov = entry.get("Covered").and_then(Value::as_array);
                let (covered_cols, covered_rows) = cov
                    .and_then(|a| Some((a.first().and_then(u32_of)?, a.get(1).and_then(u32_of)?)))
                    .unwrap_or((1, 1));
                let cur = entry.get("Cursor At Put").and_then(Value::as_array);
                let cursor_at_put = cur
                    .and_then(|a| Some((a.first().and_then(Value::as_integer)?, a.get(1).and_then(i32_of)?)))
                    .unwrap_or((0, 0));
                let origin = match entry.get("Origin").and_then(Value::as_str)? {
                    "abs" => crate::kitty::PlacementOrigin::Absolute {
                        abs_line: entry.get("Abs Line").and_then(Value::as_integer)?,
                        col: entry.get("Col").and_then(i32_of)?,
                    },
                    "rel" => crate::kitty::PlacementOrigin::Relative {
                        parent_ref_id: entry.get("Parent Ref Id").and_then(u32_of)?,
                        dx: entry.get("Dx").and_then(i32_of).unwrap_or(0),
                        dy: entry.get("Dy").and_then(i32_of).unwrap_or(0),
                    },
                    _ => return None,
                };
                let rows_clipped_at_region_top = entry.get("Rows Clipped Top").and_then(usize_of).unwrap_or(0);
                let visible_rows = match entry.get("Visible Rows") {
                    None => None,
                    Some(v) => {
                        let a = v.as_array()?;
                        let start = a.first().and_then(usize_of)?;
                        let end = a.get(1).and_then(usize_of)?;
                        if start >= end {
                            return None;
                        }
                        Some(start..end)
                    }
                };
                let alt_screen = entry.get("Alt Screen").and_then(Value::as_bool).unwrap_or(false);
                let alt_epoch = entry.get("Alt Epoch").and_then(u64_of).unwrap_or(0);
                let in_primary_history = entry.get("In Primary History").and_then(Value::as_bool).unwrap_or(false);
                Some(crate::kitty::DirectPlacement {
                    ref_id,
                    image_id,
                    placement_id,
                    image_seq,
                    z_index,
                    pixel_offset,
                    clamped_at_put,
                    source_rect,
                    columns,
                    rows,
                    covered_cols,
                    covered_rows,
                    cursor_at_put,
                    origin,
                    rows_clipped_at_region_top,
                    visible_rows,
                    alt_screen,
                    alt_epoch,
                    in_primary_history,
                })
            })() else {
                continue;
            };
            direct_placements.push(pl);
        }
    }

    let mut virtual_placements = Vec::new();
    if let Some(arr) = v.get("Virtual Placements").and_then(Value::as_array) {
        for entry in arr.iter().take(MAX_RESTORE_PLACEMENTS) {
            let Some(vp) = (|| -> Option<crate::kitty::VirtualPlacement> {
                let ref_id = entry.get("Ref Id").and_then(u32_of)?;
                let image_id = entry.get("Image Id").and_then(u32_of)?;
                if ref_id == 0 || image_id == 0 {
                    return None;
                }
                let placement_id = entry.get("Placement Id").and_then(u32_of).unwrap_or(0);
                let src = entry.get("Source").and_then(Value::as_array)?;
                let source = (
                    src.first().and_then(u32_of)?,
                    src.get(1).and_then(u32_of)?,
                    src.get(2).and_then(u32_of)?,
                    src.get(3).and_then(u32_of)?,
                );
                let cols = entry.get("Cols").and_then(usize_of).unwrap_or(1);
                let rows = entry.get("Rows").and_then(usize_of).unwrap_or(1);
                if cols == 0 || rows == 0 {
                    return None;
                }
                let columns_req = entry.get("Cols Req").and_then(u32_of);
                let rows_req = entry.get("Rows Req").and_then(u32_of);
                let z_index = entry.get("Z").and_then(i32_of).unwrap_or(0);
                Some(crate::kitty::VirtualPlacement {
                    ref_id,
                    image_id,
                    placement_id,
                    source,
                    cols,
                    rows,
                    columns_req,
                    rows_req,
                    z_index,
                })
            })() else {
                continue;
            };
            virtual_placements.push(vp);
        }
    }

    if images.is_empty() {
        return None;
    }

    Some(crate::kitty::SavedStore {
        images,
        direct_placements,
        virtual_placements,
        next_id: v.get("Next Id").and_then(u32_of).unwrap_or(1 << 31),
        next_ref_id: v.get("Next Ref Id").and_then(u32_of).unwrap_or(0),
        next_seq: v.get("Next Seq").and_then(u64_of).unwrap_or(0),
    })
}

/// Saves both screens' kitty graphics images and placements into `session`.
pub fn save_kitty(
    session: &mut toml::Table,
    primary: &crate::kitty::Kitty,
    alternate: &crate::kitty::Kitty,
    line_offset: i64,
    keeps_unplaced_with_ids: bool,
) {
    let p = primary.encode_store(line_offset, keeps_unplaced_with_ids);
    let a = alternate.encode_store(line_offset, keeps_unplaced_with_ids);
    insert_saved_kitty(session, p, a);
}

/// Saves primary kitty graphics mapped onto the exact rows kept by `sgr_restorable` / `cap_lines`.
pub fn save_kitty_mapped(
    session: &mut toml::Table,
    primary: &crate::kitty::Kitty,
    kept_abs: &[i64],
    fallback_offset: i64,
    keeps_unplaced_with_ids: bool,
) {
    let p = primary.encode_store_mapped(kept_abs, fallback_offset, keeps_unplaced_with_ids);
    insert_saved_kitty(session, p, None);
}

fn insert_saved_kitty(
    session: &mut toml::Table,
    p: Option<crate::kitty::SavedStore>,
    a: Option<crate::kitty::SavedStore>,
) {
    if p.is_none() && a.is_none() {
        return;
    }
    let mut t = toml::Table::new();
    if let Some(p) = p {
        t.insert("Primary".into(), Value::Table(encode_saved_store(&p)));
    }
    if let Some(a) = a {
        t.insert("Alternate".into(), Value::Table(encode_saved_store(&a)));
    }
    session.insert(KITTY_GRAPHICS_KEY.into(), Value::Table(t));
}

/// Loads saved kitty graphics from `session` if present.
pub fn load_kitty(session: &Value) -> Option<crate::kitty::SavedGraphics> {
    let v = session.get(KITTY_GRAPHICS_KEY)?;
    let primary = v.get("Primary").and_then(decode_saved_store);
    let alternate = v.get("Alternate").and_then(decode_saved_store);
    if primary.is_none() && alternate.is_none() {
        return None;
    }
    Some(crate::kitty::SavedGraphics { primary, alternate })
}

/// The banner's (background, text) grays from the profile's background: iTerm2's system
/// message colors, lighter on a dark background and darker on a light one.
pub fn banner_grays(bg: Rgb) -> (u8, u8) {
    let b = (0.30 * bg.r as f64 + 0.59 * bg.g as f64 + 0.11 * bg.b as f64) / 255.0;
    let s = if b > 0.5 { -1.0 } else { 1.0 };
    let gray = |k: f64| ((b + k * s).clamp(0.0, 1.0) * 255.0).floor() as u8;
    (gray(0.15), gray(0.4))
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    /// I3/I6: a tmux gateway is saved with its session's name and id and its DCS id
    /// (`PS:7912-7920`) and comes back from the binary state file; a gateway is restored only with
    /// the name and id (`PS:2545-2547`). Older state files (no flag, or round 2's bare flag) load,
    /// and their sessions are plain ones.
    #[test]
    fn the_gateway_is_saved_with_its_session_and_old_states_load() {
        use crate::arrangement::{self, SavedGateway, Value};
        let saved = SavedGateway { name: "tdef".into(), id: 3, dcs_id: Some("5A1C-DCS".into()) };
        let mut gw = arrangement::session(80, 24, Default::default(), "g", None);
        arrangement::mark_tmux_gateway(&mut gw, &saved);
        let state = |s: Value| super::State { host: None, undo_archives: Vec::new(), windows: vec![Value::Table([("Session".to_string(), s)].into_iter().collect())] };
        let back = super::decode(&super::encode(&state(gw.clone())).unwrap()).unwrap();
        assert_eq!(arrangement::tmux_gateway(&back.windows[0]["Session"]), Some(saved.clone()), "{back:?}");
        assert_eq!(gw.get("Is Tmux Gateway").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(gw.get("Tmux Gateway Session Name").and_then(|v| v.as_str()), Some("tdef"));
        assert_eq!(gw.get("Tmux Gateway Session ID").and_then(|v| v.as_integer()), Some(3));
        assert_eq!(gw.get("Tmux DCS ID").and_then(|v| v.as_str()), Some("5A1C-DCS"));
        let mut no_dcs = arrangement::session(80, 24, Default::default(), "g", None);
        arrangement::mark_tmux_gateway(&mut no_dcs, &SavedGateway { dcs_id: None, ..saved.clone() });
        assert_eq!(arrangement::tmux_gateway(&no_dcs).map(|g| g.dcs_id), Some(None), "the DCS id is optional");
        let plain = arrangement::session(80, 24, Default::default(), "p", None);
        let old = super::decode(&super::encode(&state(plain)).unwrap()).unwrap();
        assert_eq!(old.windows.len(), 1);
        assert_eq!(arrangement::tmux_gateway(&old.windows[0]["Session"]), None, "no flag: not a gateway");
        let mut bare = arrangement::session(80, 24, Default::default(), "r2", None);
        bare.as_table_mut().unwrap().insert("Is Tmux Gateway".into(), Value::Boolean(true));
        let bare = super::decode(&super::encode(&state(bare)).unwrap()).unwrap();
        assert_eq!(arrangement::tmux_gateway(&bare.windows[0]["Session"]), None, "a flag with no session: a plain session");
    }

    #[test]
    fn captured_output_checkmarks_are_saved_with_the_window() {
        let entry = |line: &str, state: bool, rows: i64| crate::captured::Captured { line: line.into(), values: vec!["v".into()], command: state.then(|| "open v".to_string()), state, abs_line: rows, mark: 9 };
        let saved = vec![crate::captured::Saved { above: 4, entries: vec![entry("a", true, 3), entry("b", false, 2)] }];
        let mut t = toml::Table::new();
        save_captured(&mut t, &saved);
        // Through the state file itself.
        let state = State { host: None, undo_archives: Vec::new(), windows: vec![Value::Table([("Session".to_string(), Value::Table(t.clone()))].into_iter().collect())] };
        let back = decode(&encode(&state).unwrap()).unwrap();
        let loaded = load_captured(&back.windows[0]["Session"]);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].above, 4);
        // The checkmark, the line and the command come back; the mark is made anew.
        assert_eq!(loaded[0].entries.iter().map(|e| (e.line.as_str(), e.state, e.command.as_deref(), e.abs_line, e.mark)).collect::<Vec<_>>(), vec![("a", true, Some("open v"), 3, 0), ("b", false, None, 2, 0)]);
        // An older state has none; none saved removes the key.
        assert!(load_captured(&Value::Table(toml::Table::new())).is_empty());
        save_captured(&mut t, &[]);
        assert!(t.get(CAPTURED_KEY).is_none());
    }

    /// The loop ending on its own (the macOS stock Quit, a window manager closing everything) saves
    /// the windows once: never after App::quit (quitting), a last-window close or a second copy (frozen).
    #[test]
    fn the_exit_saves_once() {
        assert!(super::exit_saves(false, false), "the loop ends on its own: save");
        assert!(!super::exit_saves(true, false), "App::quit already saved");
        assert!(!super::exit_saves(false, true), "the state is frozen");
    }

    use super::*;

    fn window(name: &str) -> Value {
        let mut t = toml::Table::new();
        t.insert("Tabs".into(), Value::Array(vec![]));
        t.insert("Title Override".into(), Value::String(name.into()));
        Value::Table(t)
    }

    #[test]
    fn state_round_trip() {
        let s = State { host: Some("abc".into()), undo_archives: Vec::new(), windows: vec![window("one"), window("two")] };
        assert_eq!(decode(&encode(&s).unwrap()).unwrap(), s);
        let none = State { host: None, undo_archives: Vec::new(), windows: vec![] };
        assert_eq!(decode(&encode(&none).unwrap()).unwrap(), none, "no windows is a state too");
    }

    /// The closes Undo Close can still bring back from their archives are saved with the windows,
    /// and a state with none, or an older one, reads as before.
    #[test]
    fn undo_archives_are_saved_with_the_windows() {
        let close = crate::undo_close::ArchivedClose::of(vec![(crate::layout::Tree::Leaf(1), true)], |_| Some(if crate::platform::IS_WINDOWS { "C:\\a\\1.itermarchive".into() } else { "/a/1.itermarchive".into() })).unwrap();
        let s = State { host: None, windows: vec![], undo_archives: vec![close.to_value()] };
        let back = decode(&encode(&s).unwrap()).unwrap();
        assert_eq!(back.undo_archives.iter().filter_map(crate::undo_close::ArchivedClose::from_value).collect::<Vec<_>>(), vec![close]);
        let none = decode(&encode(&State { host: None, windows: vec![], undo_archives: vec![] }).unwrap()).unwrap();
        assert!(none.undo_archives.is_empty());
    }

    #[test]
    fn bad_state_is_refused() {
        let good = encode(&State { host: None, undo_archives: Vec::new(), windows: vec![window("w")] }).unwrap();
        assert!(decode(&good[..good.len() / 2]).is_err(), "truncated");
        assert!(decode(b"not a plist").is_err());
        let mut d = plist::Dictionary::new();
        d.insert("Version".into(), plist::Value::Integer(99.into()));
        d.insert("Windows".into(), plist::Value::Array(vec![]));
        let mut other = Vec::new();
        plist::Value::Dictionary(d).to_writer_binary(&mut other).unwrap();
        let e = decode(&other).unwrap_err();
        assert!(e.contains("version"), "{e}");
        let mut arr = Vec::new();
        plist::Value::Array(vec![]).to_writer_binary(&mut arr).unwrap();
        assert!(decode(&arr).is_err(), "an arrangement file is not a state");
    }

    #[test]
    fn debounce_waits_and_floors() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        assert!(!d.due(t0), "nothing changed");
        d.mark(t0);
        assert!(!d.due(t0 + Duration::from_secs(4)));
        assert!(d.due(t0 + Duration::from_secs(5)));
        d.written(t0 + Duration::from_secs(5));
        assert!(!d.dirty());
        d.mark(t0 + Duration::from_secs(6));
        assert!(!d.due(t0 + Duration::from_secs(20)), "quiet, but within the floor");
        assert!(d.due(t0 + Duration::from_secs(35)));
        d.mark(t0 + Duration::from_secs(34));
        assert!(!d.due(t0 + Duration::from_secs(36)), "a new change restarts the quiet time");
        // Output that never stops: a save still comes once the first change waited MAX_WAIT.
        let mut busy = Debounce::default();
        for i in 0..=70 {
            busy.mark(t0 + Duration::from_secs(i));
            let due = busy.due(t0 + Duration::from_secs(i));
            assert_eq!(due, i >= 60, "second {i}");
        }
    }

    #[test]
    fn only_sgr_survives() {
        let saved = "\x1b[0;31mred\x1b[0m \x1b]52;c;SGVsbG8=\x07\x1b]0;title\x07\x1b[?1049h\x1b[2J\x1b[38:2:1:2:3mx\x1bPq#\x1b\\ok\r\n\ttab\x05\x7f";
        assert_eq!(sgr_safe(saved), "\x1b[0;31mred\x1b[0m \x1b[38:2:1:2:3mxok\r\n\ttab");
        assert_eq!(sgr_safe("\x1b[31"), "", "an unfinished sequence goes");
        assert_eq!(sgr_safe("a\x1b"), "a");
        assert_eq!(sgr_safe("\u{9b}31m"), "31m", "C1 CSI is a control, not a sequence start");
    }

    #[test]
    fn contents_are_capped() {
        assert_eq!(cap_lines("a\nb\nc\nd", 2), "c\nd");
        assert_eq!(cap_lines("a\nb", 5), "a\nb");
        assert_eq!(cap_lines("a\nb\n", 1), "b\n", "a final newline ends the last line");
        assert_eq!(cap_lines("", 3), "");
    }

    #[test]
    fn banner_grays_follow_the_background() {
        assert_eq!(banner_text("Sep 25, 2026 at 3:04 PM"), "Session Contents Restored on Sep 25, 2026 at 3:04 PM");
        // Black: brightness 0, lighter grays.
        assert_eq!(banner_grays(Rgb { r: 0, g: 0, b: 0 }), (38, 102));
        // White: brightness 1, darker grays.
        assert_eq!(banner_grays(Rgb { r: 255, g: 255, b: 255 }), (216, 153));
    }

    #[test]
    fn atomic_write_replaces() {
        let _td = TempDir::new("state");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
        assert_eq!(left.len(), 1, "no temporary file stays: {left:?}");
    }

    #[test]
    fn bidi_state_round_trips_and_defaults_when_missing() {
        use crate::bidi::LineDir;
        let mut t = toml::Table::new();
        save_bidi_state(&mut t, true, LineDir::Rtl);
        let v = Value::Table(t);
        let state = State { host: None, undo_archives: Vec::new(), windows: vec![Value::Table([("Session".into(), v)].into_iter().collect())] };
        let back = decode(&encode(&state).unwrap()).unwrap();
        assert_eq!(load_bidi_state(&back.windows[0]["Session"]), (true, LineDir::Rtl));

        let mut t2 = toml::Table::new();
        save_bidi_state(&mut t2, false, LineDir::Ltr);
        assert_eq!(load_bidi_state(&Value::Table(t2)), (false, LineDir::Ltr));

        // Missing keys (older state files) default to implicit mode and LineDir::Default.
        let legacy = Value::Table(toml::Table::new());
        assert_eq!(load_bidi_state(&legacy), (false, LineDir::Default));
    }

    #[test]
    fn an_agent_conversation_round_trips_and_is_checked() {
        let id = "0A1B2C3D-0000-4000-8000-000000000001";
        let c = AgentConversation::new("claude", id, Some("/w/p"), Some("/t/x.jsonl")).unwrap();
        assert_eq!(c.conversation_id, id.to_lowercase());
        let mut saved = toml::Table::new();
        save_agent_conversation(&mut saved, Some(&c), &["claude".to_string(), "zsh".to_string()]);
        let v = Value::Table(saved);
        assert_eq!(load_agent_conversation(&v), Some(c.clone()));
        assert_eq!(load_foreground_ancestors(&v), ["claude", "zsh"]);
        // Nothing saved when nothing runs; older states load without the keys.
        let mut empty = toml::Table::new();
        save_agent_conversation(&mut empty, None, &[]);
        assert!(empty.is_empty());
        assert_eq!(load_agent_conversation(&Value::Table(empty.clone())), None);
        assert!(load_foreground_ancestors(&Value::Table(empty)).is_empty());
        // What came through the scripting API is checked: it is typed into a shell.
        assert!(AgentConversation::new("rm", id, None, None).is_none());
        assert!(AgentConversation::new("claude", "x; rm -rf /", None, None).is_none());
        let odd = AgentConversation::new("claude", id, Some("rel/dir"), Some("/t/\u{1b}x")).unwrap();
        assert_eq!((odd.directory, odd.transcript), (None, None), "a relative path and a control character are dropped");
    }

    #[test]
    fn the_resume_command_changes_folder_only_when_it_must() {
        use crate::pathnav::Shell;
        let id = "0a1b2c3d-0000-4000-8000-000000000001";
        let c = AgentConversation::new("claude", id, Some("/w/my proj"), None).unwrap();
        assert_eq!(c.command(Some("/w/my proj"), Shell::Posix), format!("claude --resume {id}"));
        assert_eq!(c.command(Some("/w/my proj/"), Shell::Posix), format!("claude --resume {id}"), "the same folder");
        assert_eq!(c.command(Some("/home/u"), Shell::Posix), format!("cd /w/my\\ proj && claude --resume {id}"));
        assert_eq!(c.command(None, Shell::Unknown), format!("cd \"/w/my proj\" && claude --resume {id}"));
        assert_eq!(c.command(None, Shell::PowerShell), format!("cd '/w/my proj'; claude --resume {id}"));
        assert_eq!(c.command(None, Shell::Cmd), format!("cd /d \"/w/my proj\" && claude --resume {id}"));
        let x = AgentConversation::new("codex", id, None, None).unwrap();
        assert_eq!(x.command(None, Shell::Posix), format!("codex resume {id}"));
        // A folder a shell could read as something else is not typed.
        let tricky = AgentConversation::new("claude", id, Some("/w/$(id)"), None).unwrap();
        assert_eq!(tricky.command(None, Shell::Posix), format!("claude --resume {id}"));
    }

    #[test]
    fn arrangement_round_trips_snooze_and_wakes_expired_deadlines() {
        use std::time::{Duration, Instant, UNIX_EPOCH};
        let mut store = crate::snooze::SnoozeStore::default();
        let t0 = Instant::now();
        let w0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let st = crate::tabstatus::Status { status: Some("Waiting".into()), ..Default::default() };

        // Save status + indefinite snooze.
        let mut indef_session = toml::Table::new();
        save_tab_status(&mut indef_session, &st);
        store.snooze(1, 10);
        save_snooze(&mut indef_session, store.arrangement_value(1, 10));
        assert!(indef_session.contains_key(TAB_STATUS_KEY));
        assert!(indef_session.contains_key(SNOOZE_KEY));

        // Save status + timed snooze.
        let mut timed_session = toml::Table::new();
        save_tab_status(&mut timed_session, &st);
        store.snooze_for(2, 20, Duration::from_secs(3600), t0, w0);
        save_snooze(&mut timed_session, store.arrangement_value(2, 20));

        // Save awake session: omits Snooze.
        let mut awake_session = toml::Table::new();
        save_tab_status(&mut awake_session, &st);
        save_snooze(&mut awake_session, store.arrangement_value(3, 30));
        assert!(!awake_session.contains_key(SNOOZE_KEY));

        // Encode/decode through TOML state file.
        let state = State {
            host: None,
            undo_archives: Vec::new(),
            windows: vec![
                Value::Table([("Indef".into(), Value::Table(indef_session)), ("Timed".into(), Value::Table(timed_session))].into_iter().collect()),
            ],
        };
        let back = decode(&encode(&state).unwrap()).unwrap();
        let win = &back.windows[0];

        // Restore at w0 + 30m: both restore.
        let mut restored = crate::snooze::SnoozeStore::default();
        assert!(load_tab_status(&win["Indef"]).is_some());
        let indef_val = load_snooze(&win["Indef"]).expect("indef snooze");
        assert!(restored.restore_from_arrangement(1, 101, indef_val, t0 + Duration::from_secs(1800), w0 + Duration::from_secs(1800)));
        assert!(restored.is_snoozed(1, 101));

        let timed_val = load_snooze(&win["Timed"]).expect("timed snooze");
        assert!(restored.restore_from_arrangement(2, 201, timed_val, t0 + Duration::from_secs(1800), w0 + Duration::from_secs(1800)));
        assert!(restored.is_snoozed(2, 201));

        // Restore after deadline passed while closed: timed wakes, indefinite stays snoozed.
        let mut expired = crate::snooze::SnoozeStore::default();
        assert!(!expired.restore_from_arrangement(2, 201, timed_val, t0 + Duration::from_secs(3600), w0 + Duration::from_secs(3600)));
        assert!(!expired.is_snoozed(2, 201));
        assert!(expired.restore_from_arrangement(1, 101, indef_val, t0 + Duration::from_secs(3600), w0 + Duration::from_secs(3600)));
        assert!(expired.is_snoozed(1, 101));
    }

    #[test]
    fn kitty_images_restore_with_session() {
        use base64::Engine;
        let b64 = |b: &[u8]| Engine::encode(&base64::engine::general_purpose::STANDARD, b);
        let draw_over = |sc: &crate::screen::Screen| {
            let mut f = crate::scene::Frame::default();
            let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 160.0 };
            let look = crate::cursor_look::CursorLook::shown(false);
            crate::scene::pane_with(&mut f, sc, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
            f.images_over
        };

        let mut s = crate::screen::Screen::new(20, 8);
        s.set_cell_px(10, 20);
        let px_main = [10u8, 20, 30, 255].repeat(10 * 20);
        let px_child = [40u8, 50, 60, 255].repeat(10 * 20);
        let px_idless = [70u8, 80, 90, 255].repeat(10 * 20);
        s.feed(b"row0\r\nrow1\r\n");
        s.feed(format!("\x1b_Ga=T,f=32,s=10,v=20,i=1,p=1,C=1,q=2;{}\x1b\\", b64(&px_main)).as_bytes());
        s.feed(format!("\x1b_Ga=T,f=32,s=10,v=20,i=3,p=1,P=1,Q=1,H=2,V=1,z=1,q=2;{}\x1b\\", b64(&px_child)).as_bytes());
        // Indexed f=8 image and idless image and unplaced image i=7.
        s.feed(b"\x1b[5;1H");
        s.feed(format!("\x1b_Ga=T,f=8,s=2,v=2,i=2,C=1,q=2;{}\x1b\\", b64(&[1, 2, 3, 4])).as_bytes());
        s.feed(b"\x1b[6;1H");
        s.feed(format!("\x1b_Ga=T,f=32,s=10,v=20,C=1,q=2;{}\x1b\\", b64(&px_idless)).as_bytes());
        s.feed(format!("\x1b_Ga=t,f=32,s=10,v=20,i=7,q=2;{}\x1b\\", b64(&px_main)).as_bytes());

        let before = draw_over(&s);
        assert_eq!(before.len(), 4);

        let (text, cursor) = crate::styled_copy::sgr_restorable(&s);
        let mut session = toml::Table::new();
        save_kitty(&mut session, &s.kitty, &s.alt_kitty, s.term().primary_grid().dropped() as i64, true);
        assert!(session.contains_key(KITTY_GRAPHICS_KEY));

        let state = State {
            host: None,
            undo_archives: Vec::new(),
            windows: vec![Value::Table([("Session".into(), Value::Table(session))].into_iter().collect())],
        };
        let back = decode(&encode(&state).unwrap()).unwrap();
        let loaded = load_kitty(&back.windows[0]["Session"]).expect("saved kitty graphics must decode");

        let mut restored = crate::screen::Screen::new(20, 8);
        restored.set_cell_px(10, 20);
        restored.stage_kitty(Some(loaded));
        restored.feed_restored_sized(&text, Some(cursor), None, Some((20, 8)));

        let after = draw_over(&restored);
        assert_eq!(after.len(), 4, "all 4 placements must restore");
        for (a, b) in after.iter().zip(before.iter()) {
            assert_eq!(a.rect, b.rect);
            assert_eq!(a.pixels.as_slice(), b.pixels.as_slice());
        }
        // Unplaced i=7 survives when keeps_unplaced_with_ids = true.
        assert_eq!(String::from_utf8(restored.feed(b"\x1b_Ga=p,i=7,C=1;\x1b\\")).unwrap(), "\x1b_Gi=7;OK\x1b\\");
        // Relative child follows parent if parent is moved.
        restored.feed(b"\x1b[1;1H\x1b_Ga=p,i=1,p=1,C=1,q=2;\x1b\\");
        let moved = draw_over(&restored);
        assert!(moved.iter().any(|q| q.pixels[0] == 40 && q.rect.x == 20.0 && q.rect.y == 20.0));
    }

    #[test]
    fn restore_store_enforces_budget_and_validation() {
        use std::io::Write;
        let z = |raw: &[u8]| {
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(raw).unwrap();
            enc.finish().unwrap()
        };
        let px = vec![9u8; 10 * 20 * 4]; // 800 bytes RGBA
        let pz = z(&px);
        let mk_img = |id| crate::kitty::SavedImage {
            id,
            number: None,
            seq: id as u64,
            idless: false,
            width: 10,
            height: 20,
            pixels_zlib: crate::kitty::Zlib::from(&pz[..]),
            indexed: None,
        };
        let mk_pl = |ref_id, image_id, src: (u32, u32, u32, u32), vis: Option<std::ops::Range<usize>>| crate::kitty::DirectPlacement {
            ref_id,
            image_id,
            placement_id: 1,
            image_seq: 1,
            z_index: 0,
            pixel_offset: (0, 0),
            clamped_at_put: true,
            source_rect: src,
            columns: Some(1),
            rows: Some(1),
            covered_cols: 1,
            covered_rows: 1,
            cursor_at_put: (0, 0),
            origin: crate::kitty::PlacementOrigin::Absolute { abs_line: 0, col: 0 },
            rows_clipped_at_region_top: 0,
            visible_rows: vis,
            alt_screen: false,
            alt_epoch: 0,
            in_primary_history: false,
        };
        let saved = crate::kitty::SavedStore {
            images: vec![mk_img(1), mk_img(1), mk_img(2)],
            direct_placements: vec![
                mk_pl(0, 1, (0, 0, 10, 20), None),                 // zero ref_id -> skip
                mk_pl(10, 1, (u32::MAX - 2, 0, 10, 20), None),    // overflow source_rect -> skip
                mk_pl(11, 1, (0, 0, 10, 20), Some(2..1)),         // inverted visible_rows -> skip
                mk_pl(12, 1, (0, 0, 10, 20), None),               // valid
                mk_pl(12, 1, (0, 0, 10, 20), None),               // duplicate ref_id -> skip
            ],
            virtual_placements: Vec::new(),
            next_id: 1 << 31,
            next_ref_id: 20,
            next_seq: 5,
        };
        let restored = crate::kitty::Kitty::restore_store(saved, 0, (10, 20), &[0u8; 768], 1000);
        assert!(restored.images.contains_key(&1));
        assert!(!restored.images.contains_key(&2), "second 800B image exceeds 1000B budget");
        assert_eq!(restored.direct_placements.len(), 1);
        assert_eq!(restored.direct_placements[0].ref_id, 12);

        // A single malformed TOML entry must be skipped without discarding valid entries.
        let mut store_tbl = encode_saved_store(&crate::kitty::SavedStore {
            images: vec![mk_img(1)],
            direct_placements: vec![mk_pl(5, 1, (0, 0, 10, 20), None)],
            virtual_placements: Vec::new(),
            next_id: 1 << 31,
            next_ref_id: 6,
            next_seq: 2,
        });
        if let Some(Value::Array(imgs)) = store_tbl.get_mut("Images") {
            let mut bad_img = toml::Table::new();
            bad_img.insert("Id".into(), Value::String("bad".into()));
            imgs.insert(0, Value::Table(bad_img));
        }
        if let Some(Value::Array(pls)) = store_tbl.get_mut("Direct Placements") {
            let mut bad_pl = toml::Table::new();
            bad_pl.insert("Ref Id".into(), Value::Integer(99));
            bad_pl.insert("Image Id".into(), Value::Integer(1));
            bad_pl.insert("Origin".into(), Value::String("abs".into()));
            // Missing Abs Line / Source -> must skip only this placement.
            pls.insert(0, Value::Table(bad_pl));
        }
        let decoded = decode_saved_store(&Value::Table(store_tbl)).expect("valid entries must still decode");
        assert_eq!(decoded.images.len(), 1);
        assert_eq!(decoded.direct_placements.len(), 1);
        assert_eq!(decoded.direct_placements[0].ref_id, 5);
    }

    #[test]
    fn session_restore_maps_wrapped_and_alt_skipped_rows() {
        use base64::Engine;
        let b64 = |b: &[u8]| Engine::encode(&base64::engine::general_purpose::STANDARD, b);
        let draw_over = |sc: &crate::screen::Screen| {
            let mut f = crate::scene::Frame::default();
            let rect = crate::layout::Rect { x: 0.0, y: 0.0, w: 200.0, h: 120.0 };
            let look = crate::cursor_look::CursorLook::shown(false);
            crate::scene::pane_with(&mut f, sc, rect, (10.0, 20.0), false, &look, &Default::default(), None, crate::render::DEFAULT_FACE, None);
            f.images_over
        };

        let mut s = crate::screen::Screen::new(20, 6);
        s.set_cell_px(10, 20);
        // Wrapped 30-char logical line spans 2 rows, followed by an alt-screen block, then marker + image.
        s.feed("first_wrapped_line_0123456789\r\n".as_bytes());
        s.feed(b"\x1b[?1049halt_line1\r\nalt_line2\r\n\x1b[?1049l");
        s.feed(b"kept1\r\nkept2\r\n");
        let px = [51u8, 52, 53, 255].repeat(10 * 20);
        s.feed(format!("\x1b_Ga=T,f=32,s=10,v=20,i=1,C=1,q=2;{}\x1b\\", b64(&px)).as_bytes());
        s.feed(b"\r\nkept3\r\nkept4\r\nkept5");

        let (text, cursor) = crate::styled_copy::sgr_restorable(&s);
        // Capping past the wrapped line must align using screen rows and skip omitted alt rows.
        let capped = cap_lines(&text, 6);
        assert!(capped.len() < text.len(), "cap_lines must drop the leading wrapped line");
        let (kept_abs, fallback) = crate::styled_copy::restorable_abs_lines(&s, &text, capped);
        let mut session = toml::Table::new();
        save_kitty_mapped(&mut session, &s.kitty, &kept_abs, fallback, false);

        let mut restored = crate::screen::Screen::new(20, 6);
        restored.set_cell_px(10, 20);
        restored.stage_kitty(load_kitty(&Value::Table(session)));
        restored.feed_restored_sized(capped, Some(cursor), None, Some((20, 6)));

        let orig = draw_over(&s);
        let rest = draw_over(&restored);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].rect, orig[0].rect, "restored image must land on the exact screen row of its text");
    }
}
