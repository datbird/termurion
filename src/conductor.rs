//! iTerm2's Conductor (`CD`, milestone 14b): the commands it sends to conductor.sh and
//! framer.py with their wire encoding, and the conductor object with its parent chain.
//! Pure: it talks to the app only through the `Effect`s it queues (the tmux gateway's
//! `take_writes` pattern).

use crate::conductor_framer::{Job, Purpose, TtyState, REPLY_MAX};
use crate::conductor_parser::Init;
use crate::flow_control::{FlowLedger, FlowOffReason, FlowSnapshot, FramerFlowController, RoundTrip};
use crate::ssh_jumps::Reconnection;
use crate::ssh_args::{HostnameFinder, Identity, ParsedArgs};
use crate::ssh_recovery::{RecoveryInfo, Tree};
use crate::ssh_inject::{expand_local_tilde, injection_payloads, last_component, modify_remote, tarballs, tweak_destination, Payload, Source, INTEGRATION_SUBDIR};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use base64::Engine;

const MAX_QUEUE_HIGH: usize = 16_384;
const MAX_QUEUE_NORMAL: usize = 16_384;
static NEXT_FLOW_OWNER: AtomicU64 = AtomicU64::new(1);

/// O(1) priority command queue preserving FIFO within high-priority and normal-priority lanes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CommandQueue {
    high: VecDeque<Context>,
    normal: VecDeque<Context>,
}

impl CommandQueue {
    pub(crate) fn push_back(&mut self, context: Context) -> Result<(), Context> {
        if context.high_priority {
            if self.high.len() >= MAX_QUEUE_HIGH {
                return Err(context);
            }
            self.high.push_back(context);
        } else {
            if self.normal.len() >= MAX_QUEUE_NORMAL {
                return Err(context);
            }
            self.normal.push_back(context);
        }
        Ok(())
    }

    pub(crate) fn first(&self) -> Option<&Context> {
        self.high.front().or_else(|| self.normal.front())
    }

    pub(crate) fn pop_front(&mut self) -> Option<Context> {
        self.high.pop_front().or_else(|| self.normal.pop_front())
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Context> {
        self.high.iter().chain(self.normal.iter())
    }

    pub(crate) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Context> {
        self.high.iter_mut().chain(self.normal.iter_mut())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.high.is_empty() && self.normal.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.high.clear();
        self.normal.clear();
    }

    pub(crate) fn retain(&mut self, mut pred: impl FnMut(&Context) -> bool) {
        self.high.retain(&mut pred);
        self.normal.retain(pred);
    }

    pub(crate) fn drain_all(&mut self) -> Vec<Context> {
        let mut out: Vec<Context> = self.high.drain(..).collect();
        out.extend(self.normal.drain(..));
        out
    }
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// A conductor command (`CD:912-958`). Every framer variant is built here with its wire
/// form; milestone 14c sends them and 14d adds the file commands. The it2 proxy commands
/// are not built (ruling 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    ExecLoginShell(Vec<String>),
    Setenv { key: String, value: String },
    /// Replace the conductor with this command.
    Run(String),
    /// Reads the python program and executes it.
    RunPython(String),
    /// Shell out to this command and then return to the conductor.
    Shell(String),
    PythonVersion,
    GetShell,
    Write { data: Vec<u8>, dest: String },
    Cd(String),
    Quit,
    /// Base64-encoded bash code.
    Eval(String),
    FramerRun(String),
    FramerLogin { cwd: String, args: Vec<String> },
    FramerEval(String),
    FramerSend { data: Vec<u8>, pid: i32 },
    FramerKill(i32),
    FramerQuit,
    FramerRegister(i32),
    FramerDeregister(i32),
    FramerPoll,
    FramerReset1,
    FramerReset2(String),
    FramerAutopoll,
    FramerSave(Vec<(String, String)>),
    FramerGetenv(String),
    FramerExecPythonStatements(String),
    /// A framer `file` request (`CD:1026-1027`, 14d): the subcommand's lines after `file`.
    FramerFile(crate::ssh_files::FileSub),
    FramerFlowOn,
    FramerFlowOnVersion1,
    FramerDrain,
    FramerPing,
    FramerIT2Listen(String),
    FramerIT2Send { connid: String, data: Vec<u8> },
    FramerIT2Close(String),
    FramerPane { rows: u16, cols: u16, cwd: String, command: String, environment: Vec<(String, String)> },
    FramerPaneSize { pid: i32, rows: u16, cols: u16 },
    FramerPanes,
}

impl Command {
    /// Arguments sent as individual base64 chunks on the wire (`CD:1142-1155`, `959856a7d`).
    /// Free-text arguments keep embedded newlines intact instead of splitting on `\n`.
    pub fn wire_arguments(&self) -> Vec<String> {
        match self {
            Command::FramerLogin { cwd, args } => {
                std::iter::once("login".to_string())
                    .chain(std::iter::once(cwd.clone()))
                    .chain(args.iter().cloned())
                    .collect()
            }
            Command::FramerRun(cmd) => vec!["run".to_string(), cmd.clone()],
            Command::FramerSave(pairs) => {
                std::iter::once("save".to_string())
                    .chain(pairs.iter().map(|(k, v)| format!("{k}={v}")))
                    .collect()
            }
            Command::FramerIT2Listen(path) => vec!["it2listen".to_string(), path.clone()],
            Command::FramerIT2Send { connid, data } => vec!["it2send".to_string(), connid.clone(), b64(data)],
            Command::FramerIT2Close(connid) => vec!["it2close".to_string(), connid.clone()],
            Command::FramerPane { rows, cols, cwd, command, environment } => {
                std::iter::once("pane".to_string())
                    .chain([rows.to_string(), cols.to_string(), cwd.clone(), command.clone()])
                    .chain(environment.iter().map(|(k, v)| format!("{k}={v}")))
                    .collect()
            }
            _ => self.string_value().split('\n').map(String::from).collect(),
        }
    }

    /// stringValue (`CD:969-1032`).
    pub fn string_value(&self) -> String {
        let lines = |words: &[&str]| words.join("\n");
        match self {
            Command::ExecLoginShell(args) => std::iter::once("exec_login_shell").chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join("\n"),
            Command::Setenv { key, value } => format!("setenv {key} {}", bash_escape(value)),
            Command::Run(cmd) => format!("run {cmd}"),
            Command::RunPython(_) => "runpython".into(),
            Command::Shell(cmd) => format!("shell {cmd}"),
            Command::PythonVersion => "pythonversion".into(),
            Command::GetShell => "getshell".into(),
            Command::Write { data, dest } => format!("write {} {dest}", b64(data)),
            Command::Cd(dir) => format!("cd {dir}"),
            Command::Quit => "quit".into(),
            Command::Eval(code) => format!("eval {code}"),
            Command::FramerRun(cmd) => lines(&["run", cmd]),
            Command::FramerLogin { cwd, args } => ["login", cwd.as_str()].into_iter().chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join("\n"),
            Command::FramerEval(script) => lines(&["eval", &b64(script.as_bytes())]),
            Command::FramerSend { data, pid } => lines(&["send", &pid.to_string(), &b64(data)]),
            Command::FramerKill(pid) => lines(&["kill", &pid.to_string()]),
            Command::FramerQuit => "quit".into(),
            Command::FramerRegister(pid) => lines(&["register", &pid.to_string()]),
            Command::FramerDeregister(pid) => lines(&["deregister", &pid.to_string()]),
            Command::FramerPoll => "poll".into(),
            Command::FramerReset1 => "reset".into(),
            Command::FramerReset2(code) => lines(&["reset2", code]),
            Command::FramerAutopoll => "autopoll".into(),
            // iTerm2 walks a dictionary (any order); Termurion keeps the order given.
            Command::FramerSave(pairs) => std::iter::once("save".to_string()).chain(pairs.iter().map(|(k, v)| format!("{k}={v}"))).collect::<Vec<_>>().join("\n"),
            Command::FramerGetenv(name) => lines(&["getenv", name]),
            Command::FramerExecPythonStatements(statements) => lines(&["runpy", &b64(statements.as_bytes())]),
            Command::FramerFile(sub) => format!("file\n{}", sub.string_value()),
            Command::FramerFlowOn => "flow\non\n2".into(),
            Command::FramerFlowOnVersion1 => "flow\non".into(),
            Command::FramerDrain => "drain".into(),
            Command::FramerPing => "ping".into(),
            Command::FramerIT2Listen(path) => lines(&["it2listen", path]),
            Command::FramerIT2Send { connid, data } => lines(&["it2send", connid, &b64(data)]),
            Command::FramerIT2Close(connid) => lines(&["it2close", connid]),
            Command::FramerPane { rows, cols, cwd, command, environment } => std::iter::once("pane".to_string())
                .chain([rows.to_string(), cols.to_string(), cwd.clone(), command.clone()])
                .chain(environment.iter().map(|(k, v)| format!("{k}={v}")))
                .collect::<Vec<_>>()
                .join("\n"),
            Command::FramerPaneSize { pid, rows, cols } => format!("panesize\n{pid}\n{rows}\n{cols}"),
            Command::FramerPanes => "panes".into(),
        }
    }

    /// operationDescription (`CD:1034-1100`).
    pub fn description(&self) -> String {
        match self {
            Command::ExecLoginShell(args) => format!("starting login shell with args {}", args.join(" ")),
            Command::Setenv { key, value } => format!("setting {key}={value}"),
            Command::Run(cmd) => format!("running \u{201c}{cmd}\u{201d}"),
            Command::Shell(cmd) => format!("running in shell \u{201c}{cmd}\u{201d}"),
            Command::PythonVersion => "running pythonversion".into(),
            Command::RunPython(_) => "running Python code".into(),
            Command::Write { dest, .. } => format!("copying files to {dest}"),
            Command::Cd(dir) => format!("changing directory to {dir}"),
            Command::Quit => "quitting".into(),
            Command::Eval(_) => "evaling".into(),
            Command::GetShell => "getshell".into(),
            Command::FramerRun(cmd) => format!("run \u{201c}{cmd}\u{201d}"),
            Command::FramerLogin { cwd, args } => format!("login cwd={cwd} args={}", swift_array(args)),
            Command::FramerEval(_) => "eval".into(),
            Command::FramerSave(pairs) => format!("save {}", pairs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", ")),
            Command::FramerSend { data, pid } => format!("send {} to {pid}", semi_verbose(data)),
            Command::FramerKill(pid) => format!("kill {pid}"),
            Command::FramerGetenv(name) => format!("getenv {name}"),
            Command::FramerExecPythonStatements(statements) => format!("exec python statements {statements}"),
            Command::FramerFile(sub) => format!("file {}", sub.description()),
            Command::FramerQuit => "quit".into(),
            Command::FramerRegister(pid) => format!("register {pid}"),
            Command::FramerDeregister(pid) => format!("deregister {pid}"),
            Command::FramerPoll => "poll".into(),
            Command::FramerReset1 => "reset".into(),
            Command::FramerReset2(code) => format!("reset2 {code}"),
            Command::FramerAutopoll => "autopoll".into(),
            Command::FramerFlowOn => "flow on 2".into(),
            Command::FramerFlowOnVersion1 => "flow on".into(),
            Command::FramerDrain => "drain".into(),
            Command::FramerPing => "ping".into(),
            Command::FramerIT2Listen(path) => format!("it2listen {path}"),
            Command::FramerIT2Send { connid, data } => format!("it2send {connid} ({} bytes)", data.len()),
            Command::FramerIT2Close(connid) => format!("it2close {connid}"),
            Command::FramerPane { rows, cols, cwd, .. } => format!("pane {rows}x{cols} in {cwd}"),
            Command::FramerPaneSize { pid, rows, cols } => format!("panesize {pid} {rows}x{cols}"),
            Command::FramerPanes => "panes".into(),
        }
    }

    /// supportsPipelining (`CD:1375-1386`): several may be written before the first answers.
    /// Among the file commands only a fetch pipelines (`CD:1375-1388`).
    pub fn supports_pipelining(&self) -> bool {
        match self {
            Command::FramerSend { .. } | Command::FramerIT2Send { .. } => true,
            Command::FramerFile(sub) => sub.pipelines(),
            _ => false,
        }
    }

    /// size (`CD:1388-1416`): about the bytes on the wire, from the base64 form. Only a
    /// command that pipelines has a size; the others are `usize::MAX`.
    pub fn size(&self) -> usize {
        match self {
            Command::FramerSend { .. } | Command::FramerIT2Send { .. } => self.string_value().chars().count() * 4 / 3,
            Command::FramerFile(sub) if sub.pipelines() => self.string_value().chars().count() * 4 / 3,
            _ => usize::MAX,
        }
    }

    /// isFramer (`CD:957-967`).
    pub fn is_framer(&self) -> bool {
        !matches!(
            self,
            Command::ExecLoginShell(_)
                | Command::Setenv { .. }
                | Command::Run(_)
                | Command::RunPython(_)
                | Command::Shell(_)
                | Command::PythonVersion
                | Command::GetShell
                | Command::Write { .. }
                | Command::Cd(_)
                | Command::Quit
                | Command::Eval(_)
        )
    }

    /// A command whose answer may take longer than the command timeout without anything
    /// being wrong. framer.py answers every command here at once (`F:653-1430`); 14d's
    /// `file zip` streams.
    pub fn streams(&self) -> bool {
        false
    }

    /// Whether a command written while framing keeps the command timeout (ruling M14-I2: a
    /// sleeping laptop must not end SSH integration). Only the file commands but `file zip`
    /// (14d-1): a remote zip of a large folder is silent until it finishes.
    pub fn timed_when_framed(&self) -> bool {
        match self {
            Command::FramerFile(sub) => !matches!(sub, crate::ssh_files::FileSub::Zip { .. }),
            _ => false,
        }
    }
}

/// How long a timed command may go without a begin, a line or its end (Termurion's; iTerm2
/// waits forever, ruling 2), and how long a setup stalled in ground may wait.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Why a recovery that never finished fails (Termurion's).
pub const RECOVERY_TIMEOUT: &str = "The ssh connection could not be recovered: the remote did not finish answering";

/// Seconds added per square MiB of a command's encoded bytes. conductor.sh reads a command
/// one 128-character line at a time and appends each to the text so far
/// (`line="${line}${part}"`, `C:440-456`), so reading it costs the square of its size, and
/// its begin comes only after the last line. Measured with conductor.sh's own loop: dash
/// about 10 s and bash about 142 s per square MiB (a 1 MiB file is 1.78 MiB encoded: 29 s
/// and 451 s; a 4 MiB file, 7.1 MiB: 549 s under dash); this is about twice bash's, for
/// slower hosts.
pub const WRITE_COST_SECS: f64 = 300.0;

/// The timeout of a command `encoded_len` bytes long on the wire: `COMMAND_TIMEOUT` plus
/// `WRITE_COST_SECS` per square MiB, whole seconds rounded down, saturating (the cast and the
/// sum) rather than overflowing. Only Files to Copy's writes grow past a few KiB.
pub fn command_timeout(encoded_len: usize) -> Duration {
    let mib = encoded_len as f64 / (1024.0 * 1024.0);
    COMMAND_TIMEOUT.saturating_add(Duration::from_secs((WRITE_COST_SECS * mib * mib) as u64))
}

/// When a command timed from `t` for `timeout` is due: never (None) when that is past what an
/// `Instant` holds, rather than a panic.
fn due_at(t: Instant, timeout: Duration) -> Option<Instant> {
    t.checked_add(timeout)
}

/// The first line of the abort text (`PS:25594`).
pub const SETUP_ERROR: &str = "An error occurred while setting up the SSH environment:";

/// The failure text for a command the remote stopped answering for `timeout` (Termurion's),
/// built from its description so a tarball never lands on the screen, and a setenv value
/// never does.
pub fn timeout_text(cmd: &Command, timeout: Duration) -> String {
    format!("{}: No response after {} seconds", shown_description(cmd), timeout.as_secs())
}

/// Swift's description of a `[String]` (`["a", "b"]`): each element's debugDescription
/// (`UnicodeScalar.swift` `_escaped(asASCII: false)`). Swift's extra escaping of a
/// combining mark that would join the quote is not ported.
fn swift_array(items: &[String]) -> String {
    let quoted: Vec<String> = items
        .iter()
        .map(|item| {
            let mut out = String::from("\"");
            for c in item.chars() {
                match c {
                    '\\' => out.push_str("\\\\"),
                    '\'' => out.push_str("\\'"),
                    '"' => out.push_str("\\\""),
                    ' '..='~' => out.push(c),
                    '\0' => out.push_str("\\0"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 128 => out.push_str(&format!("\\u{{{:02X}}}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        })
        .collect();
    format!("[{}]", quoted.join(", "))
}

/// semiVerboseDescription (`Data+iTerm.swift:32-41`): over 32 bytes the first and last 16
/// around an ellipsis; UTF-8 text in curly quotes with controls and backslash escaped
/// (`NS:766-780`); anything else as lowercase hex.
fn semi_verbose(data: &[u8]) -> String {
    if data.len() > 32 {
        return format!("{}\u{2026}{}", semi_verbose(&data[..16]), semi_verbose(&data[data.len() - 16..]));
    }
    match std::str::from_utf8(data) {
        Ok(text) => {
            let mut safe = String::new();
            for c in text.chars() {
                match c {
                    '\\' => safe.push_str("\\\\"),
                    '\n' => safe.push_str("\\n"),
                    '\r' => safe.push_str("\\r"),
                    '\t' => safe.push_str("\\t"),
                    c if (c as u32) < 32 => safe.push_str(&format!("\\x{:04x}", c as u32)),
                    c => safe.push(c),
                }
            }
            format!("\u{201c}{safe}\u{201d}")
        }
        Err(_) => data.iter().map(|b| format!("{b:02x}")).collect(),
    }
}

/// shellEscapableCharacters (`NS:160-162`).
const SHELL_ESCAPABLE: &str = "\\ ()\"&'!$<>;|*?[]#`\t{}^+=@~";

/// stringEscapedForBash (`NS:171-175`, `NS:3251-3287`): unchanged unless an escapable
/// character, CR or LF is present; then `$'...'` with backslash doubled, `'` as `\x27`, CR
/// as `\r` and LF as `\n` (a tab stays itself).
pub fn bash_escape(s: &str) -> String {
    if !s.chars().any(|c| c == '\r' || c == '\n' || SHELL_ESCAPABLE.contains(c)) {
        return s.to_string();
    }
    let inner = s.replace('\\', "\\\\").replace('\'', "\\x27").replace('\r', "\\r").replace('\n', "\\n");
    format!("$'{inner}'")
}

/// Wire encoding for a command before `write()`'s final `\n` (`CD:3665-3682`, `959856a7d`).
/// Framer arguments are each base64-encoded (`"="` if empty) and chunked on their own with
/// continuation backslashes so newlines inside free-text arguments never split the command.
pub fn encode(cmd: &Command, line_prefix: &str) -> String {
    let args = cmd.wire_arguments();
    encode_arguments(&args, cmd.is_framer(), line_prefix)
}

/// iTerm2's `lineSafetyPrefix` (254b69486): a shell that reads a conductor's line instead of
/// conductor.sh or framer.py drops what was pending. `^U` as well as `^C`, for fish 4.
pub const LINE_SAFETY: &str = "\u{3}\u{15}";

/// Wire encoding for raw argument strings before `write()`'s final `\n`.
pub fn encode_arguments(arguments: &[String], is_framer: bool, line_prefix: &str) -> String {
    let encoded: Vec<String> = arguments.iter().map(|arg| b64(arg.as_bytes())).collect();
    if !is_framer {
        let joined = encoded.join("\n");
        let pieces: Vec<&str> = joined.as_bytes().chunks(128).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
        let chunks: Vec<String> = pieces.iter().map(|piece| format!("{line_prefix}{piece}")).collect();
        return chunks.join("\n") + "\n";
    }
    let mut chunks = Vec::new();
    for item in encoded {
        let text = if item.is_empty() { "=" } else { item.as_str() };
        let pieces: Vec<&str> = text.as_bytes().chunks(128).map(|c| std::str::from_utf8(c).unwrap_or_default()).collect();
        let last = pieces.len().saturating_sub(1);
        for (i, piece) in pieces.iter().enumerate() {
            if i < last {
                chunks.push(format!("{LINE_SAFETY}{piece}\\"));
            } else {
                chunks.push(format!("{LINE_SAFETY}{piece}"));
            }
        }
    }
    chunks.join("\n") + "\n"
}

/// What the conductor asks of the app.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// The conductor's own bytes, through `write()`: never held.
    Write(Vec<u8>),
    /// iTerm2's `conductorWrite` outside `write()`: held like typing while writes queue.
    SessionWrite(Vec<u8>),
    /// Bytes sent through `send_keys`: held while setup runs.
    Keys(Vec<u8>),
    StopQueueingInput,
    SendInitialText,
    StateChanged,
    /// The remote process rows changed: jobs, titles and triggers read them again.
    ProcessesChanged,
    /// A message for the pane (a Files to Copy job that was skipped).
    Notice(String),
    Abort(String),
    /// The conductor framed and joins the connected hosts (`CD:293-302`). The effect carries
    /// its guid and identity because a parent's effects surface through its child's queue.
    Registered { guid: String, identity: Identity },
    /// A framed conductor failed and leaves the connected hosts (`CD:3095-3103`).
    Deregistered { guid: String },
    /// The remote's clock answered (or the fetch failed). Without a token it is the pane's
    /// Clock; with one it is the answer to a script's `get_time_offset`.
    TimeOffset { token: Option<u64>, result: Result<crate::ssh_clock::Offset, String> },
    /// The conductor quit (Shell > ssh > Disconnect, `CD:1837-1842`): the pane says so,
    /// unhooks it and clears what it held (`PS:25603-25612`).
    Quit,
    /// A file request's reply is in: `id` is the one `Handler::File` carried (`CD:2273-2291`).
    /// An abort or a cancel gives status -1 and no content; a reply past its cap gives
    /// `ssh_files::OVERRUN_STATUS` (that request fails, never the connection).
    FileDone { id: u64, content: String, status: i32 },
    /// `%notif search <id> <json>` (`CD:2681-2698`): the text after `search `, unchecked (the
    /// remote chose every byte of it, P18); the app parses it and acknowledges it.
    SearchNotif(String),
    /// Activate flow ledger listening at `depth` for `owner`.
    FlowListen { depth: i32, owner: u64 },
    /// A relayed flow grant from a child at `depth` was dropped by its parent.
    FlowGrantLost { depth: i32 },
    /// The conductor at `parent_depth` started flow control v2; nested children can proceed.
    FlowParentV2Ready { parent_depth: i32 },
    /// Remote `it2` command arrived over `%it2`; the app checks policy/grants and executes it.
    It2StartRun {
        guid: String,
        client_unique_id: String,
        display_name: String,
        req: crate::conductor_it2::IT2StartRequest,
    },
    /// Remote `it2` connection closed or cancelled while active.
    It2Cancel { guid: String, connid: String },
    /// Remote host grant file write succeeded on the remote host; persist `NoSyncIT2HostGrants`
    /// only if `guid`'s conductor still has `authorized == Some(true)`.
    It2GrantMinted {
        guid: String,
        grant: crate::it2_host_grants::IT2HostGrant,
    },
    /// Dismiss any pending on-screen authorization prompt for `guid` (fail-closed teardown/recovery).
    It2DismissPrompt { guid: String },
    /// Remote git state answer for `(key, path)` from this conductor's `RemoteGitWorker`.
    RemoteGitDone {
        guid: String,
        key: String,
        path: String,
        fetched: crate::git_state::Fetched,
    },
    /// Ephemeral Claude Code remote python execution answer.
    ClaudePyDone {
        guid: String,
        op_id: u64,
        ok: bool,
        output: String,
    },
    /// Remote shell command answer for Claude Code (e.g. `CLAUDE_CONFIG_DIR` probe).
    ClaudeCmdDone {
        guid: String,
        op_id: u64,
        output: String,
        status: i32,
    },
    /// Remote workgroup peer `pane` command started on this conductor (`PANE_CHANNEL = 3`).
    FramerPaneStarted {
        token: u64,
        guid: String,
        pid: Result<i32, String>,
    },
    /// Remote workgroup peer `pane` process terminated (`%terminate <pid> <rc>`).
    FramerPaneExited {
        guid: String,
        pid: i32,
        rc: i32,
    },
    /// Answer to `panes` command after recovery/reattach.
    FramerPanesList {
        guid: String,
        pids: Vec<i32>,
    },
}

/// What an unhook restores (Decision: the remote host and the working directory).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedState {
    pub cwd: Option<String>,
    pub host: Option<String>,
    pub user: Option<String>,
    /// The verdict that host had (iTerm2 keeps it on the saved host).
    pub host_local: Option<bool>,
}

/// What the hook knows when a conductor starts (`PS:20118-20170`).
#[derive(Clone, Debug, Default)]
pub struct Setup {
    pub sshargs: String,
    pub bool_args: String,
    pub dcs_id: String,
    pub client_unique_id: String,
    pub vars_to_send: Vec<(String, String)>,
    pub client_vars: Vec<(String, String)>,
    pub initial_directory: Option<String>,
    pub inject: bool,
    pub parsed: ParsedArgs,
    /// What it2ssh's origin token and binding showed for this hook (`Claim`'s two levels). Only
    /// bound arguments are text the person typed.
    pub claim: crate::ssh_secret::Claim,
    /// Whether `SshFlowControl` allows flow control to start (`"Pace output from remote hosts."`).
    pub flow_control_available: bool,
    /// Shared arrival/execution ledger (supplied by the pane's hook tree when live).
    pub flow_ledger: Option<Arc<FlowLedger>>,
}

/// How a command's results are handled (`CD:1205-1221`). The reply lines a handler keeps
/// are its own; 14c adds handlers holding an `f64`, so no `Eq`.
#[derive(Clone, Debug, PartialEq)]
pub enum Handler {
    FailIfNonzero,
    FireAndForget,
    NonFramerLogin,
    WriteOnSuccess(String),
    GetShell(Vec<String>),
    CheckForPython(Vec<String>),
    /// A framer `run`: its reply line is the child's pid, which becomes a background job
    /// (`CD:2259-2271`); the end, an abort and a cancel do nothing.
    RunRemote(Purpose),
    /// The framer's `login` reply: its lines are the shell's pid, or the failure text
    /// (`CD:2216-2225`); the end finishes framing.
    FramerLogin(Vec<String>),
    /// The framer's `eval` of the jump script: answered as a login is (`CD:2225-2234`).
    Jump(Vec<String>),
    /// A framer `getenv`: the first line is the value of the named variable (`CD:2236-2246`).
    /// The variable's name and the first reply line: `None` before one arrived, `Some(None)`
    /// when it was too long to keep.
    Getenv(String, Option<Option<String>>),
    /// A framer command whose whole reply is text for the purpose (`Ephemeral`, `CD:2247`
    /// and the time offset's `framerExecPythonStatements`): the lines are kept up to
    /// `LOGIN_LIMIT` (more are dropped, and the reply is then invalid) and the end hands
    /// them over; an abort or a cancel answers with an error.
    Ephemeral(Purpose, Vec<String>),
    /// The framer's `reset2` (`CD:2184-2197`): the lines it answered so far, and the code the
    /// reply must hold. An end without the code is not this command's (a stale reply): it is
    /// ignored, and the command stays in flight.
    Reset { code: String, lines: Vec<String> },
    /// A framer `file` request (`handleFile`, `CD:2273-2291`): every reply line is kept (up
    /// to the request's cap) and the end completes it with them joined with "" and the
    /// status; an abort or a cancel completes it with ("", -1). `id` is Termurion's.
    File { id: u64, lines: Vec<String> },
    /// `flow on` / `flow on 2` negotiation reply.
    FlowOn { version: u8, retries_left: u8, lines: Vec<String> },
    /// Relayed flow grant sent as a high-priority keystroke through a parent conductor.
    FlowGrant { child_depth: i32 },
    /// Framer `it2listen` reply: exit status 0 enables `it2_proxy.listen_succeeded`.
    IT2Listen,
    /// Framer `runpy` writing `~/.iterm2/it2-grants/<id>`: exit status 0 persists the grant.
    It2GrantWrite(crate::it2_host_grants::IT2HostGrant),
    /// Framer `pane` reply: lines carry the spawned remote pid (`PANE_CHANNEL = 3`).
    FramerPaneStart { token: u64, lines: Vec<String> },
    /// Framer `panes` reply: space-separated pids of running panes.
    FramerPanes(Vec<String>),
}

/// The most a pipeline holds before it stops taking commands (`CD:2986-3010`).
pub const PIPELINE_BYTES: usize = 1024;

/// A command with its handler (ExecutionContext, `CD:1159-1164`).
#[derive(Clone, Debug, PartialEq)]
pub struct Context {
    pub command: Command,
    pub handler: Handler,
    canceled: bool,
    /// A `Handler::File` reply that overran its cap: the lines are gone and the rest dropped
    /// (P8), and the end completes the request with `OVERRUN_STATUS`.
    overflow: bool,
    /// The bytes a `Handler::File` reply holds so far: a running total, so a line costs O(1)
    /// and not a re-sum of every line kept.
    file_bytes: usize,
    /// Whether the conductor was framing when this command was written.
    framed_at_write: bool,
    /// Its timeout (`command_timeout` of its size), set when it is written.
    timeout: Duration,
    /// High-priority commands queue FIFO ahead of normal commands.
    pub(crate) high_priority: bool,
    /// Monotonic flow-clock time when this context was written to the wire.
    pub(crate) written_at: Option<f64>,
}

impl Context {
    /// Whether the command timeout applies while it is in flight (ruling M14-I2): written
    /// before framing and not streaming, or written while framing and timed even then.
    fn timed(&self) -> bool {
        if self.framed_at_write {
            self.command.timed_when_framed()
        } else {
            !self.command.streams()
        }
    }
}

/// The conductor's state (`CD:1483-1507`). 14c adds `Recovery` and `Recovered`.
#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Nothing written, nothing expected.
    Ground,
    /// Written, its begin not yet parsed. Never empty.
    WillExecute(Vec<Context>),
    /// The first has had a line; the rest were written behind it.
    Executing(Context, Vec<Context>),
    /// Not using the conductor: input and output are direct.
    Unhooked,
    /// Reading a recovering framer's lines (`CD:1505`); the shim of `start_recovery`.
    Recovery(RecoveryState),
    /// A recovered conductor waiting for `did_resynchronize` (`CD:1506`): nothing is sent, and
    /// stray ends are ignored.
    Recovered,
}

/// What the recovery lines have built (`CD:1466-1480`).
#[derive(Clone, Debug, PartialEq)]
pub enum RecoveryState {
    /// The recover line was sent; the block has not begun.
    Ground,
    Building(RecoveryInfo),
}

/// What a handler is told (PartialResult, `CD:1509-1515`; side-channel lines are 14c).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Partial {
    Line(String),
    /// The exit status.
    End(u8),
    /// The command could not be sent, or the conductor went away.
    Abort,
    Canceled,
}

/// The failure text for a command that ended with an unexpected status (`CD:2115,2124`,
/// iTerm2's typo kept). A setenv shows its name only: the value may be a secret. A write
/// shows its destination only, never the base64 tarball (up to about 85 MiB of the
/// person's files, where iTerm2 prints it all).
pub fn unexpected_status(cmd: &Command, status: u8) -> String {
    let shown = match cmd {
        Command::Setenv { key, .. } => format!("setenv {key}"),
        Command::Write { dest, .. } => format!("write {dest}"),
        Command::ExecLoginShell(args) if !args.is_empty() => Command::ExecLoginShell(shell_by_name(args)).string_value(),
        cmd => cmd.string_value(),
    };
    format!("{shown}: Unepected status {status}")
}

/// A command's operationDescription as the person sees it: a setenv names the variable
/// only, since the value may be a secret, and a login shell's argv[0] is the shell's name
/// only (the remote reported the path).
fn shown_description(cmd: &Command) -> String {
    match cmd {
        Command::Setenv { key, .. } => format!("setting {key}"),
        Command::ExecLoginShell(args) if !args.is_empty() => Command::ExecLoginShell(shell_by_name(args)).description(),
        cmd => cmd.description(),
    }
}

/// A login shell's argv with argv[0] cut to the shell's name (its last path component).
fn shell_by_name(args: &[String]) -> Vec<String> {
    let mut args = args.to_vec();
    if let Some(shell) = args.first_mut() {
        *shell = last_component(shell).to_string();
    }
    args
}

/// The failure text for python code that did not run (`CD:2255`).
pub fn python_status(status: u8) -> String {
    format!("Status {status} when running python code")
}

/// The oldest remote python that runs framer.py (`CD:2077-2078`).
pub const MIN_PYTHON: (u32, u32) = (3, 7);

/// The version checkForPython reads from pythonversion's reply (`CD:2143-2151`): the regex
/// `^Python ([0-9]\.[0-9][0-9]*)` at the start of the text, a minor too big to count as 0.
pub fn python_version(output: &str) -> Option<(u32, u32)> {
    let re = regex::Regex::new(r"^Python ([0-9])\.([0-9][0-9]*)").ok()?;
    let groups = re.captures(output)?;
    Some((groups[1].parse().unwrap_or(0), groups[2].parse().unwrap_or(0)))
}

/// What getshell and pythonversion keep of a reply, in bytes and lines (Termurion's: iTerm2 keeps
/// it all). The remote is not trusted, and the shell and version sit in the first lines; past
/// either limit the step fails.
pub const GETSHELL_LIMIT: (usize, usize) = (64 * 1024, 256);
pub const PYTHON_LIMIT: (usize, usize) = (4 * 1024, 64);
/// The login reply is a pid, or a short failure text (Termurion's).
pub const LOGIN_LIMIT: (usize, usize) = (REPLY_MAX, 64);

/// The failure text for a reply past its limit (Termurion's).
pub fn reply_too_long(cmd: &Command) -> String {
    format!("{}: The reply is too long", cmd.string_value())
}

/// Whether getshell's `line` can be a shell: an absolute path or a bare command name, with no
/// whitespace, quotes, control characters or `=` (controller ruling). A shell error from the
/// real it2ssh starts with its `sh -c` script, which holds the origin token and the base64
/// environment, so such a line is never taken; nor is the shell value shown or logged.
fn plausible_shell(line: &str) -> bool {
    let bad = |c: char| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '`' | '=');
    !line.is_empty() && !line.chars().any(bad) && (line.starts_with('/') || !line.contains('/'))
}

/// Where getshell's reply starts (iTerm2 bug B15 guarded): conductor.sh's guess_login_shell
/// can print a shell error ("sh: 160: using_passwd: not found") before the shell, so the
/// first line that starts a pair of absolute paths (a plausible shell, then home) is taken;
/// with no such pair, line 0 as iTerm2 (conductor.sh's fallback shell is the bare "sh").
fn shell_line(parts: &[&str]) -> usize {
    parts.windows(2).position(|pair| pair[0].starts_with('/') && plausible_shell(pair[0]) && pair[1].starts_with('/')).unwrap_or(0)
}

/// A hook's setup (`PS:20118-20170`): `env` is every variable Env reported, in stored order
/// (`Screen::exfiltrated(None)`), `env_names` the profile's Environment Variables to Copy. A
/// variable reported twice keeps its first place and its last value, as iTerm2's dictionary
/// (`VT100Screen.m:1941-1949`); only a claim of this computer's token sends any, in the configured order
/// (Decision: iTerm2's dictionary order is arbitrary).
pub fn setup_for_hook(init: &Init, claim: crate::ssh_secret::Claim, env: &[(String, String)], env_names: &[String], directory: Option<String>, inject: bool, finder: &dyn HostnameFinder) -> Setup {
    let mut client_vars: Vec<(String, String)> = Vec::new();
    for (name, value) in env {
        match client_vars.iter_mut().find(|(n, _)| n == name) {
            Some(kept) => kept.1 = value.clone(),
            None => client_vars.push((name.clone(), value.clone())),
        }
    }
    let mut vars_to_send: Vec<(String, String)> = Vec::new();
    if claim.token_is_ours() {
        for name in env_names {
            if vars_to_send.iter().any(|(n, _)| n == name) {
                continue;
            }
            if let Some(var) = client_vars.iter().find(|(n, _)| n == name) {
                vars_to_send.push(var.clone());
            }
        }
    }
    Setup {
        sshargs: init.sshargs.clone(),
        bool_args: init.bool_args.clone(),
        dcs_id: init.dcs_id.clone(),
        client_unique_id: init.unique_id.clone(),
        vars_to_send,
        client_vars,
        initial_directory: directory,
        inject,
        parsed: crate::ssh_args::parse(&init.sshargs, &init.bool_args, finder),
        claim,
        flow_control_available: false,
        flow_ledger: None,
    }
}

/// Banner shown when `it2ssh`'s hook arguments cannot be decoded (`6fc99cb40`, `e6e13ee0b`).
pub const SSH_ARGUMENTS_UNREADABLE: &str =
    "SSH integration couldn\u{2019}t start because Termurion couldn\u{2019}t read the arguments given to it2ssh. Use ssh to connect without SSH integration.";

/// The banner a hook appends (`TD:3860`, `e6e13ee0b`), with control chars escaped and cut to
/// `MAX_SHOWN`.
pub fn hook_banner(sshargs: &str) -> String {
    shown(&format!("ssh {}", crate::ssh_args::display_string(sshargs)))
}

/// The most characters of a remote-sized text (the hook banner, a failure reason naming the
/// remote's ssh args) Termurion shows (Termurion's: iTerm2 shows it all, up to its 1 MiB DCS cap).
pub const MAX_SHOWN: usize = 1024;

/// `text` cut to `MAX_SHOWN` characters, with an ellipsis when cut.
pub fn shown(text: &str) -> String {
    match text.char_indices().nth(MAX_SHOWN) {
        Some((at, _)) => format!("{}\u{2026}", &text[..at]),
        None => text.to_string(),
    }
}

/// The depth of a conductor hooked while `parent` is the pane's current one (`CD:512-518`):
/// the parent's, one more when the parent frames (an unframed parent does not wrap input
/// for it); 0 with none.
pub fn child_depth(parent: Option<&Conductor>) -> i32 {
    match parent {
        Some(p) if p.framing() => p.depth + 1,
        Some(p) => p.depth,
        None => 0,
    }
}

/// Takes the pane's innermost conductor; its parent becomes current (`PS:20199`).
pub fn pop(chain: &mut Option<Box<Conductor>>) -> Option<Box<Conductor>> {
    let mut innermost = chain.take()?;
    *chain = innermost.parent.take();
    Some(innermost)
}

/// The SSH integration level of a pane whose current conductor is `c` (`PS:25624-25636`):
/// 0 with none, 1 while not framing, 2 while framing.
pub fn level(c: Option<&Conductor>) -> u8 {
    match c {
        None => 0,
        Some(c) if c.framing() => 2,
        Some(_) => 1,
    }
}

/// Where a write to the session goes while `c` is the pane's current conductor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// To the pty.
    Direct,
    /// Held until the conductor unhooks (`_sshWriteQueue`).
    Held,
    /// Through the `send_keys` of the conductor this many parents out from the current one
    /// (0: the current one), framed.
    Conductor(usize),
}

/// handlesKeystrokes gives Conductor (`PS:4278-4293`, `PS:4411-4432`), queueWrites gives
/// Held (`PS:4191-4197`). Where iTerm2 then writes to the pty, Termurion first looks outward:
/// while an ancestor's framer reads the pty (a level 1 hop inside a framed session, a nested
/// exit before its EndSSH, a cat'd hook that unhooked, or a hop that frames under an unhooked
/// parent), the nearest one, the current conductor first, sends the bytes (Termurion-side guard:
/// iTerm2 types them into framer.py's stdin). Direct only with none.
pub fn route(c: Option<&Conductor>) -> Route {
    let Some(c) = c else { return Route::Direct };
    if c.handles_keystrokes() {
        return Route::Conductor(0);
    }
    if c.queue_writes() {
        return Route::Held;
    }
    // From the current conductor itself: one that frames with its parent unhooked has its
    // own framer running, and it is the first to take the bytes.
    let mut hops = 0;
    let mut up = Some(c);
    while let Some(p) = up {
        if p.frames_keys() {
            return Route::Conductor(hops);
        }
        hops += 1;
        up = p.parent.as_deref();
    }
    Route::Direct
}

/// One conductor.sh (or framer.py) on the other side of an ssh (`CD`).
pub struct Conductor {
    pub setup: Setup,
    pub parent: Option<Box<Conductor>>,
    pub framed_pid: Option<i32>,
    pub payloads: Vec<Payload>,
    pub modified_vars: Option<Vec<(String, String)>>,
    pub modified_command_args: Option<Vec<String>>,
    pub home_directory: Option<String>,
    pub shell: Option<String>,
    pub saved: Option<SavedState>,
    pub python_ok: bool,
    /// Set by `exec_framer` (14c, `conductor_framer.rs`).
    pub(crate) framer_version: Option<u8>,
    /// The `%it2` frames this conductor owns, the newest 16, each cut at `IT2_ENTRY_MAX`.
    pub it2_inbox: Vec<String>,
    /// Remote `it2` proxy state (socket, nonce, py path, authorization) and demultiplexer.
    pub it2_proxy: crate::conductor_it2::IT2ProxyState,
    pub(crate) it2_demux: crate::conductor_it2::ConductorIT2Demux,
    pub(crate) pending_it2_home: Option<String>,
    pub(crate) pending_it2_on_shell_path: bool,
    pub(crate) put_it2_on_command_path: bool,
    pub(crate) login_shell: Option<String>,
    /// Requests queued on this conductor while host-grant verification or user authorization is pending.
    pub it2_waiters: Vec<crate::conductor_it2::IT2StartRequest>,
    /// The remote's `uname` output, trimmed (`CD:1912-1917`).
    pub uname: Option<String>,
    /// The name `hostname -f` printed, trimmed (`CD:2198-2214`).
    pub discovered_hostname: Option<String>,
    /// The commands running in the background on the remote, by pid (`CD:471`); not restorable.
    pub background_jobs: BTreeMap<i32, Job>,
    /// The bytes of output the jobs hold in all (kept in step with `background_jobs`).
    pub(crate) job_output: usize,
    /// The remote tty's echo and icanon, from `%notif tty` (`CD:672-679`).
    pub tty: TtyState,
    /// This conductor's own id in the connected hosts (iTerm2's `guid`).
    pub guid: String,
    /// What `getenv` learned about the remote's environment (`CD:2236-2246`).
    pub(crate) environment_variables: BTreeMap<String, String>,
    /// Whether framing starts the remote process list (`CD:381`, always true).
    pub autopoll_enabled: bool,
    /// The autopoll text so far, taken at its "EOF" piece (`CD:2600-2611`).
    pub(crate) autopoll: String,
    /// The remote process list, made at first use (`CD:461-470`).
    pub(crate) procs: Option<crate::ssh_procs::Provider>,
    /// The command whose output is the remote's `uname` (the `unameCommand` setting).
    pub uname_command: String,
    /// Where this hop reconnects to (`myJump`, `CD:444`): set by `start_jumping`, used up by
    /// the framing sequence's jump.
    pub my_jump: Option<Reconnection>,
    /// The hops after `my_jump` (`subsequentJumps`, `CD:442`), taken by the next hop's conductor.
    pub subsequent_jumps: Vec<Reconnection>,
    /// The remote shell's current directory (`currentDirectory`), from the pane's tracking.
    pub current_directory: Option<String>,
    /// A recovered or restored conductor that has not resynchronized yet (`CD:460`): it has no
    /// process list until it has (`CD:721`).
    pub(crate) waiting_to_resync: bool,
    /// The code of the next `reset2` (None: a fresh one), so a test can know it.
    pub(crate) reset_code: Option<String>,
    /// Per-conductor remote git poll worker (`RemoteGitState`).
    pub(crate) remote_git: crate::git_state::RemoteGitWorker,
    /// Active remote `pane` processes (`PANE_CHANNEL = 3`) started on this conductor.
    pub(crate) framer_panes: BTreeSet<i32>,
    /// Every background job completion, for the tests.
    #[cfg(test)]
    pub(crate) completed: Vec<(Purpose, Vec<u8>, i32)>,
    pub(crate) line_prefix: String,
    depth: i32,
    /// Set by `fail`: the pane's abort takes this conductor, and every one inside it, out.
    failed: bool,
    pub(crate) effects: Vec<Effect>,
    pub(crate) state: State,
    pub(crate) queue: CommandQueue,
    /// Set while a handler runs and while commands are written: `send` only enqueues, and
    /// the transition's own dequeue sends it next (`CD:384-391`, `CD:2964-2969`).
    transition: bool,
    /// When the conductor last wrote a command or heard a begin, a line or an end for one.
    /// None before the first write and after a failure.
    pub(crate) last_activity: Option<Instant>,
    /// The timeout text of the last command written, for a setup stalled in ground.
    last_written: Option<String>,
    /// The clock for tests: `now()` reads this when set.
    pub(crate) fake_now: Option<Instant>,
    /// Every handler call with the state at that moment, for the tests.
    #[cfg(test)]
    pub(crate) updates: Vec<(Command, Partial, State)>,
    pub(crate) flow_controller: Option<FramerFlowController>,
    pub(crate) flow_version: u8,
    pub(crate) flow_clock_name: Option<String>,
    pub(crate) flow_off_reason: Option<FlowOffReason>,
    pub(crate) flow_on_pending: bool,
    pub(crate) flow_on_retries: u8,
    pub(crate) flow_may_be_on: bool,
    pub(crate) flow_restarting_after_restore: bool,
    pub(crate) flow_waiting_on_parent: bool,
    pub(crate) flow_ledger_active: bool,
    pub(crate) flow_ledger_owner: u64,
    pub(crate) flow_known_panes: BTreeSet<i32>,
    pub(crate) flow_round_trips: VecDeque<RoundTrip>,
    pub(crate) flow_clock_fn: Option<Arc<dyn Fn() -> f64 + Send + Sync>>,
    pub(crate) flow_nested_override: Option<bool>,
    pub(crate) flow_next_tick: Option<Instant>,
    pub(crate) flow_pending_retry: Option<u8>,
    pub(crate) abandoned: bool,
    pub(crate) has_ended: bool,
    /// The framer's `quit` was written: another would reach the shell before it.
    pub(crate) framer_quit_sent: bool,
    pub(crate) restored: bool,
    /// The user was told this connection's host won't be reconnected (the outermost hop's).
    pub(crate) told_unreachable: bool,
    /// Restored or recovered: the claim its hook had is not kept. It picks the explanation and
    /// lets a workgroup use the channel that is up; it never lets ssh run here.
    pub(crate) claim_lost: bool,
}

/// Flow control telemetry snapshot for one conductor in a pane (`Task 6`).
#[derive(Clone, Debug, PartialEq)]
pub struct ConductorFlowTelemetry {
    pub depth: i32,
    pub guid: String,
    pub host: String,
    pub name: String,
    pub framing: bool,
    pub flow_control_available: bool,
    pub flow_on_pending: bool,
    pub flow_version: u8,
    pub flow_clock_name: Option<String>,
    pub flow_off_reason: Option<FlowOffReason>,
    pub round_trips: Vec<RoundTrip>,
    pub snapshot: Option<FlowSnapshot>,
}

impl Conductor {
    /// A conductor for a hook (`CD:484-517`): `^C^U` (254b69486) plus `prefix_uuid` starts each
    /// pre-framer line; the depth is the parent's, one more when the parent frames (an
    /// unframed parent does not wrap input for it).
    pub fn new(setup: Setup, parent: Option<Box<Conductor>>, prefix_uuid: &str) -> Conductor {
        let depth = child_depth(parent.as_deref());
        Conductor {
            setup,
            parent,
            framed_pid: None,
            payloads: Vec::new(),
            modified_vars: None,
            modified_command_args: None,
            home_directory: None,
            shell: None,
            saved: None,
            python_ok: false,
            framer_version: None,
            it2_inbox: Vec::new(),
            it2_proxy: crate::conductor_it2::IT2ProxyState::default(),
            it2_demux: crate::conductor_it2::ConductorIT2Demux::default(),
            pending_it2_home: None,
            pending_it2_on_shell_path: false,
            put_it2_on_command_path: false,
            login_shell: None,
            it2_waiters: Vec::new(),
            uname: None,
            discovered_hostname: None,
            background_jobs: BTreeMap::new(),
            job_output: 0,
            tty: TtyState::default(),
            guid: uuid::Uuid::new_v4().hyphenated().to_string(),
            environment_variables: BTreeMap::new(),
            autopoll_enabled: true,
            autopoll: String::new(),
            procs: None,
            uname_command: "uname -s".to_string(),
            my_jump: None,
            subsequent_jumps: Vec::new(),
            current_directory: None,
            waiting_to_resync: false,
            reset_code: None,
            remote_git: crate::git_state::RemoteGitWorker::default(),
            framer_panes: BTreeSet::new(),
            #[cfg(test)]
            completed: Vec::new(),
            line_prefix: format!("{LINE_SAFETY}{prefix_uuid}"),
            depth,
            failed: false,
            effects: Vec::new(),
            state: State::Ground,
            queue: CommandQueue::default(),
            transition: false,
            last_activity: None,
            last_written: None,
            fake_now: None,
            #[cfg(test)]
            updates: Vec::new(),
            flow_controller: None,
            flow_version: 0,
            flow_clock_name: None,
            flow_off_reason: None,
            flow_on_pending: false,
            flow_on_retries: 0,
            flow_may_be_on: false,
            flow_restarting_after_restore: false,
            flow_waiting_on_parent: false,
            flow_ledger_active: false,
            flow_ledger_owner: NEXT_FLOW_OWNER.fetch_add(1, Ordering::Relaxed),
            flow_known_panes: BTreeSet::new(),
            flow_round_trips: VecDeque::new(),
            flow_clock_fn: None,
            flow_nested_override: None,
            flow_next_tick: None,
            flow_pending_retry: None,
            abandoned: false,
            has_ended: false,
            framer_quit_sent: false,
            restored: false,
            told_unreachable: false,
            claim_lost: false,
        }
    }

    /// add(path:destination:) (`CD:1590-1604`): a Files to Copy entry, its local `~` being
    /// `local_home`.
    pub fn add_path(&mut self, path: &str, destination: &str, local_home: &Path) {
        self.payloads.push(Payload { source: Source::Disk(expand_local_tilde(path, local_home)), destination: tweak_destination(destination) });
    }

    /// The profile's Files to Copy (`PS:20151-20156`), only for a connection it2ssh here started.
    pub fn add_profile_files(&mut self, files: &[(String, String)], local_home: &Path) {
        if self.setup.claim.token_is_ours() {
            for (path, destination) in files {
                self.add_path(path, destination, local_home);
            }
        }
    }

    /// startJumping (`CD:1613-1618`): the first hop is this conductor's own jump, the rest
    /// wait for the next hop's conductor. No hops is an ordinary start, and so is a list
    /// `ssh_jumps::safe_hops` refuses (beyond iTerm2, final review I1).
    pub fn start_jumping(&mut self, jumps: Vec<Reconnection>) {
        let mut rest = crate::ssh_jumps::safe_hops(&jumps).unwrap_or_default().into_iter();
        self.my_jump = rest.next();
        self.subsequent_jumps = rest.collect();
        self.start();
    }

    /// start (`CD:1606-1611`): the line prefix conductor.sh reads first, then getshell.
    pub fn start(&mut self) {
        if !self.line_prefix.is_empty() {
            let prefix = self.line_prefix.clone();
            self.write(&prefix);
        }
        self.send(Command::GetShell, Handler::GetShell(Vec::new()), false);
    }

    /// The end of getshell's reply (`CD:2303-2369`).
    fn did_get_shell(&mut self, lines: &[String]) {
        let joined = lines.concat();
        let all: Vec<&str> = joined.split('\n').map(|p| p.trim_matches([' ', '\t'])).collect();
        let parts = &all[shell_line(&all)..];
        let command_args = self.setup.parsed.command_args.clone();
        let launch_kind = crate::ssh_inject::remote_launch_kind(&command_args);
        let login_shell = parts[0];
        let shell = match &launch_kind {
            crate::ssh_inject::RemoteLaunchKind::CustomShell(s) => Some(s.clone()),
            _ => plausible_shell(login_shell).then(|| login_shell.to_string()),
        };
        let Some(shell) = shell else {
            self.effects.push(Effect::StateChanged);
            self.did_finish_get_shell();
            return;
        };
        let home = parts.get(1).copied().unwrap_or("");
        let version = parts.get(2..).map(|v| v.join("\n")).unwrap_or_default();
        let custom_interactive = crate::ssh_inject::custom_shell_is_interactive(command_args.get(1..).unwrap_or_default());
        let supports = !shell.is_empty() && crate::ssh_inject::shell_supports_injection_for_login(&shell, login_shell, &version);
        let rsetup = crate::ssh_inject::remote_setup(&launch_kind, supports, self.setup.inject, !home.is_empty(), custom_interactive);
        if rsetup.inject_shell_integration {
            let dir = format!("{home}/{INTEGRATION_SUBDIR}");
            let argv = command_args.get(1..).unwrap_or_default();
            let (vars, mut args) = modify_remote(&dir, home, &self.setup.vars_to_send, &shell, argv);
            if let Some(first) = command_args.first() {
                // An explicit command keeps its first word as argv[0].
                args.insert(0, first.clone());
            } else if !args.is_empty() {
                // bash's --posix: the shell must be named for its arguments to count.
                args.insert(0, shell.clone());
            }
            self.modified_vars = Some(vars);
            self.modified_command_args = Some(args);
            self.payloads.extend(injection_payloads());
        }
        if rsetup.upload_it2 {
            self.payloads.extend(crate::ssh_inject::it2_payloads());
        }
        if rsetup.activate_it2 {
            self.pending_it2_home = Some(home.to_string());
            self.pending_it2_on_shell_path = rsetup.put_it2_on_shell_path;
        }
        self.put_it2_on_command_path = rsetup.put_it2_on_command_path;
        self.login_shell = Some(login_shell.to_string());
        self.shell = Some(shell);
        self.effects.push(Effect::StateChanged);
        self.did_finish_get_shell();
    }

    /// didFinishGetShell (`CD:1780-1787`, `CD:2014-2026`, `CD:1942-1951`): each setenv, each
    /// tarball, the directory, then the python check. Inside a handler these only queue.
    fn did_finish_get_shell(&mut self) {
        let vars = self.modified_vars.clone().unwrap_or_else(|| self.setup.vars_to_send.clone());
        for (key, value) in vars {
            self.send(Command::Setenv { key, value }, Handler::FailIfNonzero, false);
        }
        let (packed, skipped) = tarballs(&self.payloads);
        self.effects.extend(skipped.into_iter().map(Effect::Notice));
        for (data, dest) in packed {
            self.send(Command::Write { data, dest }, Handler::FailIfNonzero, false);
        }
        if let Some(dir) = self.setup.initial_directory.clone() {
            self.send(Command::Cd(dir), Handler::FailIfNonzero, false);
        }
        self.send(Command::PythonVersion, Handler::CheckForPython(Vec::new()), false);
    }

    /// The end of pythonversion's reply (`CD:2130-2161`): a usable python is ready; a python
    /// below the minimum with a jump pending evals the jump script; anything else starts the
    /// login shell.
    fn did_check_for_python(&mut self, lines: &[String], status: u8) {
        match python_version(&lines.join("\n")) {
            Some(version) if status == 0 && version >= MIN_PYTHON => self.python_ready(),
            Some(_) if status == 0 && self.my_jump.is_some() => self.jump_with_eval(),
            _ => self.exec_login_shell(),
        }
    }

    /// A remote python of `MIN_PYTHON` or later starts the framer (ruling 14b-6).
    fn python_ready(&mut self) {
        self.python_ok = true;
        self.frame();
    }

    /// execLoginShell (`CD:2028-2038`): input stops queueing in the connecting pane, then an
    /// empty injected argv or no command starts the login shell, else the command runs.
    pub fn exec_login_shell(&mut self) {
        self.effects.push(Effect::StopQueueingInput);
        let command_args = &self.setup.parsed.command_args;
        if self.modified_command_args.as_ref().is_some_and(Vec::is_empty) || command_args.is_empty() {
            self.send(Command::ExecLoginShell(Vec::new()), Handler::NonFramerLogin, false);
        } else if let Some(command) = crate::ssh_inject::remote_command_string(self.modified_command_args.as_deref(), command_args) {
            self.send(Command::Run(command), Handler::FailIfNonzero, false);
        } else {
            self.send(Command::ExecLoginShell(Vec::new()), Handler::NonFramerLogin, false);
        }
    }

    pub fn line_prefix(&self) -> &str {
        &self.line_prefix
    }

    pub fn depth(&self) -> i32 {
        self.depth
    }

    /// Whether this conductor failed (`fail`) and waits for the pane's abort.
    pub fn failed(&self) -> bool {
        self.failed
    }

    pub fn framing(&self) -> bool {
        self.framed_pid.is_some()
    }

    /// ancestryContains (`CD:1850-1852`).
    pub fn ancestry_contains(&self, unique_id: &str) -> bool {
        self.setup.client_unique_id == unique_id || self.parent.as_ref().is_some_and(|p| p.ancestry_contains(unique_id))
    }

    pub fn identity(&self) -> Identity {
        self.setup.parsed.identity()
    }

    /// Everything queued for the app: the parents' effects first, outermost first, then
    /// this conductor's (the app drains only a pane's innermost conductor).
    pub fn take_effects(&mut self) -> Vec<Effect> {
        let mut out = self.parent.as_mut().map(|p| p.take_effects()).unwrap_or_default();
        out.append(&mut self.effects);
        out
    }

    /// Whether `take_effects` would give anything.
    pub fn has_effects(&self) -> bool {
        !self.effects.is_empty() || self.parent.as_ref().is_some_and(|p| p.has_effects())
    }

    pub fn abandoned(&self) -> bool {
        self.abandoned
    }

    /// Marks this conductor abandoned (Disconnect without waiting for peer shutdown):
    /// refuses any future writes/commands, stops flow control, and aborts queued requests.
    pub fn abandon(&mut self) {
        if self.abandoned {
            return;
        }
        self.teardown_it2(true);
        self.abandoned = true;
        self.stop_flow_control();
        self.ground_self();
        self.state = State::Unhooked;
        self.last_activity = None;
    }

    /// Abandons this conductor and all ancestors.
    pub fn abandon_chain(&mut self) {
        self.abandon();
        self.via_parent(Conductor::abandon_chain);
    }

    /// sendKeys (`CD:2203-2225`): keystrokes are high-priority so Control-C and typing cut
    /// ahead of bulk transfers.
    pub fn send_keys(&mut self, data: &[u8]) {
        self.send_keys_with_priority(data, true);
    }

    pub fn send_keys_with_priority(&mut self, data: &[u8], high_priority: bool) {
        if data.is_empty() || self.abandoned {
            return;
        }
        match self.framed_pid {
            Some(pid) => self.send(Command::FramerSend { data: data.to_vec(), pid }, Handler::FireAndForget, high_priority),
            None => self.effects.push(Effect::Keys(data.to_vec())),
        }
    }

    /// The conductor's own bytes as a parent carries them for a child's `write()`
    /// (`CD:3039-3058`: the parent's `sendKeys`).
    fn write_through(&mut self, bytes: Vec<u8>, high_priority: bool) {
        if self.abandoned {
            return;
        }
        if self.frames_keys() {
            self.send_keys_with_priority(&bytes, high_priority);
        } else if self.parent.is_some() {
            self.via_parent(|parent| parent.write_through(bytes, high_priority));
        } else {
            self.effects.push(Effect::Write(bytes));
        }
    }

    /// Whether this conductor's framer is running to read what it sends: framing and not
    /// unhooked (the framer's end is its unhook).
    pub fn frames_keys(&self) -> bool {
        self.framing() && !self.unhooked()
    }

    /// The conductor `hops` parents out (0: this one).
    pub fn ancestor(&self, hops: usize) -> Option<&Conductor> {
        match hops {
            0 => Some(self),
            n => self.parent.as_deref()?.ancestor(n - 1),
        }
    }

    /// The conductor `hops` parents out (0: this one); its effects surface through this one's.
    pub fn ancestor_mut(&mut self, hops: usize) -> Option<&mut Conductor> {
        match hops {
            0 => Some(self),
            n => self.parent.as_deref_mut()?.ancestor_mut(n - 1),
        }
    }

    /// Runs `f` on the parent, if any, and moves what the parent queues meanwhile into this
    /// conductor's queue after its own, so the effects keep the order they were made in.
    pub(crate) fn via_parent(&mut self, f: impl FnOnce(&mut Conductor)) {
        if let Some(parent) = self.parent.as_deref_mut() {
            let before = parent.effects.len();
            f(parent);
            self.effects.extend(parent.effects.drain(before..));
        }
    }

    /// How many parents out the nearest conductor with a running framer is (`frames_keys`),
    /// not counting this one: where a failing setup's own write is sent from, so the bytes
    /// stay queued on a conductor that outlives the abort.
    pub(crate) fn framing_ancestor(&self) -> Option<usize> {
        let mut hops = 1;
        let mut c = self.parent.as_deref();
        while let Some(p) = c {
            if p.frames_keys() {
                return Some(hops);
            }
            hops += 1;
            c = p.parent.as_deref();
        }
        None
    }

    /// write (`CD:3039-3058`): `text` plus `\n`, through the parent when there is one.
    /// `_queueWrites` is not toggled: an `Effect::Write` is never held.
    pub(crate) fn write(&mut self, text: &str) {
        self.write_with_priority(text, false);
    }

    pub(crate) fn write_with_priority(&mut self, text: &str, high_priority: bool) {
        if self.abandoned {
            return;
        }
        let bytes = format!("{text}\n").into_bytes();
        if self.parent.is_some() {
            self.via_parent(|parent| parent.write_through(bytes, high_priority));
        } else {
            self.effects.push(Effect::Write(bytes));
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn unhooked(&self) -> bool {
        self.state == State::Unhooked
    }

    /// Whether `pred` holds for the command in flight or one queued.
    pub(crate) fn has_command(&self, pred: &dyn Fn(&Command) -> bool) -> bool {
        self.in_flight().is_some_and(pred) || self.queue.iter().any(|c| pred(&c.command))
    }

    /// The commands written and not yet ended (a pipeline, first to last), then the queued
    /// ones; `in_flight` is the first of them.
    pub fn pending(&self) -> Vec<&Command> {
        let written: Vec<&Context> = match &self.state {
            State::WillExecute(contexts) => contexts.iter().collect(),
            State::Executing(context, rest) => std::iter::once(context).chain(rest).collect(),
            State::Ground | State::Unhooked | State::Recovery(_) | State::Recovered => Vec::new(),
        };
        written.into_iter().chain(self.queue.iter()).map(|c| &c.command).collect()
    }

    /// The bytes of keystrokes waiting in the queue (not yet written), for a coprocess's flow
    /// control.
    pub fn queued_bytes(&self) -> usize {
        self.queue
            .iter()
            .map(|c| match &c.command {
                Command::FramerSend { data, .. } => data.len(),
                _ => 0,
            })
            .sum()
    }

    /// The command written and not yet ended, for the command timer (Task 9) and tests.
    pub fn in_flight(&self) -> Option<&Command> {
        self.in_flight_context().map(|c| &c.command)
    }

    fn in_flight_context(&self) -> Option<&Context> {
        match &self.state {
            State::WillExecute(contexts) => contexts.first(),
            State::Executing(context, _) => Some(context),
            State::Ground | State::Unhooked | State::Recovery(_) | State::Recovered => None,
        }
    }

    /// Whether Disconnect can end this connection (`e0f077e36`): a framing conductor always
    /// can; an unframed one only during pre-framer `conductor.sh` setup (not after unhook/end,
    /// and not after state restoration).
    pub fn can_quit(&self) -> bool {
        self.framing() || (!self.has_ended && !self.restored)
    }

    /// queueWrites (`CD:656-670`, `caabf13d0`): the session holds its writes while this is true,
    /// transitive only through a framing parent. A parent without a framer passes writes straight
    /// through once unhooked, so it has no say.
    pub fn queue_writes(&self) -> bool {
        !self.unhooked() && self.parent.as_deref().filter(|p| p.framing()).is_none_or(|p| p.queue_writes())
    }

    /// handlesKeystrokes (`CD:700-703`): route writes through `send_keys`.
    pub fn handles_keystrokes(&self) -> bool {
        self.framing() && self.queue_writes()
    }

    /// currentOperationDescription (`CD:3060-3083`), with setenv values hidden.
    pub fn description(&self) -> String {
        match &self.state {
            State::Ground => "waiting".into(),
            State::Executing(context, pending) if pending.is_empty() => shown_description(&context.command),
            State::Executing(context, pending) => format!("{} and {} more", shown_description(&context.command), pending.len()),
            State::WillExecute(contexts) => {
                let first = format!("{} (preparation stage)", shown_description(&contexts[0].command));
                match contexts.len() {
                    1 => first,
                    n => format!("{first} and {} more", n - 1),
                }
            }
            State::Unhooked => "unhooked".into(),
            State::Recovery(_) => "recovering".into(),
            State::Recovered => "recovered".into(),
        }
    }

    /// send (`CD:2802-2846`): enqueue (FIFO among `high_priority`, ahead of normal items);
    /// from ground the command is written at once. During a transition it only enqueues.
    /// Non-high-priority commands are capped so a hostile or runaway sender cannot OOM.
    pub fn send(&mut self, cmd: Command, handler: Handler, high_priority: bool) {
        let context = Context {
            command: cmd,
            handler,
            canceled: false,
            overflow: false,
            file_bytes: 0,
            framed_at_write: false,
            timeout: COMMAND_TIMEOUT,
            high_priority,
            written_at: None,
        };
        if self.abandoned || (self.has_ended && !matches!(context.command, Command::Quit | Command::FramerQuit)) {
            self.update(&context, Partial::Abort);
            return;
        }
        if let Err(context) = self.queue.push_back(context) {
            self.update(&context, Partial::Abort);
            return;
        }
        if self.transition {
            return;
        }
        match self.state {
            State::Ground => self.dequeue(),
            State::WillExecute(_) | State::Executing(..) => self.extend(),
            // Nothing is sent from here until the conductor has resynchronized (`CD:1796`).
            State::Unhooked | State::Recovery(_) | State::Recovered => {}
        }
    }

    /// The cancels of `quit` (`CD:1822-1836`): every queued context and every context of the
    /// pipeline in flight is canceled, the state is ground, and each handler hears
    /// `Canceled` once it is (so a stale reply fires nothing). Written commands are not
    /// recalled; whatever the remote answers to them meets the ground state.
    pub fn cancel_all(&mut self) {
        let mut canceled: Vec<Context> = self.written().cloned().collect();
        canceled.extend(self.queue.drain_all());
        self.remote_git.clear_pending();
        self.state = State::Ground;
        self.in_transition(|c| {
            for context in canceled {
                c.update(&context, Partial::Canceled);
            }
        });
    }

    /// cancelEnqueuedRequests (`CD:2848-2858`): matching queued commands are dropped with
    /// `Partial::Canceled` when their turn comes.
    pub fn cancel_enqueued(&mut self, pred: &dyn Fn(&Command) -> bool) {
        for context in self.queue.iter_mut().filter(|c| pred(&c.command)) {
            context.canceled = true;
        }
    }

    /// dequeue from ground (`CD:2860-2869`): a pipeline of what is queued.
    fn dequeue(&mut self) {
        debug_assert_eq!(self.state, State::Ground);
        self.extend();
    }

    /// The contexts written and not yet ended, first to last.
    fn written(&self) -> impl Iterator<Item = &Context> {
        let (first, rest): (Option<&Context>, &[Context]) = match &self.state {
            State::WillExecute(contexts) => (None, contexts),
            State::Executing(first, rest) => (Some(first), rest),
            State::Ground | State::Unhooked | State::Recovery(_) | State::Recovered => (None, &[]),
        };
        first.into_iter().chain(rest)
    }

    /// The contexts written and not yet ended, then the queued ones.
    pub(crate) fn written_and_queued(&self) -> impl Iterator<Item = &Context> {
        self.written().chain(self.queue.iter())
    }

    /// extendPipeline (`CD:2888-2960`) and takeNextContextPipeline (`CD:2986-3010`): takes
    /// what can ride along behind the state's written pipeline (nothing when a written command
    /// does not pipeline; from ground, the first command whatever it is), while the total size
    /// is under `PIPELINE_BYTES` and each next command pipelines. The taken ones join the
    /// state's pipeline (behind an executing first, which stays executing) before anything is
    /// written, inside the transition guard; canceled contexts are dropped and their handlers
    /// told last, once the state is consistent.
    fn extend(&mut self) {
        if !self.written().all(|c| c.command.supports_pipelining()) {
            return;
        }
        let from_ground = self.written().next().is_none();
        let mut size: usize = self.written().map(|c| c.command.size()).sum();
        let mut pipeline = Vec::new();
        let mut dropped = Vec::new();
        let mut texts = Vec::new();
        while size < PIPELINE_BYTES {
            while self.queue.first().is_some_and(|c| c.canceled) {
                if let Some(c) = self.queue.pop_front() {
                    dropped.push((c, Partial::Canceled));
                }
            }
            let Some(next) = self.queue.first() else { break };
            if !(from_ground && pipeline.is_empty()) && !next.command.supports_pipelining() {
                break;
            }
            let Some(mut context) = self.queue.pop_front() else { break };
            context.framed_at_write = self.framing();
            self.framer_quit_sent |= context.command == Command::FramerQuit;
            let text = encode(&context.command, &self.line_prefix);
            context.timeout = command_timeout(text.len());
            // A stall in ground after it waits COMMAND_TIMEOUT, whatever its size.
            self.last_written = Some(timeout_text(&context.command, COMMAND_TIMEOUT));
            let pipelines = context.command.supports_pipelining();
            if pipelines {
                size += context.command.size();
            }
            pipeline.push(context);
            texts.push(text);
            if !pipelines {
                break;
            }
        }
        if !pipeline.is_empty() {
            let now = self.flow_clock();
            if from_ground {
                self.last_activity = Some(self.now());
            }
            for ctx in &mut pipeline {
                ctx.written_at = Some(now);
            }
            self.in_transition(|c| {
                match &mut c.state {
                    State::WillExecute(contexts) | State::Executing(_, contexts) => contexts.append(&mut pipeline),
                    State::Ground | State::Unhooked | State::Recovery(_) | State::Recovered => c.state = State::WillExecute(pipeline),
                }
                for (text, ctx_hp) in texts.iter().zip(c.written_tail_priorities(texts.len())) {
                    c.write_with_priority(text, ctx_hp);
                }
            });
        }
        for (context, result) in dropped {
            self.update(&context, result);
        }
    }

    /// withPipelineTransition (`CD:2964-2969`): nested transitions restore the flag.
    fn in_transition(&mut self, f: impl FnOnce(&mut Conductor)) {
        let saved = self.transition;
        self.transition = true;
        f(self);
        self.transition = saved;
    }

    /// handleCommandBegin (`CD:2468-2472`): iTerm2 only logs it; Termurion's command clock
    /// restarts. A begin from a deeper framed conductor is its parent's, as a line.
    #[allow(clippy::only_used_in_recursion)] // the id/kind/status mirror iTerm2's signature (it only logs them); kept for parity
    pub fn handle_begin(&mut self, id: &str, depth: i32) {
        if self.abandoned {
            return;
        }
        // A shallower one is an ancestor's too, as in `handle_line`: it must not restart the
        // clock of a shim that waits.
        if (depth != self.depth && self.framing()) || depth < self.depth {
            self.via_parent(|parent| parent.handle_begin(id, depth));
            return;
        }
        if self.in_flight().is_some() {
            self.last_activity = Some(self.now());
        }
    }

    /// handle(line:depth:) (`CD:2413-2433`).
    pub fn handle_line(&mut self, line: &str, depth: i32) {
        if self.abandoned {
            return;
        }
        // A shallower depth is an ancestor's even when this one does not frame yet, as while it
        // is being recovered: the parser only goes deeper below a framing conductor (ad80b196b).
        if (depth != self.depth && self.framing()) || depth < self.depth {
            self.via_parent(|parent| parent.handle_line(line, depth));
            return;
        }
        match std::mem::replace(&mut self.state, State::Ground) {
            State::WillExecute(mut contexts) => {
                let first = contexts.remove(0);
                self.state = State::Executing(first, contexts);
            }
            executing @ State::Executing(..) => self.state = executing,
            // Ground and unhooked tolerate stray input.
            other => {
                self.state = other;
                return;
            }
        }
        self.last_activity = Some(self.now());
        #[cfg(test)]
        if let State::Executing(context, _) = &self.state {
            self.updates.push((context.command.clone(), Partial::Line(line.to_string()), self.state.clone()));
        }
        self.collect_line(line);
    }

    /// handleCommandEnd (`CD:2475-2537`): `kind` is "f" for framer.py, "r" for conductor.sh.
    #[allow(clippy::only_used_in_recursion)] // the id/kind/status mirror iTerm2's signature (it only logs them); kept for parity
    pub fn handle_end(&mut self, id: &str, kind: &str, status: u8, depth: i32) {
        if self.abandoned {
            return;
        }
        let expect_framing = self.framing() || matches!(&self.state, State::Executing(c, _) if c.command.is_framer());
        if (!expect_framing && kind == "f") || (self.framing() && depth != self.depth) || depth < self.depth {
            self.via_parent(|parent| parent.handle_end(id, kind, status, depth));
            return;
        }
        let (context, pending) = match &self.state {
            State::WillExecute(contexts) => (contexts[0].clone(), contexts[1..].to_vec()),
            State::Executing(context, pending) => (context.clone(), pending.clone()),
            // Ground and unhooked tolerate stray input, and so do the recovery states: that is
            // how a restored session gets back on its feet (`CD:2494-2498`).
            State::Ground | State::Unhooked | State::Recovery(_) | State::Recovered => return,
        };
        // Before the handler, so a failure it causes clears the clock.
        self.last_activity = Some(self.now());
        // A handler may answer "not mine" (a stale end while waiting for a reset code): the
        // state is then left as it was (`CD:2186-2197`, `CD:2517-2519`).
        let mut ignore = false;
        self.in_transition(|c| ignore = c.update(&context, Partial::End(status)));
        if ignore {
            return;
        }
        self.flow_command_did_end(&context);
        if pending.is_empty() {
            self.state = State::Ground;
            self.dequeue();
        } else {
            // amendPipeline: what was behind is still written; more may ride along.
            self.state = State::WillExecute(pending);
            self.extend();
        }
    }

    /// handleUnhook (`CD:2435-2466`): the in-flight and queued contexts are taken, the
    /// state is set, and only then their handlers hear `Abort`.
    pub fn handle_unhook(&mut self) {
        self.has_ended = true;
        self.flow_may_be_on = false;
        self.teardown_it2(true);
        self.stop_flow_control();
        let mut aborted: Vec<Context> = match std::mem::replace(&mut self.state, State::Unhooked) {
            State::WillExecute(mut contexts) => vec![contexts.remove(0)],
            State::Executing(context, _) => vec![context],
            State::Ground | State::Unhooked | State::Recovery(_) | State::Recovered => Vec::new(),
        };
        aborted.extend(self.queue.drain_all());
        for context in aborted {
            self.update(&context, Partial::Abort);
        }
        self.state = State::Unhooked;
    }

    /// forceReturnToGroundState (`CD:3085-3093`): ground, the queue aborted (the in-flight
    /// command is dropped unheard), then the parent's. The handlers run in a transition and
    /// the queue is cleared after them, so what an abort handler sends (CheckForPython's
    /// login shell) is dropped too, never written after the failure. An unhooked conductor
    /// stays unhooked (iTerm2 bug B17 fixed): iTerm2 grounds every parent, so a failed
    /// nested setup makes the unhooked level 1 parent hold typing forever.
    pub fn force_ground(&mut self) {
        self.ground_self();
        self.via_parent(Conductor::force_ground);
    }

    /// `force_ground` without the parents: what `reset` needs (the parent has just sent its own
    /// reset, which grounding it again would drop with everything queued behind it).
    pub(crate) fn ground_self(&mut self) {
        // A clock fetch, a file request, or flow negotiation that was written is still owed its
        // abort cleanup (P5), though other written commands are dropped unheard.
        let mut aborted: Vec<Context> = self
            .written()
            .filter(|c| {
                matches!(
                    c.handler,
                    Handler::Ephemeral(..)
                        | Handler::File { .. }
                        | Handler::FlowOn { .. }
                        | Handler::FlowGrant { .. }
                        | Handler::FramerPaneStart { .. }
                        | Handler::FramerPanes(..)
                )
            })
            .cloned()
            .collect();
        if !self.unhooked() {
            self.state = State::Ground;
        }
        aborted.extend(self.queue.drain_all());
        self.in_transition(|c| {
            for context in aborted {
                c.update(&context, Partial::Abort);
            }
        });
        self.queue.clear();
    }

    /// Tells every written and queued file request it is over (-1), without touching anything
    /// else: a conductor that leaves its pane (popped, unhooked) is never read again, so what
    /// it still owes is answered here (P5).
    pub fn abort_files(&mut self) {
        let mut owed: Vec<Context> = self.written_and_queued().filter(|c| matches!(c.handler, Handler::File { .. })).cloned().collect();
        self.queue.retain(|c| !matches!(c.handler, Handler::File { .. }));
        // A written one is told once: its handler is no longer a file handler.
        let written_ids: Vec<u64> = owed.iter().filter_map(|c| if let Handler::File { id, .. } = &c.handler { Some(*id) } else { None }).collect();
        for context in owed.drain(..) {
            self.update(&context, Partial::Abort);
        }
        match &mut self.state {
            State::WillExecute(contexts) => contexts.iter_mut().for_each(|c| silence_file(c, &written_ids)),
            State::Executing(first, rest) => std::iter::once(first).chain(rest.iter_mut()).for_each(|c| silence_file(c, &written_ids)),
            _ => {}
        }
    }

    /// fail (`CD:3095-3103`): back to ground, then the raw `exec_login_shell` line through
    /// the session (outside `write()`, so it is held like typing; without the line prefix,
    /// base64 or the blank line conductor.sh needs: iTerm2 bug B3, kept), then the abort.
    pub fn fail(&mut self, reason: &str) {
        if self.abandoned {
            return;
        }
        self.has_ended = true;
        self.flow_may_be_on = false;
        self.teardown_it2(true);
        self.stop_flow_control();
        self.failed = true;
        self.force_ground();
        // Nothing more is expected of a failed conductor: no deadline, one abort.
        self.last_activity = None;
        // A framed one leaves the connected hosts first (`CD:3095-3103`).
        if self.framing() {
            self.effects.push(Effect::Deregistered { guid: self.guid.clone() });
        }
        let line = format!("{LINE_SAFETY}{}\n", Command::ExecLoginShell(Vec::new()).string_value());
        self.effects.push(Effect::SessionWrite(line.into_bytes()));
        self.effects.push(Effect::Abort(reason.to_string()));
    }

    pub(crate) fn now(&self) -> Instant {
        self.fake_now.unwrap_or_else(Instant::now)
    }

    /// When `tick` fails the conductor if nothing happens first: the in-flight command's
    /// last activity plus its timeout (`command_timeout`) when it is timed; in ground, the
    /// last activity plus `COMMAND_TIMEOUT` while the conductor does not frame (iTerm2 bugs B5
    /// and B6: a setup stalled there holds typing, or its hook swallows output, forever);
    /// else none.
    pub fn deadline(&self) -> Option<Instant> {
        let timeout = match &self.state {
            State::WillExecute(_) | State::Executing(..) => self.in_flight_context().filter(|c| c.timed()).map(|c| c.timeout),
            // A nested setup under an unhooked parent holds no writes, but the pane's DCS hook
            // still takes its output (final review Minor 1): it is timed as well.
            State::Ground => (!self.framing()).then_some(COMMAND_TIMEOUT),
            // Termurion's: a remote that begins a recovery and stops is failed, not waited on.
            State::Recovery(_) => Some(COMMAND_TIMEOUT),
            State::Unhooked | State::Recovered => None,
        };
        self.last_activity.zip(timeout).and_then(|(t, timeout)| due_at(t, timeout))
    }

    /// The command timer: at or past the deadline, setup fails with the timeout text of the
    /// command in flight, or in ground of the last command written. A pre-framer command's
    /// late `end` would otherwise be credited to the next command.
    pub fn tick(&mut self, now: Instant) {
        if !self.deadline().is_some_and(|due| now >= due) {
            return;
        }
        let reason = match self.in_flight_context() {
            Some(context) => timeout_text(&context.command, context.timeout),
            None if matches!(self.state, State::Recovery(_)) => RECOVERY_TIMEOUT.to_string(),
            None => self.last_written.clone().unwrap_or_default(),
        };
        self.fail(&reason);
    }

    /// The in-flight command's reply line, kept in place by its handler (iTerm2's StringArray
    /// is a reference), up to the handler's limit; past it the step fails.
    fn collect_line(&mut self, line: &str) {
        let State::Executing(context, _) = &mut self.state else { return };
        if let Handler::RunRemote(purpose) = &context.handler {
            let (purpose, command) = (purpose.clone(), context.command.clone());
            self.add_background_job(line, command, purpose);
            return;
        }
        let (lines, (max_bytes, max_lines)) = match &mut context.handler {
            Handler::GetShell(lines) => (lines, GETSHELL_LIMIT),
            Handler::CheckForPython(lines) => (lines, PYTHON_LIMIT),
            Handler::FramerLogin(lines) | Handler::Jump(lines) => (lines, LOGIN_LIMIT),
            // Lines that pile up past the limit are dropped: a reply that never holds the code
            // is ignored anyway, and must not grow without end.
            Handler::Reset { lines, .. } => {
                let kept: usize = lines.iter().map(String::len).sum();
                if lines.len() < LOGIN_LIMIT.1 && kept + line.len() <= LOGIN_LIMIT.0 {
                    lines.push(line.to_string());
                }
                return;
            }
            // A reply past the limit is dropped, not a reason to fail the connection: what
            // was kept then reads as an invalid reply.
            Handler::Ephemeral(_, lines) | Handler::FlowOn { lines, .. } | Handler::FramerPaneStart { lines, .. } | Handler::FramerPanes(lines) => {
                let kept: usize = lines.iter().map(String::len).sum();
                if lines.len() < LOGIN_LIMIT.1 && kept + line.len() <= LOGIN_LIMIT.0 {
                    lines.push(line.to_string());
                }
                return;
            }
            // A reply past its cap fails THAT request (P8), not the connection: what was kept is
            // dropped and the end says so.
            Handler::File { lines, .. } => {
                if context.overflow {
                    return;
                }
                let (max_bytes, max_lines) = match &context.command {
                    Command::FramerFile(sub) if sub.pipelines() => (crate::ssh_files::FETCH_REPLY_MAX, crate::ssh_files::FILE_REPLY_LINES),
                    _ => (crate::ssh_files::FILE_REPLY_MAX, crate::ssh_files::FILE_REPLY_LINES),
                };
                if crate::ssh_files::reply_fits(context.file_bytes, lines.len(), line.len(), max_bytes, max_lines) {
                    context.file_bytes += line.len();
                    lines.push(line.to_string());
                } else {
                    context.file_bytes = 0;
                    lines.clear();
                    lines.shrink_to_fit();
                    context.overflow = true;
                }
                return;
            }
            // Only the first line is the value; a value past the limit is not kept (F13).
            Handler::Getenv(_, first) => {
                if first.is_none() {
                    *first = Some((line.len() <= REPLY_MAX).then(|| line.to_string()));
                }
                return;
            }
            _ => return,
        };
        let kept: usize = lines.iter().map(String::len).sum();
        if lines.len() < max_lines && kept + line.len() <= max_bytes {
            lines.push(line.to_string());
            return;
        }
        let reason = reply_too_long(&context.command);
        self.fail(&reason);
    }

    /// update(executionContext:result:) (`CD:2106-2396`) for the 14b handlers. True when the
    /// end is not this command's and must be ignored (`IgnoreCommandError`, `CD:2186-2197`).
    fn update(&mut self, context: &Context, result: Partial) -> bool {
        #[cfg(test)]
        self.updates.push((context.command.clone(), result.clone(), self.state.clone()));
        let status = match result {
            Partial::End(status) => status,
            // Lines are kept by `collect_line`, never through a copy of the context.
            Partial::Line(_) => return false,
            Partial::Abort | Partial::Canceled => {
                if matches!(context.handler, Handler::CheckForPython(_)) {
                    self.exec_login_shell();
                }
                self.time_offset_lost(&context.handler);
                if let Handler::File { id, .. } = &context.handler {
                    self.effects.push(Effect::FileDone { id: *id, content: String::new(), status: -1 });
                }
                if let Handler::FlowOn { retries_left, .. } = &context.handler {
                    if result == Partial::Canceled {
                        self.flow_on_did_cancel();
                    } else {
                        self.flow_on_did_abort(*retries_left);
                    }
                }
                if let Handler::FlowGrant { child_depth } = &context.handler {
                    self.effects.push(Effect::FlowGrantLost { depth: *child_depth });
                }
                if matches!(context.handler, Handler::IT2Listen) {
                    self.it2_proxy.listen_succeeded = false;
                }
                if let Handler::FramerPaneStart { token, .. } = &context.handler {
                    self.effects.push(Effect::FramerPaneStarted {
                        token: *token,
                        guid: self.guid.clone(),
                        pid: Err("pane launch aborted".into()),
                    });
                }
                if let Handler::FramerPanes(_) = &context.handler {
                    self.effects.push(Effect::FramerPanesList {
                        guid: self.guid.clone(),
                        pids: Vec::new(),
                    });
                }
                return false;
            }
        };
        match &context.handler {
            Handler::FireAndForget => {}
            Handler::FailIfNonzero => {
                if status != 0 {
                    self.fail(&unexpected_status(&context.command, status));
                }
            }
            Handler::NonFramerLogin => {
                if status == 0 {
                    self.effects.push(Effect::SendInitialText);
                } else {
                    self.fail(&unexpected_status(&context.command, status));
                }
            }
            Handler::WriteOnSuccess(code) => {
                if status == 0 {
                    self.write(&format!("{code}\nEOF\n"));
                } else {
                    self.fail(&python_status(status));
                }
            }
            // A non-zero status stalls setup with nothing queued (iTerm2 bug B6, kept;
            // unreachable because conductor.sh always reports 0, B1).
            Handler::GetShell(lines) => {
                if status == 0 {
                    self.did_get_shell(lines);
                }
            }
            Handler::CheckForPython(lines) => self.did_check_for_python(lines, status),
            Handler::RunRemote(_) => {}
            Handler::FramerLogin(lines) | Handler::Jump(lines) => self.finalize_framing(status, lines),
            Handler::Getenv(name, first) => {
                if let Some(Some(line)) = first {
                    self.environment_variables.insert(name.clone(), line.clone());
                }
            }
            Handler::Ephemeral(purpose, lines) => self.finish_ephemeral(purpose, lines, status),
            Handler::Reset { code, lines } => return !lines.contains(code),
            Handler::File { id, lines } => {
                let (content, status) = if context.overflow { (String::new(), crate::ssh_files::OVERRUN_STATUS) } else { (lines.concat(), i32::from(status)) };
                self.effects.push(Effect::FileDone { id: *id, content, status });
            }
            Handler::FlowOn { version, retries_left, lines } => {
                self.flow_on_did_reply(status, lines, *version, *retries_left);
            }
            Handler::FlowGrant { .. } => {}
            Handler::IT2Listen => {
                self.it2_proxy.listen_succeeded = status == 0;
                self.effects.push(Effect::StateChanged);
            }
            Handler::It2GrantWrite(grant) => {
                if status == 0 {
                    self.effects.push(Effect::It2GrantMinted { guid: self.guid.clone(), grant: grant.clone() });
                }
            }
            Handler::FramerPaneStart { token, lines } => {
                let text = lines.concat();
                let parsed = if status == 0 {
                    text.trim().parse::<i32>().map_err(|_| format!("invalid pane pid: {text}"))
                } else {
                    Err(if text.trim().is_empty() { format!("pane exited with status {status}") } else { text.trim().to_string() })
                };
                if let Ok(pid) = parsed {
                    self.framer_panes.insert(pid);
                    self.flow_pane_did_start(pid);
                    self.register_tracked_pid(pid);
                }
                self.effects.push(Effect::FramerPaneStarted {
                    token: *token,
                    guid: self.guid.clone(),
                    pid: parsed,
                });
            }
            Handler::FramerPanes(lines) => {
                let pids = if status == 0 {
                    lines.concat().split_whitespace().filter_map(|s| s.parse::<i32>().ok()).collect()
                } else {
                    Vec::new()
                };
                self.effects.push(Effect::FramerPanesList {
                    guid: self.guid.clone(),
                    pids,
                });
            }
        }
        false
    }

    fn written_tail_priorities(&self, count: usize) -> Vec<bool> {
        let slice = match &self.state {
            State::WillExecute(contexts) => &contexts[contexts.len().saturating_sub(count)..],
            State::Executing(_, rest) => &rest[rest.len().saturating_sub(count)..],
            _ => return vec![false; count],
        };
        slice.iter().map(|c| c.high_priority).collect()
    }

    pub(crate) fn flow_clock(&self) -> f64 {
        self.flow_clock_fn.as_ref().map_or_else(|| crate::ssh_clock::monotonic(self.now()), |f| f())
    }

    /// Telemetry snapshot of this conductor's flow controller for Task 6 (`FlowControlMonitor`).
    pub fn flow_telemetry(&self, now: f64) -> ConductorFlowTelemetry {
        let id = self.identity();
        ConductorFlowTelemetry {
            depth: self.depth,
            guid: self.guid.clone(),
            host: id.hostname.clone(),
            name: id.compact(&crate::ssh_args::local_user()),
            framing: self.framing(),
            flow_control_available: self.setup.flow_control_available,
            flow_on_pending: self.flow_on_pending,
            flow_version: self.flow_version,
            flow_clock_name: self.flow_clock_name.clone(),
            flow_off_reason: self.flow_off_reason,
            round_trips: self.flow_round_trips.iter().copied().collect(),
            snapshot: self.flow_controller.as_ref().map(|fc| fc.snapshot(now)),
        }
    }

    /// Flow telemetry across the chain, outermost conductor first (`Task 6`).
    pub fn chain_flow_telemetry(&self, now: f64) -> Vec<ConductorFlowTelemetry> {
        let mut out = self.parent.as_deref().map(|p| p.chain_flow_telemetry(now)).unwrap_or_default();
        out.push(self.flow_telemetry(now));
        out
    }
}

/// A written file request that has been told it is over hears nothing more: its handler
/// becomes one that does nothing.
fn silence_file(context: &mut Context, told: &[u64]) {
    if matches!(&context.handler, Handler::File { id, .. } if told.contains(id)) {
        context.handler = Handler::FireAndForget;
    }
}

/// The most a restored conductor's JSON may hold (Termurion's): the state file is read as
/// untrusted, and one conductor's saved strings are each a few KiB at most.
pub const JSON_MAX: usize = 1024 * 1024;

/// The most conductors one saved chain may hold (a chain deeper than the hooks nest is not one
/// Termurion saved).
const CHAIN_MAX: usize = 16;

/// A saved id (a dcs id, a client unique id) is a token, not a document.
const SAVED_ID_MAX: usize = 256;

/// A conductor's restorable state (`RestorableState`, `CD:100-225`) as JSON: identity and ids,
/// the framed pid, what the remote told us, and the chain above it. Never the environment
/// values, the modified variables or the Files to Copy (F26: they may be secrets, and a
/// restored conductor is past setup), nor the state and queue (iTerm2 writes ground and an
/// empty queue, `CD:212-213`); the depth and guid are made again.
fn default_inject() -> bool {
    true
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    sshargs: String,
    bool_args: String,
    dcs_id: String,
    client_unique_id: String,
    initial_directory: Option<String>,
    #[serde(default = "default_inject")]
    inject: bool,
    parsed: ParsedArgs,
    // Never `claim`: a state file can be edited, so a restored conductor is unvouched
    // (ruling) and builds no local command. An old file's field is ignored.
    framed_pid: Option<i32>,
    home_directory: Option<String>,
    shell: Option<String>,
    uname: Option<String>,
    discovered_hostname: Option<String>,
    framer_version: Option<u8>,
    #[serde(default)]
    flow_may_be_on: bool,
    #[serde(default)]
    it2_nonce: Option<String>,
    #[serde(default)]
    it2_socket_path: Option<String>,
    #[serde(default)]
    it2_py_path: Option<String>,
    #[serde(default)]
    it2_authorized: Option<bool>,
    // Only keeps the explanation from showing twice.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    told_unreachable: bool,
    parent: Option<Box<Saved>>,
}

impl Saved {
    /// Whether every value is one Termurion would have saved: text of a sane size with no control
    /// characters, ids that are short, a pid that names a process.
    fn sane(&self) -> bool {
        let text = |s: &str| s.len() <= crate::ssh_recovery::VALUE_MAX && !s.chars().any(char::is_control);
        let opt = |s: &Option<String>| s.as_deref().is_none_or(text);
        let id = |s: &str| s.len() <= SAVED_ID_MAX && !s.chars().any(char::is_control);
        let p = &self.parsed;
        text(&self.sshargs)
            && text(&self.bool_args)
            && id(&self.dcs_id)
            && id(&self.client_unique_id)
            && opt(&self.initial_directory)
            && opt(&self.home_directory)
            && opt(&self.shell)
            && opt(&self.uname)
            && opt(&self.discovered_hostname)
            && opt(&self.it2_nonce)
            && opt(&self.it2_socket_path)
            && opt(&self.it2_py_path)
            && self.framed_pid.is_none_or(|pid| pid > 0)
            && text(&p.host)
            && text(&p.hostname)
            && opt(&p.username)
            && opt(&p.login_name)
            && opt(&p.port_param)
            && p.command_args.len() <= 1024
            && p.command_args.iter().all(|a| text(a))
    }

    /// The conductor, its chain first. None when any of it is not sane or the chain is too long.
    fn build(self, links: usize) -> Option<Conductor> {
        if links >= CHAIN_MAX || !self.sane() {
            return None;
        }
        let parent = match self.parent {
            Some(p) => Some(Box::new(p.build(links + 1)?)),
            None => None,
        };
        let setup = Setup {
            sshargs: self.sshargs,
            bool_args: self.bool_args,
            dcs_id: self.dcs_id,
            client_unique_id: self.client_unique_id,
            initial_directory: self.initial_directory,
            inject: self.inject,
            parsed: self.parsed,
            ..Setup::default()
        };
        let mut c = Conductor::new(setup, parent, "");
        c.restored = true;
        c.claim_lost = true;
        c.told_unreachable = self.told_unreachable;
        // Its remote code predates the prefix, so it has none (`CD:484-496`).
        c.line_prefix = String::new();
        c.framed_pid = self.framed_pid;
        c.home_directory = self.home_directory;
        c.shell = self.shell;
        c.uname = self.uname;
        c.discovered_hostname = self.discovered_hostname;
        c.framer_version = self.framer_version;
        c.flow_may_be_on = self.flow_may_be_on;
        c.it2_proxy = crate::conductor_it2::IT2ProxyState {
            nonce: self.it2_nonce,
            socket_path: self.it2_socket_path,
            py_path: self.it2_py_path,
            authorized: self.it2_authorized,
            listen_succeeded: false,
            auth_pending: false,
        };
        // Not waiting to resynchronize: iTerm2 sets that only for a recovery (`CD:593`,
        // `CD:1791`), and `did_resynchronize` clears only the innermost.
        Some(c)
    }
}

impl Conductor {
    fn to_saved(&self) -> Saved {
        Saved {
            sshargs: self.setup.sshargs.clone(),
            bool_args: self.setup.bool_args.clone(),
            dcs_id: self.setup.dcs_id.clone(),
            client_unique_id: self.setup.client_unique_id.clone(),
            initial_directory: self.setup.initial_directory.clone(),
            inject: self.setup.inject,
            parsed: self.setup.parsed.clone(),
            framed_pid: self.framed_pid,
            home_directory: self.home_directory.clone(),
            shell: self.shell.clone(),
            uname: self.uname.clone(),
            discovered_hostname: self.discovered_hostname.clone(),
            framer_version: self.framer_version,
            flow_may_be_on: self.flow_may_be_on,
            it2_nonce: self.it2_proxy.nonce.clone(),
            it2_socket_path: self.it2_proxy.socket_path.clone(),
            it2_py_path: self.it2_proxy.py_path.clone(),
            it2_authorized: self.it2_proxy.authorized,
            told_unreachable: self.told_unreachable,
            parent: self.parent.as_ref().map(|p| Box::new(p.to_saved())),
        }
    }

    /// The restorable state as JSON (`CD:227-260`): this conductor and the chain above it.
    pub fn json(&self) -> String {
        serde_json::to_string(&self.to_saved()).unwrap_or_default()
    }

    /// A conductor from its saved JSON (`newConductorWithJSON`, `CD:262-300`): state ground, an
    /// empty queue and line prefix, a fresh guid, waiting to resynchronize. The text is
    /// untrusted: anything of the wrong shape or size gives None.
    pub fn from_json(s: &str) -> Option<Conductor> {
        if s.len() > JSON_MAX {
            return None;
        }
        serde_json::from_str::<Saved>(s).ok()?.build(0)
    }

    /// The parser tree of the chain down to this conductor (`CD:1551-1572`).
    pub fn tree(&self) -> Tree {
        crate::ssh_recovery::chain_tree(&self.links())
    }

    /// Each conductor's framed pid and dcs id, outermost first.
    fn links(&self) -> Vec<(Option<i32>, String)> {
        let mut links = self.parent.as_ref().map(|p| p.links()).unwrap_or_default();
        links.push((self.framed_pid, self.setup.dcs_id.clone()));
        links
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;
    use Command::Cd;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn pre_framer() -> Vec<Command> {
        vec![
            Command::ExecLoginShell(vec![]),
            Command::ExecLoginShell(s(&["a", "b"])),
            Command::Setenv { key: "FOO".into(), value: "bar".into() },
            Command::Run("ls -l".into()),
            Command::RunPython("print(1)".into()),
            Command::Shell("x".into()),
            Command::PythonVersion,
            Command::GetShell,
            Command::Write { data: vec![1, 2, 3], dest: "/$HOME/x".into() },
            Command::Cd("/tmp".into()),
            Command::Quit,
            Command::Eval("ZWNobw==".into()),
        ]
    }

    fn framer() -> Vec<Command> {
        vec![
            Command::FramerRun("uname -s".into()),
            Command::FramerLogin { cwd: "$HOME".into(), args: s(&["top", "-d"]) },
            Command::FramerEval("echo".into()),
            Command::FramerSend { data: b"ls\r".to_vec(), pid: 4242 },
            Command::FramerKill(7),
            Command::FramerQuit,
            Command::FramerRegister(4242),
            Command::FramerDeregister(4242),
            Command::FramerPoll,
            Command::FramerReset1,
            Command::FramerReset2("C0DE".into()),
            Command::FramerAutopoll,
            Command::FramerSave(vec![("dcsID".into(), "D0".into()), ("sshargs".into(), "h".into())]),
            Command::FramerGetenv("PATH".into()),
            Command::FramerExecPythonStatements("x=1".into()),
        ]
    }

    /// iTerm2 254b69486 `lineSafetyPrefix`; a restored conductor's remote code predates it.
    #[test]
    fn conductor_command_lines_start_with_ctrl_c_ctrl_u_and_the_uuid() {
        let c = Conductor::new(Setup::default(), None, "PFX");
        assert_eq!(c.line_prefix(), "\u{3}\u{15}PFX");
        let line = encode(&Command::GetShell, c.line_prefix());
        assert!(line.starts_with("\u{3}\u{15}PFX"), "{line:?}");
        let restored = Conductor::from_json(&c.json()).expect("restores");
        assert_eq!(restored.line_prefix(), "");
    }

    #[test]
    fn commands_follow_iterm2() {
        let pre: Vec<String> = pre_framer().iter().map(Command::string_value).collect();
        assert_eq!(
            pre,
            [
                "exec_login_shell",
                "exec_login_shell\na\nb",
                "setenv FOO bar",
                "run ls -l",
                "runpython",
                "shell x",
                "pythonversion",
                "getshell",
                "write AQID /$HOME/x",
                "cd /tmp",
                "quit",
                "eval ZWNobw==",
            ]
        );
        let framed: Vec<String> = framer().iter().map(Command::string_value).collect();
        assert_eq!(
            framed,
            [
                "run\nuname -s",
                "login\n$HOME\ntop\n-d",
                "eval\nZWNobw==",
                "send\n4242\nbHMN",
                "kill\n7",
                "quit",
                "register\n4242",
                "deregister\n4242",
                "poll",
                "reset",
                "reset2\nC0DE",
                "autopoll",
                "save\ndcsID=D0\nsshargs=h",
                "getenv\nPATH",
                "runpy\neD0x",
            ]
        );
        assert_eq!(pre_framer().len(), 12, "eleven variants, ExecLoginShell twice");
        for c in pre_framer() {
            assert!(!c.is_framer(), "{c:?}");
        }
        for c in framer() {
            assert!(c.is_framer(), "{c:?}");
        }
        for c in pre_framer().into_iter().chain(framer()) {
            assert!(!c.streams(), "{c:?}");
        }

        let mut framer_descriptions: Vec<String> = framer().iter().map(Command::description).collect();
        framer_descriptions[3] = Command::FramerSend { data: b"ls".to_vec(), pid: 4242 }.description();
        assert_eq!(
            framer_descriptions,
            [
                "run \u{201c}uname -s\u{201d}",
                "login cwd=$HOME args=[\"top\", \"-d\"]",
                "eval",
                "send \u{201c}ls\u{201d} to 4242",
                "kill 7",
                "quit",
                "register 4242",
                "deregister 4242",
                "poll",
                "reset",
                "reset2 C0DE",
                "autopoll",
                "save dcsID, sshargs",
                "getenv PATH",
                "exec python statements x=1",
            ]
        );
        let pre: Vec<String> = pre_framer().iter().skip(1).map(Command::description).collect();
        assert_eq!(
            pre,
            [
                "starting login shell with args a b",
                "setting FOO=bar",
                "running \u{201c}ls -l\u{201d}",
                "running Python code",
                "running in shell \u{201c}x\u{201d}",
                "running pythonversion",
                "getshell",
                "copying files to /$HOME/x",
                "changing directory to /tmp",
                "quitting",
                "evaling",
            ]
        );
        assert_eq!(Command::ExecLoginShell(vec![]).description(), "starting login shell with args ");
    }

    #[test]
    fn semi_verbose_follows_iterm2() {
        let send = |data: &[u8]| Command::FramerSend { data: data.to_vec(), pid: 1 }.description();
        assert_eq!(send(b"ls\r"), "send \u{201c}ls\\r\u{201d} to 1");
        assert_eq!(send(b"a\\b\t\n\x01"), "send \u{201c}a\\\\b\\t\\n\\x0001\u{201d} to 1");
        assert_eq!(send(b""), "send \u{201c}\u{201d} to 1");
        assert_eq!(send(&[0xff, 0x00, 0x7f]), "send ff007f to 1", "not UTF-8: hex");
        let long: Vec<u8> = (b'a'..=b'z').chain(b'A'..=b'J').collect();
        assert_eq!(long.len(), 36);
        assert_eq!(send(&long), "send \u{201c}abcdefghijklmnop\u{201d}\u{2026}\u{201c}uvwxyzABCDEFGHIJ\u{201d} to 1");
        let exactly = &long[..32];
        assert_eq!(send(exactly), format!("send \u{201c}{}\u{201d} to 1", std::str::from_utf8(exactly).unwrap()));
        // A 16-byte half that cuts a character in two is hex.
        let mut split = vec![b'x'; 15];
        split.extend("\u{e9}".as_bytes());
        split.extend(vec![b'y'; 17]);
        assert_eq!(send(&split), format!("send {}c3\u{2026}\u{201c}{}\u{201d} to 1", "78".repeat(15), "y".repeat(16)));

        let login = |args: &[&str]| Command::FramerLogin { cwd: "/".into(), args: s(args) }.description();
        assert_eq!(login(&[]), "login cwd=/ args=[]");
        assert_eq!(login(&["it's", "a\"b", "c\\d", "\t\n\r\0", "\u{1}\u{7f}", "\u{e9}"]), "login cwd=/ args=[\"it\\'s\", \"a\\\"b\", \"c\\\\d\", \"\\t\\n\\r\\0\", \"\\u{01}\\u{7F}\", \"\u{e9}\"]");
    }

    #[test]
    fn bash_escape_follows_iterm2() {
        for plain in ["abc", "/home/u/.iterm2", ""] {
            assert_eq!(bash_escape(plain), plain);
        }
        assert_eq!(bash_escape("x y"), "$'x y'");
        assert_eq!(bash_escape("a=b"), "$'a=b'");
        assert_eq!(bash_escape("~"), "$'~'");
        assert_eq!(bash_escape("it's"), "$'it\\x27s'");
        assert_eq!(bash_escape("a\\b"), "$'a\\\\b'");
        assert_eq!(bash_escape("a\nb"), "$'a\\nb'");
        assert_eq!(bash_escape("a\rb"), "$'a\\rb'");
        // A tab is escapable but stays itself inside the quotes (NS:3251-3287 replaces only CR and LF).
        assert_eq!(bash_escape("a\tb"), "$'a\tb'");
        assert_eq!(bash_escape("\u{e9}"), "\u{e9}");
        assert_eq!(Command::Setenv { key: "A".into(), value: "x y".into() }.string_value(), "setenv A $'x y'");
    }

    #[test]
    fn encoding_follows_iterm2() {
        let p = "\u{3}ABC";
        assert_eq!(encode(&Command::GetShell, p), "\u{3}ABCZ2V0c2hlbGw=\n");
        assert_eq!(encode(&Command::ExecLoginShell(s(&["x"])), p), "\u{3}ABCZXhlY19sb2dpbl9zaGVsbA==\neA==\n");

        // "write " + 216 base64 characters + " /x" is 225 characters, 300 in base64.
        let write = Command::Write { data: vec![7; 162], dest: "/x".into() };
        assert_eq!(write.string_value().len(), 225);
        let out = encode(&write, p);
        let lines: Vec<&str> = out.strip_suffix('\n').unwrap().split('\n').collect();
        assert_eq!(lines.len(), 3);
        for line in &lines {
            assert!(line.starts_with(p), "{line}");
            assert!(!line.ends_with('\\'), "{line}");
        }
        assert_eq!(lines.iter().map(|l| l.len() - p.len()).collect::<Vec<_>>(), [128, 128, 44]);
        assert_eq!(lines.iter().map(|l| &l[p.len()..]).collect::<String>(), b64(write.string_value().as_bytes()));

        let setenv = Command::Setenv { key: "A".into(), value: "x\ny".into() };
        assert_eq!(encode(&setenv, p), format!("{p}{}\n", b64(b"setenv A $'x\\ny'")));

        assert_eq!(encode(&Command::FramerSend { data: b"ls\r".to_vec(), pid: 4242 }, p), "\x03\x15c2VuZA==\n\x03\x15NDI0Mg==\n\x03\x15YkhNTg==\n");
        let runpy = Command::FramerExecPythonStatements("a".repeat(200));
        let out = encode(&runpy, p);
        let body = out.strip_suffix('\n').unwrap();
        // arg 0 ("runpy") is its own chunk without continuation; arg 1 (360 chars) is 3 chunks
        // (128 + `\`, 128 + `\`, 104).
        let lines: Vec<&str> = body.split('\n').map(|l| l.strip_prefix("\u{3}\u{15}").expect("every chunk")).collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "cnVucHk=");
        assert_eq!((lines[1].len(), lines[2].len(), lines[3].len()), (129, 129, 104));
        assert!(lines[1].ends_with('\\') && lines[2].ends_with('\\') && !lines[3].contains('\\'));
        let arg1_text = format!("{}{}{}", lines[1].strip_suffix('\\').unwrap(), lines[2].strip_suffix('\\').unwrap(), lines[3]);
        assert_eq!(arg1_text, b64(b64(&[b'a'; 200]).as_bytes()));
        assert!(!body.contains(p));
    }

    #[test]
    fn long_commands_are_sent_whole() {
        let multi = Command::FramerRun(format!("echo 1\n{}", "x".repeat(220)));
        assert_eq!(multi.wire_arguments(), vec!["run".to_string(), format!("echo 1\n{}", "x".repeat(220))]);
        let encoded = encode(&multi, "");
        let lines: Vec<&str> = encoded.strip_suffix('\n').unwrap().split('\n').map(|l| l.strip_prefix("\u{3}\u{15}").expect("every chunk")).collect();
        // Arg 0 is "cnVu", arg 1 is 304 base64 chars -> 128 + '\', 128 + '\', 48.
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "cnVu");
        assert!(lines[1].ends_with('\\') && lines[2].ends_with('\\') && !lines[3].contains('\\'));
        let decoded_arg1 = base64::engine::general_purpose::STANDARD
            .decode(format!("{}{}{}", lines[1].strip_suffix('\\').unwrap(), lines[2].strip_suffix('\\').unwrap(), lines[3]))
            .unwrap();
        assert_eq!(decoded_arg1, format!("echo 1\n{}", "x".repeat(220)).as_bytes());
        // Empty argument encodes as "=" so it does not terminate the command.
        assert_eq!(encode(&Command::FramerLogin { cwd: String::new(), args: vec![] }, ""), "\u{3}\u{15}bG9naW4=\n\u{3}\u{15}=\n");
    }

    #[test]
    fn control_c_is_fifo_ahead_of_normal_queue() {
        let mut c = root();
        c.framed_pid = Some(4242);
        c.send(Command::FramerPoll, Handler::FireAndForget, false);
        c.take_effects();
        c.send(Command::FramerSave(vec![("k".into(), "v".into())]), Handler::FireAndForget, false);
        c.send(Command::FramerPoll, Handler::FireAndForget, false);
        c.send_keys(b"\x03");
        c.send_keys(b"a");
        let queued: Vec<&Command> = c.queue.iter().map(|ctx| &ctx.command).collect();
        assert_eq!(queued.len(), 4);
        assert_eq!(queued[0], &Command::FramerSend { data: b"\x03".to_vec(), pid: 4242 });
        assert_eq!(queued[1], &Command::FramerSend { data: b"a".to_vec(), pid: 4242 });
        assert_eq!(queued[2], &Command::FramerSave(vec![("k".into(), "v".into())]));
        assert_eq!(queued[3], &Command::FramerPoll);
    }

    #[test]
    fn encode_matches_recording() {
        let recorded = include_bytes!("../tests/fixtures/ssh/level1-nopython.in.bin");
        let first = recorded.iter().position(|&b| b == b'\n').unwrap();
        let prefix = std::str::from_utf8(&recorded[..first]).unwrap();
        assert!(prefix.starts_with('\u{3}'));
        let payload = include_bytes!("../tests/fixtures/ssh/payload.tgz").to_vec();
        let commands = [
            Command::GetShell,
            Command::Setenv { key: "FOO".into(), value: "bar".into() },
            Command::Write { data: payload, dest: "/$HOME/.t".into() },
            Command::Cd("/tmp".into()),
            Command::PythonVersion,
            Command::ExecLoginShell(vec![]),
        ];
        let mut want = format!("{prefix}\n");
        for c in &commands {
            want += &encode(c, prefix);
            want += "\n";
        }
        // After the unhook the recorder typed two lines of its own.
        want += "echo hi\nexit\n";
        assert_eq!(String::from_utf8_lossy(recorded), want);
        assert_eq!(recorded.as_slice(), want.as_bytes());
    }

    fn setup(id: &str) -> Setup {
        Setup { client_unique_id: id.into(), ..Setup::default() }
    }

    #[test]
    fn conductor_basics_follow_iterm2() {
        let root = Conductor::new(setup("P"), None, "U");
        assert_eq!((root.depth(), root.line_prefix()), (0, "\u{3}\u{15}U"));
        assert!(!root.framing());

        let child = Conductor::new(setup("C"), Some(Box::new(root)), "V");
        assert_eq!(child.depth(), 0, "an unframed parent: the same depth");
        assert_eq!(child.line_prefix(), "\u{3}\u{15}V");
        assert!(child.ancestry_contains("C") && child.ancestry_contains("P"));
        assert!(!child.ancestry_contains("X"));
        assert!(!child.parent.as_ref().unwrap().ancestry_contains("C"));

        let mut framed = Conductor::new(setup("F"), None, "W");
        framed.framed_pid = Some(1);
        assert!(framed.framing());
        let deeper = Conductor::new(setup("D"), Some(Box::new(framed)), "Y");
        assert_eq!(deeper.depth(), 1, "a framed parent: one deeper");
        let deepest = Conductor::new(setup("E"), Some(Box::new(deeper)), "Z");
        assert_eq!(deepest.depth(), 1, "under an unframed depth-1 parent");

        let parsed = crate::ssh_args::ParsedArgs { host: "h".into(), hostname: "h.example".into(), username: Some("u".into()), port: 2222, ..Default::default() };
        let c = Conductor::new(Setup { parsed: parsed.clone(), ..Setup::default() }, None, "U");
        assert_eq!(c.identity(), parsed.identity());

        let mut root = Conductor::new(setup("P"), None, "U");
        root.write("x");
        assert_eq!(root.take_effects(), [Effect::Write(b"x\n".to_vec())]);
        assert!(root.take_effects().is_empty());
        root.send_keys(b"k");
        assert_eq!(root.take_effects(), [Effect::Keys(b"k".to_vec())]);

        let mut child = Conductor::new(setup("C"), Some(Box::new(root)), "V");
        child.write("y");
        assert_eq!(child.effects, [Effect::Write(b"y\n".to_vec())], "an unframed parent writes raw, into the child's queue");
        assert!(child.parent.as_ref().unwrap().effects.is_empty());
        child.effects.clear();

        child.parent.as_mut().unwrap().effects.push(Effect::StateChanged);
        child.write("z");
        assert_eq!(child.take_effects(), [Effect::StateChanged, Effect::Write(b"z\n".to_vec())]);
        assert!(child.effects.is_empty() && child.parent.as_ref().unwrap().effects.is_empty());
    }

    /// The concatenated `Effect::Write` bytes taken so far.
    fn wire(c: &mut Conductor) -> Vec<u8> {
        c.take_effects()
            .into_iter()
            .filter_map(|e| match e {
                Effect::Write(bytes) => Some(bytes),
                _ => None,
            })
            .flatten()
            .collect()
    }

    /// What `write()` puts on the wire for a command of a conductor with prefix `U`.
    fn sent(cmd: &Command) -> Vec<u8> {
        (encode(cmd, "\u{3}\u{15}U") + "\n").into_bytes()
    }

    fn cd(dir: &str) -> Command {
        Command::Cd(dir.into())
    }

    fn root() -> Conductor {
        Conductor::new(setup("A"), None, "U")
    }

    #[test]
    fn queue_follows_iterm2() {
        let mut c = root();
        assert_eq!((c.state(), c.description().as_str()), (&State::Ground, "waiting"));
        c.send(cd("/a"), Handler::FailIfNonzero, false);
        assert_eq!(wire(&mut c), sent(&cd("/a")), "ground writes at once");
        assert_eq!(c.description(), "changing directory to /a (preparation stage)");
        assert_eq!(c.in_flight(), Some(&cd("/a")));
        c.send(cd("/b"), Handler::FailIfNonzero, false);
        assert!(wire(&mut c).is_empty(), "one in flight: the next waits");

        let before = c.state().clone();
        c.handle_begin("1", 0);
        assert_eq!(c.state(), &before, "a begin is only logged (CD:2468-2472)");
        assert_eq!(c.description(), "changing directory to /a (preparation stage)");
        c.handle_line("out", 0);
        assert!(matches!(c.state(), State::Executing(ctx, rest) if ctx.command == cd("/a") && rest.is_empty()));
        assert_eq!(c.description(), "changing directory to /a");

        c.handle_end("1", "r", 0, 0);
        assert_eq!(wire(&mut c), sent(&cd("/b")));
        assert_eq!(c.description(), "changing directory to /b (preparation stage)");
        c.handle_end("2", "r", 0, 0);
        assert_eq!(c.description(), "waiting");
        assert_eq!((c.state(), c.in_flight()), (&State::Ground, None));
        assert!(wire(&mut c).is_empty());

        // A high-priority send goes before older queued commands.
        c.send(cd("/c"), Handler::FireAndForget, false);
        c.send(cd("/d"), Handler::FireAndForget, false);
        c.send(cd("/e"), Handler::FireAndForget, true);
        assert_eq!(wire(&mut c), sent(&cd("/c")));
        c.handle_end("3", "r", 0, 0);
        assert_eq!(wire(&mut c), sent(&cd("/e")));
        c.handle_end("4", "r", 0, 0);
        assert_eq!(wire(&mut c), sent(&cd("/d")));
        c.handle_end("5", "r", 0, 0);

        // During a transition a send only enqueues; the transition's own dequeue sends it.
        c.transition = true;
        c.send(cd("/f"), Handler::FireAndForget, false);
        assert!(wire(&mut c).is_empty());
        assert_eq!(c.state(), &State::Ground);
        c.transition = false;
        c.dequeue();
        assert_eq!(wire(&mut c), sent(&cd("/f")));
    }

    #[test]
    fn lines_follow_iterm2() {
        let mut c = root();
        c.send(Command::GetShell, Handler::FireAndForget, false);
        c.take_effects();
        assert!(matches!(c.state(), State::WillExecute(v) if v.len() == 1));
        c.handle_line("/bin/zsh", 0);
        assert!(matches!(c.state(), State::Executing(..)));
        c.handle_line("/home/u", 0);
        let got: Vec<(Command, Partial)> = c.updates.iter().map(|(cmd, p, _)| (cmd.clone(), p.clone())).collect();
        assert_eq!(got, [(Command::GetShell, Partial::Line("/bin/zsh".into())), (Command::GetShell, Partial::Line("/home/u".into()))]);
        assert!(matches!(&c.updates[0].2, State::Executing(..)), "the state moves before the handler sees the line");

        // Ground tolerates lines and ends.
        let mut g = root();
        g.handle_line("stray", 0);
        g.handle_begin("7", 0);
        g.handle_end("7", "r", 1, 0);
        assert_eq!(g.state(), &State::Ground);
        assert!(g.take_effects().is_empty() && g.updates.is_empty());

        // So does unhooked.
        g.handle_unhook();
        g.handle_line("stray", 0);
        g.handle_end("7", "r", 1, 0);
        assert_eq!(g.state(), &State::Unhooked);
        assert!(g.take_effects().is_empty() && g.updates.is_empty());
    }

    #[test]
    fn routes_follow_iterm2() {
        assert_eq!(route(None), Route::Direct);
        let mut c = root();
        assert_eq!(route(Some(&c)), Route::Held, "setting up");
        c.framed_pid = Some(1);
        assert_eq!(route(Some(&c)), Route::Conductor(0), "framing with writes queued");
        c.handle_unhook();
        assert_eq!(route(Some(&c)), Route::Direct, "unhooked");
        // Unframed unhooked parent passes writes through, so child still holds typing (`caabf13d0`).
        let mut parent = root();
        parent.handle_unhook();
        let child = Conductor::new(setup("B"), Some(Box::new(parent)), "V");
        assert_eq!(route(Some(&child)), Route::Held, "child under unframed unhooked parent holds");
        // Framing unhooked parent stops child writes (`caabf13d0`).
        let mut parent = root();
        parent.framed_pid = Some(9);
        parent.handle_unhook();
        let child = Conductor::new(setup("B"), Some(Box::new(parent)), "V");
        assert_eq!(route(Some(&child)), Route::Direct, "child setting up under framing unhooked parent");
    }

    #[test]
    fn routes_never_bypass_a_framing_ancestor() {
        // Termurion-side guard: while an ancestor's framer runs, the nearest one sends.
        let framing = || {
            let mut c = root();
            c.framed_pid = Some(1);
            c
        };
        let mut level1 = Conductor::new(setup("B"), Some(Box::new(framing())), "V");
        assert_eq!(route(Some(&level1)), Route::Held, "a child setting up is held for its unhook");
        level1.handle_unhook();
        assert_eq!(route(Some(&level1)), Route::Conductor(1), "a level 1 child under a framer");
        // Under framing(), an unframed unhooked level1 passes writes through so deeper holds while
        // setting up (`caabf13d0`). When level1 itself frames and unhooked, deeper routes outward.
        let mut deeper = Conductor::new(setup("C"), Some(Box::new(level1)), "W");
        assert_eq!(route(Some(&deeper)), Route::Held);
        deeper.handle_unhook();
        assert_eq!(route(Some(&deeper)), Route::Conductor(2));
        let mut framed_l1 = Conductor::new(setup("B"), Some(Box::new(framing())), "V");
        framed_l1.framed_pid = Some(2);
        framed_l1.handle_unhook();
        let deeper_under_framed = Conductor::new(setup("C"), Some(Box::new(framed_l1)), "W");
        assert_eq!(route(Some(&deeper_under_framed)), Route::Conductor(2));
        // A framer that ended (unhooked) is skipped; with none left, Direct.
        let mut ended = framing();
        ended.handle_unhook();
        let mut child = Conductor::new(setup("B"), Some(Box::new(ended)), "V");
        child.handle_unhook();
        assert_eq!(route(Some(&child)), Route::Direct);
        // A framing child whose framer ended, before its EndSSH.
        let mut exited = Conductor::new(setup("B"), Some(Box::new(framing())), "V");
        exited.framed_pid = Some(2);
        assert_eq!(route(Some(&exited)), Route::Conductor(0));
        exited.handle_unhook();
        assert_eq!(route(Some(&exited)), Route::Conductor(1));
    }

    #[test]
    fn writes_through_an_unframed_parent_reach_the_framer_above() {
        // A child set up under an unhooked level 1 hop inside a framed session: its setup
        // lines are the framer's sends, never raw into framer.py's stdin.
        let mut outer = root();
        outer.framed_pid = Some(7);
        let mut level1 = Conductor::new(setup("B"), Some(Box::new(outer)), "V");
        level1.handle_unhook();
        let mut child = Conductor::new(setup("C"), Some(Box::new(level1)), "W");
        child.write("x");
        let fx = child.take_effects();
        assert_eq!(fx, [Effect::Write(crate::ssh_fixtures::framer_cmd(&["send", "7", &b64(b"x\n")]))]);
    }

    #[test]
    fn end_passes_to_the_parent_follows_iterm2() {
        let child_under_busy_parent = || {
            let mut parent = root();
            parent.framed_pid = Some(1);
            parent.send(Command::FramerPoll, Handler::FireAndForget, false);
            assert_eq!(wire(&mut parent), b"\x03\x15cG9sbA==\n\n");
            Conductor::new(setup("C"), Some(Box::new(parent)), "V")
        };

        let mut child = child_under_busy_parent();
        child.handle_end("9", "f", 0, 0);
        let parent = child.parent.as_ref().unwrap();
        assert_eq!((parent.state(), parent.in_flight()), (&State::Ground, None), "a framer end goes to the parent (CD:2487-2496)");
        assert_eq!(parent.updates.iter().map(|(_, p, _)| p.clone()).collect::<Vec<_>>(), [Partial::End(0)]);
        assert_eq!(child.state(), &State::Ground);
        assert!(child.updates.is_empty());

        // The child's own output is read one depth down (its parent frames).
        let mut child = child_under_busy_parent();
        child.handle_end("9", "r", 0, 1);
        let parent = child.parent.as_ref().unwrap();
        assert_eq!(parent.in_flight(), Some(&Command::FramerPoll), "a regular end stays with the child");
        assert!(parent.updates.is_empty());

        // A shallower one is the parent's, framing child or not (ad80b196b).
        let mut child = child_under_busy_parent();
        child.handle_end("9", "r", 0, 0);
        assert_eq!(child.parent.as_ref().unwrap().in_flight(), None);
    }

    #[test]
    fn unhook_follows_iterm2() {
        let mut c = root();
        c.send(cd("/a"), Handler::FailIfNonzero, false);
        c.send(cd("/b"), Handler::FailIfNonzero, false);
        c.take_effects();
        assert!(c.queue_writes());
        c.handle_unhook();
        assert!(c.unhooked());
        assert!(!c.queue_writes());
        assert!(c.queue.is_empty());
        assert_eq!(c.description(), "unhooked");
        assert_eq!(c.in_flight(), None);
        assert_eq!(
            c.updates,
            [(cd("/a"), Partial::Abort, State::Unhooked), (cd("/b"), Partial::Abort, State::Unhooked)],
            "the in-flight command first, each handler after the state is set"
        );
        assert!(c.take_effects().is_empty(), "an aborted FailIfNonzero writes nothing");
        c.send(cd("/c"), Handler::FailIfNonzero, false);
        assert!(wire(&mut c).is_empty());
        assert_eq!(c.state(), &State::Unhooked);
    }

    #[test]
    fn queue_writes_follow_iterm2() {
        let c = root();
        assert!(c.queue_writes());
        assert!(!c.handles_keystrokes(), "unframed");

        // A non-framing unhooked parent passes writes straight through, so a framing child
        // still handles keystrokes (`caabf13d0`).
        let mut nonframing_parent = root();
        nonframing_parent.handle_unhook();
        let mut child_under_nonframing = Conductor::new(setup("C"), Some(Box::new(nonframing_parent)), "V");
        child_under_nonframing.framed_pid = Some(8);
        assert!(child_under_nonframing.queue_writes());
        assert!(child_under_nonframing.handles_keystrokes(), "non-framing unhooked parent never vetoes child framing");

        // A framing unhooked parent still vetoes queueing for a child (`caabf13d0`).
        let mut parent = root();
        parent.framed_pid = Some(9);
        parent.handle_unhook();
        let child = Conductor::new(setup("C"), Some(Box::new(parent)), "V");
        assert!(!child.unhooked());
        assert!(!child.queue_writes(), "transitive through a framing parent");

        let mut framed = root();
        framed.framed_pid = Some(7);
        assert!(framed.handles_keystrokes(), "framing and writes queue (CD:700-703)");
        framed.handle_unhook();
        assert!(!framed.handles_keystrokes());

        let mut parent = root();
        parent.framed_pid = Some(9);
        parent.handle_unhook();
        let mut child = Conductor::new(setup("C"), Some(Box::new(parent)), "V");
        child.framed_pid = Some(8);
        assert!(!child.handles_keystrokes(), "a framing parent's unhook stops the child's queueing");
    }

    #[test]
    fn fail_follows_iterm2() {
        let mut parent = root();
        parent.send(cd("/p1"), Handler::FailIfNonzero, false);
        parent.send(cd("/p2"), Handler::FailIfNonzero, false);
        let mut c = Conductor::new(setup("C"), Some(Box::new(parent)), "V");
        c.send(cd("/a"), Handler::FailIfNonzero, false);
        c.send(cd("/b"), Handler::FailIfNonzero, false);
        c.take_effects();

        c.fail("boom");
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("boom".into())]);
        assert_eq!((c.state(), c.in_flight()), (&State::Ground, None));
        assert!(c.queue.is_empty());
        assert_eq!(c.updates, [(cd("/b"), Partial::Abort, State::Ground)], "the queue is aborted, the in-flight command dropped (CD:3085-3093)");
        assert!(c.queue_writes(), "fail writes outside write(): writes still queue");
        let parent = c.parent.as_ref().unwrap();
        assert_eq!((parent.state(), parent.queue.is_empty()), (&State::Ground, true));
        assert_eq!(parent.updates, [(cd("/p2"), Partial::Abort, State::Ground)], "and the parent's");
    }

    #[test]
    fn fail_keeps_an_unhooked_parent_unhooked() {
        // iTerm2 bug B17 fixed: a nested it2ssh that fails must not make the outer
        // conductor, unhooked at level 1, hold typing again.
        let mut grandparent = root();
        grandparent.send(cd("/g"), Handler::FailIfNonzero, false);
        let mut parent = Conductor::new(setup("P"), Some(Box::new(grandparent)), "W");
        parent.framed_pid = Some(9);
        parent.handle_unhook();
        let mut c = Conductor::new(setup("C"), Some(Box::new(parent)), "V");
        c.send(cd("/a"), Handler::FailIfNonzero, false);
        c.take_effects();
        assert!(!c.queue_writes(), "under an unhooked parent writes never queue");

        c.fail("boom");
        let parent = c.parent.as_ref().unwrap();
        assert_eq!(parent.state(), &State::Unhooked, "an unhooked parent stays unhooked");
        let grandparent = parent.parent.as_ref().unwrap();
        assert_eq!(grandparent.state(), &State::Ground, "the force still reaches past it");
        assert!(!c.queue_writes(), "so typing is still not held");
        assert_eq!(c.state(), &State::Ground);
    }

    #[test]
    fn fail_drops_what_abort_handlers_send() {
        // CheckForPython's abort arm sends exec_login_shell; iTerm2 clears the queue after
        // the abort loop (CD:3085-3093), so nothing is written after the failure.
        let mut c = Conductor::new(Setup { initial_directory: Some("/srv".into()), ..setup("A") }, None, "U");
        c.start();
        c.take_effects();
        c.handle_end("1", "r", 0, 0);
        c.take_effects();
        assert_eq!(c.in_flight(), Some(&cd("/srv")));
        assert_eq!(c.queue.iter().map(|q| q.command.clone()).collect::<Vec<_>>(), [Command::PythonVersion]);
        c.handle_end("2", "r", 1, 0);
        assert_eq!(
            c.take_effects(),
            [Effect::StopQueueingInput, Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("cd /srv: Unepected status 1".into())]
        );
        assert_eq!((c.state(), c.in_flight()), (&State::Ground, None));
        assert!(c.queue.is_empty());

        // The same from outside a handler.
        let mut c = Conductor::new(Setup { initial_directory: Some("/srv".into()), ..setup("A") }, None, "U");
        c.start();
        c.handle_end("1", "r", 0, 0);
        c.take_effects();
        c.fail("boom");
        assert_eq!(c.take_effects(), [Effect::StopQueueingInput, Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("boom".into())]);
        assert_eq!((c.state(), c.in_flight()), (&State::Ground, None));
        assert!(c.queue.is_empty());
    }

    #[test]
    fn handlers_follow_iterm2() {
        // FailIfNonzero: 0 does nothing, then the next command goes.
        let mut c = root();
        c.send(cd("/a"), Handler::FailIfNonzero, false);
        c.send(cd("/b"), Handler::FailIfNonzero, false);
        c.take_effects();
        c.handle_end("1", "r", 0, 0);
        assert_eq!(c.take_effects(), [Effect::Write(sent(&cd("/b")))]);

        // Non-zero fails, and the fail wins over the dequeue that follows the handler.
        let mut c = root();
        c.send(cd("/a"), Handler::FailIfNonzero, false);
        c.send(cd("/b"), Handler::FailIfNonzero, false);
        c.take_effects();
        c.handle_end("1", "r", 1, 0);
        assert_eq!(unexpected_status(&cd("/a"), 1), "cd /a: Unepected status 1");
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("cd /a: Unepected status 1".into())]);
        assert_eq!(c.state(), &State::Ground);
        assert!(c.queue.is_empty());

        // NonFramerLogin.
        let login = Command::ExecLoginShell(vec![]);
        let mut c = root();
        c.send(login.clone(), Handler::NonFramerLogin, false);
        c.take_effects();
        c.handle_line("ignored", 0);
        c.handle_end("1", "r", 0, 0);
        assert_eq!(c.take_effects(), [Effect::SendInitialText]);
        c.send(login.clone(), Handler::NonFramerLogin, false);
        c.take_effects();
        c.handle_end("2", "r", 3, 0);
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("exec_login_shell: Unepected status 3".into())]);

        // WriteOnSuccess: the code, "\nEOF\n" and write()'s own newline (CD:2253, CD:3039-3058).
        let py = Command::RunPython("print(1)".into());
        let mut c = root();
        c.send(py.clone(), Handler::WriteOnSuccess("code".into()), false);
        c.take_effects();
        c.handle_end("1", "r", 0, 0);
        assert_eq!(c.take_effects(), [Effect::Write(b"code\nEOF\n\n".to_vec())]);
        c.send(py.clone(), Handler::WriteOnSuccess("code".into()), false);
        c.take_effects();
        c.handle_end("2", "r", 2, 0);
        assert_eq!(python_status(2), "Status 2 when running python code");
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("Status 2 when running python code".into())]);

        // Nested under an unframed parent: the parent carries it raw.
        let mut c = Conductor::new(setup("C"), Some(Box::new(root())), "V");
        c.send(py.clone(), Handler::WriteOnSuccess("code".into()), false);
        c.take_effects();
        c.handle_end("1", "r", 0, 0);
        assert_eq!(c.take_effects(), [Effect::Write(b"code\nEOF\n\n".to_vec())]);

        // FireAndForget ignores everything.
        let mut c = root();
        for status in [0, 5] {
            c.send(cd("/x"), Handler::FireAndForget, false);
            c.take_effects();
            c.handle_line("l", 0);
            c.handle_end("1", "r", status, 0);
            assert!(c.take_effects().is_empty());
            assert_eq!(c.state(), &State::Ground);
        }
        c.send(cd("/x"), Handler::FireAndForget, false);
        c.take_effects();
        c.handle_unhook();
        assert!(c.take_effects().is_empty());
    }

    #[test]
    fn cancel_follows_iterm2() {
        let mut c = root();
        c.send(cd("/a"), Handler::FailIfNonzero, false);
        c.send(cd("/b"), Handler::FailIfNonzero, false);
        c.send(Command::Run("x".into()), Handler::FailIfNonzero, false);
        c.take_effects();
        c.cancel_enqueued(&|cmd| matches!(cmd, Command::Cd(_)));
        assert_eq!(c.in_flight(), Some(&cd("/a")), "only queued commands are canceled");
        c.handle_end("1", "r", 0, 0);
        assert_eq!(wire(&mut c), sent(&Command::Run("x".into())), "the canceled command is dropped, the next written");
        assert_eq!(c.updates.len(), 2);
        assert_eq!((&c.updates[0].0, &c.updates[0].1), (&cd("/a"), &Partial::End(0)));
        assert_eq!((&c.updates[1].0, &c.updates[1].1), (&cd("/b"), &Partial::Canceled));
        assert!(matches!(&c.updates[1].2, State::WillExecute(v) if v.len() == 1 && v[0].command == Command::Run("x".into())));
    }

    #[test]
    fn shown_texts_hide_environment_values() {
        let setenv = Command::Setenv { key: "TOKEN".into(), value: "s3cret".into() };
        assert_eq!(unexpected_status(&setenv, 1), "setenv TOKEN: Unepected status 1");
        let mut c = root();
        c.send(setenv.clone(), Handler::FailIfNonzero, false);
        assert_eq!(c.description(), "setting TOKEN (preparation stage)");
        c.handle_line("x", 0);
        assert_eq!(c.description(), "setting TOKEN");
        c.take_effects();
        c.handle_end("1", "r", 1, 0);
        let effects = c.take_effects();
        assert_eq!(effects.last(), Some(&Effect::Abort("setenv TOKEN: Unepected status 1".into())));
        assert!(!format!("{effects:?}").contains("s3cret"));
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// One reply: begin, each line, then the end with `status`.
    fn reply(c: &mut Conductor, lines: &[&str], status: u8) {
        c.handle_begin("1", 0);
        for line in lines {
            c.handle_line(line, 0);
        }
        c.handle_end("1", "r", status, 0);
    }

    /// A started conductor, its start writes taken.
    fn started(setup: Setup) -> Conductor {
        let mut c = Conductor::new(setup, None, "U");
        c.start();
        c.take_effects();
        c
    }

    fn with_command(setup: Setup, command: &[&str]) -> Setup {
        Setup { parsed: ParsedArgs { command_args: s(command), ..ParsedArgs::default() }, ..setup }
    }

    fn zsh_injected() -> Setup {
        Setup { inject: true, ..setup("A") }
    }

    /// The remote home as the injection used it.
    fn home_seen(c: &Conductor) -> Option<String> {
        let vars = c.modified_vars.as_ref()?;
        let (_, dir) = vars.iter().find(|(k, _)| k == "ZDOTDIR")?;
        dir.strip_suffix("/.iterm2/shell-integration").map(str::to_string)
    }

    #[test]
    fn start_follows_iterm2() {
        let mut c = Conductor::new(setup("A"), None, "U");
        c.start();
        assert_eq!(c.take_effects(), [Effect::Write(b"\x03\x15U\n".to_vec()), Effect::Write(sent(&Command::GetShell))]);
        assert_eq!(c.in_flight(), Some(&Command::GetShell));
    }

    #[test]
    fn getshell_follows_iterm2() {
        let base = Setup { vars_to_send: pairs(&[("FOO", "bar"), ("BAZ", "x y")]), initial_directory: Some("/srv".into()), inject: false, ..setup("A") };
        let mut c = started(base.clone());
        reply(&mut c, &["/bin/bash\n/home/u\nGNU bash, version 5.2"], 0);
        assert_eq!(c.shell.as_deref(), Some("/bin/bash"));
        let foo = Command::Setenv { key: "FOO".into(), value: "bar".into() };
        assert_eq!(c.take_effects(), [Effect::StateChanged, Effect::Write(sent(&foo))]);
        // The rest were queued inside the handler; the guard sends them one at a time.
        let baz = Command::Setenv { key: "BAZ".into(), value: "x y".into() };
        assert_eq!(baz.string_value(), "setenv BAZ $'x y'");
        for next in [baz, cd("/srv"), Command::PythonVersion] {
            reply(&mut c, &[], 0);
            assert_eq!(c.take_effects(), [Effect::Write(sent(&next))]);
        }

        // Lines are joined with nothing between them (CD:2323-2325).
        let mut c = started(setup("A"));
        reply(&mut c, &["/bin/sh\n/ho", "me/u\n"], 0);
        assert_eq!(c.shell.as_deref(), Some("/bin/sh"));
        let mut c = started(zsh_injected());
        reply(&mut c, &["/bin/zsh\n/ho", "me/u\n"], 0);
        assert_eq!(home_seen(&c).as_deref(), Some("/home/u"));

        // Spaces and tabs are trimmed.
        let mut c = started(setup("A"));
        reply(&mut c, &[" /bin/sh \n/home/u"], 0);
        assert_eq!(c.shell.as_deref(), Some("/bin/sh"));
        let mut c = started(zsh_injected());
        reply(&mut c, &[" /bin/zsh \n\t/home/u "], 0);
        assert_eq!((c.shell.as_deref(), home_seen(&c).as_deref()), (Some("/bin/zsh"), Some("/home/u")));

        // An explicit command names the shell whatever line 0 says (surprise 17).
        let mut c = started(with_command(setup("A"), &["/usr/local/bin/zsh"]));
        reply(&mut c, &["/bin/bash\n/home/u"], 0);
        assert_eq!(c.shell.as_deref(), Some("/usr/local/bin/zsh"));

        // A non-zero status sends nothing further (iTerm2 bug B6, unreachable because of B1).
        let mut c = started(base);
        reply(&mut c, &["/bin/bash\n/home/u"], 1);
        assert!(c.take_effects().is_empty());
        assert_eq!((c.state(), c.shell.as_deref()), (&State::Ground, None));
    }

    #[test]
    fn getshell_skips_error_lines() {
        // iTerm2 bug B15: conductor.sh calls an undefined using_passwd, and the shell's error
        // comes first in getshell's reply; Termurion takes the first line that starts a shell and
        // home pair of absolute paths.
        let mut c = started(zsh_injected());
        reply(&mut c, &["sh: 160: using_passwd: not found\n/bin/zsh\n/home/user\n"], 0);
        assert_eq!((c.shell.as_deref(), home_seen(&c).as_deref()), (Some("/bin/zsh"), Some("/home/user")));

        // conductor.sh's own fallback "sh" is not an error line.
        let mut c = started(setup("A"));
        reply(&mut c, &["sh\n/home/u\nGNU bash, version 5.2"], 0);
        assert_eq!(c.shell.as_deref(), Some("sh"));
        // With no pair, line 0 is the shell as iTerm2, but only when it can be a shell: an
        // error line leaves the shell unknown (controller ruling, Task 6 review).
        let mut c = started(setup("A"));
        reply(&mut c, &["sh: 160: using_passwd: not found\nsh\n/home/u"], 0);
        assert_eq!(c.shell, None);

        // The real recording, through the parser.
        let recorded = include_bytes!("../tests/fixtures/ssh/level1-nopython.bin");
        let start = b"\x1bP2000p";
        assert!(recorded.starts_with(start));
        let mut parser = crate::conductor_parser::Parser::new("D");
        let mut c = started(Setup { vars_to_send: pairs(&[("FOO", "bar")]), ..setup("A") });
        for token in parser.feed(&recorded[start.len()..]).tokens {
            use crate::conductor_parser::Token;
            match token {
                Token::Begin(id) => c.handle_begin(&id, 0),
                Token::Line(line) => c.handle_line(&line, 0),
                Token::End { id, status, kind } => {
                    c.handle_end(&id, &kind, status, 0);
                    break;
                }
                Token::Init(_) | Token::InitFailed { .. } | Token::Unhook(_) | Token::Error(_) | Token::Output { .. } | Token::Terminate { .. } | Token::It2(_) | Token::BeginFramerRecovery(_) | Token::RecoveryLine(_) => {}
            }
        }
        assert_eq!(c.shell.as_deref(), Some("/bin/sh"));
        let foo = Command::Setenv { key: "FOO".into(), value: "bar".into() };
        assert_eq!(c.take_effects(), [Effect::StateChanged, Effect::Write(sent(&foo))]);
    }

    #[test]
    fn getshell_never_takes_a_script_as_the_shell() {
        for ok in ["/bin/sh", "/usr/local/bin/zsh", "sh", "bash", "-zsh"] {
            assert!(plausible_shell(ok), "{ok}");
        }
        for bad in ["", "a b", "sh\t", "x=y", "bin/zsh", "'sh'", "\"sh\"", "`sh`", "sh\u{1b}", "/bin/sh\u{7}", "sh: 160: using_passwd: not found"] {
            assert!(!plausible_shell(bad), "{bad:?}");
        }
        // The real it2ssh runs `sh -c <sanitized script>`, so a shell error starts with the
        // script: the origin token and the base64 environment.
        let script = "printf '\\033]1337;it2ssh=0123abcd\\007\\033]1337;Env=report=all:QUJDPTE=\\007'; exec sh -c 'main': 1: eval: using_passwd: not found";
        let mut c = started(zsh_injected());
        reply(&mut c, &[&format!("{script}\n/bin/zsh\n/home/user\n")], 0);
        assert_eq!((c.shell.as_deref(), home_seen(&c).as_deref()), (Some("/bin/zsh"), Some("/home/user")));
        let mut c = started(zsh_injected());
        reply(&mut c, &[&format!("{script}\nsh\n/home/user\n")], 0);
        assert_eq!(c.shell, None, "the script is never the shell");
        assert_eq!(c.modified_vars, None, "an unknown shell is not injected");
        let written: Vec<u8> = c.take_effects().into_iter().flat_map(|e| if let Effect::Write(b) = e { b } else { Vec::new() }).collect();
        let written = String::from_utf8_lossy(&written);
        assert!(!written.contains("0123abcd") && !written.contains("QUJD"), "{written}");
        // A shell with a pair of absolute paths but no plausible name is skipped as well.
        let mut c = started(setup("A"));
        reply(&mut c, &["/bin/sh -c x\n/bin/zsh\n/home/u"], 0);
        assert_eq!(c.shell.as_deref(), Some("/bin/zsh"));
    }

    #[test]
    fn reply_lines_are_capped() {
        let failed = |c: &mut Conductor| c.take_effects().into_iter().find_map(|e| if let Effect::Abort(r) = e { Some(r) } else { None });
        // Up to the line limit a getshell reply is kept.
        let mut c = started(setup("A"));
        c.handle_begin("1", 0);
        for _ in 0..GETSHELL_LIMIT.1 {
            c.handle_line("x", 0);
        }
        assert_eq!(failed(&mut c), None);
        c.handle_line("x", 0);
        assert_eq!(failed(&mut c).as_deref(), Some("getshell: The reply is too long"));
        assert_eq!(c.state(), &State::Ground);
        c.handle_end("1", "r", 0, 0);
        assert!(c.take_effects().is_empty(), "the end of a failed reply is ignored");
        // The byte limit.
        let mut c = started(setup("A"));
        c.handle_line(&"y".repeat(GETSHELL_LIMIT.0), 0);
        assert_eq!(failed(&mut c), None);
        c.handle_line("y", 0);
        assert_eq!(failed(&mut c).as_deref(), Some("getshell: The reply is too long"));
        // pythonversion keeps less.
        let mut c = started(setup("A"));
        reply(&mut c, &["/bin/sh\n/home/u"], 0);
        c.take_effects();
        assert_eq!(c.in_flight(), Some(&Command::PythonVersion));
        c.handle_line(&"z".repeat(PYTHON_LIMIT.0 + 1), 0);
        assert_eq!(failed(&mut c).as_deref(), Some("pythonversion: The reply is too long"));
        assert_eq!(c.state(), &State::Ground);
        assert!(c.take_effects().is_empty(), "no login shell after the failure");
    }

    #[test]
    fn python_rule_follows_iterm2() {
        assert_eq!(MIN_PYTHON, (3, 7));
        assert_eq!(python_version("Python 3.6.9"), Some((3, 6)));
        assert_eq!(python_version("Python 3.10.4"), Some((3, 10)));
        assert_eq!(python_version("Python 4.0"), Some((4, 0)));
        assert_eq!(python_version("Python 2.7.18"), Some((2, 7)));
        assert_eq!(python_version(""), None);
        assert_eq!(python_version("python 3.9"), None);
        assert_eq!(python_version("x\nPython 3.9"), None, "^ is the start of the text");

        let login = Command::ExecLoginShell(vec![]);
        // Reaches pythonversion with nothing else queued.
        let at_python = || {
            let mut c = started(setup("A"));
            reply(&mut c, &["/bin/sh\n/home/u"], 0);
            c.take_effects();
            assert_eq!(c.in_flight(), Some(&Command::PythonVersion));
            c
        };
        let goes_to_login = |c: &mut Conductor, why: &str| {
            assert_eq!(c.take_effects(), [Effect::StopQueueingInput, Effect::Write(sent(&login))], "{why}");
            assert!(!c.python_ok, "{why}");
        };

        let mut c = at_python();
        reply(&mut c, &["Python 3.6.9"], 0);
        goes_to_login(&mut c, "3.6");
        let mut c = at_python();
        reply(&mut c, &["Python 3.12.1"], 1);
        goes_to_login(&mut c, "status 1");
        let mut c = at_python();
        reply(&mut c, &[], 0);
        goes_to_login(&mut c, "no line");

        // A usable python launches the framer (14c Task 1), not the login shell (after 3 IT2 setenv commands).
        let runpython = |c: &Conductor| c.in_flight() == Some(&Command::RunPython(crate::framer_script::framer_code(0)));
        for ok in ["Python 3.12.1", "Python 3.7"] {
            let mut c = at_python();
            reply(&mut c, &[ok], 0);
            assert!(c.python_ok, "{ok}");
            for _ in 0..3 {
                reply(&mut c, &[], 0);
            }
            assert!(runpython(&c), "{ok}");
            assert!(!c.take_effects().contains(&Effect::StopQueueingInput), "{ok}");
        }

        // Lines are joined with "\n" before the regex (CD:2143-2145).
        let mut c = at_python();
        reply(&mut c, &["Python 3.", "9"], 0);
        assert!(!c.python_ok, "\"Python 3.\\n9\" has no minor digit");
        let mut c = at_python();
        reply(&mut c, &["Python 3.9", "junk"], 0);
        assert!(c.python_ok);

        // Once unhooked (`has_ended = true`), aborting CheckForPython queues nothing (`e3639138b`).
        let mut c = at_python();
        c.handle_unhook();
        assert_eq!(c.take_effects(), [Effect::StopQueueingInput]);
        assert!(c.queue.is_empty());
        let _ = login;
    }

    #[test]
    fn exec_login_shell_follows_iterm2() {
        let run = |setup: Setup, modified: Option<Vec<String>>| {
            let mut c = Conductor::new(setup, None, "U");
            c.modified_command_args = modified;
            c.exec_login_shell();
            let effects = c.take_effects();
            let handler = c.in_flight().and_then(|_| match c.state() {
                State::WillExecute(v) => Some(v[0].handler.clone()),
                _ => None,
            });
            (effects, c.in_flight().cloned(), handler)
        };
        let login = Command::ExecLoginShell(vec![]);
        for modified in [None, Some(vec![]), Some(s(&["/bin/bash", "--posix"]))] {
            let (effects, cmd, handler) = run(setup("A"), modified.clone());
            assert_eq!(effects, [Effect::StopQueueingInput, Effect::Write(sent(&login))], "{modified:?}");
            assert_eq!((cmd, handler), (Some(login.clone()), Some(Handler::NonFramerLogin)), "{modified:?}");
        }
        let (effects, cmd, handler) = run(with_command(setup("A"), &["top"]), None);
        let top = Command::Run("top".into());
        assert_eq!(effects, [Effect::StopQueueingInput, Effect::Write(sent(&top))]);
        assert_eq!((cmd, handler), (Some(top), Some(Handler::FailIfNonzero)));
        let (_, cmd, _) = run(with_command(setup("A"), &["ls", "-l"]), None);
        assert_eq!(cmd, Some(Command::Run("ls -l".into())));
        // An empty injected argv wins over the command (CD:2030-2032).
        let (_, cmd, _) = run(with_command(setup("A"), &["top"]), Some(vec![]));
        assert_eq!(cmd, Some(login));
    }

    /// The commands written from now on, answering each with an empty reply and status 0
    /// `replies` times; a write shows its destination only.
    fn commands_sent(c: &mut Conductor, replies: usize) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0..=replies {
            for e in c.take_effects() {
                let Effect::Write(bytes) = e else { continue };
                let text = String::from_utf8(bytes).unwrap();
                let body: String = text.lines().filter_map(|l| l.strip_prefix("\u{3}\u{15}U")).collect();
                let decoded = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(body).unwrap()).unwrap();
                out.push(match decoded.strip_prefix("write ") {
                    Some(rest) => format!("write {}", rest.split(' ').nth(1).unwrap()),
                    None => decoded,
                });
            }
            if i < replies {
                reply(c, &[], 0);
            }
        }
        out
    }

    #[test]
    fn injection_branch_follows_iterm2() {
        let base = Setup { vars_to_send: pairs(&[("FOO", "bar")]), inject: true, ..setup("A") };
        let mut c = started(base.clone());
        reply(&mut c, &["/usr/bin/zsh\n/home/u\nzsh 5.9"], 0);
        let want_vars = pairs(&[("FOO", "bar"), ("ZDOTDIR", "/home/u/.iterm2/shell-integration"), ("ITERM_INJECT_SHELL_INTEGRATION", "1")]);
        assert_eq!(c.modified_vars.as_ref(), Some(&want_vars));
        assert_eq!(c.modified_command_args, Some(vec![]));
        assert!(!format!("{:?}", c.modified_vars).contains("IT2_SOCK") && !format!("{:?}", c.modified_vars).contains("IT2_NONCE"), "IT2_SOCK/IT2_NONCE are minted when framing starts");
        assert_eq!(
            commands_sent(&mut c, 8),
            [
                "setenv FOO bar",
                "setenv ZDOTDIR /home/u/.iterm2/shell-integration",
                "setenv ITERM_INJECT_SHELL_INTEGRATION 1",
                "write /$HOME/.iterm2/shell-integration",
                "write /$HOME/.iterm2/shell-integration/fish/vendor_conf.d",
                "write /$HOME/.iterm2/bin",
                "write /$HOME/.iterm2",
                "pythonversion",
                "exec_login_shell",
            ]
        );

        // bash: --posix goes in and the shell becomes argv[0]; HISTFILE is the remote home's.
        let bash = "GNU bash, version 5.1.16(1)-release (x86_64-pc-linux-gnu)";
        let mut c = started(base.clone());
        reply(&mut c, &[&format!("/bin/bash\n/home/u\n{bash}")], 0);
        assert_eq!(c.modified_command_args, Some(s(&["/bin/bash", "--posix"])));
        let vars = c.modified_vars.clone().unwrap();
        assert!(vars.contains(&("HISTFILE".into(), "/home/u/.bash_history".into())), "{vars:?}");
        assert_eq!(vars[0], ("FOO".into(), "bar".into()));
        // With a command, its first word is put back as argv[0] (CD:2329-2333).
        let mut c = started(with_command(base.clone(), &["/bin/bash", "-l"]));
        reply(&mut c, &[&format!("/usr/bin/zsh\n/home/u\n{bash}")], 0);
        assert_eq!(c.shell.as_deref(), Some("/bin/bash"));
        assert_eq!(c.modified_command_args, Some(s(&["/bin/bash", "--posix", "-l"])));

        // No shell integration injection (macOS bash 3.2, tcsh), or no home, or injection off.
        // With a home and inject=true, macOS bash 3.2 and tcsh still upload it2 payloads!
        let cases_no_it2 = [
            (base.clone(), "/usr/bin/zsh\n\nzsh 5.9"),
            (Setup { inject: false, ..base.clone() }, "/usr/bin/zsh\n/home/u\nzsh 5.9"),
        ];
        for (setup, text) in cases_no_it2 {
            let mut c = started(setup);
            reply(&mut c, &[text], 0);
            assert_eq!((&c.modified_vars, &c.modified_command_args), (&None, &None), "{text}");
            assert!(c.payloads.is_empty(), "{text}");
            let foo = Command::Setenv { key: "FOO".into(), value: "bar".into() };
            assert_eq!(c.take_effects(), [Effect::StateChanged, Effect::Write(sent(&foo))], "{text}");
        }
        for text in ["/bin/bash\n/Users/u\nGNU bash, version 3.2.57(1)-release (arm64-apple-darwin23)", "/bin/tcsh\n/home/u\ntcsh 6.24"] {
            let mut c = started(base.clone());
            reply(&mut c, &[text], 0);
            assert_eq!((&c.modified_vars, &c.modified_command_args), (&None, &None), "{text}");
            assert_eq!(c.payloads, crate::ssh_inject::it2_payloads(), "{text}");
            assert!(c.pending_it2_on_shell_path, "{text}");
        }

        // nushell login shell and explicit `it2ssh host /opt/homebrew/bin/nu` both inject
        // NU_VENDOR_AUTOLOAD_DIR and upload the nu script.
        let mut c = started(base.clone());
        reply(&mut c, &["/opt/homebrew/bin/nu\n/home/u\n0.102.0"], 0);
        assert_eq!(c.shell.as_deref(), Some("/opt/homebrew/bin/nu"));
        assert_eq!(c.modified_vars.as_ref(), Some(&pairs(&[("FOO", "bar"), ("NU_VENDOR_AUTOLOAD_DIR", "/home/u/.iterm2/shell-integration")])));
        assert_eq!(c.modified_command_args, Some(vec![]));
        assert!(c.payloads.iter().any(|p| p.source == Source::Embedded(4)));

        let mut c = started(with_command(base, &["/opt/homebrew/bin/nu"]));
        reply(&mut c, &["/bin/zsh\n/home/u\nzsh 5.9"], 0);
        assert_eq!(c.shell.as_deref(), Some("/opt/homebrew/bin/nu"));
        assert_eq!(c.modified_vars.as_ref(), Some(&pairs(&[("FOO", "bar"), ("NU_VENDOR_AUTOLOAD_DIR", "/home/u/.iterm2/shell-integration")])));
        assert_eq!(c.modified_command_args, Some(s(&["/opt/homebrew/bin/nu"])));
    }

    #[test]
    fn payload_order_follows_iterm2() {
        let _td = TempDir::new("conductor-payloa");
        let home = _td.to_path_buf();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join(".vimrc"), b"set nu\n").unwrap();

        let mut c = Conductor::new(Setup { inject: true, ..setup("A") }, None, "U");
        c.add_path("~/.vimrc", "~/", &home);
        c.add_path("~/.vimrc", "x/y/", &home);
        assert_eq!(
            c.payloads,
            [
                Payload { source: Source::Disk(home.join(".vimrc")), destination: "/$HOME".into() },
                Payload { source: Source::Disk(home.join(".vimrc")), destination: "/$HOME/y".into() },
            ],
            "tweak_destination (iTerm2 bug B8 kept) and expand_local_tilde"
        );
        c.payloads.pop();
        c.start();
        c.take_effects();
        reply(&mut c, &["/usr/bin/zsh\n/home/u\nzsh 5.9"], 0);
        let order: Vec<String> = commands_sent(&mut c, 8).into_iter().filter(|w| w.starts_with("write ")).collect();
        assert_eq!(order, ["write /$HOME", "write /$HOME/.iterm2/shell-integration", "write /$HOME/.iterm2/shell-integration/fish/vendor_conf.d", "write /$HOME/.iterm2/bin", "write /$HOME/.iterm2"]);
    }

    struct Hosts;

    impl crate::ssh_args::HostnameFinder for Hosts {
        fn hostname(&self, host: &str) -> String {
            format!("{host}.internal")
        }
    }

    fn env_pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn setup_for_hook_follows_iterm2() {
        let init = crate::conductor_parser::Init { token: "t".into(), unique_id: "12345".into(), bool_args: "46AaCf".into(), sshargs: "-p 2222 example.com ".into(), dcs_id: "D1".into() };
        let env = env_pairs(&[("A", "1"), ("B", "2"), ("C", "3"), ("A", "4")]);
        let names = s(&["C", "A", "X"]);
        let local = setup_for_hook(&init, crate::ssh_secret::Claim::ClaimedWithBoundArguments, &env, &names, Some("/srv".into()), true, &Hosts);
        assert_eq!(local.vars_to_send, env_pairs(&[("C", "3"), ("A", "4")]), "configured order, missing names skipped, the last value");
        assert_eq!(local.client_vars, env_pairs(&[("A", "4"), ("B", "2"), ("C", "3")]), "first appearance, last value");
        assert_eq!(local.sshargs, "-p 2222 example.com ");
        assert_eq!(local.bool_args, "46AaCf");
        assert_eq!(local.dcs_id, "D1");
        assert_eq!(local.client_unique_id, "12345");
        assert_eq!(local.initial_directory.as_deref(), Some("/srv"));
        assert!(local.inject);
        assert_eq!(local.parsed, crate::ssh_args::parse("-p 2222 example.com ", "46AaCf", &Hosts));
        assert_eq!(local.parsed.hostname, "example.com.internal");
        let remote = setup_for_hook(&init, crate::ssh_secret::Claim::Invalid, &env, &names, None, false, &Hosts);
        assert_eq!(remote.vars_to_send, vec![], "a remote origin sends nothing (`PS:20137-20146`)");
        assert_eq!(remote.client_vars, local.client_vars);
        assert_eq!(remote.initial_directory, None);
        assert!(!remote.inject);
        let twice = setup_for_hook(&init, crate::ssh_secret::Claim::ClaimedWithBoundArguments, &env, &s(&["A", "A"]), None, false, &Hosts);
        assert_eq!(twice.vars_to_send, env_pairs(&[("A", "4")]), "a name listed twice is sent once, as a dictionary");
        assert_eq!(hook_banner("example.com "), "ssh example.com ");
        let long = hook_banner(&"\u{e9}".repeat(1 << 20));
        assert_eq!(long.chars().count(), MAX_SHOWN + 1, "cut, with an ellipsis");
        assert!(long.starts_with("ssh \u{e9}") && long.ends_with("\u{e9}\u{2026}"));
        assert_eq!(shown(&"x".repeat(MAX_SHOWN)), "x".repeat(MAX_SHOWN), "not cut at the limit");
    }

    #[test]
    fn skipped_files_reach_the_pane() {
        let tmp = TempDir::new("cond-missing");
        let missing = tmp.file("nothing.txt");
        let mut c = Conductor::new(setup("A"), None, "U");
        c.add_path(&missing.to_string_lossy(), "~/", Path::new("C:\\"));
        c.start();
        c.take_effects();
        reply(&mut c, &["/bin/sh\n/home/u\n"], 0);
        let notices: Vec<String> = c.take_effects().into_iter().filter_map(|e| if let Effect::Notice(t) = e { Some(t) } else { None }).collect();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].starts_with("A Files to Copy tarball for /$HOME was skipped: "), "{}", notices[0]);
    }

    /// The recorder's line prefix UUID (`scripts/record-conductor.py`).
    const RECORDER_PREFIX: &str = "8C3A5E1F-0000-4000-8000-00000000A11E";

    /// Feeds `outs` to the pane's conductor as `ssh_pump` does (an Init hooks a conductor
    /// with `hook`), collecting every effect in the order it was taken.
    fn dispatch(current: &mut Option<Box<Conductor>>, outs: Vec<crate::ssh_hook::Out>, hook: &dyn Fn(&Init, Option<Box<Conductor>>) -> Conductor) -> Vec<Effect> {
        use crate::conductor_parser::Token;
        use crate::ssh_hook::Out;
        let mut effects = Vec::new();
        for out in outs {
            match out {
                Out::Screen(_) | Out::Side { .. } | Out::Pane { .. } | Out::Raw(_) | Out::FlowExecuted { .. } => {}
                Out::Ssh(Token::Init(init), _) => {
                    let mut c = hook(&init, current.take());
                    c.start();
                    *current = Some(Box::new(c));
                }
                Out::Ssh(token, depth) => {
                    let Some(c) = current.as_mut() else { continue };
                    match token {
                        Token::Begin(id) => c.handle_begin(&id, depth),
                        Token::Line(line) => c.handle_line(&line, depth),
                        Token::End { id, status, kind } => c.handle_end(&id, &kind, status, depth),
                        Token::Unhook(_) => c.handle_unhook(),
                        Token::Error(reason) => c.fail(&reason),
                        Token::Init(_) | Token::InitFailed { .. } | Token::Output { .. } | Token::Terminate { .. } | Token::It2(_) | Token::BeginFramerRecovery(_) | Token::RecoveryLine(_) => {}
                    }
                }
            }
            loop {
                let taken = current.as_mut().map(|c| c.take_effects()).unwrap_or_default();
                if taken.is_empty() {
                    break;
                }
                for effect in taken {
                    // What was typed while connecting (nothing here) goes through sendKeys.
                    if effect == Effect::StopQueueingInput
                        && let Some(c) = current.as_mut() {
                            c.send_keys(b"");
                        }
                    effects.push(effect);
                }
            }
        }
        effects
    }

    /// The command a pre-framer write carries: its chunks after the prefix, joined and
    /// base64-decoded.
    fn decoded_command(bytes: &[u8], prefix: &str) -> String {
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let body: String = text.lines().filter_map(|l| l.strip_prefix(prefix)).collect();
        String::from_utf8(base64::engine::general_purpose::STANDARD.decode(body).unwrap()).unwrap()
    }

    #[test]
    fn a_long_begin_id_fails_setup_at_once() {
        // The hook, then a begin whose id is past conductor_parser::MAX_ID: the conductor
        // fails with the reason now, not 30 seconds later, and the output after it shows.
        let hook = |init: &Init, parent: Option<Box<Conductor>>| Conductor::new(setup_for_hook(init, crate::ssh_secret::Claim::Invalid, &[], &[], None, false, &crate::ssh_args::NoConfig), parent, "U");
        let mut ssh = crate::ssh_hook::Hook::with_ids(|| "D".into());
        let mut current = None;
        let mut bytes = b"\x1bP2000pnone a YQ== - Yg==\n".to_vec();
        bytes.extend_from_slice(format!("\x1b]135;:begin {}\x1b\\$ ", "1".repeat(1 << 16)).as_bytes());
        let outs = ssh.feed(&bytes, true);
        assert!(matches!(outs.last(), Some(crate::ssh_hook::Out::Screen(b)) if b == b"$ "), "output again");
        let effects = dispatch(&mut current, outs, &hook);
        assert_eq!(effects.last(), Some(&Effect::Abort(crate::conductor_parser::ID_TOO_LONG.into())));
        assert_eq!(current.as_deref().unwrap().deadline(), None);
    }

    #[test]
    fn level_one_follows_iterm2() {
        let _td = TempDir::new("conductor-level1");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let hello = dir.join("hello.txt");
        std::fs::write(&hello, b"hi\n").unwrap();
        let hello_path = hello.to_string_lossy().to_string();

        let env = env_pairs(&[("FOO", "bar")]);
        let hook = |init: &Init, parent: Option<Box<Conductor>>| {
            // Replay of pre-it2 fixture recorded with inject=false against /bin/sh.
            let setup = setup_for_hook(init, crate::ssh_secret::Claim::ClaimedWithBoundArguments, &env, &s(&["FOO"]), Some("/tmp".into()), false, &crate::ssh_args::NoConfig);
            let mut c = Conductor::new(setup, parent, RECORDER_PREFIX);
            c.add_path(&hello_path, "~/.t", &dir);
            c
        };
        let recording = std::fs::read("tests/fixtures/ssh/level1-nopython.bin").unwrap();
        let mut ssh = crate::ssh_hook::Hook::with_ids(|| "D".into());
        let mut current = None;
        let effects = dispatch(&mut current, ssh.feed(&recording, true), &hook);
        let c = current.as_deref().unwrap();

        // The commands, decoded.
        let prefix = format!("\u{3}\u{15}{RECORDER_PREFIX}");
        let writes: Vec<Vec<u8>> = effects.iter().filter_map(|e| if let Effect::Write(b) = e { Some(b.clone()) } else { None }).collect();
        assert_eq!(writes[0], format!("{prefix}\n").into_bytes(), "the line prefix first");
        let (packed, skipped) = tarballs(&[Payload { source: Source::Disk(hello.clone()), destination: "/$HOME/.t".into() }]);
        assert!(skipped.is_empty(), "{skipped:?}");
        let write = Command::Write { data: packed[0].0.clone(), dest: "/$HOME/.t".into() }.string_value();
        let commands: Vec<String> = writes[1..].iter().map(|w| decoded_command(w, &prefix)).collect();
        assert_eq!(commands, ["getshell", "setenv FOO bar", write.as_str(), "cd /tmp", "pythonversion", "exec_login_shell"]);

        // Every line but the write's is the recording's, byte for byte.
        let recorded = std::fs::read("tests/fixtures/ssh/level1-nopython.in.bin").unwrap();
        let first = recorded.iter().position(|&b| b == b'\n').unwrap() + 1;
        let mut segments = vec![recorded[..first].to_vec()];
        let mut at = first;
        while let Some(end) = recorded[at..].windows(2).position(|w| w == b"\n\n") {
            segments.push(recorded[at..at + end + 2].to_vec());
            at += end + 2;
        }
        assert_eq!(&recorded[at..], b"echo hi\nexit\n", "typed after the unhook, not the conductor's");
        assert_eq!(segments.len(), writes.len());
        // The recording predates the `^U` after each line's `^C` (254b69486).
        let segments: Vec<Vec<u8>> = segments.iter().map(|w| String::from_utf8_lossy(w).replace('\u{3}', "\u{3}\u{15}").into_bytes()).collect();
        for (i, (ours, theirs)) in writes.iter().zip(&segments).enumerate() {
            if i == 3 {
                assert_eq!(decoded_command(theirs, &prefix).split(' ').nth(2), Some("/$HOME/.t"), "the recorded write");
                continue;
            }
            assert_eq!(ours, theirs, "command {i}");
        }

        // The login shell: input stops queueing just before it, Initial Text after its end.
        let login = sent_with(&Command::ExecLoginShell(vec![]), &prefix);
        let at_login = effects.iter().position(|e| *e == Effect::Write(login.clone())).unwrap();
        assert_eq!(effects[at_login - 1], Effect::StopQueueingInput);
        assert!(effects[at_login + 1..].contains(&Effect::SendInitialText));
        assert!(!effects[..at_login].contains(&Effect::SendInitialText));
        assert!(effects.iter().all(|e| !matches!(e, Effect::Abort(_))), "{effects:?}");

        assert!(c.unhooked());
        assert_eq!(level(Some(c)), 1);
        assert!(!c.queue_writes());
    }

    /// What `write()` puts on the wire for a command under `prefix`.
    fn sent_with(cmd: &Command, prefix: &str) -> Vec<u8> {
        (encode(cmd, prefix) + "\n").into_bytes()
    }

    #[test]
    fn end_ssh_pops_the_chain() {
        use crate::ssh_session::{Chain, Hop, PaneSsh};
        let at = |id: &str, host: &str| {
            let parsed = ParsedArgs { host: host.into(), hostname: host.into(), port: 22, ..ParsedArgs::default() };
            Setup { client_unique_id: id.into(), parsed, ..Setup::default() }
        };
        let hop = |c: &Conductor| Hop { unique_id: c.setup.client_unique_id.clone(), location: c.identity().compact("me") };
        let a = Conductor::new(at("a", "alpha.example"), None, "U");
        let a_compact = a.identity().compact("me");
        let b = Conductor::new(at("b", "beta.example"), Some(Box::new(a)), "V");
        let c = Conductor::new(at("c", "gamma.example"), Some(Box::new(b)), "W");
        let hops = {
            let b = c.parent.as_deref().unwrap();
            vec![hop(b.parent.as_deref().unwrap()), hop(b), hop(&c)]
        };
        let mut current = Some(Box::new(c));
        let mut ssh = PaneSsh { chain: Chain { hops: hops.clone() }, ..PaneSsh::default() };

        let n = ssh.chain.count_to("b");
        assert_eq!(n, 2);
        for _ in 0..n {
            assert!(pop(&mut current).is_some());
        }
        assert_eq!(current.as_ref().map(|c| c.setup.client_unique_id.as_str()), Some("a"));
        assert!(current.as_ref().unwrap().parent.is_none());
        assert_eq!(ssh.end_ssh("b"), Some(format!("2 ssh sessions ended. \u{2014} now at {a_compact}.")));
        assert_eq!(a_compact, "alpha.example");
        assert_eq!(ssh.chain.hops, hops[..1]);

        // An id no conductor has: nothing counted, ended or popped.
        let a = Conductor::new(at("a", "alpha.example"), None, "U");
        let b = Conductor::new(at("b", "beta.example"), Some(Box::new(a)), "V");
        let mut ssh = PaneSsh { chain: Chain { hops: hops[..2].to_vec() }, ..PaneSsh::default() };
        let mut current = Some(Box::new(b));
        assert_eq!(ssh.chain.count_to("zzz"), 0);
        assert_eq!(ssh.end_ssh("zzz"), None);
        assert_eq!(ssh.chain.hops, hops[..2]);
        assert_eq!(current.as_ref().map(|c| c.setup.client_unique_id.as_str()), Some("b"));
        assert_eq!(Chain { hops: hops.clone() }.count_to("c"), 1);

        // Popping the last leaves none; popping none gives none.
        assert_eq!(pop(&mut current).map(|c| c.setup.client_unique_id.clone()).as_deref(), Some("b"));
        assert_eq!(pop(&mut current).map(|c| c.setup.client_unique_id.clone()).as_deref(), Some("a"));
        assert!(current.is_none());
        assert!(pop(&mut current).is_none());

        assert_eq!(level(None), 0);
        let mut framed = Conductor::new(setup("F"), None, "U");
        assert_eq!(level(Some(&framed)), 1);
        framed.framed_pid = Some(1);
        assert_eq!(level(Some(&framed)), 2);
    }

    #[test]
    fn nested_setup_follows_iterm2() {
        // A level 1 session: set up, then unhooked.
        let mut first = started(setup("A"));
        first.handle_unhook();
        first.take_effects();
        assert_eq!(level(Some(&first)), 1);
        assert!(!first.queue_writes());

        // it2ssh typed at an unframed unhooked parent's prompt holds its own typing (`caabf13d0`).
        let mut second = Conductor::new(setup("B"), Some(Box::new(first)), "V");
        assert_eq!(second.depth(), 0, "an unframed parent: the same depth");
        assert!(second.queue_writes(), "unframed parent passes writes through so child holds");
        second.start();
        assert!(second.queue_writes());
        assert_eq!(
            second.effects,
            [Effect::Write(b"\x03\x15V\n".to_vec()), Effect::Write(sent_with(&Command::GetShell, "\u{3}\u{15}V"))],
            "written through the parent, in the child's effects"
        );
        assert!(second.parent.as_ref().unwrap().effects.is_empty());
        assert_eq!(level(Some(&second)), 1);

        // When the parent had a framer and unhooked, child queueing is vetoed (`caabf13d0`).
        let mut framed_first = started(setup("A"));
        framed_first.framed_pid = Some(9);
        framed_first.handle_unhook();
        let nested = Conductor::new(setup("B"), Some(Box::new(framed_first)), "V");
        assert!(!nested.queue_writes());
    }

    /// A conductor with its clock at `t`: the next call reads `t` as now.
    fn at(c: &mut Conductor, t: Instant) -> &mut Conductor {
        c.fake_now = Some(t);
        c
    }

    const SECS: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn stalled_command_times_out() {
        let t0 = Instant::now();
        let mut c = Conductor::new(setup("A"), None, "U");
        at(&mut c, t0).start();
        c.take_effects();
        assert_eq!(c.deadline(), Some(t0 + SECS(30)));
        c.tick(t0 + SECS(29));
        assert!(c.take_effects().is_empty(), "not yet");
        assert_eq!(c.in_flight(), Some(&Command::GetShell));
        c.send(cd("/queued"), Handler::FailIfNonzero, false);
        c.tick(t0 + SECS(31));
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("getshell: No response after 30 seconds".into())]);
        assert_eq!((c.state(), c.in_flight()), (&State::Ground, None));
        assert!(c.queue.is_empty());
        assert_eq!(c.deadline(), None, "a failed conductor waits for nothing");
        c.tick(t0 + SECS(3600));
        assert!(c.take_effects().is_empty(), "it fails once");
        c.handle_unhook();
        assert_eq!(c.deadline(), None);

        // An unhooked conductor has no deadline, even with a command in flight before it.
        let mut c = Conductor::new(setup("A"), None, "U");
        at(&mut c, t0).start();
        c.handle_unhook();
        assert_eq!(c.deadline(), None);
        c.tick(t0 + SECS(31));
        assert!(!c.take_effects().iter().any(|e| matches!(e, Effect::Abort(_))));

        // No 14b command streams, so every one written before framing is timed.
        for cmd in pre_framer().into_iter().chain(framer()) {
            assert!(!cmd.streams(), "{cmd:?}");
        }

        // The recorded stall: quirks.bin cut right after its first begin.
        let recording = std::fs::read("tests/fixtures/ssh/quirks.bin").unwrap();
        let begin = recording.windows(8).position(|w| w == b":begin 0").unwrap();
        let cut = begin + recording[begin..].windows(2).position(|w| w == b"\x1b\\").unwrap() + 2;
        let hook = |init: &Init, parent: Option<Box<Conductor>>| {
            let mut c = Conductor::new(setup_for_hook(init, crate::ssh_secret::Claim::Invalid, &[], &[], None, false, &crate::ssh_args::NoConfig), parent, RECORDER_PREFIX);
            c.fake_now = Some(t0);
            c
        };
        let mut ssh = crate::ssh_hook::Hook::with_ids(|| "D".into());
        let mut current = None;
        dispatch(&mut current, ssh.feed(&recording[..cut], true), &hook);
        let c = current.as_deref_mut().unwrap();
        assert_eq!(c.in_flight(), Some(&Command::GetShell), "its begin came, nothing more");
        assert_eq!(c.deadline(), Some(t0 + SECS(30)));
        c.tick(t0 + SECS(30));
        assert_eq!(c.take_effects().last(), Some(&Effect::Abort("getshell: No response after 30 seconds".into())));

        // The silent stall (iTerm2 bugs B5 and B6): getshell's non-zero status leaves setup in
        // ground with nothing in flight while typing is held.
        let mut c = Conductor::new(setup("A"), None, "U");
        at(&mut c, t0).start();
        reply(at(&mut c, t0 + SECS(5)), &["/bin/sh\n/home/u"], 1);
        c.take_effects();
        assert_eq!((c.state(), c.in_flight()), (&State::Ground, None));
        assert!(c.queue_writes());
        assert_eq!(c.deadline(), Some(t0 + SECS(35)), "30 s after the last activity");
        c.tick(t0 + SECS(34));
        assert!(c.take_effects().is_empty());
        c.tick(t0 + SECS(36));
        assert_eq!(c.take_effects(), [Effect::SessionWrite(b"\x03\x15exec_login_shell\n".to_vec()), Effect::Abort("getshell: No response after 30 seconds".into())], "the last command written");
        assert_eq!(c.deadline(), None);

        // A silent unhook of the hook (garbage, an unknown word) leaves a command in flight:
        // it times out as a stalled command does. Ground stalls are only for a conductor
        // that does not frame.
        let mut framing = Conductor::new(setup("A"), None, "U");
        at(&mut framing, t0).start();
        reply(at(&mut framing, t0), &["/bin/sh\n/home/u"], 1);
        framing.framed_pid = Some(4242);
        assert_eq!(framing.deadline(), None, "a framing conductor has no ground deadline");
        let mut unhooked = started(setup("A"));
        unhooked.handle_unhook();
        assert_eq!(unhooked.deadline(), None);
        let mut parent = started(setup("P"));
        parent.framed_pid = Some(9);
        parent.handle_unhook();
        let mut child = Conductor::new(setup("C"), Some(Box::new(parent)), "V");
        at(&mut child, t0).start();
        assert_eq!(child.deadline(), Some(t0 + SECS(30)), "its own command is timed");
        // Its replies are read one depth down, under its parent.
        at(&mut child, t0).handle_begin("1", 1);
        child.handle_line("/bin/sh\n/home/u", 1);
        child.handle_end("1", "r", 1, 1);
        assert!(!child.queue_writes());
        assert_eq!(child.state(), &State::Ground);
        assert_eq!(child.deadline(), Some(t0 + SECS(30)), "nothing is held, but the pane's hook swallows output until it ends");
        child.tick(t0 + SECS(30));
        assert_eq!(child.take_effects().last(), Some(&Effect::Abort("getshell: No response after 30 seconds".into())));
    }

    #[test]
    fn zip_is_not_timed_out() {
        // Ruling M14-I2 with 14d-1: once framed only file commands but `file zip` are timed.
        use crate::ssh_files::FileSub;
        let t0 = Instant::now();
        let mut c = root();
        c.framed_pid = Some(4242);
        at(&mut c, t0).send(Command::FramerFile(FileSub::Zip { path: "/h/d".into() }), Handler::File { id: 1, lines: Vec::new() }, false);
        c.take_effects();
        assert_eq!(c.deadline(), None);
        c.tick(t0 + SECS(31));
        assert!(c.take_effects().is_empty());

        let mut c = root();
        c.framed_pid = Some(4242);
        at(&mut c, t0).send(Command::FramerFile(FileSub::Stat { path: "/h/a".into() }), Handler::File { id: 1, lines: Vec::new() }, false);
        c.take_effects();
        assert_eq!(c.deadline(), Some(t0 + SECS(30)));
        c.tick(t0 + SECS(31));
        assert_eq!(c.take_effects().last(), Some(&Effect::Abort("file stat /h/a: No response after 30 seconds".into())));

        let mut c = root();
        c.framed_pid = Some(4242);
        at(&mut c, t0).send(Command::FramerGetenv("PATH".into()), Handler::FireAndForget, false);
        c.take_effects();
        assert_eq!(c.deadline(), None);
        c.tick(t0 + SECS(31));
        assert!(c.take_effects().is_empty());

        let fetch = Command::FramerFile(FileSub::Fetch { path: "/h/a".into(), chunk: None, unique_id: None });
        let zip = Command::FramerFile(FileSub::Zip { path: "/h/a".into() });
        assert!(fetch.timed_when_framed());
        assert!(!zip.timed_when_framed());
        assert!(!fetch.streams() && !zip.streams());
    }

    #[test]
    fn framed_commands_are_not_timed_out() {
        // Ruling M14-I2: a sleeping laptop must not end SSH integration.
        let t0 = Instant::now();
        let mut c = root();
        c.framed_pid = Some(4242);
        at(&mut c, t0).send(Command::FramerGetenv("PATH".into()), Handler::FireAndForget, false);
        c.take_effects();
        assert_eq!(c.in_flight(), Some(&Command::FramerGetenv("PATH".into())));
        assert_eq!(c.deadline(), None);
        for later in [SECS(31), SECS(3600)] {
            c.tick(t0 + later);
            assert!(c.take_effects().is_empty());
            assert!(c.framing());
            assert_eq!(c.in_flight(), Some(&Command::FramerGetenv("PATH".into())));
        }
        for cmd in pre_framer().into_iter().chain(framer()) {
            assert!(!cmd.timed_when_framed(), "{cmd:?}");
        }

        // Written before framing began: its 30 s stand.
        let mut c = root();
        at(&mut c, t0).send(cd("/a"), Handler::FailIfNonzero, false);
        c.framed_pid = Some(4242);
        assert_eq!(c.deadline(), Some(t0 + SECS(30)));
        c.take_effects();
        c.tick(t0 + SECS(31));
        assert_eq!(c.take_effects().last(), Some(&Effect::Abort("changing directory to /a: No response after 30 seconds".into())));
    }

    #[test]
    fn a_write_has_time_for_its_size() {
        assert_eq!(command_timeout(0), COMMAND_TIMEOUT);
        assert_eq!(command_timeout(16 << 10), COMMAND_TIMEOUT, "every command but a large write: 30 s");
        assert_eq!(command_timeout(1 << 20), SECS(330));
        assert_eq!(command_timeout(4 << 20), SECS(30 + 4800));
        // Past any real write (Files to Copy is capped far below this), the sum saturates
        // rather than overflowing, and a deadline past what an Instant holds is never due.
        assert_eq!(command_timeout(usize::MAX), Duration::MAX);
        assert_eq!(due_at(Instant::now(), Duration::MAX), None);

        // Files to Copy of 4 MiB of incompressible data (its gzip tarball is as large): about
        // 7.5 MB on the wire, over four hours, where 30 s failed it (conductor.sh takes about
        // 9 minutes under dash, 2 hours under bash).
        let t0 = Instant::now();
        let mut c = root();
        let write = Command::Write { data: vec![0xa5; 4 << 20], dest: "/$HOME".into() };
        at(&mut c, t0).send(write, Handler::FailIfNonzero, false);
        let len = wire(&mut c).len();
        let due = c.deadline().unwrap();
        assert_eq!(due, t0 + command_timeout(len));
        assert!(due > t0 + SECS(4 * 3600), "{:?}", due - t0);
        c.tick(due - SECS(1));
        assert!(c.take_effects().is_empty());
        at(&mut c, t0 + SECS(60)).handle_begin("1", 0);
        assert_eq!(c.deadline(), Some(t0 + SECS(60) + command_timeout(len)), "each restart gets the write's time");
        c.tick(t0 + SECS(60) + command_timeout(len));
        let text = format!("copying files to /$HOME: No response after {} seconds", command_timeout(len).as_secs());
        assert_eq!(c.take_effects().last(), Some(&Effect::Abort(text)));
    }

    #[test]
    fn activity_restarts_the_clock() {
        let t0 = Instant::now();
        let mut c = root();
        at(&mut c, t0).send(cd("/a"), Handler::FailIfNonzero, false);
        c.send(cd("/b"), Handler::FailIfNonzero, false);
        assert_eq!(c.deadline(), Some(t0 + SECS(30)));
        at(&mut c, t0 + SECS(20)).handle_begin("1", 0);
        assert_eq!(c.deadline(), Some(t0 + SECS(50)), "a begin");
        at(&mut c, t0 + SECS(40)).handle_line("out", 0);
        assert_eq!(c.deadline(), Some(t0 + SECS(70)), "a line");
        c.tick(t0 + SECS(69));
        c.take_effects();
        assert_eq!(c.in_flight(), Some(&cd("/a")));
        at(&mut c, t0 + SECS(45)).handle_end("1", "r", 0, 0);
        assert_eq!(c.in_flight(), Some(&cd("/b")));
        assert_eq!(c.deadline(), Some(t0 + SECS(75)), "the next command's clock starts at its write");
        c.tick(t0 + SECS(76));
        assert_eq!(c.take_effects().last(), Some(&Effect::Abort("changing directory to /b: No response after 30 seconds".into())));

        // Stray input in ground restarts nothing.
        let mut c = started(setup("A"));
        reply(at(&mut c, t0), &["/bin/sh\n/home/u"], 1);
        at(&mut c, t0 + SECS(20)).handle_begin("2", 0);
        at(&mut c, t0 + SECS(20)).handle_line("x", 0);
        at(&mut c, t0 + SECS(20)).handle_end("2", "r", 0, 0);
        assert_eq!(c.deadline(), Some(t0 + SECS(30)));
    }

    #[test]
    fn texts_follow_iterm2() {
        assert_eq!(SETUP_ERROR, "An error occurred while setting up the SSH environment:");
        assert_eq!(COMMAND_TIMEOUT, Duration::from_secs(30));
        assert_eq!(unexpected_status(&Cd("/a".into()), 1), "cd /a: Unepected status 1");
        assert_eq!(timeout_text(&Command::Write { data: vec![0; 3], dest: "/$HOME/x".into() }, COMMAND_TIMEOUT), "copying files to /$HOME/x: No response after 30 seconds");
        assert_eq!(timeout_text(&Command::GetShell, Duration::from_secs(331)), "getshell: No response after 331 seconds");
        // Never an environment value, and a shell by its name only.
        let secret = Command::Setenv { key: "TOKEN".into(), value: "s3cret".into() };
        assert_eq!(timeout_text(&secret, COMMAND_TIMEOUT), "setting TOKEN: No response after 30 seconds");
        let login = Command::ExecLoginShell(s(&["/opt/secret/bin/bash", "--posix"]));
        assert_eq!(timeout_text(&login, COMMAND_TIMEOUT), "starting login shell with args bash --posix: No response after 30 seconds");
        assert_eq!(timeout_text(&Command::ExecLoginShell(vec![]), COMMAND_TIMEOUT), "starting login shell with args : No response after 30 seconds");
        assert_eq!(unexpected_status(&login, 1), "exec_login_shell\nbash\n--posix: Unepected status 1", "the status text trims the shell too");
        assert_eq!(unexpected_status(&Command::ExecLoginShell(vec![]), 1), "exec_login_shell: Unepected status 1");
        // A write never puts its tarball on the screen, only where it goes.
        let write = Command::Write { data: vec![7; 4096], dest: "/$HOME/.config".into() };
        assert_eq!(unexpected_status(&write, 1), "write /$HOME/.config: Unepected status 1");
    }

    fn send_of(len: usize) -> Command {
        Command::FramerSend { data: vec![b'a'; len], pid: 4242 }
    }

    fn wire_writes(c: &mut Conductor) -> usize {
        c.take_effects().iter().filter(|e| matches!(e, Effect::Write(_))).count()
    }

    #[test]
    fn pipeline_follows_iterm2() {
        // 300 bytes: 400 base64 characters plus "send\n4242\n" is 410 characters, times 4 / 3.
        let big = send_of(300);
        assert_eq!(big.size(), 546);
        assert!(big.supports_pipelining());
        let run = Command::FramerRun("x".into());
        assert!(!run.supports_pipelining());
        assert_eq!(run.size(), usize::MAX);
        assert_eq!(PIPELINE_BYTES, 1024);

        let mut c = Conductor::new(setup("P"), None, "U");
        c.framed_pid = Some(4242);
        for _ in 0..3 {
            c.send(send_of(300), Handler::FireAndForget, false);
        }
        // 546, then 1092 reaches the limit: two are written at once, the third waits.
        assert_eq!(wire_writes(&mut c), 2);
        assert_eq!(c.pending().len(), 3);
        assert!(matches!(c.state(), State::WillExecute(v) if v.len() == 2));
        let first = big.description();
        assert_eq!(c.description(), format!("{first} (preparation stage) and 1 more"));
        // The first has begun (its first line arrived).
        c.handle_line("", 0);
        assert_eq!(c.description(), format!("{first} and 1 more"));
        // An end for the first tops the pipeline up: the third goes out.
        c.handle_end("a", "f", 0, 0);
        assert_eq!(wire_writes(&mut c), 1);
        assert!(matches!(c.state(), State::WillExecute(v) if v.len() == 2));
        c.handle_end("b", "f", 0, 0);
        c.handle_end("c", "f", 0, 0);
        assert!(c.pending().is_empty() && *c.state() == State::Ground);

        // A run queued behind a pipeline is written only when the pipeline has ended.
        for _ in 0..3 {
            c.send(send_of(1), Handler::FireAndForget, false);
        }
        c.send(Command::FramerRun("x".into()), Handler::FireAndForget, false);
        assert_eq!(wire_writes(&mut c), 3);
        c.handle_end("a", "f", 0, 0);
        c.handle_end("b", "f", 0, 0);
        assert_eq!(wire_writes(&mut c), 0, "the run still waits for the last send");
        c.handle_end("c", "f", 0, 0);
        assert_eq!(wire_writes(&mut c), 1);
        assert_eq!(c.in_flight(), Some(&run));
        // A send behind a run waits for it, and a send after keystrokes joins them.
        c.send(send_of(1), Handler::FireAndForget, false);
        assert_eq!(wire_writes(&mut c), 0);
        c.handle_end("d", "f", 0, 0);
        assert_eq!(wire_writes(&mut c), 1);
    }

    fn file_cmd(sub: crate::ssh_files::FileSub) -> Command {
        Command::FramerFile(sub)
    }

    fn stat(path: &str) -> crate::ssh_files::FileSub {
        crate::ssh_files::FileSub::Stat { path: path.into() }
    }

    fn fetch(path: &str) -> crate::ssh_files::FileSub {
        crate::ssh_files::FileSub::Fetch { path: path.into(), chunk: Some(crate::ssh_files::Chunk { offset: 0, size: 4096 }), unique_id: None }
    }

    fn framing_root() -> Conductor {
        let mut c = root();
        c.framed_pid = Some(4242);
        c
    }

    fn file_reply(c: &mut Conductor, lines: &[&str], status: u8) {
        c.handle_begin("a", 0);
        for l in lines {
            c.handle_line(l, 0);
        }
        c.handle_end("a", "f", status, 0);
    }

    fn file_done(c: &mut Conductor) -> Vec<Effect> {
        c.take_effects().into_iter().filter(|e| matches!(e, Effect::FileDone { .. })).collect()
    }

    #[test]
    fn framer_file_command_follows_iterm2() {
        let cmd = file_cmd(stat("/tmp"));
        assert_eq!(cmd.string_value(), "file\nstat\nL3RtcA==");
        assert_eq!(cmd.description(), "file stat /tmp");
        assert!(cmd.is_framer());
        let fetch_cmd = file_cmd(fetch("/tmp"));
        assert_eq!(fetch_cmd.string_value(), "file\nfetch\nL3RtcA==\n0\n4096");
        assert_eq!(fetch_cmd.description(), "file fetch /tmp offset=0 size=4096");
        assert!(fetch_cmd.supports_pipelining());
        assert!(!cmd.supports_pipelining());
        assert!(!cmd.streams() && !fetch_cmd.streams());
        assert_eq!(fetch_cmd.size(), 34);
        assert_eq!(cmd.size(), usize::MAX);
        let lines: Vec<String> = ["file", "stat", "L3RtcA=="].iter().map(|l| format!("\u{3}\u{15}{}", b64(l.as_bytes()))).collect();
        assert_eq!(encode(&cmd, ""), lines.join("\n") + "\n");

        // Lines are joined with nothing, and the end hands them over.
        let mut c = framing_root();
        c.send(cmd.clone(), Handler::File { id: 7, lines: vec![] }, false);
        assert_eq!(c.take_effects(), [Effect::Write((encode(&cmd, "") + "\n").into_bytes())]);
        file_reply(&mut c, &["a", "b"], 0);
        assert_eq!(file_done(&mut c), [Effect::FileDone { id: 7, content: "ab".into(), status: 0 }]);
        // A status is passed on as it came.
        c.send(cmd.clone(), Handler::File { id: 8, lines: vec![] }, false);
        c.take_effects();
        file_reply(&mut c, &[], 2);
        assert_eq!(file_done(&mut c), [Effect::FileDone { id: 8, content: String::new(), status: 2 }]);

        // An abort is -1.
        let mut c = framing_root();
        c.send(cmd.clone(), Handler::File { id: 7, lines: vec![] }, false);
        c.take_effects();
        c.handle_unhook();
        assert_eq!(file_done(&mut c), [Effect::FileDone { id: 7, content: String::new(), status: -1 }]);

        // So is a cancel of a queued one (told when its turn comes).
        let mut c = framing_root();
        c.send(cmd.clone(), Handler::File { id: 1, lines: vec![] }, false);
        c.send(cmd.clone(), Handler::File { id: 2, lines: vec![] }, false);
        c.take_effects();
        c.cancel_enqueued(&|x| matches!(x, Command::FramerFile(_)));
        file_reply(&mut c, &["x"], 0);
        assert_eq!(
            file_done(&mut c),
            [Effect::FileDone { id: 1, content: "x".into(), status: 0 }, Effect::FileDone { id: 2, content: String::new(), status: -1 }]
        );
    }

    #[test]
    fn file_replies_are_capped_per_request() {
        use crate::ssh_files::{FETCH_REPLY_MAX, OVERRUN_STATUS};
        // A fetch reply past 16 KiB fails that request, never the conductor (P8).
        let mut c = framing_root();
        c.send(file_cmd(fetch("/tmp")), Handler::File { id: 9, lines: vec![] }, false);
        c.take_effects();
        let big = "A".repeat(FETCH_REPLY_MAX / 2 + 1);
        file_reply(&mut c, &[&big, &big, "more"], 0);
        let effects = c.take_effects();
        assert!(!effects.iter().any(|e| matches!(e, Effect::Abort(_))), "{effects:?}");
        assert!(effects.contains(&Effect::FileDone { id: 9, content: String::new(), status: OVERRUN_STATUS }), "{effects:?}");
        assert!(!c.failed() && c.framing());
        // The next request is served.
        c.send(file_cmd(stat("/tmp")), Handler::File { id: 10, lines: vec![] }, false);
        c.take_effects();
        file_reply(&mut c, &["ok"], 0);
        assert_eq!(file_done(&mut c), [Effect::FileDone { id: 10, content: "ok".into(), status: 0 }]);

        // The running byte total sums across lines: 163 lines of 100 bytes fit a fetch's
        // 16 KiB, the 164th does not (a few hundred lines only: this test log is quadratic).
        let line = "A".repeat(100);
        for (n, want) in [(163usize, 0), (164, OVERRUN_STATUS)] {
            c.send(file_cmd(fetch("/tmp")), Handler::File { id: 20, lines: vec![] }, false);
            c.take_effects();
            let lines: Vec<&str> = (0..n).map(|_| line.as_str()).collect();
            file_reply(&mut c, &lines, 0);
            let effects = c.take_effects();
            let done = effects.iter().find_map(|e| match e { Effect::FileDone { id: 20, status, .. } => Some(*status), _ => None });
            assert_eq!(done, Some(want), "{n} lines");
            assert!(!c.failed() && c.framing());
        }

        // The line count is `ssh_files::reply_fits`' (tested there): this conductor's test log
        // clones the state on every line, so 100000 lines here would take gigabytes.
    }

    #[test]
    fn a_failed_conductor_tells_written_file_requests() {
        // P5: a written (in flight) file request is answered -1 when the conductor fails.
        let mut c = framing_root();
        c.send(file_cmd(stat("/a")), Handler::File { id: 1, lines: vec![] }, false);
        c.send(file_cmd(stat("/b")), Handler::File { id: 2, lines: vec![] }, false);
        c.take_effects();
        assert_eq!(c.in_flight(), Some(&file_cmd(stat("/a"))));
        c.fail("boom");
        let effects = c.take_effects();
        let done: Vec<&Effect> = effects.iter().filter(|e| matches!(e, Effect::FileDone { .. })).collect();
        assert_eq!(done.len(), 2, "{effects:?}");
        for (i, e) in done.iter().enumerate() {
            assert_eq!(**e, Effect::FileDone { id: i as u64 + 1, content: String::new(), status: -1 });
        }
        // A popped conductor answers them through `abort_files`.
        let mut c = framing_root();
        c.send(file_cmd(stat("/a")), Handler::File { id: 5, lines: vec![] }, false);
        c.take_effects();
        c.abort_files();
        assert_eq!(file_done(&mut c), [Effect::FileDone { id: 5, content: String::new(), status: -1 }]);
        c.abort_files();
        assert!(file_done(&mut c).is_empty(), "answered once");
    }
}
