//! The Capture Output trigger's store: what it saves on a command mark, and the rules the
//! Captured Output tool reads it by (iTerm2's `CapturedOutput`, `CaptureTrigger.m`,
//! `ToolCapturedOutputView.m`).

/// One capture: the whole matched line, its regex groups, the parameter with backreferences
/// replaced (the coprocess to run, if any), whether it is checked off, and where it lives.
#[derive(Clone, Debug, PartialEq)]
pub struct Captured {
    pub line: String,
    pub values: Vec<String>,
    pub command: Option<String>,
    pub state: bool,
    pub abs_line: i64,
    pub mark: u32,
}

/// Adds a capture, merging into the last entry when `canMergeFrom:` would (`CapturedOutput.m`,
/// `VT100ScreenMark.m:657-673`): same line, the new text starts with the old, same command,
/// state and mark.
pub fn add(list: &mut Vec<Captured>, c: Captured) {
    if let Some(last) = list.last_mut() {
        let can_merge = last.abs_line == c.abs_line && last.mark == c.mark && last.command == c.command && last.state == c.state && c.line.starts_with(last.line.as_str());
        if can_merge {
            *last = c;
            return;
        }
    }
    list.push(c);
}

/// The tool's row label: a check mark or a dash, then the line, no space (`CO:289-299`).
pub fn label(c: &Captured) -> String {
    let mark = if c.state { "\u{2714}" } else { "-" };
    format!("{mark}{}", c.line)
}

/// Indices of `list` whose label contains `query`, case-insensitively (`CO:169-177`).
pub fn filter(list: &[Captured], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    list.iter().enumerate().filter(|(_, c)| label(c).to_lowercase().contains(&q)).map(|(i, _)| i).collect()
}

/// What a Clear remembers (the tool's Clear button, or OSC 1337 ClearCapturedOutput): the mark
/// it was cleared for, the last entry's line at that moment, and the clear generation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cleared {
    pub mark: Option<u32>,
    pub abs_line: i64,
    pub clear_count: u32,
}

/// A Clear for `mark`: the highest line among its entries (or `i64::MIN` with none), tagged
/// with `clear_count`.
pub fn clear(list: &[Captured], mark: u32, clear_count: u32) -> Cleared {
    let abs_line = list.iter().filter(|c| c.mark == mark).map(|c| c.abs_line).max().unwrap_or(i64::MIN);
    Cleared { mark: Some(mark), abs_line, clear_count }
}

/// Entries of `list` for `mark` that should show: hidden up to `cleared`'s line when it is for
/// this mark; a `cleared.clear_count` above the caller's own `clear_count` means the caller's
/// view is stale, so nothing shows until it catches up.
pub fn visible(list: &[Captured], mark: u32, clear_count: u32, cleared: &Cleared) -> Vec<usize> {
    let for_this_mark = cleared.mark == Some(mark);
    if for_this_mark && cleared.clear_count > clear_count {
        return Vec::new();
    }
    list.iter().enumerate().filter(|(_, c)| c.mark == mark && !(for_this_mark && c.abs_line <= cleared.abs_line)).map(|(i, _)| i).collect()
}

/// A stable key for entry `i` of a mark's `list`, which survives entries added after it (a menu
/// picked later must toggle the entry it was opened on, not whatever row is there now): its
/// line and its place among the entries on that line. `add` merges into the last entry in
/// place, so the key holds through a merge too.
pub fn key_of(list: &[Captured], i: usize) -> Option<(i64, usize)> {
    let c = list.get(i)?;
    Some((c.abs_line, list[..i].iter().filter(|e| e.abs_line == c.abs_line).count()))
}

/// The entry `key_of` gave `key`.
pub fn find(list: &[Captured], key: (i64, usize)) -> Option<usize> {
    list.iter().enumerate().filter(|(_, e)| e.abs_line == key.0).nth(key.1).map(|(i, _)| i)
}

/// The most captures a session saves for window restoration (the newest marks first).
pub const MAX_SAVED: usize = 500;

/// One command's captures as saved with its window: how many rows above the cursor its mark sat,
/// and its entries, each `abs_line` held as the rows above the cursor too (absolute lines mean
/// nothing to a new buffer). The checkmarks go with them (`CapturedOutput.state`).
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub above: i64,
    pub entries: Vec<Captured>,
}

/// The Capture Output trigger's warnings (`PS:25167-25233`).
pub const NOT_VISIBLE: &str = "A Capture Output trigger fired, but the Captured Output tool is not visible.";
pub const NO_SHELL_INTEGRATION: &str = "A Capture Output trigger fired, but Shell Integration is not installed.";
pub const SUPPRESS_KEY: &str = "NoSyncSuppressCaptureOutputToolNotVisibleWarning";
pub const SUPPRESS_SI_KEY: &str = "NoSyncSuppressCaptureOutputRequiresShellIntegrationWarning";
pub const HELP_URL: &str = crate::links::HELP_CAPTURED_OUTPUT;
pub const RUN_TITLE: &str = "Captured Output trigger";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_key_survives_later_captures() {
        let mut list = vec![c("a", &[], None, 5, 1), c("b", &[], Some("x"), 5, 1), c("c", &[], None, 7, 1)];
        let key = key_of(&list, 1).unwrap();
        assert_eq!(key, (5, 1));
        // Entries added after (and a merge into the last) leave the key on the same entry.
        add(&mut list, c("cc", &[], None, 7, 1));
        add(&mut list, c("d", &[], None, 9, 1));
        assert_eq!(find(&list, key), Some(1));
        assert_eq!(find(&list, key_of(&list, 2).unwrap()), Some(2));
        assert_eq!(find(&list, (6, 0)), None);
        assert_eq!(key_of(&list, 10), None);
    }

    fn c(line: &str, values: &[&str], command: Option<&str>, abs_line: i64, mark: u32) -> Captured {
        Captured { line: line.into(), values: values.iter().map(|s| s.to_string()).collect(), command: command.map(str::to_string), state: false, abs_line, mark }
    }

    #[test]
    fn capture_follows_iterm2() {
        let mut list = Vec::new();
        add(&mut list, c("error: x", &["x"], Some("run x"), 10, 1));
        assert_eq!(list.len(), 1);
        // Same line, same command, growing text (a progress line): merges into the last entry.
        add(&mut list, c("error: xy", &["xy"], Some("run x"), 10, 1));
        assert_eq!(list.len(), 1, "merged into the last entry");
        assert_eq!(list[0].line, "error: xy");
        assert_eq!(list[0].values, vec!["xy".to_string()]);
        // A different line appends.
        add(&mut list, c("error: z", &["z"], Some("run x"), 11, 1));
        assert_eq!(list.len(), 2);

        let cleared = clear(&list, 1, 1);
        assert_eq!(cleared, Cleared { mark: Some(1), abs_line: 11, clear_count: 1 });
        assert!(visible(&list, 1, 1, &cleared).is_empty(), "hides entries up to the cleared line");

        add(&mut list, c("error: later", &["later"], Some("run x"), 12, 1));
        assert_eq!(visible(&list, 1, 1, &cleared), vec![2], "shows later ones");

        // A different mark ignores the clear entirely.
        add(&mut list, c("other", &[], None, 5, 2));
        assert_eq!(visible(&list, 2, 0, &cleared), vec![3]);

        // A clear_count above the caller's own shows nothing.
        assert!(visible(&list, 1, 0, &cleared).is_empty(), "a clear_count above the view's shows nothing");
    }

    #[test]
    fn checkmarks_survive_a_restoration() {
        use crate::screen::Screen;
        let mut s = Screen::new(30, 8);
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07make\r\n\x1b]133;C\x07");
        let id = s.marks.last_command.unwrap();
        let abs = s.abs_cursor_line();
        let list = &mut s.marks.records.get_mut(&id).unwrap().captured;
        add(list, Captured { line: "error: a".into(), values: vec!["a".into()], command: Some("open a".into()), state: true, abs_line: abs, mark: id });
        add(list, Captured { line: "error: b".into(), values: vec![], command: None, state: false, abs_line: abs, mark: id });
        s.feed(b"error: a\r\nerror: b\r\n");
        let saved = s.captured_state();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].entries.iter().map(|e| e.state).collect::<Vec<_>>(), vec![true, false]);
        // The same screen's text comes back into a new one, then the saved captures.
        let text = s.restorable_text();
        let mut t = Screen::new(30, 8);
        t.stage_captured(saved);
        t.feed_restored(&text, None, None);
        let marks = t.marks_in_order();
        let (_, mark) = marks.iter().find(|(_, m)| !m.captured.is_empty()).expect("the command's mark is back");
        assert_eq!(mark.captured.iter().map(|e| (e.line.as_str(), e.state, e.command.as_deref())).collect::<Vec<_>>(), vec![("error: a", true, Some("open a")), ("error: b", false, None)]);
        assert!(mark.captured.iter().all(|e| e.mark == mark.id));
    }

    #[test]
    fn double_clicking_runs_a_command_with_session_variables() {
        use crate::screen::Screen;
        use crate::trigger_eval::TriggerPrefs;
        // The stored command already holds the variable's value, so the double-click has a command.
        let mut s = Screen::new(40, 8);
        s.shell_mut().cwd = Some("/srv/app".into());
        let trigger = crate::triggers::Trigger { regex: "error: (.+)".into(), action: "CaptureTrigger".into(), parameter: "grep \\(matches[1]) \\(session.path)".into(), instant: false, enabled: true, name: String::new(), job: String::new(), match_type: 0, extra: toml::Table::new() };
        s.set_triggers(vec![trigger], TriggerPrefs { interpolated: true, ..TriggerPrefs::default() });
        s.feed(b"\x1b]133;A\x07$ \x1b]133;B\x07make\r\n\x1b]133;C\x07error: boom\r\n");
        let id = s.marks.last_command.unwrap();
        let entry = &s.marks.records[&id].captured[0];
        // Quoted for the shell that will run it; both values are in, and no variable is left.
        let command = entry.command.as_deref().unwrap();
        assert!(command.contains("boom") && command.contains("/srv/app") && !command.contains("\\("), "{command}");
    }

    #[test]
    fn labels_follow_iterm2() {
        let done = Captured { line: "build ok".into(), values: vec![], command: None, state: true, abs_line: 0, mark: 1 };
        let pending = Captured { line: "error: x".into(), values: vec![], command: None, state: false, abs_line: 0, mark: 1 };
        assert_eq!(label(&done), "\u{2714}build ok");
        assert_eq!(label(&pending), "-error: x");
        let list = vec![done, pending];
        assert_eq!(filter(&list, "ERR"), vec![1]);
        assert_eq!(filter(&list, "-e"), vec![1], "matches the prefix too");
    }
}
