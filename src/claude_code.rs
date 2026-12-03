//! The Claude Code integration's pure half (`OB`, `MC`, `HM`, `CWT`): the settings.json hook
//! merge and strip, the health checks, the menu rule, the steps and every text. The person's
//! `settings.json` is theirs: a file that cannot be read or parsed is never written, only
//! Termurion's own cc-status entries are touched, a backup is kept, and the write is a temp file
//! renamed over the old one. Every path is passed in, so a test never reaches the real
//! `%USERPROFILE%\.claude`.

pub mod hook_command;

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// The hook events, in iTerm2's order (`OB:1595`).
pub const HOOK_EVENTS: [&str; 10] = ["UserPromptSubmit", "Stop", "StopFailure", "Notification", "PermissionRequest", "SessionEnd", "PreToolUse", "PostToolUse", "SessionStart", "SubagentStop"];
/// The hook program, beside termurion.exe (`src/bin/cc-status.rs`).
pub const EXE: &str = "cc-status.exe";
/// iTerm2's `NoSyncClaudeCodeIntegrationCompleted`.
pub const COMPLETED_KEY: &str = "NoSyncClaudeCodeIntegrationCompleted";
/// The folder the hook was last installed in (iTerm2's config dir path).
pub const DIR_KEY: &str = "NoSyncClaudeCodeConfigDirPath";
/// The hooks cache: set by a successful install, cleared by an uninstall.
pub const HOOKS_KEY: &str = "NoSyncClaudeCodeHooksInstalled";
/// The triggers cache: true when every eligible profile has both workgroup triggers
/// (`iTermUserDefaults.m:31`, no `NoSync` prefix, R13xy-10).
pub const TRIGGERS_INSTALLED_KEY: &str = "ClaudeCodeTriggersInstalled";
/// Set by "_Yes" and "Never" on the announcement.
pub const WATCHER_OFF_KEY: &str = "NoSyncDisableClaudeWatcher";
/// The repair prompt's silence identifier.
pub const REPAIR_ID: &str = "NoSyncSuppressClaudeCodeIntegrationRepairPrompt";
/// The announcement bar's identifier (`ClaudeCodeStatusTool`).
pub const WATCHER_BAR: &str = "ClaudeCodeStatusTool";
/// The announcement shows when this many sessions run claude.
pub const WATCHER_THRESHOLD: usize = 3;
pub const HELP_URL: &str = crate::links::HELP_CLAUDE_CODE;

// ---- texts ("Claude Code texts")
pub const INTRO_TITLE: &str = "Before You Start";
pub const INTRO_LEAD: &str = "Don\u{2019}t panic! All of this can be undone later via Termurion > Uninstall Claude Code Integration.";
pub const WHAT_CHANGES: &str = "What gets changed";
pub const LEARN_MORE: &str = "Learn more about the Claude Code integration";
pub const CONTINUE: &str = "Continue";
pub const PANEL_TITLE: &str = "Claude Code Integration Setup";
pub const NEXT: &str = "Next";
pub const DO_IT: &str = "Do It";
pub const BACK: &str = "Back";
pub const CLOSE: &str = "Close";
pub const HOOK_FAILED: &str = "Failed to install hook";
pub const UNINSTALL_HEADING: &str = "Uninstall Claude Code Integration?";
pub const UNINSTALL: &str = "Uninstall";
pub const REMOVE_FAILED_HEADING: &str = "Couldn\u{2019}t Remove Hooks";
pub const CONTINUE_BUTTON: &str = "Continue";
pub const DISABLE_API_HEADING: &str = "Disable the Python API?";
pub const DISABLE_API_TEXT: &str = "The installer enabled Termurion\u{2019}s Python API. Other scripts or integrations may be using it now. Leave it enabled, or turn it off?";
pub const LEAVE_ENABLED: &str = "Leave Enabled";
pub const DISABLE: &str = "Disable";
pub const BROKEN_HEADING: &str = "Claude Code Integration Looks Broken";
pub const REINSTALL: &str = "Reinstall";
pub const NOT_NOW: &str = "Not Now";
pub const WATCHER_TEXT: &str = "Want to try Termurion\u{2019}s Claude Code integration?";
pub const WATCHER_BUTTONS: [&str; 3] = ["_Yes", "Never", "Ask Later"];

/// The settings the person is asked about: "\u{2022} ..." lines.
pub fn bullets(settings: &Path) -> String {
    format!(
        "\u{2022} Termurion\u{2019}s Python API is enabled\n\u{2022} A cc-status hook is added to {}\n\u{2022} The toolbelt is shown\n\u{2022} A Claude Code workgroup is added to Termurion\u{2019}s settings\n\u{2022} Enter/Exit Workgroup triggers are added to the profiles you pick",
        settings.display()
    )
}

pub fn write_failed(path: &Path, e: impl std::fmt::Display) -> String {
    format!("Could not write to {}: {e}", path.display())
}

pub fn read_failed(path: &Path, e: impl std::fmt::Display) -> String {
    format!("Could not read {}: {e}", path.display())
}

pub fn not_json(path: &Path) -> String {
    format!("{} couldn\u{2019}t be parsed as JSON. Open it in a text editor and check it for syntax errors.", path.display())
}

/// `%USERPROFILE%` is not set, so Claude Code's folder cannot be found.
pub const NO_PROFILE: &str = "Could not find your user folder (USERPROFILE is not set).";

/// The hook program is not beside termurion.exe: a hook pointing at nothing would fail at every
/// Claude Code event.
pub fn missing_exe(exe: &Path) -> String {
    format!("{} was not found. Reinstall Termurion, then try again.", exe.display())
}

pub fn uninstall_text(path: &Path) -> String {
    format!("This removes the cc-status hook from {}, the Claude Code workgroup from your settings, and the Enter/Exit Workgroup triggers from every profile. You can reinstall any time using Termurion > Install Claude Code Integration.", path.display())
}

pub fn remove_failed(detail: &str) -> String {
    format!("{detail} Continue removing the workgroup and triggers anyway? cc-status will keep running until you fix the underlying issue and try again.")
}

pub fn broken_text(path: &Path) -> String {
    format!("Termurion\u{2019}s cc-status hook is no longer in {}. This usually means Claude Code rewrote that file. Reinstall the hook so per-tab status indicators (\u{201C}Working\u{2026},\u{201D} \u{201C}Waiting\u{2026}\u{201D}) work again?", path.display())
}

/// The hook command for the exe: its path with forward slashes in double quotes, a form cmd
/// and Git Bash both run as a program.
pub fn hook_command(exe: &Path) -> String {
    format!("\"{}\"", exe.to_string_lossy().replace('\\', "/"))
}

/// What the install steps are, and what each says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    EnablePythonApi,
    /// Session cookies, which cc-status needs to be heard (its own question).
    EnableCookie,
    InstallHook,
    ShowToolbelt,
    /// Adds the Claude Code workgroup to Termurion's workgroups (iTerm2's step 4).
    InstallWorkgroup,
    /// Adds Enter/Exit Workgroup triggers to the profiles the person picks (iTerm2's step 5).
    InstallTriggers,
}

impl Step {
    pub fn title(self) -> &'static str {
        match self {
            Step::EnablePythonApi => "Enable Python API",
            Step::EnableCookie => "Enable Session Cookies",
            Step::InstallHook => "Install Hook",
            Step::ShowToolbelt => "Show Toolbelt",
            Step::InstallWorkgroup => "Install Workgroup",
            Step::InstallTriggers => "Auto-Enter Workgroup",
        }
    }

    pub fn button(self) -> &'static str {
        match self {
            Step::EnablePythonApi | Step::EnableCookie => "Enable",
            Step::InstallHook | Step::InstallWorkgroup | Step::InstallTriggers => "Install",
            Step::ShowToolbelt => "Show",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Step::EnablePythonApi => "The Claude Code integration relies on Termurion\u{2019}s Python API to find sessions running Claude and track their status.\n\nThe Python API is currently disabled. Setup can\u{2019}t continue until it is enabled. Click Enable to turn it on.",
            Step::EnableCookie => "The hook runs in a new process that has to prove it belongs to a Termurion session. Session cookies let it do that.\n\nWith cookies on, every new session gets a secret that lets a program running in it use Termurion\u{2019}s Python API without a prompt. Click Enable and confirm to turn them on. Setup cannot go on without them: Cancel leaves them as they are, and you can close setup.",
            Step::InstallHook => "Install a Claude Code hook that lets Termurion detect Claude\u{2019}s state (working, waiting, idle) and display it in the Session Status tool.\n\nThis adds a hook to your Claude Code settings that runs automatically as Claude works.",
            Step::ShowToolbelt => "Show the toolbelt and enable the Session Status tool. The toolbelt appears on the right side of your terminal window.\n\nYou can toggle the toolbelt from View > Toolbelt > Show Toolbelt (the menu shows its shortcut).",
            Step::InstallWorkgroup => "Install the Claude Code workgroup, which groups your main Claude session with two peer sessions: a diff viewer and a code-review session. You can switch between them with one click.\n\nYou can customize this layout later in Settings > Arrangements > Workgroups.",
            Step::InstallTriggers => "Pick the terminal profiles where you run claude. Termurion will add triggers so the Claude Code workgroup is entered automatically when claude starts and exited when it stops.\n\nWithout this, you can still enter the workgroup manually via Shell > Workgroups > Claude Code.",
        }
    }
}

// ---- impl begin
/// "Enable Session Cookies?": the step's own question (a closed window is Cancel).
pub const COOKIE_HEADING: &str = "Enable Session Cookies?";
pub const COOKIE_TEXT: &str = "New Termurion sessions will get a secret cookie that lets any program running in them use Termurion\u{2019}s Python API without asking you. The Claude Code hook needs it to report status. Cancel leaves cookies as they are.";
pub const COOKIE_BUTTONS: [&str; 2] = ["Enable", "Cancel"];
/// Set while the cookie setting is on because Termurion turned it on (with the person's OK) and
/// nobody changed it since: any other change of the setting clears it (`Globals::set`).
pub const COOKIE_BY_KEY: &str = "NoSyncClaudeCodeTurnedOnCookie";

/// The cookie setting and whether Termurion is the one who turned it on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CookieState {
    pub on: bool,
    pub by_termurion: bool,
}

impl CookieState {
    /// The person said Enable: on, and Termurion's own only when it was off.
    pub fn enabled(self) -> CookieState {
        if self.on { self } else { CookieState { on: true, by_termurion: true } }
    }

    /// Undo what Termurion did, and only that: a setting the person made is left as it is.
    pub fn reverted(self) -> CookieState {
        if self.by_termurion { CookieState { on: false, by_termurion: false } } else { self }
    }
}

/// Whether two paths name the same folder: by final path when both exist (a junction, a
/// substitute drive or a short name included), else by absolute path with the same separators,
/// no trailing separator and no case (Windows ignores case).
pub fn same_path(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| crate::localfs::LocalPath::judge(p).and_then(|p| crate::localfs::canonicalize(&p));
    if let (Some(x), Some(y)) = (real(a), real(b)) {
        return lexical(x.path()) == lexical(y.path());
    }
    lexical(a) == lexical(b)
}

fn lexical(p: &Path) -> Vec<String> {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    abs.components().map(|c| c.as_os_str().to_string_lossy().to_lowercase()).collect()
}

/// Where Claude Code keeps its settings: `CLAUDE_CONFIG_DIR` (a leading `~` is the profile
/// folder), else `<profile>\.claude`. Termurion has no login shell to ask, so only its own
/// environment counts. A relative value or a network folder means nothing safe here and
/// falls back to the default.
pub fn config_dir(env_value: Option<&str>, userprofile: &Path) -> PathBuf {
    let default = userprofile.join(".claude");
    let Some(v) = env_value.map(str::trim).filter(|v| !v.is_empty()) else { return default };
    if v == "~" {
        return userprofile.to_path_buf();
    }
    if let Some(rest) = v.strip_prefix("~\\").or_else(|| v.strip_prefix("~/")) {
        return userprofile.join(rest.trim_start_matches(['\\', '/']));
    }
    let p = PathBuf::from(v);
    if p.is_absolute() && !is_network(v) { p } else { default }
}

/// A `\\host` or `//host` path: never probed, never written to.
fn is_network(path: &str) -> bool {
    crate::scripts::is_network_path(path)
}

pub fn settings_path(dir: &Path) -> PathBuf {
    dir.join("settings.json")
}

/// The program a hook command runs: the text in double quotes, else the whole command.
pub fn command_path(command: &str) -> String {
    let c = command.trim();
    match c.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or_default().to_string(),
        None => c.to_string(),
    }
}

/// Whether a hook command refers to the status hook (`CCStatusHookCommand.refersToCCStatus`): a word
/// whose last part is cc-status or cc-status.exe, however it is spelled (`$HOME/...`, `~/...`, in a
/// wrapper), or `it2 handle-agent-hook`. A command that only mentions the name (`echo cc-status`,
/// `> /tmp/cc-status`) is not ours. An older install's unquoted path with backslashes is one word
/// with no shell meaning, so it is read as a plain path.
pub fn is_cc_status(command: &str) -> bool {
    let c = command.trim();
    let plain = !c.is_empty() && c.chars().all(|ch| !ch.is_whitespace() && !"\"'`$;|&<>()".contains(ch));
    if plain && c.contains('\\') {
        return c.rsplit(['/', '\\']).next().is_some_and(|b| matches!(b.to_ascii_lowercase().as_str(), "cc-status" | "cc-status.exe"));
    }
    hook_command::refers_to_hook(c)
}

/// The settings file's text from what reading it returned. Only a missing file is `None`;
/// every other error refuses (the file is left alone). A byte order mark is dropped and an
/// empty file reads as `{}`.
pub fn read_settings(r: std::io::Result<Vec<u8>>, path: &Path) -> Result<Option<String>, String> {
    let bytes = match r {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(read_failed(path, e)),
    };
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| read_failed(path, "the file is not UTF-8"))?;
    Ok(Some(if text.trim().is_empty() { "{}".to_string() } else { text.to_string() }))
}

fn pretty(v: &Value) -> String {
    let mut text = serde_json::to_string_pretty(v).unwrap_or_default();
    text.push('\n');
    text
}

fn parse_object(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text).ok().filter(Value::is_object)
}

/// An object with its keys in order (the objects Termurion creates; the person's keep theirs).
fn sorted_object(entries: Vec<(String, Value)>) -> Value {
    let mut entries = entries;
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Value::Object(entries.into_iter().collect())
}

fn fresh_group(command: &str) -> Value {
    let entry = sorted_object(vec![("command".into(), command.into()), ("type".into(), "command".into())]);
    sorted_object(vec![("hooks".into(), Value::Array(vec![entry]))])
}

/// What a reinstall does with an existing hook command that refers to the hook
/// (`existingHookAction`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExistingAction {
    /// It runs the hook, or might: keep it as it is.
    Keep,
    /// Make it run our command.
    Rewrite,
    /// It cannot run the hook but runs something of the person's too: leave it, add ours beside it.
    AddAlongside,
}

/// A plain absolute path is the form the installer writes, so it is updated whenever it differs.
/// Anything else was written by the person (`$HOME/...` for a settings.json shared between
/// computers, a wrapper that tolerates a missing program): kept unless every reference resolves to
/// a path that is not a program, which means the hook cannot work. Even then a command that also
/// runs something else is not replaced, since that would drop the rest of it.
pub fn existing_action(existing: &str, command: &str, env: &dyn Fn(&str) -> Option<String>, is_executable: &dyn Fn(&str) -> bool) -> ExistingAction {
    if existing == command {
        return ExistingAction::Keep;
    }
    if hook_command::is_installer_form(existing) {
        return ExistingAction::Rewrite;
    }
    let resolutions = hook_command::resolutions(existing, env, is_executable);
    let broken = !resolutions.is_empty() && resolutions.iter().all(|r| matches!(r, hook_command::Resolution::NotExecutable(_)));
    if !broken {
        return ExistingAction::Keep;
    }
    if hook_command::runs_only_hook(existing) { ExistingAction::Rewrite } else { ExistingAction::AddAlongside }
}

/// The process environment, as hook commands are judged here (Termurion has no login shell to ask).
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// One event's groups with the hook run once: the first existing entry of ours is kept, rewritten
/// or left beside a new one as `existing_action` decides; further entries that only run the hook
/// are removed (the agent would run each), and a group emptied by that goes.
fn merge_event(groups: &mut Vec<Value>, command: &str, env: &dyn Fn(&str) -> Option<String>, is_executable: &dyn Fn(&str) -> bool) {
    let mut found = false;
    let mut g = 0;
    while g < groups.len() {
        let Some(Value::Array(entries)) = groups[g].get_mut("hooks") else {
            g += 1;
            continue;
        };
        let mut removed = false;
        let mut e = 0;
        while e < entries.len() {
            let Some(existing) = entries[e].get("command").and_then(Value::as_str).filter(|c| is_cc_status(c)).map(str::to_string) else {
                e += 1;
                continue;
            };
            if found {
                if hook_command::runs_only_hook(&existing) {
                    entries.remove(e);
                    removed = true;
                    continue;
                }
                e += 1;
                continue;
            }
            match existing_action(&existing, command, env, is_executable) {
                ExistingAction::Keep => found = true,
                ExistingAction::Rewrite => {
                    found = true;
                    if entries[e]["command"] != command {
                        entries[e]["command"] = command.into();
                    }
                }
                ExistingAction::AddAlongside => {}
            }
            e += 1;
        }
        if removed && entries.is_empty() {
            groups.remove(g);
            continue;
        }
        g += 1;
    }
    if !found {
        groups.push(fresh_group(command));
    }
}

/// The settings with Termurion's hook on all ten events (`OB:1581-1726`): an old cc-status entry is
/// rewritten in place, any other hook stays, an event with none gets a group of its own.
/// Nothing of the person's is removed, and a file that is already right comes back byte for
/// byte. Text that is not a JSON object is an `Err`: it is refused, never replaced (iTerm2
/// starts from `{}`); the caller names the file.
pub fn merge(existing: Option<&str>, command: &str) -> Result<String, String> {
    merge_with(existing, command, &process_env, &runnable_path)
}

/// `merge` with the environment and the program check supplied (a test never reads the real ones).
pub fn merge_with(existing: Option<&str>, command: &str, env: &dyn Fn(&str) -> Option<String>, is_executable: &dyn Fn(&str) -> bool) -> Result<String, String> {
    let original = match existing {
        None => Value::Object(Map::new()),
        Some(t) => parse_object(t).ok_or_else(|| "settings.json is not a JSON object".to_string())?,
    };
    let mut root = original.clone();
    let obj = root.as_object_mut().expect("an object");
    if !obj.get("hooks").is_some_and(Value::is_object) {
        obj.insert("hooks".into(), Value::Object(Map::new()));
    }
    let hooks = obj.get_mut("hooks").and_then(Value::as_object_mut).expect("an object");
    let mut missing = Vec::new();
    for event in HOOK_EVENTS {
        let present = hooks.contains_key(event);
        match hooks.get_mut(event) {
            Some(Value::Array(groups)) => merge_event(groups, command, env, is_executable),
            _ if present => {
                hooks.insert(event.into(), Value::Array(vec![fresh_group(command)]));
            }
            _ => missing.push(event),
        }
    }
    // New events go in sorted order after the person's own.
    missing.sort_unstable();
    for event in missing {
        hooks.insert(event.into(), Value::Array(vec![fresh_group(command)]));
    }
    if root == original
        && let Some(t) = existing {
            return Ok(t.to_string());
        }
    Ok(pretty(&root))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StripError {
    Unreadable(String),
    Malformed,
    WriteFailed(String),
}

impl StripError {
    /// iTerm2's text for each cause (`OB:158-237`).
    pub fn text(&self, path: &Path) -> String {
        match self {
            StripError::Malformed => not_json(path),
            StripError::Unreadable(_) => format!("Could not read {} \u{2014} check the file\u{2019}s permissions.", path.display()),
            StripError::WriteFailed(_) => format!("Could not write to {} \u{2014} check the file\u{2019}s permissions.", path.display()),
        }
    }
}

/// Removes Termurion's cc-status entries, then the groups, events and `hooks` that this left
/// empty, and nothing else; text with none of ours comes back as it was. An entry that also runs
/// something of the person's (`cc-status && notify`) stays: removing it would stop that too.
pub fn strip(text: &str) -> Result<String, StripError> {
    let original = parse_object(text).ok_or(StripError::Malformed)?;
    let mut root = original.clone();
    if let Some(Value::Object(hooks)) = root.get_mut("hooks") {
        let mut kept = Map::new();
        let mut removed_any = false;
        for (event, value) in std::mem::take(hooks) {
            let Value::Array(groups) = value else {
                kept.insert(event, value);
                continue;
            };
            let mut event_removed = false;
            let mut left = Vec::new();
            for mut group in groups {
                let mut emptied = false;
                if let Some(Value::Array(entries)) = group.get_mut("hooks") {
                    let before = entries.len();
                    entries.retain(|e| !e.get("command").and_then(Value::as_str).is_some_and(|c| is_cc_status(c) && hook_command::runs_only_hook(c)));
                    emptied = entries.len() != before && entries.is_empty();
                    event_removed |= entries.len() != before;
                }
                if !emptied {
                    left.push(group);
                }
            }
            removed_any |= event_removed;
            if !(event_removed && left.is_empty()) {
                kept.insert(event, Value::Array(left));
            }
        }
        *hooks = kept;
        if removed_any && hooks.is_empty() {
            root.as_object_mut().expect("an object").retain(|k, _| k != "hooks");
        }
    }
    if root == original {
        return Ok(text.to_string());
    }
    Ok(pretty(&root))
}

/// The hook commands of an event's groups that refer to the hook.
fn hook_commands(groups: &Value) -> impl Iterator<Item = &str> {
    groups.as_array().into_iter().flatten().filter_map(|g| g.get("hooks")?.as_array()).flatten().filter_map(|e| e.get("command")?.as_str()).filter(|c| is_cc_status(c))
}

/// The strict check (`OB:461-495`): all ten events have a cc-status entry that works. A command
/// works when some reference to the hook resolves to a program, or cannot be resolved without
/// running a shell: like Claude Code, we cannot know whether such a command works, and a false
/// alarm at every launch is worse than missing a rare real breakage.
pub fn healthy(text: Option<&str>, runnable: &dyn Fn(&str) -> bool) -> bool {
    healthy_in(text, &process_env, runnable)
}

/// `healthy` with the environment that expands `~` and variables supplied.
pub fn healthy_in(text: Option<&str>, env: &dyn Fn(&str) -> Option<String>, runnable: &dyn Fn(&str) -> bool) -> bool {
    let Some(root) = text.and_then(parse_object) else { return false };
    let Some(hooks) = root.get("hooks") else { return false };
    HOOK_EVENTS.iter().all(|e| {
        hooks.get(e).is_some_and(|g| {
            hook_commands(g).any(|c| hook_command::resolutions(c, env, runnable).iter().any(|r| !matches!(r, hook_command::Resolution::NotExecutable(_))))
        })
    })
}

/// The loose check (`OB:505-525`): any cc-status entry on any event.
pub fn any_hook(text: Option<&str>) -> bool {
    let Some(root) = text.and_then(parse_object) else { return false };
    root.get("hooks").and_then(Value::as_object).is_some_and(|h| h.values().any(|g| hook_commands(g).next().is_some()))
}

/// The distinct hook commands in the text, in order. After an uninstall these are the ones it left
/// in place because they also run something of the person's (`ccStatusCommandsOnDisk`).
pub fn hook_commands_in(text: Option<&str>) -> Vec<String> {
    let Some(root) = text.and_then(parse_object) else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for event in HOOK_EVENTS {
        for c in root.get("hooks").and_then(|h| h.get(event)).into_iter().flat_map(hook_commands) {
            if !out.iter().any(|o| o == c) {
                out.push(c.to_string());
            }
        }
    }
    out
}

/// After an uninstall: "Some Hooks Were Left in Place" and why.
pub const KEPT_HEADING: &str = "Some Hooks Were Left in Place";

pub fn kept_text(path: &Path, commands: &[String]) -> String {
    format!("Some hook commands in {} refer to Termurion\u{2019}s status hook but also run other programs, so Uninstall didn\u{2019}t remove them. If you don\u{2019}t want them anymore, edit the file by hand:\n\n{}", path.display(), commands.join("\n"))
}

/// Whether a hook's program exists as a file. A network path is never probed.
pub fn runnable_path(path: &str) -> bool {
    !is_network(path) && crate::localfs::is_local_file(Path::new(path))
}

/// "Known" (`MC:24-39`, `CCM:integrationKnownToHaveExisted`): any artifact (the hooks cache, the
/// workgroup, the triggers cache) or the completed flag says the integration is in.
pub fn known(hooks_cache: bool, workgroup_installed: bool, triggers_installed: bool, completed: bool) -> bool {
    hooks_cache || workgroup_installed || triggers_installed || completed
}

/// Which of Install, Reinstall and Uninstall are enabled (muda cannot hide an item).
pub fn menu_enabled(known: bool) -> [bool; 3] {
    [!known, known, known]
}

/// The setup's steps: the API step only while the API is off, the cookie step only while
/// cookies are off.
pub fn steps(api_enabled: bool, cookie_on: bool) -> Vec<Step> {
    let mut v = Vec::new();
    if !api_enabled {
        v.push(Step::EnablePythonApi);
    }
    // The hook reports only with a cookie, so a setup with it off always asks.
    if !cookie_on {
        v.push(Step::EnableCookie);
    }
    // Every other step is always listed so a person sees what is already done (`CCO:714-721`).
    v.extend([Step::InstallHook, Step::ShowToolbelt, Step::InstallWorkgroup, Step::InstallTriggers]);
    v
}

/// The install steps already done when the setup opens, so they show their check mark
/// (`CCO:744-749`). The hook and the toolbelt are marked by the app from their own state.
pub fn pre_completed(workgroup_installed: bool, triggers_installed: bool) -> Vec<Step> {
    let mut v = Vec::new();
    if workgroup_installed {
        v.push(Step::InstallWorkgroup);
    }
    if triggers_installed {
        v.push(Step::InstallTriggers);
    }
    v
}

// ---- the workgroup triggers (`CCO:315-333`, `CCO:2111-2137`)

/// The job both triggers watch.
const JOB: &str = "claude";

fn trigger_value(action: &str, parameter: &str, event: crate::trigger_events::EventKind, params: toml::Table) -> toml::Value {
    let mut t = crate::triggers::Trigger {
        regex: String::new(),
        action: action.into(),
        parameter: parameter.into(),
        instant: false,
        enabled: true,
        name: String::new(),
        job: String::new(),
        match_type: event.match_type(),
        extra: toml::Table::new(),
    }
    .to_table();
    t.insert("eventParams".into(), toml::Value::Table(params));
    toml::Value::Table(t)
}

/// "Job Started: claude" enters the Claude Code workgroup (`makeEnterWorkgroupTrigger`).
pub fn enter_trigger() -> toml::Value {
    let params = toml::Table::from_iter([("jobName".to_string(), toml::Value::String(JOB.into()))]);
    trigger_value("iTermEnterWorkgroupTrigger", crate::workgroup::claude_code::WORKGROUP, crate::trigger_events::EventKind::JobStarted, params)
}

/// "Job Ended: claude" exits it, from the leader only: a peer's own claude ending or reloading
/// must not tear the workgroup down (`makeExitWorkgroupTrigger`).
pub fn exit_trigger() -> toml::Value {
    let params = toml::Table::from_iter([("jobName".to_string(), toml::Value::String(JOB.into())), (crate::triggers::LEADER_ONLY_KEY.to_string(), toml::Value::Boolean(true))]);
    trigger_value("iTermExitWorkgroupTrigger", "", crate::trigger_events::EventKind::JobEnded, params)
}

fn job_of(t: &toml::Table) -> Option<&str> {
    t.get("eventParams")?.as_table()?.get("jobName")?.as_str()
}

/// One of the triggers this installer manages: an Enter trigger for the Claude Code workgroup, or
/// an Exit trigger on the "claude" job, with or without the leader-only flag so an older install is
/// still recognized (and replaced on a reinstall, removed on an uninstall). A hand-made Exit trigger
/// on another job is not ours.
pub fn is_ours(trigger: &toml::Value) -> bool {
    let Some(t) = trigger.as_table() else { return false };
    match t.get("action").and_then(toml::Value::as_str) {
        Some("iTermEnterWorkgroupTrigger") => t.get("parameter").and_then(toml::Value::as_str) == Some(crate::workgroup::claude_code::WORKGROUP),
        Some("iTermExitWorkgroupTrigger") => job_of(t) == Some(JOB),
        _ => false,
    }
}

/// The list without our triggers; every other entry, whatever it is, stays as stored.
pub fn strip_ours(triggers: &[toml::Value]) -> Vec<toml::Value> {
    triggers.iter().filter(|t| !is_ours(t)).cloned().collect()
}

/// A profile's stored `Triggers` with our two added after the older copies are stripped (so a
/// reinstall upgrades in place). None when the list would pass the most a profile keeps: the
/// write point would cut the new ones off, so nothing is written.
pub fn with_ours(stored: Option<&toml::Value>) -> Option<toml::Value> {
    let existing: Vec<toml::Value> = stored.and_then(toml::Value::as_array).cloned().unwrap_or_default();
    let mut list = strip_ours(&existing);
    if list.len() + 2 > crate::triggers::MAX_TRIGGERS {
        return None;
    }
    list.push(enter_trigger());
    list.push(exit_trigger());
    Some(toml::Value::Array(list))
}

/// Whether a stored `Triggers` holds both of ours as installed: the Enter trigger, and an Exit
/// trigger on "claude" with the leader-only flag (a pre-flag install reads as not installed, so a
/// reinstall upgrades it).
pub fn has_both(stored: Option<&toml::Value>) -> bool {
    let list = stored.and_then(toml::Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let enter = list.iter().any(|t| t.as_table().is_some_and(|t| t.get("action").and_then(toml::Value::as_str) == Some("iTermEnterWorkgroupTrigger") && t.get("parameter").and_then(toml::Value::as_str) == Some(crate::workgroup::claude_code::WORKGROUP)));
    let exit = list.iter().any(|t| {
        t.as_table().is_some_and(|t| {
            t.get("action").and_then(toml::Value::as_str) == Some("iTermExitWorkgroupTrigger")
                && job_of(t) == Some(JOB)
                && t.get("eventParams").and_then(toml::Value::as_table).and_then(|p| p.get(crate::triggers::LEADER_ONLY_KEY)).and_then(toml::Value::as_bool) == Some(true)
        })
    });
    enter && exit
}

/// Whether the installer may write a profile's triggers: a saved profile, or a dynamic one only
/// when it is rewritable (the others are regenerated from their file, so an edit would be lost).
pub fn eligible(profile: &crate::profile::Profile) -> bool {
    !profile.bool(crate::dynamic_profiles::DYNAMIC_KEY) || profile.bool(crate::dynamic_profiles::REWRITABLE_KEY)
}

/// Whether the announcement may show (`CWT:13-213`).
pub fn watcher_enabled(off: bool, status_tool_last_use: f64, status_tool_visible: bool) -> bool {
    !off && status_tool_last_use <= 0.0 && !status_tool_visible
}

/// The backup kept beside a settings file before a change.
fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".termurion-backup");
    path.with_file_name(name)
}

/// Where a write to `path` goes, and whether `path` is a dangling link. People keep settings.json
/// in a dotfiles repo (GNU Stow, chezmoi) as a symlink: renaming a temp file over the link's own
/// path would replace the link with a regular file, so the real file silently stops getting changes
/// and the copy would not inherit its mode. Every link is resolved first, so the rename happens
/// next to the real file. A dangling link resolves to nothing, so writing through one replaces it
/// (iTerm2 7ade1ebf3, bc248c3ab).
fn write_target(path: &Path) -> std::io::Result<(crate::localfs::LocalPath, bool)> {
    use crate::localfs::{self, judge_io};
    let local = judge_io(path)?;
    if !localfs::lstat(&local).is_ok_and(|s| s.is_link) {
        return Ok((local, false));
    }
    match localfs::canonicalize(&local) {
        Some(real) => Ok((real, false)),
        // The link leads somewhere that exists but the judge refused (a network share): not ours to write.
        None if localfs::stat(&local).is_ok() => Err(localfs::refused()),
        None => Ok((local, true)),
    }
}

/// Writes `bytes` to `dest` through a temp file made beside it: a random name, created exclusively and
/// never through a link (a link planted at a guessed name would otherwise carry the person's API keys
/// elsewhere, or truncate a file such as authorized_keys), with the mode of `like`, then renamed over
/// `dest`, which replaces a link at that name instead of following it. The temp file never outlives a
/// failure.
fn write_beside(dir: &crate::localfs::LocalPath, dest: &crate::localfs::LocalPath, bytes: &[u8], like: Option<&std::fs::File>) -> std::io::Result<()> {
    use crate::localfs::{self, judge_io};
    use std::io::Write;
    let name = dest.path().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = dir.unfollowed(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple())).ok_or_else(localfs::refused)?;
    let written = (|| {
        let mut f = localfs::create_new_like(&temp, like)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        localfs::rename(&judge_io(temp.path())?, dest)
    })();
    if written.is_err() {
        let _ = localfs::remove_unfollowed(&temp);
    }
    written
}

/// Writes `text` over the real file (a link is resolved first, see `write_target`), which keeps its
/// mode; with `backup`, the file being replaced is first written aside the same way. A dangling link is
/// replaced by a new file with the mode any new file gets. A failure names settings.json, never a temp
/// file (`write_failed`).
fn write_replacing(path: &Path, text: &str, backup: bool) -> std::io::Result<()> {
    use crate::localfs::{self, judge_io};
    let (local, dangling) = write_target(path)?;
    let real = local.path().to_path_buf();
    let dir = local.parent().ok_or_else(localfs::refused)?;
    let source = if dangling { None } else { localfs::open(&local).ok() };
    if backup && let Some(src) = source.as_ref() {
        let kept = localfs::read(&local)?;
        write_beside(&dir, &judge_io(backup_path(&real))?, &kept, Some(src))?;
    }
    write_beside(&dir, &local, text.as_bytes(), source.as_ref())
}

/// What the Claude Code hook has said about a session, kept apart from what is displayed
/// (`ClaudeCodeHookFacts`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookFacts {
    pub turn_open: Option<bool>,
    pub background_tasks: i64,
    pub last_message: Option<String>,
}

/// State reported by an agent via OSC 7501 (`ProgramStatusReport.State`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

/// Combined outcome of an agent report and hook facts (`ClaudeCodeStatusOverlay.Resolution`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OverlayResolution {
    AsReported,
    Background(i64),
    Detail(String),
}

/// Resolves an agent status report against the Claude Code hook's facts (`ClaudeCodeStatusOverlay.resolve`).
pub fn resolve_overlay(state: ReportState, is_root: bool, has_message: bool, facts: &HookFacts) -> OverlayResolution {
    match state {
        ReportState::Blocked | ReportState::Error | ReportState::Clear => return OverlayResolution::AsReported,
        ReportState::Working | ReportState::Done | ReportState::Idle => {}
    }
    if facts.turn_open != Some(false) {
        return OverlayResolution::AsReported;
    }
    if facts.background_tasks > 0 {
        return OverlayResolution::Background(facts.background_tasks);
    }
    if matches!(state, ReportState::Done | ReportState::Idle)
        && is_root
        && !has_message
        && let Some(msg) = facts.last_message.as_deref().filter(|m| !m.is_empty())
    {
        return OverlayResolution::Detail(msg.to_string());
    }
    OverlayResolution::AsReported
}

/// One OSC 7501 report snapshot held for merging with `cc-status` hook facts (`3e937a620`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentReport {
    pub state: ReportState,
    pub is_root: bool,
    pub message: Option<String>,
}

/// Coordinates OSC 7501 agent status reports with Claude Code hook facts on a session
/// (`ProgramStatusController` overlay state, `3e937a620`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentOverlay {
    pub reporting: bool,
    pub last_message: Option<String>,
    pub report: Option<AgentReport>,
}

impl AgentOverlay {
    /// Applies the status the most urgent OSC 7501 record asks for. With `claude` set the hook's
    /// facts are merged in (`3e937a620`); otherwise the record shows as reported.
    pub fn apply_report(&mut self, report: AgentReport, claude: bool, status: &mut crate::tabstatus::Status, ctl: &mut crate::tabstatus::Controller) -> bool {
        self.reporting = claude;
        self.report = Some(report);
        self.apply_resolved(status, ctl)
    }

    /// Parks a Claude Code hook write as facts while OSC 7501 is reporting, then re-evaluates
    /// the combined status (`claudeCodeHookDidWrite`).
    pub fn hook_did_write(&mut self, update: &crate::tabstatus::Update, status: &mut crate::tabstatus::Status, ctl: &mut crate::tabstatus::Controller) -> bool {
        let holds = update.preconditions_hold(status);
        let mut changed = ctl.apply(status, update.bookkeeping_only());
        if holds {
            if update.turn_open == Some(Some(true)) {
                self.last_message = None;
            }
            if let Some(st) = update.pairs.iter().rfind(|(k, _)| k == "status").map(|(_, v)| v.as_str()) {
                let detail = update.pairs.iter().rfind(|(k, _)| k == "detail").map(|(_, v)| v.as_str());
                if st == "done" || (st == "idle" && detail.is_some_and(|d| !d.is_empty())) {
                    self.last_message = detail.filter(|d| !d.is_empty()).map(str::to_string);
                } else {
                    self.last_message = None;
                }
            }
        }
        changed |= self.apply_resolved(status, ctl);
        changed
    }

    /// Recomputes and applies the overlaid status from the current report and hook facts.
    pub fn apply_resolved(&self, status: &mut crate::tabstatus::Status, ctl: &mut crate::tabstatus::Controller) -> bool {
        let Some(report) = &self.report else { return false };
        // Outside Claude Code the hook's facts have no say.
        let facts = if self.reporting { HookFacts { turn_open: status.turn_open, background_tasks: status.background_tasks, last_message: self.last_message.clone() } } else { HookFacts::default() };
        let has_message = report.message.as_deref().is_some_and(|m| !m.is_empty());
        let (st, dot, text, detail) = match resolve_overlay(report.state, report.is_root, has_message, &facts) {
            OverlayResolution::Background(count) => ("background", crate::cc_status::BACKGROUND, crate::cc_status::BACKGROUND, crate::cc_status::background_detail(count)),
            OverlayResolution::Detail(msg) => {
                let (st, dot, text) = crate::program_status::palette(report.state);
                (st, dot, text, msg)
            }
            OverlayResolution::AsReported => {
                let (st, dot, text) = crate::program_status::palette(report.state);
                (st, dot, text, report.message.clone().unwrap_or_default())
            }
        };
        if st.is_empty() {
            return false;
        }
        let pairs = vec![
            ("status".to_string(), st.to_string()),
            ("indicator".to_string(), dot.to_string()),
            ("status-color".to_string(), text.to_string()),
            ("detail".to_string(), detail),
        ];
        ctl.apply(status, crate::tabstatus::Update { pairs, ..Default::default() })
    }

    pub fn reset(&mut self) {
        self.reporting = false;
        self.last_message = None;
        self.report = None;
    }
}

/// The settings file's bytes, judged before it is read (the folder may be a stored one, P17).
fn read_judged(path: &Path) -> std::io::Result<Vec<u8>> {
    crate::localfs::judge_io(path).and_then(|p| crate::localfs::read(&p))
}

/// Adds the hook to the settings file at `path`, creating the folder and file when missing.
/// Returns whether the file changed. Every failure is one text and leaves the file as it was.
pub fn install_to(path: &Path, command: &str) -> Result<bool, String> {
    let existing = read_settings(read_judged(path), path)?;
    let merged = merge(existing.as_deref(), command).map_err(|_| not_json(path))?;
    if existing.as_deref() == Some(merged.as_str()) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        crate::localfs::judge_io(dir).and_then(|d| crate::localfs::create_dir_all(&d)).map_err(|e| write_failed(path, e))?;
    }
    write_replacing(path, &merged, existing.is_some()).map_err(|e| write_failed(path, e))?;
    Ok(true)
}

/// Removes the hook from the settings file at `path`; a missing file is success.
pub fn uninstall_from(path: &Path) -> Result<(), StripError> {
    let text = match read_settings(read_judged(path), path) {
        Ok(None) => return Ok(()),
        Ok(Some(t)) => t,
        Err(e) => return Err(StripError::Unreadable(e)),
    };
    let stripped = strip(&text)?;
    if stripped == text {
        return Ok(());
    }
    write_replacing(path, &stripped, true).map_err(|e| StripError::WriteFailed(e.to_string()))
}

/// The settings file of the folder the hook was installed in before, when it is not the one in
/// use. The stored folder is untrusted (P17): it must be an absolute local path with no parent
/// steps and name a folder that exists; only that folder's `settings.json` is returned.
pub fn old_folder_settings(stored: &str, current: &Path) -> Option<PathBuf> {
    let s = stored.trim();
    if s.is_empty() || is_network(s) {
        return None;
    }
    let dir = PathBuf::from(s);
    if !dir.is_absolute() || dir.components().any(|c| matches!(c, std::path::Component::ParentDir)) || !crate::localfs::is_local_dir(&dir) {
        return None;
    }
    // The folders are compared, never the raw text: a stored "C:/cc" is the folder "C:\cc\settings.json" is in.
    let same = current.parent().is_some_and(|p| same_path(&dir, p));
    (!same).then(|| settings_path(&dir))
}
// ---- which runs of claude are worth offering the integration for (iTerm2 afce7c434)

/// What claude's command line says about the run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeInvocation {
    /// A one-off run that never becomes a session here: `-p`, `--version`, a management subcommand.
    NonInteractive,
    /// Nothing on the command line rules out a session. A bare `claude` and `claude "fix the bug"`
    /// are sessions, but so is anything not recognized, so this is not proof of one.
    Undetermined,
}

/// Flags that make claude exit without starting a session in this terminal.
const NON_INTERACTIVE_FLAGS: [&str; 8] = ["-p", "--print", "-v", "--version", "-h", "--help", "--bg", "--background"];

/// Subcommands, as of Claude Code 2.1.289 plus a few older ones. None starts a session, even the
/// ones that prompt. `attach` is missing on purpose: it opens a background session in this terminal.
const SUBCOMMANDS: [&str; 22] = [
    "agents", "auth", "auto-mode", "config", "doctor", "gateway", "import", "install", "kill", "logs", "mcp", "migrate-installer", "plugin", "plugins", "purge", "respawn", "rm", "setup-token", "stop", "ultrareview", "update", "upgrade",
];

/// Classifies claude's arguments (argv without argv[0]).
pub fn classify_claude_arguments(arguments: &[String]) -> ClaudeInvocation {
    // A subcommand counts only as the first argument: a word after an option may be that option's
    // value (`claude --add-dir config`, `claude --resume update` are sessions).
    if arguments.first().is_some_and(|a| SUBCOMMANDS.contains(&a.as_str())) {
        return ClaudeInvocation::NonInteractive;
    }
    for a in arguments {
        // Everything after `--` is the prompt.
        if a == "--" {
            return ClaudeInvocation::Undetermined;
        }
        if a.starts_with('-') {
            // An attached value (--print=x) still names the flag.
            let flag = a.split_once('=').map_or(a.as_str(), |(f, _)| f);
            if NON_INTERACTIVE_FLAGS.contains(&flag) {
                return ClaudeInvocation::NonInteractive;
            }
        }
    }
    ClaudeInvocation::Undetermined
}

/// Classifies a process's command line as the process table gives it. Unix: words joined by a blank,
/// a word with a blank in it in double quotes; only a line that splits back into exactly the words it
/// was joined from is judged (a prompt with a quote in it loses its boundaries, and a quoted prompt
/// split into words could read as a flag or a subcommand and be declined for good); such a line is
/// left undetermined. Windows: the one line the program was started with, split by
/// `CommandLineToArgvW`'s rules, so `claude -p` and `claude plugin list` are told as on Unix.
pub fn classify_claude_cmdline(cmdline: &str) -> ClaudeInvocation {
    let Some(words) = crate::cc_status::split_command_line(cmdline) else { return ClaudeInvocation::Undetermined };
    classify_claude_arguments(words.get(1..).unwrap_or_default())
}

// ---- when an interactive claude is worth an offer (iTerm2 afce7c434)

/// The terminal mode of the tty claude runs on. Interactive Claude Code puts its tty in raw mode
/// (ICANON off) to read single keys; a non-interactive run leaves it canonical.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TtyMode {
    Raw,
    Canonical,
    /// The tty cannot be read from here.
    Unknown,
}

impl TtyMode {
    /// From the console-mode bits `pty::console_mode_unless` gives: `ENABLE_LINE_INPUT` is ICANON.
    pub fn of_console_mode(mode: u32) -> TtyMode {
        if mode & crate::pwm_prompt::ENABLE_LINE_INPUT == 0 { TtyMode::Raw } else { TtyMode::Canonical }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Offer,
    /// Not a session: stop checking until claude runs again.
    Decline,
    /// Look again once claude has run this long (a deadline, never a poll).
    CheckAt(std::time::Duration),
}

/// Raw mode counts only once claude has run this long: a raw reading earlier could still be the
/// shell's line editor at its prompt.
pub const SETTLE: std::time::Duration = std::time::Duration::from_millis(1500);
/// When the tty cannot be read, offer if claude is still running after this long. Short-lived runs
/// like `claude plugin list` finish well within it.
pub const FALLBACK_DWELL: std::time::Duration = std::time::Duration::from_secs(3);
/// A claude that kept its tty canonical this long is not going to start a session.
pub const GIVE_UP: std::time::Duration = std::time::Duration::from_secs(15);

/// The decision for a run of claude from its command line, its tty mode and how long it has run.
/// `claude_has_foreground` is whether claude's own process group has the tty (a raw reading means
/// something only then: every common shell goes raw at its prompt); None when it cannot be told.
pub fn decide(invocation: ClaudeInvocation, mode: TtyMode, claude_has_foreground: Option<bool>, elapsed: std::time::Duration) -> Decision {
    if invocation == ClaudeInvocation::NonInteractive {
        return Decision::Decline;
    }
    // Usually a shell's prompt read after claude exited. It says nothing about claude; give up eventually.
    if claude_has_foreground == Some(false) {
        return if elapsed >= GIVE_UP { Decision::Decline } else { Decision::CheckAt(next_milestone(elapsed)) };
    }
    match mode {
        TtyMode::Raw if elapsed >= SETTLE => Decision::Offer,
        TtyMode::Raw => Decision::CheckAt(SETTLE),
        TtyMode::Canonical if elapsed >= GIVE_UP => Decision::Decline,
        TtyMode::Canonical => Decision::CheckAt(next_milestone(elapsed)),
        TtyMode::Unknown if elapsed >= FALLBACK_DWELL => Decision::Offer,
        TtyMode::Unknown => Decision::CheckAt(FALLBACK_DWELL),
    }
}

/// The next time after `elapsed` at which the answer can change by itself.
fn next_milestone(elapsed: std::time::Duration) -> std::time::Duration {
    [SETTLE, FALLBACK_DWELL, GIVE_UP].into_iter().find(|m| *m > elapsed).unwrap_or(GIVE_UP)
}

// ---- impl end

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    #[test]
    fn network_paths_follow_the_one_rule() {
        for p in [r"\\h\s", "//h/s", r"\/h/s", r"/\h\s", r"\\?\UNC\h\s"] {
            assert!(super::is_network(p), "{p}");
        }
        assert!(!super::is_network(r"C:\a\b"));
    }

    use super::*;
    use std::io::ErrorKind;

    const CMD: &str = "\"C:/Program Files/Termurion/cc-status.exe\"";

    fn parse(t: &str) -> Value {
        serde_json::from_str(t).expect("valid JSON")
    }

    fn scratch(name: &str) -> TempDir {
        TempDir::new(&format!("cc-{name}"))
    }

    /// Every object's keys are in sorted order, at every level.
    fn sorted(v: &Value) -> bool {
        match v {
            Value::Object(m) => m.keys().zip(m.keys().skip(1)).all(|(a, b)| a < b) && m.values().all(sorted),
            Value::Array(a) => a.iter().all(sorted),
            _ => true,
        }
    }

    fn entries(v: &Value, event: &str) -> Vec<String> {
        v["hooks"][event].as_array().into_iter().flatten().flat_map(|g| g["hooks"].as_array().into_iter().flatten()).filter_map(|e| e["command"].as_str().map(str::to_string)).collect()
    }

    /// The same rule for any separator: no setting means the home's own folder.
    #[test]
    fn config_dir_defaults_to_the_homes_claude_folder() {
        let home = Path::new("home").join("u");
        assert_eq!(config_dir(None, &home), home.join(".claude"));
        assert_eq!(config_dir(Some(""), &home), home.join(".claude"));
        assert_eq!(settings_path(&home.join("cc")), home.join("cc").join("settings.json"));
    }

    #[test]
    fn config_dir_follows_windows() {
        // Windows drive paths and backslashes: Windows only.
        if !crate::platform::IS_WINDOWS {
            return;
        }
        let home = Path::new(r"C:\Users\u");
        assert_eq!(config_dir(None, home), PathBuf::from(r"C:\Users\u\.claude"));
        assert_eq!(config_dir(Some(""), home), PathBuf::from(r"C:\Users\u\.claude"));
        assert_eq!(config_dir(Some(r"D:\cc"), home), PathBuf::from(r"D:\cc"));
        assert_eq!(config_dir(Some(r"~\cc"), home), PathBuf::from(r"C:\Users\u\cc"));
        // A network folder is never written to or probed; a relative one means nothing here.
        assert_eq!(config_dir(Some(r"\\host\share\cc"), home), PathBuf::from(r"C:\Users\u\.claude"));
        assert_eq!(config_dir(Some("cc"), home), PathBuf::from(r"C:\Users\u\.claude"));
        assert_eq!(settings_path(Path::new(r"D:\cc")), PathBuf::from(r"D:\cc\settings.json"));
        let exe = Path::new(r"C:\Program Files\Termurion\cc-status.exe");
        assert_eq!(hook_command(exe), CMD);
        assert_eq!(command_path(CMD), "C:/Program Files/Termurion/cc-status.exe");
        for yes in [CMD, r"C:\T\cc-status.exe", "/Users/u/.iterm2/cc-status", "\"x/CC-STATUS.EXE\""] {
            assert!(is_cc_status(yes), "{yes}");
        }
        for no in ["cc-status-old", "echo cc-status", ""] {
            assert!(!is_cc_status(no), "{no}");
        }
    }

    #[test]
    fn merge_follows_iterm2() {
        let fresh = merge(None, CMD).unwrap();
        let v = parse(&fresh);
        assert!(sorted(&v), "{fresh}");
        assert!(fresh.contains("\n  \"hooks\""), "two-space indentation");
        for e in HOOK_EVENTS {
            assert_eq!(v["hooks"][e], serde_json::json!([{"hooks": [{"command": CMD, "type": "command"}]}]), "{e}");
        }
        assert_eq!(v["hooks"].as_object().unwrap().len(), 10);

        let old = r#"{"model": "opus", "hooks": {"Stop": [{"matcher": "", "hooks": [{"type": "command", "command": "\"C:/old/cc-status.exe\""}, {"type": "command", "command": "other"}]}]}}"#;
        let v = parse(&merge(Some(old), CMD).unwrap());
        assert_eq!(v["model"], "opus");
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 1, "no second Stop group");
        assert_eq!(v["hooks"]["Stop"][0]["matcher"], "");
        assert_eq!(entries(&v, "Stop"), [CMD, "other"]);
        for e in HOOK_EVENTS.iter().filter(|e| **e != "Stop") {
            assert_eq!(entries(&v, e), [CMD], "{e}");
        }
        // A current file is left byte for byte.
        let current = merge(None, CMD).unwrap();
        assert_eq!(merge(Some(&current), CMD).unwrap(), current);
        let odd = "{ \"hooks\":{},\n\"b\":1, \"a\":2 }".to_string();
        let merged = merge(Some(&odd), CMD).unwrap();
        let keys: Vec<_> = parse(&merged).as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["hooks", "b", "a"], "the person's key order stays");
        // An event whose value is not an array is replaced by a fresh one.
        let v = parse(&merge(Some(r#"{"hooks": {"Stop": "nope"}}"#), CMD).unwrap());
        assert_eq!(entries(&v, "Stop"), [CMD]);
        // Unparsable text or a root that is not an object is refused, not replaced.
        for bad in ["{oops", "[1]", "3", "\"x\""] {
            assert!(merge(Some(bad), CMD).is_err(), "{bad}");
        }
    }

    #[test]
    fn settings_read_follows_windows() {
        let p = Path::new(r"C:\Users\u\.claude\settings.json");
        assert_eq!(read_settings(Err(std::io::Error::from(ErrorKind::NotFound)), p), Ok(None));
        let denied = read_settings(Err(std::io::Error::from(ErrorKind::PermissionDenied)), p).unwrap_err();
        assert_eq!(denied, read_failed(p, std::io::Error::from(ErrorKind::PermissionDenied)));
        assert!(denied.starts_with(r"Could not read C:\Users\u\.claude\settings.json: "));
        let locked = read_settings(Err(std::io::Error::from_raw_os_error(32)), p).unwrap_err();
        assert!(locked.starts_with("Could not read "), "{locked}");
        assert_eq!(read_settings(Ok(vec![0xff, 0xfe, b'{', b'}']), p), Err(read_failed(p, "the file is not UTF-8")));
        assert_eq!(read_settings(Ok(b"\xef\xbb\xbf{}".to_vec()), p), Ok(Some("{}".to_string())));
        assert_eq!(read_settings(Ok(vec![]), p), Ok(Some("{}".to_string())));
        assert_eq!(read_settings(Ok(b" \n".to_vec()), p), Ok(Some("{}".to_string())));
        assert_eq!(read_settings(Ok(b"{\"a\":1}".to_vec()), p), Ok(Some("{\"a\":1}".to_string())));
        assert_eq!(not_json(p), r"C:\Users\u\.claude\settings.json couldn’t be parsed as JSON. Open it in a text editor and check it for syntax errors.");
        assert_eq!(write_failed(p, "disk full"), r"Could not write to C:\Users\u\.claude\settings.json: disk full");
    }

    /// Every refusal leaves the file's bytes alone: unparsable text, a root that is not an
    /// object, and a path that cannot be read as a file.
    #[test]
    fn an_unparsable_settings_file_is_never_overwritten() {
        let dir = scratch("unparsable");
        let path = dir.join("settings.json");
        for bad in [&b"{oops"[..], b"[1, 2]", b"\xff\xfe{}", b"{\"hooks\": ", b"// a comment\n{}"] {
            std::fs::write(&path, bad).unwrap();
            let e = install_to(&path, CMD).unwrap_err();
            assert!(e.contains("settings.json"), "{e}");
            assert_eq!(std::fs::read(&path).unwrap(), bad, "install left it alone");
            assert!(uninstall_from(&path).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), bad, "uninstall left it alone");
            let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
            assert_eq!(names.len(), 1, "no temp or backup left: {names:?}");
        }
        std::fs::write(&path, b"{oops").unwrap();
        assert_eq!(install_to(&path, CMD), Err(not_json(&path)));
        assert_eq!(uninstall_from(&path), Err(StripError::Malformed));
        // A folder where the file should be is a read error, never an empty settings.json.
        let odd = dir.join("dir");
        std::fs::create_dir_all(odd.join("settings.json")).unwrap();
        assert!(install_to(&odd.join("settings.json"), CMD).unwrap_err().starts_with("Could not read "));
        assert!(odd.join("settings.json").is_dir());
    }

    #[test]
    fn other_hooks_survive_install_and_uninstall() {
        let dir = scratch("survive");
        let path = dir.join("settings.json");
        let original = "{\n  \"model\": \"opus\",\n  \"permissions\": {\"allow\": [\"Bash(ls)\"]},\n  \"hooks\": {\n    \"Stop\": [{\"matcher\": \"*\", \"hooks\": [{\"type\": \"command\", \"command\": \"notify-me\", \"timeout\": 5}]}],\n    \"Custom\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"mine\"}]}]\n  }\n}\n";
        std::fs::write(&path, original).unwrap();
        assert_eq!(install_to(&path, CMD), Ok(true));
        let v = parse(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(v["model"], "opus");
        assert_eq!(v["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(entries(&v, "Custom"), ["mine"]);
        assert_eq!(entries(&v, "Stop"), ["notify-me", CMD]);
        assert_eq!(v["hooks"]["Stop"][0]["hooks"][0]["timeout"], 5);
        assert_eq!(entries(&v, "SessionEnd"), [CMD]);
        // The original is kept beside it.
        assert_eq!(std::fs::read_to_string(dir.join("settings.json.termurion-backup")).unwrap(), original);
        // A second install changes nothing and writes nothing.
        let after = std::fs::read(&path).unwrap();
        assert_eq!(install_to(&path, CMD), Ok(false));
        assert_eq!(std::fs::read(&path).unwrap(), after);

        assert_eq!(uninstall_from(&path), Ok(()));
        let v = parse(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(v["model"], "opus");
        assert_eq!(v["permissions"]["allow"][0], "Bash(ls)");
        assert_eq!(entries(&v, "Custom"), ["mine"]);
        assert_eq!(entries(&v, "Stop"), ["notify-me"]);
        assert_eq!(v["hooks"]["Stop"][0]["matcher"], "*");
        assert_eq!(v["hooks"].as_object().unwrap().len(), 2, "only the events with other hooks stay: {v}");
        // Nothing of Termurion's is left behind but the backup.
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, ["settings.json", "settings.json.termurion-backup"]);
    }

    #[test]
    fn install_creates_the_folder_and_a_missing_file_uninstalls_clean() {
        let dir = scratch("create");
        let path = dir.join("nested").join(".claude").join("settings.json");
        assert_eq!(uninstall_from(&path), Ok(()), "a missing file is success");
        assert!(!path.exists());
        assert_eq!(install_to(&path, CMD), Ok(true));
        assert!(sorted(&parse(&std::fs::read_to_string(&path).unwrap())));
        assert!(!path.with_file_name("settings.json.termurion-backup").exists(), "nothing to back up");
        // Stripping what Termurion alone put there leaves a file with no hooks.
        assert_eq!(uninstall_from(&path), Ok(()));
        assert_eq!(parse(&std::fs::read_to_string(&path).unwrap()), serde_json::json!({}));
    }

    #[test]
    fn strip_follows_iterm2() {
        let merged = merge(Some(r#"{"model": "opus"}"#), CMD).unwrap();
        let v = parse(&strip(&merged).unwrap());
        assert_eq!(v, serde_json::json!({"model": "opus"}));
        let with_other = merge(Some(r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "other"}]}]}}"#), CMD).unwrap();
        let v = parse(&strip(&with_other).unwrap());
        assert_eq!(v, serde_json::json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "other"}]}]}}));
        // Text with nothing of ours comes back as it was.
        assert_eq!(strip("{ \"a\" :1 }").unwrap(), "{ \"a\" :1 }");
        // A group, event or hooks object that was already empty is not Termurion's to remove.
        let kept = r#"{"hooks": {"Empty": [], "G": [{"hooks": []}]}}"#;
        assert_eq!(strip(kept).unwrap(), kept);
        assert_eq!(strip("{oops"), Err(StripError::Malformed));
        assert_eq!(strip("[]"), Err(StripError::Malformed));
        let p = Path::new(r"C:\c\settings.json");
        assert_eq!(StripError::Malformed.text(p), r"C:\c\settings.json couldn’t be parsed as JSON. Open it in a text editor and check it for syntax errors.");
        assert_eq!(StripError::Unreadable("x".into()).text(p), "Could not read C:\\c\\settings.json \u{2014} check the file\u{2019}s permissions.");
        assert_eq!(StripError::WriteFailed("x".into()).text(p), "Could not write to C:\\c\\settings.json \u{2014} check the file\u{2019}s permissions.");
    }

    #[test]
    fn health_follows_iterm2() {
        let merged = merge(None, CMD).unwrap();
        assert!(healthy(Some(&merged), &|_| true));
        let mut v = parse(&merged);
        v["hooks"].as_object_mut().unwrap().remove("SessionEnd");
        assert!(!healthy(Some(&v.to_string()), &|_| true), "one event missing");
        assert!(!healthy(Some(&merged), &|_| false), "the program is not runnable");
        assert!(!healthy(None, &|_| true));
        assert!(!healthy(Some("{oops"), &|_| true));
        let seen = std::cell::RefCell::new(Vec::new());
        assert!(healthy(Some(&merged), &|p| {
            seen.borrow_mut().push(p.to_string());
            true
        }));
        assert!(seen.borrow().iter().all(|p| p == "C:/Program Files/Termurion/cc-status.exe"), "the check gets the path, not the quoted command");
        let only_stop = r#"{"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "\"C:/T/cc-status.exe\""}]}]}}"#;
        assert!(any_hook(Some(only_stop)));
        assert!(!any_hook(Some(r#"{"hooks": {"Stop": [{"hooks": [{"command": "other"}]}]}}"#)));
        assert!(!any_hook(None));
        // A network path is never probed, and a folder is not a program.
        assert!(!runnable_path(r"\\host\share\cc-status.exe"));
        assert!(!runnable_path("//host/share/cc-status.exe"));
        let _td = TempDir::new("t");
        assert!(!runnable_path(&_td.path().to_string_lossy()));
        let dir = scratch("runnable");
        let exe = dir.join("cc-status.exe");
        std::fs::write(&exe, b"x").unwrap();
        assert!(runnable_path(&exe.to_string_lossy()));
    }

    #[test]
    fn menu_rule_follows_iterm2() {
        assert!(!known(false, false, false, false));
        assert_eq!(menu_enabled(false), [true, false, false]);
        assert!(known(true, false, false, false) && known(false, false, false, true));
        assert!(known(false, true, false, false) && known(false, false, true, false), "any artifact counts, as iTerm2's anyArtifactInstalled");
        assert_eq!(menu_enabled(true), [false, true, true]);
        let titles: Vec<_> = steps(false, true).iter().map(|s| (s.title(), s.button())).collect();
        assert_eq!(titles, [("Enable Python API", "Enable"), ("Install Hook", "Install"), ("Show Toolbelt", "Show"), ("Install Workgroup", "Install"), ("Auto-Enter Workgroup", "Install")]);
        assert!(!Step::EnablePythonApi.description().contains("cookie"), "the API step turns nothing else on");
        assert_eq!(bullets(Path::new(r"C:\c\settings.json")), "\u{2022} Termurion\u{2019}s Python API is enabled\n\u{2022} A cc-status hook is added to C:\\c\\settings.json\n\u{2022} The toolbelt is shown\n\u{2022} A Claude Code workgroup is added to Termurion\u{2019}s settings\n\u{2022} Enter/Exit Workgroup triggers are added to the profiles you pick");
    }

    /// Review Focus 7: iTerm2's steps 4 and 5, the two trigger dictionaries and the matching that
    /// installs and removes them (`CCO:26-75`, `CCO:315-333`, `CCO:714-749`, `CCO:2111-2137`).
    #[test]
    fn claude_code_steps_follow_iterm2() {
        use crate::trigger_events::EventKind;
        assert_eq!((Step::InstallWorkgroup.title(), Step::InstallWorkgroup.button()), ("Install Workgroup", "Install"));
        assert_eq!(
            Step::InstallWorkgroup.description(),
            "Install the Claude Code workgroup, which groups your main Claude session with two peer sessions: a diff viewer and a code-review session. You can switch between them with one click.\n\nYou can customize this layout later in Settings > Arrangements > Workgroups."
        );
        assert_eq!((Step::InstallTriggers.title(), Step::InstallTriggers.button()), ("Auto-Enter Workgroup", "Install"));
        assert!(Step::InstallTriggers.description().starts_with("Pick the terminal profiles where you run claude. Termurion will add triggers"));
        assert!(Step::InstallTriggers.description().ends_with("Shell > Workgroups > Claude Code."));
        assert!(!Step::InstallTriggers.description().contains("iTerm2"));
        let tail = [Step::InstallHook, Step::ShowToolbelt, Step::InstallWorkgroup, Step::InstallTriggers];
        assert_eq!(steps(true, true), tail);
        assert_eq!(steps(false, false)[..2], [Step::EnablePythonApi, Step::EnableCookie]);
        assert_eq!(steps(false, true)[0], Step::EnablePythonApi);
        assert_eq!(pre_completed(true, false), [Step::InstallWorkgroup]);
        assert_eq!(pre_completed(false, true), [Step::InstallTriggers]);
        assert_eq!(pre_completed(true, true), [Step::InstallWorkgroup, Step::InstallTriggers]);
        assert!(pre_completed(false, false).is_empty());
        assert_eq!(TRIGGERS_INSTALLED_KEY, "ClaudeCodeTriggersInstalled");
        assert!(bullets(Path::new("s.json")).contains("A Claude Code workgroup is added to Termurion\u{2019}s settings\n\u{2022} Enter/Exit Workgroup triggers are added to the profiles you pick"));
        assert!(remove_failed("x").contains("Continue removing the workgroup and triggers anyway?"));
        assert!(uninstall_text(Path::new("s.json")).contains("the Claude Code workgroup from your settings, and the Enter/Exit Workgroup triggers from every profile."));

        let enter = crate::triggers::Trigger::from_table(enter_trigger().as_table().unwrap());
        assert_eq!((enter.action.as_str(), enter.regex.as_str(), enter.match_type, enter.parameter.as_str()), ("iTermEnterWorkgroupTrigger", "", EventKind::JobStarted.match_type(), "builtin.claudeCode"));
        assert!(enter.enabled && !enter.instant);
        let params = enter.extra.get("eventParams").and_then(|v| v.as_table()).unwrap();
        assert_eq!(params.get("jobName").and_then(|v| v.as_str()), Some("claude"));
        assert!(params.get("leaderOnly").is_none());
        let exit = crate::triggers::Trigger::from_table(exit_trigger().as_table().unwrap());
        assert_eq!((exit.action.as_str(), exit.match_type, exit.parameter.as_str()), ("iTermExitWorkgroupTrigger", EventKind::JobEnded.match_type(), ""));
        let params = exit.extra.get("eventParams").and_then(|v| v.as_table()).unwrap();
        assert_eq!((params.get("jobName").and_then(|v| v.as_str()), params.get("leaderOnly").and_then(|v| v.as_bool())), (Some("claude"), Some(true)));

        // Matching: ours with or without the flag; not a hand-made one.
        assert!(is_ours(&enter_trigger()) && is_ours(&exit_trigger()));
        let mut old_exit = exit_trigger();
        old_exit.as_table_mut().unwrap().get_mut("eventParams").unwrap().as_table_mut().unwrap().remove("leaderOnly");
        assert!(is_ours(&old_exit), "a pre-leaderOnly Exit trigger is still ours");
        let mut vim = exit_trigger();
        vim.as_table_mut().unwrap().get_mut("eventParams").unwrap().as_table_mut().unwrap().insert("jobName".into(), "vim".into());
        assert!(!is_ours(&vim), "an Exit trigger on job vim");
        let mut other = enter_trigger();
        other.as_table_mut().unwrap().insert("parameter".into(), "something-else".into());
        assert!(!is_ours(&other), "an Enter trigger for another workgroup");
        assert!(!is_ours(&toml::Value::Integer(3)));
        let mut bell = enter_trigger();
        bell.as_table_mut().unwrap().insert("action".into(), "BellTrigger".into());
        assert!(!is_ours(&bell));

        let mine = toml::Value::Table(toml::Table::from_iter([("action".to_string(), "BellTrigger".into()), ("regex".to_string(), "x".into())]));
        let list = [mine.clone(), enter_trigger(), vim.clone(), old_exit.clone(), toml::Value::Integer(7)];
        assert_eq!(strip_ours(&list), vec![mine.clone(), vim.clone(), toml::Value::Integer(7)], "everything else stays as stored, in order");

        // A reinstall upgrades in place: the older copies go and the two come back once.
        let stored = toml::Value::Array(vec![mine.clone(), old_exit.clone()]);
        let again = with_ours(Some(&stored)).unwrap();
        assert_eq!(again.as_array().unwrap().iter().filter(|t| is_ours(t)).count(), 2);
        assert_eq!(again.as_array().unwrap()[0], mine);
        assert!(has_both(Some(&again)));
        assert_eq!(with_ours(Some(&again)), Some(again.clone()), "idempotent");
        assert!(!has_both(Some(&stored)) && !has_both(None));
        assert!(!has_both(Some(&toml::Value::Array(vec![enter_trigger(), old_exit]))), "a pre-flag install reads as not installed");
        // A list at the most a profile keeps is not written (the write point would cut ours off).
        let full = toml::Value::Array((0..crate::triggers::MAX_TRIGGERS - 1).map(|_| mine.clone()).collect());
        assert_eq!(with_ours(Some(&full)), None);

        // Dynamic profiles only when rewritable.
        let mut p = crate::profile::Profile::from_values(Default::default());
        assert!(eligible(&p));
        p.set("Is Dynamic Profile", toml::Value::Boolean(true));
        assert!(!eligible(&p));
        p.set("Rewritable", toml::Value::Boolean(true));
        assert!(eligible(&p));
    }

    #[test]
    fn watcher_follows_iterm2() {
        assert!(watcher_enabled(false, 0.0, false));
        assert!(!watcher_enabled(true, 0.0, false));
        assert!(!watcher_enabled(false, 1.0, false));
        assert!(!watcher_enabled(false, 0.0, true));
        assert_eq!(WATCHER_THRESHOLD, 3);
        assert_eq!(WATCHER_TEXT, "Want to try Termurion\u{2019}s Claude Code integration?");
        assert_eq!(WATCHER_BUTTONS, ["_Yes", "Never", "Ask Later"]);
    }

    /// The recorded folder is untrusted (P17): only an absolute, local, existing folder other
    /// than the current one is stripped, and only its settings.json.
    #[test]
    fn the_old_folder_is_untrusted() {
        let dir = scratch("old");
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let current = settings_path(&a);
        assert_eq!(old_folder_settings(&b.to_string_lossy(), &current), Some(settings_path(&b)));
        assert_eq!(old_folder_settings(&a.to_string_lossy(), &current), None, "the folder in use");
        assert_eq!(old_folder_settings(&a.to_string_lossy().to_uppercase(), &current), None, "Windows paths ignore case");
        assert_eq!(old_folder_settings("", &current), None);
        assert_eq!(old_folder_settings("relative\\dir", &current), None);
        assert_eq!(old_folder_settings(&dir.join("missing").to_string_lossy(), &current), None);
        assert_eq!(old_folder_settings(r"\\host\share\x", &current), None, "never probe a network path");
        assert_eq!(old_folder_settings("//host/share/x", &current), None);
        assert_eq!(old_folder_settings(&format!("{}\\..\\b", a.display()), &current), None, "no parent steps");
        // A file where a folder should be is not a folder.
        let f = dir.join("file");
        std::fs::write(&f, b"x").unwrap();
        assert_eq!(old_folder_settings(&f.to_string_lossy(), &current), None);
    }

    #[test]
    fn texts_follow_iterm2() {
        let p = Path::new(r"C:\c\settings.json");
        assert_eq!(uninstall_text(p), "This removes the cc-status hook from C:\\c\\settings.json, the Claude Code workgroup from your settings, and the Enter/Exit Workgroup triggers from every profile. You can reinstall any time using Termurion > Install Claude Code Integration.");
        assert_eq!(remove_failed("Boom."), "Boom. Continue removing the workgroup and triggers anyway? cc-status will keep running until you fix the underlying issue and try again.");
        assert!(broken_text(p).starts_with("Termurion\u{2019}s cc-status hook is no longer in C:\\c\\settings.json. This usually means"));
        assert_eq!(REMOVE_FAILED_HEADING, "Couldn\u{2019}t Remove Hooks");
        assert_eq!(HELP_URL, "https://github.com/datbird/termurion/blob/main/docs/help/claude-code.md");
        assert_eq!(EXE, "cc-status.exe");
        assert!(missing_exe(Path::new(r"C:\T\cc-status.exe")).contains(r"C:\T\cc-status.exe"));
    }

    /// Fix round 1: the cookie is its own step with its own question; the hook cannot report
    /// without it, so setup never shows every step done while it is off.
    #[test]
    fn steps_follow_the_api_and_the_cookie() {
        let tail = [Step::InstallHook, Step::ShowToolbelt, Step::InstallWorkgroup, Step::InstallTriggers];
        assert_eq!(steps(false, false), [&[Step::EnablePythonApi, Step::EnableCookie][..], &tail].concat());
        assert_eq!(steps(true, false), [&[Step::EnableCookie][..], &tail].concat(), "API on and cookie off: the cookie is asked for");
        assert_eq!(steps(false, true), [&[Step::EnablePythonApi][..], &tail].concat());
        assert_eq!(steps(true, true), tail);
        assert_eq!((Step::EnableCookie.title(), Step::EnableCookie.button()), ("Enable Session Cookies", "Enable"));
        assert!(Step::EnableCookie.description().contains("cookie") && Step::EnableCookie.description().contains("Cancel"));
        assert_eq!((COOKIE_HEADING, COOKIE_BUTTONS), ("Enable Session Cookies?", ["Enable", "Cancel"]));
        assert!(COOKIE_TEXT.contains("without asking") || COOKIE_TEXT.contains("any program"));
    }

    /// Fix round 1: Termurion turns the cookie on only on the person's OK, remembers that it did,
    /// and turns it back off only if it did.
    #[test]
    fn the_cookie_is_turned_off_only_if_termurion_turned_it_on() {
        let off = CookieState { on: false, by_termurion: false };
        // Cancel does nothing: the state is simply never changed.
        let on = off.enabled();
        assert_eq!(on, CookieState { on: true, by_termurion: true });
        assert_eq!(on.reverted(), off);
        // The person's own setting is never claimed or reverted.
        let theirs = CookieState { on: true, by_termurion: false };
        assert_eq!(theirs.enabled(), theirs);
        assert_eq!(theirs.reverted(), theirs);
        // The person switched it off themselves meanwhile: the marker goes, nothing turns on.
        assert_eq!(CookieState { on: false, by_termurion: true }.reverted(), off);
        assert_eq!(on.enabled(), on);
    }

    /// Task 8 fix round 2: the marker holds only while nobody else changed the setting since
    /// Termurion set it. Switching it off and on again elsewhere makes it the person's own.
    #[test]
    fn a_cookie_changed_elsewhere_is_the_persons_own() {
        let mut g = crate::globals::Globals::empty(std::path::Path::new("cookie-test.toml"));
        let key = crate::api_profile::SET_COOKIE;
        g.set(key, toml::Value::Boolean(true));
        g.set(COOKIE_BY_KEY, toml::Value::Boolean(true));
        g.set(key, toml::Value::Boolean(true));
        assert!(g.bool(COOKIE_BY_KEY), "writing the same value changes nothing");
        g.set(key, toml::Value::Boolean(false));
        g.set(key, toml::Value::Boolean(true));
        assert!(!g.bool(COOKIE_BY_KEY), "off and on again by someone else: no longer Termurion's");
        let state = CookieState { on: g.bool(key), by_termurion: g.bool(COOKIE_BY_KEY) };
        assert_eq!(state.reverted(), state, "Uninstall leaves the person's setting on");
        assert!(!Step::EnableCookie.description().contains("the hook cannot report"), "Cancel does not let setup go on");
    }

    /// Fix round 1: the same folder is found by normalized path, never by raw text, so an install
    /// can never strip the hook it just wrote.
    /// The same rule with this OS's own spellings: a trailing slash or a "." is the folder in use,
    /// another folder is still stripped.
    #[test]
    fn the_same_folder_is_found_by_normalized_path_on_any_os() {
        let dir = scratch("same-any");
        let a = dir.join("a");
        std::fs::create_dir_all(&a).unwrap();
        let current = settings_path(&a);
        let sep = std::path::MAIN_SEPARATOR;
        let text = a.to_string_lossy().into_owned();
        for spelling in [text.clone(), format!("{text}{sep}"), format!("{text}{sep}.")] {
            assert_eq!(old_folder_settings(&spelling, &current), None, "{spelling} is the folder in use");
            assert!(same_path(Path::new(&spelling), &a), "{spelling}");
        }
        let b = dir.join("b");
        std::fs::create_dir_all(&b).unwrap();
        assert_eq!(old_folder_settings(&b.to_string_lossy(), &current), Some(settings_path(&b)));
        assert!(!same_path(&a, &b));
        assert!(!same_path(&dir.join("a2"), &a), "a longer name is not the same folder");
    }

    #[test]
    fn the_same_folder_is_found_by_normalized_path() {
        // Windows drive paths and backslashes: Windows only.
        if !crate::platform::IS_WINDOWS {
            return;
        }
        let dir = scratch("same");
        let a = dir.join("a");
        std::fs::create_dir_all(&a).unwrap();
        let current = settings_path(&a);
        let text = a.to_string_lossy().into_owned();
        for spelling in [text.replace('\\', "/"), format!("{text}\\"), format!("{text}/"), text.to_uppercase(), text.to_lowercase(), format!("{text}\\.")] {
            assert_eq!(old_folder_settings(&spelling, &current), None, "{spelling} is the folder in use");
            assert!(same_path(Path::new(&spelling), &a), "{spelling}");
        }
        // And the current file spelled the other way round.
        let slashed = PathBuf::from(current.to_string_lossy().replace('\\', "/"));
        assert_eq!(old_folder_settings(&text, &slashed), None);
        // A genuinely different folder is still stripped.
        let b = dir.join("b");
        std::fs::create_dir_all(&b).unwrap();
        assert_eq!(old_folder_settings(&b.to_string_lossy(), &current), Some(settings_path(&b)));
        assert!(!same_path(&a, &b));
        assert!(!same_path(&dir.join("a2"), &a), "a longer name is not the same folder");
    }

    /// A junction to the folder in use is the folder in use (the final path is compared when
    /// both exist).
    #[cfg(windows)]
    #[test]
    fn a_junction_is_the_same_folder() {
        let dir = scratch("junction");
        let (real, link) = (dir.join("real"), dir.join("link"));
        std::fs::create_dir_all(&real).unwrap();
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&real).output().map(|o| o.status.success()).unwrap_or(false);
        assert!(made, "mklink /J");
        assert!(same_path(&link, &real));
        assert_eq!(old_folder_settings(&link.to_string_lossy(), &settings_path(&real)), None);
        let _ = std::fs::remove_dir(&link);
    }

    // ---- settings.json the person keeps their own way (iTerm2 7ade1ebf3 f8363613b 7c0477c87 cf33c462d 4ccf2bc25 bc248c3ab bf655e047)

    fn env_of(name: &str) -> Option<String> {
        match name {
            "HOME" => Some("/home/u".to_string()),
            "PATH" => Some("/usr/bin".to_string()),
            _ => None,
        }
    }

    const INSTALLED: &str = "\"/opt/t/cc-status\"";

    /// A settings.json kept in a dotfiles repo (GNU Stow, chezmoi) is a symlink: the edit goes to the
    /// real file, the link stays, and the real file keeps its mode (it can hold API keys).
    #[cfg(unix)]
    #[test]
    fn a_symlinked_settings_json_is_edited_through_the_link() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = scratch("link");
        let repo = dir.join("dotfiles");
        let claude = dir.join(".claude");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&claude).unwrap();
        let real = repo.join("settings.json");
        std::fs::write(&real, "{\"model\": \"opus\"}").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        // An absolute link, then a relative (Stow-style) one.
        for (name, to) in [("abs", real.clone()), ("rel", PathBuf::from("../dotfiles/settings.json"))] {
            let link = claude.join(format!("{name}.json"));
            symlink(&to, &link).unwrap();
            std::fs::write(&real, "{\"model\": \"opus\"}").unwrap();
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(install_to(&link, CMD), Ok(true), "{name}");
            assert_eq!(std::fs::read_link(&link).unwrap(), to, "{name}: the link survives and still points where it did");
            let v = parse(&std::fs::read_to_string(&real).unwrap());
            assert_eq!(v["model"], "opus");
            assert_eq!(entries(&v, "Stop"), [CMD], "{name}: the real file has the hook");
            assert_eq!(mode(&real), 0o600, "{name}: and keeps its mode");
            assert_eq!(uninstall_from(&link), Ok(()), "{name}");
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "{name}: still a link after the uninstall");
            assert_eq!(parse(&std::fs::read_to_string(&real).unwrap()), serde_json::json!({"model": "opus"}));
            assert_eq!(mode(&real), 0o600);
            std::fs::remove_file(&link).unwrap();
        }
        // Nothing but the file, the backup beside it, and the links' folder is left behind.
        let names: Vec<_> = std::fs::read_dir(&repo).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert!(names.iter().all(|n| n == "settings.json" || n == "settings.json.termurion-backup"), "{names:?}");
    }

    /// A dangling link is replaced by a new regular file with the mode any new file gets, not the link's
    /// own mode (0755).
    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_gets_mode_0644() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = scratch("dangling");
        let link = dir.join("settings.json");
        symlink(dir.join("gone").join("settings.json"), &link).unwrap();
        let fresh = dir.join("fresh");
        std::fs::write(&fresh, b"x").unwrap();
        let new_file_mode = std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777;
        assert_eq!(install_to(&link, CMD), Ok(true));
        let meta = std::fs::symlink_metadata(&link).unwrap();
        assert!(meta.file_type().is_file(), "the link is replaced by a file");
        assert_eq!(meta.permissions().mode() & 0o777, new_file_mode);
        assert_ne!(meta.permissions().mode() & 0o777, 0o755);
        assert!(!dir.join("gone").exists(), "nothing is made where the link led");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(names.len(), 2, "no temp file is left: {names:?}");
    }

    /// A settings.json that cannot be read or parsed is never written: install, reinstall and uninstall
    /// leave the person's permissions and env where they are, through a link too.
    #[test]
    fn an_unparseable_settings_json_is_left_alone() {
        let dir = scratch("unparseable2");
        let path = dir.join("settings.json");
        let broken = b"{\n  \"permissions\": {\"allow\": [\"Bash(ls)\"]},\n  \"env\": {\"K\": \"v\"},\n  \"model\": \n}\n";
        std::fs::write(&path, broken).unwrap();
        let e = install_to(&path, CMD).unwrap_err();
        assert_eq!(e, not_json(&path), "the alert names the file and what to do");
        assert_eq!(uninstall_from(&path), Err(StripError::Malformed));
        assert_eq!(std::fs::read(&path).unwrap(), broken);
        #[cfg(unix)]
        {
            let link = dir.join("link.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(install_to(&link, CMD).is_err());
            assert_eq!(std::fs::read(&path).unwrap(), broken, "left alone through a link too");
            assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        }
        // A write that fails says settings.json, never the temp file it was made in.
        let text = write_failed(&path, std::io::Error::from(ErrorKind::PermissionDenied));
        assert!(text.contains("settings.json") && !text.contains(".tmp") && !text.replace(&path.display().to_string(), "").contains("termurion-"), "{text}");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.contains(".tmp") || n.contains("backup")).collect();
        assert!(names.is_empty(), "{names:?}");
    }

    /// An empty or blank settings.json holds no hooks: uninstalling it succeeds and touches nothing.
    #[test]
    fn an_empty_settings_json_uninstalls_quietly() {
        let dir = scratch("empty");
        let path = dir.join("settings.json");
        for blank in ["", " \n\t ", "\u{feff}"] {
            std::fs::write(&path, blank).unwrap();
            assert_eq!(uninstall_from(&path), Ok(()), "{blank:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), blank, "not rewritten");
        }
        assert_eq!(strip("{}"), Ok("{}".to_string()));
        // Install still starts from an empty object.
        std::fs::write(&path, "").unwrap();
        assert_eq!(install_to(&path, CMD), Ok(true));
        assert_eq!(entries(&parse(&std::fs::read_to_string(&path).unwrap()), "Stop"), [CMD]);
    }

    /// `$HOME/...`, `~/...` and a wrapper that tolerates a missing program are the person's own: Reinstall
    /// keeps them (no second entry), the health check does not call them broken, Uninstall removes them
    /// because they run only the hook.
    #[test]
    fn home_tilde_and_wrapper_hooks_are_recognized() {
        let wrapper = "[ -x \"$HOME/x/cc-status\" ] || exit 0; exec \"$HOME/x/cc-status\"";
        let mine = [("$HOME/.config/termurion/cc-status", true), ("~/.config/termurion/cc-status", true), (wrapper, true)];
        let exec = |p: &str| p == "/home/u/.config/termurion/cc-status" || p == "/home/u/x/cc-status";
        for (command, _) in mine {
            let settings = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": command}]}]}}).to_string();
            let merged = merge_with(Some(&settings), INSTALLED, &env_of, &exec).unwrap();
            let v = parse(&merged);
            assert_eq!(entries(&v, "Stop"), [command], "{command}: kept, no second entry");
            assert_eq!(entries(&v, "Stop").len(), 1);
            for e in HOOK_EVENTS.iter().filter(|e| **e != "Stop") {
                assert_eq!(entries(&v, e), [INSTALLED], "{e}");
            }
            assert!(any_hook(Some(&settings)), "{command}");
            let all = serde_json::json!({"hooks": HOOK_EVENTS.iter().map(|e| (e.to_string(), serde_json::json!([{"hooks": [{"command": command}]}]))).collect::<serde_json::Map<_, _>>()}).to_string();
            assert!(healthy_in(Some(&all), &env_of, &exec), "{command}: works");
            assert!(!healthy_in(Some(&all), &env_of, &|_| false), "{command}: judged by where it resolves");
            // Uninstall removes it: it runs only the hook.
            assert_eq!(strip(&all).map(|t| parse(&t)), Ok(serde_json::json!({})), "{command}");
        }
        // A command that cannot be resolved without running a shell counts as working.
        let subst = serde_json::json!({"hooks": HOOK_EVENTS.iter().map(|e| (e.to_string(), serde_json::json!([{"hooks": [{"command": "$(brew --prefix)/bin/cc-status"}]}]))).collect::<serde_json::Map<_, _>>()}).to_string();
        assert!(healthy_in(Some(&subst), &env_of, &|_| false));
        // One that resolves to a path that is not a program is broken, and is rewritten.
        let gone = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"command": "$HOME/gone/cc-status"}]}]}}).to_string();
        assert_eq!(entries(&parse(&merge_with(Some(&gone), INSTALLED, &env_of, &|_| false).unwrap()), "Stop"), [INSTALLED]);
        // The installer's own forms are updated when they differ.
        for form in ["\"/old/cc-status\"", "/old/cc-status", "\"/old/it2\" handle-agent-hook"] {
            let old = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"command": form}]}]}}).to_string();
            assert_eq!(entries(&parse(&merge_with(Some(&old), INSTALLED, &env_of, &exec).unwrap()), "Stop"), [INSTALLED], "{form}");
        }
        // Two entries that only run the hook are one too many: the agent would run each.
        let twice = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"command": "\"/a/cc-status\""}]}, {"hooks": [{"command": "$HOME/b/cc-status"}, {"command": "mine"}]}]}}).to_string();
        let v = parse(&merge_with(Some(&twice), INSTALLED, &env_of, &exec).unwrap());
        assert_eq!(entries(&v, "Stop"), [INSTALLED, "mine"]);
    }

    /// An entry that also runs the person's own programs is left by Uninstall and by Reinstall, and an
    /// entry that only mentions the name is not ours at all.
    #[test]
    fn a_hook_that_runs_other_programs_is_kept() {
        let dir = scratch("others");
        let path = dir.join("settings.json");
        let keep = ["/opt/t/cc-status && say done", "$HOME/x/cc-status; notify-send hi", "echo done > /tmp/cc-status", "notify cc-status"];
        let events = serde_json::json!({"hooks": {"Stop": keep.iter().map(|c| serde_json::json!({"hooks": [{"type": "command", "command": c}]})).collect::<Vec<_>>()}});
        std::fs::write(&path, events.to_string()).unwrap();
        assert_eq!(uninstall_from(&path), Ok(()));
        let v = parse(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(entries(&v, "Stop"), keep, "none of them was removed");
        // The ones that run the hook are the warning's list; a mention is not.
        let kept = hook_commands_in(Some(&std::fs::read_to_string(&path).unwrap()));
        assert_eq!(kept, ["/opt/t/cc-status && say done", "$HOME/x/cc-status; notify-send hi"]);
        assert!(kept_text(&path, &kept).contains("/opt/t/cc-status && say done") && kept_text(&path, &kept).starts_with("Some hook commands in "));
        // Reinstall: a broken one that also runs something else gets a fresh entry beside it.
        let broken = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"command": "~/gone/cc-status; notify"}]}]}}).to_string();
        let v = parse(&merge_with(Some(&broken), INSTALLED, &env_of, &|_| false).unwrap());
        assert_eq!(entries(&v, "Stop"), ["~/gone/cc-status; notify", INSTALLED]);
        // And Uninstall after that removes only ours.
        let v = parse(&strip(&v.to_string()).unwrap());
        assert_eq!(entries(&v, "Stop"), ["~/gone/cc-status; notify"]);
        // A working one that also runs something else is kept as it is, nothing added.
        let works = serde_json::json!({"hooks": {"Stop": [{"hooks": [{"command": "/opt/t/cc-status && notify"}]}]}}).to_string();
        let v = parse(&merge_with(Some(&works), INSTALLED, &env_of, &|p| p == "/opt/t/cc-status").unwrap());
        assert_eq!(entries(&v, "Stop"), ["/opt/t/cc-status && notify"]);
    }

    /// Only a run that can become a session is worth offering the integration for: not `claude -p`,
    /// not `claude plugin list`.
    #[test]
    fn the_offer_skips_claude_p_and_plugin_list() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        for off in [&["-p", "hi"][..], &["--print"], &["--print=x"], &["--version"], &["-v"], &["-h"], &["--help"], &["--bg"], &["--background"], &["plugin", "list"], &["mcp", "add"], &["doctor"], &["update"], &["--model", "x", "-p"]] {
            assert_eq!(classify_claude_arguments(&a(off)), ClaudeInvocation::NonInteractive, "{off:?}");
        }
        for on in [&[][..], &["fix the bug"], &["--resume"], &["attach"], &["--add-dir", "config"], &["--resume", "update"], &["--", "-p"], &["-c"], &["update the readme"]] {
            assert_eq!(classify_claude_arguments(&a(on)), ClaudeInvocation::Undetermined, "{on:?}");
        }
        if !crate::platform::IS_WINDOWS {
            assert_eq!(classify_claude_cmdline("claude -p hi"), ClaudeInvocation::NonInteractive);
            assert_eq!(classify_claude_cmdline("/usr/bin/claude plugin list"), ClaudeInvocation::NonInteractive);
            assert_eq!(classify_claude_cmdline("claude --print=x"), ClaudeInvocation::NonInteractive);
            // A quoted prompt keeps its words together and is a session.
            assert_eq!(classify_claude_cmdline("claude \"update the readme\""), ClaudeInvocation::Undetermined);
            assert_eq!(classify_claude_cmdline("claude"), ClaudeInvocation::Undetermined);
            // A line that lost its boundaries (a prompt with a quote in it) is not read.
            assert_eq!(classify_claude_cmdline("claude \"say \"hi -p\" now\""), ClaudeInvocation::Undetermined);
        } else {
            // Windows keeps the line as started, split by CommandLineToArgvW's rules.
            assert_eq!(classify_claude_cmdline(r#""C:\Users\u\.local\bin\claude.exe" -p hi"#), ClaudeInvocation::NonInteractive);
            assert_eq!(classify_claude_cmdline("claude.exe plugin list"), ClaudeInvocation::NonInteractive);
            assert_eq!(classify_claude_cmdline(r#"claude.exe "update the readme""#), ClaudeInvocation::Undetermined);
            assert_eq!(classify_claude_cmdline(r#"claude.exe "say \"hi -p\" now""#), ClaudeInvocation::Undetermined);
            assert_eq!(classify_claude_cmdline("claude.exe"), ClaudeInvocation::Undetermined);
        }
        // The checks wait on one deadline the loop wakes for; none polls, and a resume waiting for a
        // prompt hears of it from the screen instead of looking each pass.
        let app = include_str!("app/claude_code_app.rs").split("#[cfg(test)]").next().unwrap();
        assert!(app.contains("pub(super) fn claude_tick(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant>"));
        assert!(app.contains("cc::decide(cc::ClaudeInvocation::Undetermined, self.claude_tty_mode(*pane), Some(true), elapsed)"));
        let tick = &app[app.find("pub(super) fn agent_resume_tick").unwrap()..app.find("fn apply_resume_effects").unwrap()];
        assert!(!tick.contains("at_prompt"), "{tick}");
        assert!(include_str!("app/mod.rs").contains("progress_due, sleep_due, claude_due];"), "the one wake is the loop's");

        // The announcement counts only runs that are not one-off.
        let app = include_str!("app/claude_code_app.rs").split("#[cfg(test)]").next().unwrap();
        assert!(app.contains("&& !claude_is_one_off(own.shell())"));
    }

    /// Settings.json and its backup are written through a random temp name made exclusively and never
    /// through a link: a link planted at a guessed name, or at the backup's, is never followed.
    #[cfg(unix)]
    #[test]
    fn a_planted_link_is_never_followed() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = scratch("planted");
        let victim = dir.join("authorized_keys");
        std::fs::write(&victim, "ssh-ed25519 AAA keep\n").unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "{\"model\": \"opus\", \"env\": {\"KEY\": \"sk-secret\"}}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // The names the old code used: the temp with this process's id, and the backup.
        let old_temp = dir.join(format!("settings.json.termurion-{}.tmp", std::process::id()));
        symlink(&victim, &old_temp).unwrap();
        symlink(&victim, dir.join("settings.json.termurion-backup")).unwrap();
        assert_eq!(install_to(&path, CMD), Ok(true));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ssh-ed25519 AAA keep\n", "nothing was written through a planted link");
        assert!(std::fs::symlink_metadata(&old_temp).unwrap().file_type().is_symlink(), "the planted link is left as it was");
        // The backup name now holds a regular file with the original text and the original's mode.
        let backup = dir.join("settings.json.termurion-backup");
        let meta = std::fs::symlink_metadata(&backup).unwrap();
        assert!(meta.file_type().is_file(), "the backup replaced the link, it did not follow it");
        assert!(std::fs::read_to_string(&backup).unwrap().contains("sk-secret"));
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "never wider than the file it copies");
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        // No temp is left, and a temp's name cannot be guessed: two writes use two names.
        let temps = |d: &Path| std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.ends_with(".tmp") && !n.contains("termurion-")).count();
        assert_eq!(temps(&dir), 0);
        // The temp itself: an existing entry at a name is refused, never reused.
        let local = crate::localfs::judge_io(dir.path()).unwrap();
        let name = local.unfollowed("taken.tmp").unwrap();
        std::fs::write(dir.join("taken.tmp"), "x").unwrap();
        assert!(crate::localfs::create_new_like(&name, None).is_err());
        std::fs::remove_file(dir.join("taken.tmp")).unwrap();
        symlink(&victim, dir.join("taken.tmp")).unwrap();
        assert!(crate::localfs::create_new_like(&name, None).is_err(), "a link at the name is refused");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "ssh-ed25519 AAA keep\n");
    }

    #[test]
    fn a_new_claude_is_offered_once_its_tty_says_so() {
        use std::time::Duration as D;
        let ms = D::from_millis;
        let go = |inv, mode, fg, t| decide(inv, mode, fg, t);
        let u = ClaudeInvocation::Undetermined;
        // `claude -p` is never offered, whatever the tty says.
        assert_eq!(go(ClaudeInvocation::NonInteractive, TtyMode::Raw, Some(true), D::from_secs(9)), Decision::Decline);
        // Raw only counts after the settle time; the deadline is the settle time, not a cadence.
        assert_eq!(go(u, TtyMode::Raw, Some(true), ms(100)), Decision::CheckAt(SETTLE));
        assert_eq!(go(u, TtyMode::Raw, Some(true), SETTLE), Decision::Offer);
        // A canonical tty (a claude -p that outlives three seconds) waits, then is given up on.
        assert_eq!(go(u, TtyMode::Canonical, Some(true), ms(100)), Decision::CheckAt(SETTLE));
        assert_eq!(go(u, TtyMode::Canonical, Some(true), D::from_secs(4)), Decision::CheckAt(GIVE_UP));
        assert_eq!(go(u, TtyMode::Canonical, Some(true), GIVE_UP), Decision::Decline);
        // A tty that cannot be read: the dwell, as upstream's fallback.
        assert_eq!(go(u, TtyMode::Unknown, None, ms(100)), Decision::CheckAt(FALLBACK_DWELL));
        assert_eq!(go(u, TtyMode::Unknown, None, FALLBACK_DWELL), Decision::Offer);
        // A raw reading while a shell holds the foreground says nothing about claude.
        assert_eq!(go(u, TtyMode::Raw, Some(false), D::from_secs(5)), Decision::CheckAt(GIVE_UP));
        assert_eq!(go(u, TtyMode::Raw, Some(false), GIVE_UP), Decision::Decline);
        // Every wait ends: nothing asks for a time before now, or past the give-up.
        for t in [0u64, 1, 2, 3, 5, 14, 15, 60] {
            for mode in [TtyMode::Raw, TtyMode::Canonical, TtyMode::Unknown] {
                if let Decision::CheckAt(at) = go(u, mode, Some(true), D::from_secs(t)) {
                    assert!(at > D::from_secs(t) && at <= GIVE_UP, "{t} {mode:?} {at:?}");
                }
            }
        }
        assert_eq!(TtyMode::of_console_mode(0), TtyMode::Raw);
        assert_eq!(TtyMode::of_console_mode(crate::pwm_prompt::ENABLE_LINE_INPUT | crate::pwm_prompt::ENABLE_ECHO_INPUT), TtyMode::Canonical);
    }
}
