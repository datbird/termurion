//! When closing asks first, and what it says: iTerm2's session, tab, and window close
//! questions and its quit question.


use crate::close_prompt::oxford;

/// What is closing, for the rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Session,
    Tab,
    Window,
}

/// What the question's body names (iTerm2's iTermCloseSubject, without pinned tabs, which
/// ask through their own reason).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    Session,
    Tab,
    MultiPaneTab,
    Window,
    LockedSession,
    TabLocked,
    MultiPaneTabLocked,
    WindowLocked,
}

/// `any_locked`: a pane among those closing is locked (`PT:2165-2310`).
pub fn subject(kind: Kind, panes: usize, any_locked: bool) -> Subject {
    match (kind, any_locked) {
        (Kind::Session, false) => Subject::Session,
        (Kind::Session, true) => Subject::LockedSession,
        (Kind::Tab, false) if panes > 1 => Subject::MultiPaneTab,
        (Kind::Tab, false) => Subject::Tab,
        (Kind::Tab, true) if panes > 1 => Subject::MultiPaneTabLocked,
        (Kind::Tab, true) => Subject::TabLocked,
        (Kind::Window, false) => Subject::Window,
        (Kind::Window, true) => Subject::WindowLocked,
    }
}

/// A locked pane's reason to ask before closing (`iTermPromptOnCloseReason.m:237-239`).
pub const LOCKED_REASON: &str = "This pane is locked.";

/// Whether a close asks first. `running` counts sessions whose shell has not exited;
/// `has_reason` is a Prompt Before Closing reason; `confirm_multiple` is OnlyWhenMoreTabs.
pub fn must_ask(kind: Kind, running: usize, has_reason: bool, confirm_multiple: bool) -> bool {
    let reason = running > 0 && has_reason;
    match kind {
        Kind::Session => reason,
        Kind::Tab | Kind::Window => reason || (running > 1 && confirm_multiple),
    }
}

/// The most job names the question lists (Termurion-side guard: iTerm2 lists them all).
pub const NAMES_SHOWN: usize = 32;

/// Job names sorted without case; a repeated name reads `N instances of "name"`.
pub fn counted(names: &[String]) -> Vec<String> {
    // Each name with its first place and its count, in one pass (a remote can name 20000).
    let mut seen: std::collections::HashMap<&String, (usize, usize)> = std::collections::HashMap::new();
    for (i, n) in names.iter().enumerate() {
        seen.entry(n).or_insert((i, 0)).1 += 1;
    }
    let mut keys: Vec<(&String, usize, usize)> = seen.into_iter().map(|(k, (first, c))| (k, first, c)).collect();
    // Sorted without case; names equal without case keep the order they came in.
    keys.sort_by_cached_key(|(k, first, _)| (k.to_lowercase(), *first));
    keys.into_iter().map(|(k, _, c)| if c > 1 { format!("{c} instances of \"{k}\"") } else { k.clone() }).collect()
}

/// The question's body for the subject and its sorted job names.
pub fn body(subject: Subject, names: &[String]) -> String {
    let what = match subject {
        Subject::Session => "This session",
        Subject::Tab => "This tab",
        Subject::MultiPaneTab => "This multi-pane tab",
        Subject::Window => "This window",
        Subject::LockedSession => "This locked session",
        Subject::TabLocked => "This tab (with a locked session)",
        Subject::MultiPaneTabLocked => "This multi-pane tab (with locked sessions)",
        Subject::WindowLocked => "This window (with locked sessions)",
    };
    match names.len() {
        0 => format!("{what} will be closed."),
        1 => format!("{what} is running {}.", names[0]),
        2..=10 => format!("{what} is running the following jobs: {}.", oxford(names)),
        n if n <= NAMES_SHOWN => format!("{what} is running the following jobs: {}, plus {} others.", oxford(names), n - 10),
        // Termurion-side guard: the first NAMES_SHOWN, then the true count of the rest.
        n => format!("{what} is running the following jobs: {}, plus {} others.", names[..NAMES_SHOWN].join(", "), n - NAMES_SHOWN),
    }
}

/// The body with extra notes after it (iTerm2's additionalMessage), such as a process tree
/// that could not be read.
pub fn with_notes(body: String, notes: &[String]) -> String {
    if notes.is_empty() { body } else { format!("{body}\n\n{}", notes.join("\n")) }
}

/// One tab of a batch close, as the question reads it (`closeConfirmationBodyForTabs:`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TabJobs {
    /// The tab's number as the bar shows it (from 1).
    pub number: usize,
    /// The programs running under every one of its sessions, not the shells.
    pub jobs: Vec<String>,
    /// Sessions whose shell has not exited.
    pub live: usize,
    pub pinned: bool,
    /// Prompt Before Closing (or a lock, or a workgroup) gives a reason to ask about this tab.
    pub has_reason: bool,
    /// A session of the tab is locked.
    pub locked: bool,
}

/// When a batch close asks beyond its tabs' own reasons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatchRules {
    /// Asks even when no tab would ask closed alone (the group commands do).
    pub always: bool,
    /// "Confirm closing multiple sessions" (`OnlyWhenMoreTabs`).
    pub confirm_multiple: bool,
}

/// What a batch close's question says after its first line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    /// The paragraphs after the question, joined by blank lines; empty when there is nothing to add.
    pub body: String,
}

impl Prompt {
    /// The whole text: "<question> (N tabs)" and then the body (`confirmCloseTabs:question:`).
    pub fn text(&self, question: &str, count: usize) -> String {
        let first = format!("{question} ({count} tabs)");
        if self.body.is_empty() { first } else { format!("{first}\n\n{}", self.body) }
    }
}

/// The most job names a batch question lists in a sentence; more become one bullet per tab.
const MAX_JOBS_IN_SENTENCE: usize = 3;

/// The jobs of the tabs being closed together (`closeConfirmationBodyForTabs:`), None when none
/// runs anything. A few jobs get a sentence; more get one bullet per tab with jobs.
pub fn batch_body(tabs: &[TabJobs]) -> Option<String> {
    let mut all: Vec<String> = Vec::new();
    let mut bullets: Vec<String> = Vec::new();
    let mut with_jobs: Vec<&TabJobs> = Vec::new();
    for t in tabs.iter().filter(|t| !t.jobs.is_empty()) {
        with_jobs.push(t);
        all.extend(t.jobs.iter().cloned());
        bullets.push(format!("\u{2022} Tab #{}: {}", t.number, oxford(&counted(&t.jobs))));
    }
    if all.is_empty() {
        return None;
    }
    let sorted = counted(&all);
    if sorted.len() <= MAX_JOBS_IN_SENTENCE {
        let joined = oxford(&sorted);
        return Some(match with_jobs.as_slice() {
            [only] => format!("Tab #{} is running {joined}.", only.number),
            _ => format!("The tabs being closed are running {joined}."),
        });
    }
    let mut lines = vec!["The tabs being closed are running the following jobs:".to_string()];
    lines.extend(bullets);
    Some(lines.join("\n"))
}

/// Whether a batch close of `tabs` asks (`confirmCloseTabs:question:alwaysConfirm:`): `always`, a
/// pinned tab, a tab with a live session and a reason, or more than one live session with
/// "Confirm closing multiple sessions" on.
pub fn batch_must_ask(tabs: &[TabJobs], rules: BatchRules) -> bool {
    let live: usize = tabs.iter().map(|t| t.live).sum();
    rules.always || tabs.iter().any(|t| t.pinned || (t.live > 0 && t.has_reason)) || (live > 1 && rules.confirm_multiple)
}

/// The question for closing `tabs` together, None when they close without asking: the jobs
/// they run, a note when a session is locked, then the notes (a workgroup's cascade) the caller
/// gathered. The first line is the caller's (`Prompt::text`).
pub fn batch_prompt_with(tabs: &[TabJobs], rules: BatchRules, notes: &[String]) -> Option<Prompt> {
    if !batch_must_ask(tabs, rules) {
        return None;
    }
    let mut paragraphs: Vec<String> = Vec::new();
    paragraphs.extend(batch_body(tabs));
    if tabs.iter().any(|t| t.locked) {
        paragraphs.push("Some of these tabs have locked sessions.".to_string());
    }
    paragraphs.extend(notes.iter().filter(|n| !n.is_empty()).cloned());
    Some(Prompt { body: paragraphs.join("\n\n") })
}

/// `batch_prompt_with` for Close Other Tabs and Close Tabs to the Right: asks only when a tab's
/// own rules ask, and not for "Confirm closing multiple sessions".
pub fn batch_prompt(tabs: &[TabJobs]) -> Option<Prompt> {
    batch_prompt_with(tabs, BatchRules::default(), &[])
}

/// The question's first line for Close Other Tabs (`closeOtherTabs:`).
pub const CLOSE_OTHERS_QUESTION: &str = "Close all other tabs?";

/// The question's first line for Close Tabs to the Right, or Below on a side bar
/// (`closeTabsToTheRight:`).
pub fn close_right_question(vertical: bool) -> &'static str {
    if vertical { "Close all tabs below this one?" } else { "Close all tabs to the right of this one?" }
}

/// The jobs of every pane being closed, one list (`jobNamesForSessions:`): each pane adds to it
/// and none replaces what the others named.
pub fn every_pane_jobs(panes: &[Vec<String>]) -> Vec<String> {
    panes.iter().flatten().cloned().collect()
}

/// The tabs of `wanted` (ids, in order) that are still open in `open`: a tab that closed while
/// the question was up is skipped (`PT closeTabs:`, "A tab might have closed on its own while
/// the confirmation was open").
pub fn still_open(wanted: &[u64], open: &[u64]) -> Vec<u64> {
    wanted.iter().copied().filter(|t| open.contains(t)).collect()
}

/// The tab to select after tab `closed` goes, leaving `remaining`; with
/// moveLeftAfterClosingTab, the one to the left of a closed active tab.
pub fn active_after_close(active: usize, closed: usize, remaining: usize, move_left: bool) -> usize {
    let a = if closed < active || (closed == active && move_left && active > 0) { active - 1 } else { active };
    a.min(remaining.saturating_sub(1))
}


pub const CONFIRM_QUIT: &str = "\u{201c}Settings > General > Closing > Confirm Quit Termurion\u{201d} is enabled and there is at least one terminal window.";
pub const CONFIRM_QUIT_NO_WINDOWS: &str = "\u{201c}Settings > General > Closing > Confirm Quit Termurion\u{201d} and \u{201c}Even if there are no windows\u{201d} is enabled.";
pub const CONFIRM_MULTIPLE: &str = "\u{201c}Settings > General > Closing > Confirm closing multiple sessions\u{201d} is enabled.";

/// The Closing settings a quit reads.
#[derive(Clone, Copy, Debug)]
pub struct QuitPrefs {
    /// PromptOnQuit.
    pub prompt_on_quit: bool,
    /// PromptOnQuitEvenIfThereAreNoWindows.
    pub even_if_no_windows: bool,
    /// OnlyWhenMoreTabs.
    pub confirm_multiple: bool,
}

/// One reason a quit asks: its priority and kind (iTerm2's reason classes).
#[derive(Clone, Debug, PartialEq)]
pub struct Reason {
    pub priority: u32,
    pub kind: ReasonKind,
    pub text: String,
}

/// Prompt Before Closing's two kinds carry the Settings footer; the plain messages do not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasonKind {
    Blocked,
    Always,
    Message,
}

const PROFILE_FOOTER: &str = "You can change this setting in Settings > Profiles > Session";

/// A Prompt Before Closing reason's kind and priority, from its text.
fn profile_reason(text: &str) -> Reason {
    if text == LOCKED_REASON {
        Reason { priority: 75, kind: ReasonKind::Message, text: text.into() }
    } else if text.ends_with("always requires confirmation.") {
        Reason { priority: 50, kind: ReasonKind::Always, text: text.into() }
    } else if text.starts_with("A session with profile") {
        Reason { priority: 25, kind: ReasonKind::Blocked, text: text.into() }
    } else {
        Reason { priority: 25, kind: ReasonKind::Message, text: text.into() }
    }
}

/// Why quitting asks: each profile's Prompt Before Closing reasons, more than one session
/// (Confirm closing multiple sessions, 90), and Confirm Quit (100). `last_window_closed`
/// is a quit that closing the last window caused (no Confirm Quit reason then).
pub fn quit_reasons(profile_reasons: &[String], windows: usize, sessions: usize, p: QuitPrefs, last_window_closed: bool) -> Vec<Reason> {
    let msg = |priority, text: &str| Reason { priority, kind: ReasonKind::Message, text: text.into() };
    let mut out: Vec<Reason> = profile_reasons.iter().map(|t| profile_reason(t)).collect();
    if !last_window_closed && p.prompt_on_quit {
        if windows > 0 {
            out.push(msg(100, CONFIRM_QUIT));
        } else if p.even_if_no_windows {
            out.push(msg(100, CONFIRM_QUIT_NO_WINDOWS));
        }
    }
    if p.confirm_multiple && sessions > 1 {
        out.push(msg(90, CONFIRM_MULTIPLE));
    }
    out
}

/// The quit question's text, formatted as iTerm2's compound reason: lowest priority first,
/// a repeated reason once, each with a bullet, and the Settings footer after each Prompt
/// Before Closing group (iTerm2 shows this in a disclosure).
/// Whether Quit leaves the shells running in the session host for the next launch
/// (iTerm2's shouldLeaveSessionsRunningOnQuit, without the update-restart case).
pub fn keep_jobs(run_in_servers: bool, restore_contents: bool, system_policy: bool, kill_on_quit: bool) -> bool {
    run_in_servers && restore_contents && system_policy && !kill_on_quit
}

pub fn quit_body(keep: bool) -> &'static str {
    if keep { "Sessions will be restored automatically when Termurion is relaunched." } else { "All sessions will be closed." }
}

/// The quit question as two parts: what happens to the sessions, and the reasons the disclosure
/// "Why am I being prompted?" opens (`iTermApplicationDelegate.m:1043-1057`).
pub fn quit_parts(reasons: &[Reason], keep: bool) -> (String, String) {
    let mut sorted: Vec<&Reason> = reasons.iter().collect();
    sorted.sort_by_key(|r| r.priority);
    sorted.dedup_by(|a, b| a.text == b.text);
    let footer = |k: ReasonKind| matches!(k, ReasonKind::Blocked | ReasonKind::Always).then_some(PROFILE_FOOTER);
    let mut lines: Vec<String> = Vec::new();
    let mut previous = sorted.first().map(|r| r.kind);
    for r in &sorted {
        if Some(r.kind) != previous
            && let Some(f) = previous.and_then(footer) {
                lines.push(f.to_string());
                lines.push(String::new());
            }
        lines.push(format!("\u{2022} {}", r.text));
        previous = Some(r.kind);
    }
    if let Some(f) = previous.and_then(footer) {
        lines.push(f.to_string());
    }
    (quit_body(keep).to_string(), format!("You are being prompted because:\n\n{}", lines.join("\n")))
}

/// The quit question as one text (the plain box's, when the disclosure dialog cannot open).
pub fn quit_text(reasons: &[Reason], keep: bool) -> String {
    let (body, why) = quit_parts(reasons, keep);
    format!("{body}\n\n{why}")
}

#[cfg(test)]
mod tests {
    fn tab(number: usize, jobs: &[&str], live: usize) -> TabJobs {
        TabJobs { number, jobs: jobs.iter().map(|j| j.to_string()).collect(), live, ..TabJobs::default() }
    }

    /// 7ea65c742: Close Other Tabs and Close Tabs to the Right follow Prompt Before Closing: they
    /// ask when a tab with a live session has a reason (a profile that asks, a lock), when a pinned
    /// tab is among them, or when the multiple-sessions setting applies; never for tabs with
    /// nothing to ask about. The body lists the jobs.
    #[test]
    fn close_others_asks_when_jobs_run() {
        let quiet = [tab(1, &[], 1), tab(3, &[], 1)];
        assert_eq!(batch_prompt(&quiet), None, "nothing to ask about");
        // A tab whose profile asks and has a live session.
        let asks = TabJobs { has_reason: true, ..tab(2, &["vim"], 1) };
        let p = batch_prompt(&[tab(1, &[], 1), asks.clone()]).expect("asks");
        assert_eq!(p.body, "Tab #2 is running vim.");
        assert_eq!(p.text(CLOSE_OTHERS_QUESTION, 2), "Close all other tabs? (2 tabs)\n\nTab #2 is running vim.");
        // A reason on a tab with no live session asks nothing.
        assert_eq!(batch_prompt(&[TabJobs { has_reason: true, ..tab(2, &[], 0) }]), None);
        // Confirm closing multiple sessions: two live sessions ask, one does not.
        let multi = BatchRules { confirm_multiple: true, ..BatchRules::default() };
        assert!(batch_prompt_with(&quiet, multi, &[]).is_some());
        assert_eq!(batch_prompt_with(&[tab(1, &[], 1)], multi, &[]), None);
        assert_eq!(batch_prompt(&quiet), None, "the plain batch never reads that setting");
        // A pinned tab always asks; the group commands ask even with nothing to say.
        assert_eq!(batch_prompt(&[TabJobs { pinned: true, ..tab(1, &[], 0) }]).map(|p| p.body), Some(String::new()));
        let always = BatchRules { always: true, ..BatchRules::default() };
        assert_eq!(batch_prompt_with(&quiet, always, &[]).map(|p| p.text("Close this tab group?", 2)), Some("Close this tab group? (2 tabs)".to_string()));
        // Locked sessions and a workgroup's cascade note follow the jobs, each a paragraph.
        let locked = TabJobs { locked: true, has_reason: true, ..tab(4, &["vim"], 1) };
        let p = batch_prompt_with(&[locked], BatchRules::default(), &["Closing this ends its workgroup.".to_string()]).unwrap();
        assert_eq!(p.body, "Tab #4 is running vim.\n\nSome of these tabs have locked sessions.\n\nClosing this ends its workgroup.");
        // The questions.
        assert_eq!(CLOSE_OTHERS_QUESTION, "Close all other tabs?");
        assert_eq!(close_right_question(false), "Close all tabs to the right of this one?");
        assert_eq!(close_right_question(true), "Close all tabs below this one?");
    }

    /// 7ea65c742: a few jobs read as one sentence ("Tab #N is running ..." for one tab, "The tabs
    /// being closed are running ..." for several); more than three kinds become one bullet per tab.
    #[test]
    fn batch_body_follows_iterm2() {
        assert_eq!(batch_body(&[tab(1, &[], 1)]), None);
        assert_eq!(batch_body(&[tab(3, &["vim", "ssh"], 1), tab(4, &[], 1)]).as_deref(), Some("Tab #3 is running ssh and vim."));
        assert_eq!(batch_body(&[tab(1, &["vim"], 1), tab(2, &["htop"], 1)]).as_deref(), Some("The tabs being closed are running htop and vim."));
        assert_eq!(batch_body(&[tab(1, &["sleep", "sleep", "vim"], 1)]).as_deref(), Some("Tab #1 is running 2 instances of \"sleep\" and vim."));
        // Three kinds still fit a sentence; four do not.
        assert_eq!(batch_body(&[tab(1, &["a", "b"], 1), tab(2, &["c"], 1)]).as_deref(), Some("The tabs being closed are running a, b, and c."));
        let many = batch_body(&[tab(1, &["a", "b"], 1), tab(2, &[], 1), tab(5, &["c", "d", "c"], 1)]).unwrap();
        assert_eq!(many, "The tabs being closed are running the following jobs:\n\u{2022} Tab #1: a and b\n\u{2022} Tab #5: 2 instances of \"c\" and d");
    }

    /// 7ea65c742: closing a window, or a tab with split panes, names the jobs of every pane, not
    /// the last pane's.
    #[test]
    fn the_window_close_prompt_lists_every_panes_jobs() {
        // Three panes of a window, each with its own jobs, collected as the close question does.
        let panes: [Vec<String>; 3] = [vec!["vim".into()], vec!["htop".into(), "vim".into()], Vec::new()];
        let all = every_pane_jobs(&panes);
        assert_eq!(all, vec!["vim".to_string(), "htop".into(), "vim".into()]);
        let sorted = counted(&all);
        assert_eq!(body(Subject::Window, &sorted), "This window is running the following jobs: htop and 2 instances of \"vim\".");
        assert_eq!(body(Subject::MultiPaneTab, &counted(&every_pane_jobs(&panes[..2]))), "This multi-pane tab is running the following jobs: htop and 2 instances of \"vim\".");
        // The last pane having none does not empty the list (the old bug).
        assert!(!body(Subject::Window, &sorted).contains("will be closed"));
        // The App collects through this function, pane by pane.
        let ui = include_str!("app/close_ui.rs");
        let jobs = &ui[ui.find("fn job_names(").unwrap()..];
        assert!(jobs[..jobs.find("\n    }\n").unwrap()].contains("every_pane_jobs"));
    }

    use super::*;

    fn n(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn quit_body_follows_kept_jobs() {
        assert!(keep_jobs(true, true, true, false));
        assert!(!keep_jobs(true, true, true, true), "Quit ends jobs by default");
        assert!(!keep_jobs(false, true, true, false), "no host");
        assert!(!keep_jobs(true, false, true, false), "no contents restored");
        assert!(!keep_jobs(true, true, false, false), "another startup policy");
        assert_eq!(quit_body(true), "Sessions will be restored automatically when Termurion is relaunched.");
        assert_eq!(quit_body(false), "All sessions will be closed.");
        let r = [Reason { kind: ReasonKind::Message, priority: 100, text: "x".into() }];
        assert!(quit_text(&r, true).starts_with("Sessions will be restored automatically"));
    }

    #[test]
    fn bodies_follow_iterm2() {
        assert_eq!(body(Subject::Tab, &n(&["vim"])), "This tab is running vim.");
        assert_eq!(body(Subject::MultiPaneTab, &n(&["a", "b", "c"])), "This multi-pane tab is running the following jobs: a, b, and c.");
        assert_eq!(body(Subject::Window, &[]), "This window will be closed.");
        assert_eq!(body(Subject::Session, &n(&["a", "b"])), "This session is running the following jobs: a and b.");
        let many: Vec<String> = (0..12).map(|i| format!("j{i:02}")).collect();
        assert_eq!(body(Subject::Tab, &many), format!("This tab is running the following jobs: {}, plus 2 others.", crate::close_prompt::oxford(&many)), "iTerm2 joins them all, then adds the count");
    }

    #[test]
    fn counted_names() {
        assert_eq!(counted(&n(&["vim", "Git", "vim", "bash"])), n(&["bash", "Git", "2 instances of \"vim\""]));
    }

    #[test]
    fn tab_close_asks_like_iterm2() {
        assert!(must_ask(Kind::Tab, 2, false, true), "two running sessions with Confirm closing multiple sessions");
        assert!(!must_ask(Kind::Tab, 2, false, false));
        assert!(!must_ask(Kind::Tab, 1, false, true), "one running session");
        assert!(must_ask(Kind::Tab, 1, true, false), "a Prompt Before Closing reason");
        assert!(!must_ask(Kind::Tab, 0, true, true), "nothing running");
        assert!(!must_ask(Kind::Session, 3, false, true), "a session asks only for a reason");
        assert!(must_ask(Kind::Session, 1, true, false));
        assert!(must_ask(Kind::Window, 2, false, true));
        assert_eq!(subject(Kind::Tab, 3, false), Subject::MultiPaneTab);
        assert_eq!(subject(Kind::Tab, 1, false), Subject::Tab);
    }

    #[test]
    fn move_left_after_close() {
        assert_eq!(active_after_close(2, 2, 3, false), 2, "the tab that took its place (the right one)");
        assert_eq!(active_after_close(2, 2, 3, true), 1, "MoveLeftAfterClosingTab");
        assert_eq!(active_after_close(0, 0, 2, true), 0);
        assert_eq!(active_after_close(3, 1, 3, false), 2, "a tab before the active one closed");
        assert_eq!(active_after_close(2, 2, 2, false), 1, "the last tab closed");
    }

    #[test]
    fn quit_asks_for_the_right_reasons() {
        let q = |profile: &[&str], windows, sessions, on, even, multi, last| quit_reasons(&n(profile), windows, sessions, QuitPrefs { prompt_on_quit: on, even_if_no_windows: even, confirm_multiple: multi }, last);
        assert!(q(&[], 1, 1, false, false, true, false).is_empty(), "Confirm Quit off, one session: no question");
        assert_eq!(quit_text(&q(&[], 1, 1, true, false, true, false), false), format!("All sessions will be closed.\n\nYou are being prompted because:\n\n\u{2022} {CONFIRM_QUIT}"));
        assert!(q(&[], 0, 0, true, false, true, false).is_empty(), "no windows");
        assert_eq!(q(&[], 0, 0, true, true, true, false).len(), 1);
        assert!(q(&[], 1, 1, true, false, true, true).is_empty(), "closing the last window skips Confirm Quit");
        let always = "The profile \u{201c}P\u{201d} always requires confirmation.";
        let blocked = "A session with profile \u{201c}P\u{201d} is running vim.";
        let r = q(&[always, blocked, always], 2, 3, true, false, true, false);
        let footer = "You can change this setting in Settings > Profiles > Session";
        let expect = format!("\u{2022} {blocked}\n{footer}\n\n\u{2022} {always}\n{footer}\n\n\u{2022} {CONFIRM_MULTIPLE}\n\u{2022} {CONFIRM_QUIT}");
        assert_eq!(quit_text(&r, false), format!("All sessions will be closed.\n\nYou are being prompted because:\n\n{expect}"), "iTerm2's order (lowest priority first), one of each, bullets, and the profile footer");
    }

    #[test]
    fn notes_follow_the_body() {
        assert_eq!(with_notes("This tab will be closed.".into(), &[]), "This tab will be closed.");
        assert_eq!(with_notes("This tab will be closed.".into(), &["Termurion could not read the programs (x).".into()]), "This tab will be closed.\n\nTermurion could not read the programs (x).");
    }

    #[test]
    fn lock_texts_follow_iterm2() {
        assert_eq!(subject(Kind::Session, 1, true), Subject::LockedSession);
        assert_eq!(subject(Kind::Tab, 1, true), Subject::TabLocked);
        assert_eq!(subject(Kind::Tab, 3, true), Subject::MultiPaneTabLocked);
        assert_eq!(subject(Kind::Window, 4, true), Subject::WindowLocked);
        assert_eq!(subject(Kind::Session, 1, false), Subject::Session);
        assert_eq!(subject(Kind::Tab, 3, false), Subject::MultiPaneTab);
        assert_eq!(subject(Kind::Window, 4, false), Subject::Window);
        assert_eq!(body(Subject::LockedSession, &[]), "This locked session will be closed.");
        assert_eq!(body(Subject::LockedSession, &n(&["vim"])), "This locked session is running vim.");
        assert_eq!(body(Subject::TabLocked, &n(&["vim"])), "This tab (with a locked session) is running vim.");
        assert_eq!(body(Subject::MultiPaneTabLocked, &n(&["a", "b"])), "This multi-pane tab (with locked sessions) is running the following jobs: a and b.");
        assert_eq!(body(Subject::WindowLocked, &[]), "This window (with locked sessions) will be closed.");
        let r = quit_reasons(&[LOCKED_REASON.to_string()], 1, 1, QuitPrefs { prompt_on_quit: false, even_if_no_windows: false, confirm_multiple: false }, false);
        assert_eq!(r, vec![Reason { priority: 75, kind: ReasonKind::Message, text: "This pane is locked.".into() }]);
    }
}
