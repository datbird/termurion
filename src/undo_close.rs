//! Undo Close: sessions, tabs, and windows closed by the person wait here, their shells
//! still running, until Session Close Undo Timeout passes.


use std::time::{Duration, Instant};

/// What closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Session,
    Tab,
    Window,
}

/// Where an undone close goes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Where {
    SameTab,
    NewTab,
    SameWindow,
    NewWindow,
}

/// A session goes back into its tab (or a new tab in the window used now); a tab into its
/// window (or a new window); a window is made again.
pub fn target(kind: Kind, window_alive: bool, tab_alive: bool) -> Where {
    match kind {
        Kind::Session if window_alive && tab_alive => Where::SameTab,
        Kind::Session => Where::NewTab,
        Kind::Tab if window_alive => Where::SameWindow,
        Kind::Tab | Kind::Window => Where::NewWindow,
    }
}

/// The profile's Session Close Undo Timeout; None (0, negative, not a number) means a close
/// cannot be undone.
pub fn timeout(secs: f64) -> Option<Duration> {
    (secs.is_finite() && secs > 0.0).then(|| Duration::from_secs_f64(secs.min(86400.0)))
}

/// The most closes kept after their shells ended, for an Undo Close from their archives (iTerm2
/// 4acdd013c keeps the 20 most recent).
pub const MAX_ARCHIVED: usize = 20;

/// The archives of a close's panes, in order, when every one of them has one: a close with any
/// pane that was not archived (its profile does not archive, or the write was refused) cannot come
/// back from archives and is gone for good.
pub fn archives_of(panes: &[u64], lookup: impl Fn(u64) -> Option<std::path::PathBuf>) -> Option<Vec<std::path::PathBuf>> {
    if panes.is_empty() {
        return None;
    }
    panes.iter().map(|id| lookup(*id)).collect()
}

/// The most recent closes whose shells ended but whose sessions are in archive files, newest
/// last, at most `MAX_ARCHIVED`.
#[derive(Debug)]
pub struct Archived<T> {
    items: Vec<T>,
}

impl<T> Default for Archived<T> {
    fn default() -> Self {
        Archived { items: Vec::new() }
    }
}

impl<T> Archived<T> {
    pub fn push(&mut self, t: T) {
        self.items.push(t);
        let extra = self.items.len().saturating_sub(MAX_ARCHIVED);
        self.items.drain(..extra);
    }

    /// Undo Close with nothing alive to bring back: the newest archived close.
    pub fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Closed things with their deadlines, newest last.
#[derive(Debug)]
pub struct Stack<T> {
    entries: Vec<(Instant, T)>,
}

impl<T> Default for Stack<T> {
    fn default() -> Self {
        Stack { entries: Vec::new() }
    }
}

impl<T> Stack<T> {
    pub fn push(&mut self, t: T, deadline: Instant) {
        self.entries.push((deadline, t));
    }

    /// Undo Close: the newest entry still before its deadline.
    pub fn pop(&mut self, now: Instant) -> Option<T> {
        let i = self.entries.iter().rposition(|(d, _)| *d > now)?;
        Some(self.entries.remove(i).1)
    }

    /// Entries whose deadline passed (their shells end).
    pub fn expire(&mut self, now: Instant) -> Vec<T> {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries).into_iter().partition(|(d, _)| *d <= now);
        self.entries = kept;
        gone.into_iter().map(|(_, t)| t).collect()
    }

    /// Quit: everything ends.
    pub fn clear(&mut self) -> Vec<T> {
        std::mem::take(&mut self.entries).into_iter().map(|(_, t)| t).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every waiting entry, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|(_, t)| t)
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.entries.iter().map(|(d, _)| *d).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A close whose undo time ran out keeps its archives, and Undo Close opens them (iTerm2
    /// 4acdd013c): every pane must have one, the newest 20 are kept, the newest comes back first.
    #[test]
    fn undo_close_restores_from_archives_after_the_timeout() {
        let p = |s: &str| std::path::PathBuf::from(s);
        let archives = |id: u64| if id < 10 { Some(p(&format!("/a/{id}.itermarchive"))) } else { None };
        assert_eq!(archives_of(&[1, 2], archives), Some(vec![p("/a/1.itermarchive"), p("/a/2.itermarchive")]));
        assert_eq!(archives_of(&[1, 12], archives), None, "a pane that was not archived makes the close unrestorable");
        assert_eq!(archives_of(&[], archives), None);
        let mut kept: Archived<u64> = Archived::default();
        for n in 0..25 {
            kept.push(n);
        }
        assert_eq!(kept.len(), MAX_ARCHIVED, "the 20 most recent");
        assert_eq!(kept.pop(), Some(24), "the newest first");
        assert_eq!(kept.pop(), Some(23));
        // The stack: an entry past its deadline is not undoable alive, it ends and is archived.
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push("a", t0 + Duration::from_secs(5));
        assert_eq!(s.pop(t0 + Duration::from_secs(6)), None, "alive no more");
        assert_eq!(s.expire(t0 + Duration::from_secs(6)), vec!["a"]);
        // Wired: the expiry records the archives, Undo Close with nothing alive opens the newest.
        let ui = include_str!("app/undo_ui.rs");
        let expire = &ui[ui.find("pub(super) fn expire_undo(").unwrap()..];
        let expire = &expire[..expire.find("\n    }\n").unwrap()];
        assert!(expire.contains("archives_of(") && expire.contains("undo_archived.push("), "{expire}");
        let undo = &ui[ui.find("pub(super) fn undo_close(").unwrap()..];
        assert!(undo[..400].contains("undo_close_from_archives()"));
        assert!(ui.contains("self.restore_archive(Some(path))"), "each archive opens through Restore Archive's own gate");
        // And a close archives only when it waits for Undo, so the paths are not kept for nothing.
        assert!(include_str!("app/archive_ui.rs").contains("if self.undo_capture.is_some() {"));
    }

    #[test]
    fn entries_expire() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push("a", t0 + Duration::from_secs(5));
        s.push("b", t0 + Duration::from_secs(1));
        assert_eq!(s.expire(t0 + Duration::from_secs(2)), vec!["b"]);
        assert_eq!(s.pop(t0 + Duration::from_secs(6)), None, "after its deadline nothing comes back");
        assert_eq!(s.expire(t0 + Duration::from_secs(6)), vec!["a"], "and it ends");
        assert!(s.is_empty());
    }

    #[test]
    fn undo_pops_the_newest() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push(1, t0 + Duration::from_secs(5));
        s.push(2, t0 + Duration::from_secs(5));
        assert_eq!(s.pop(t0), Some(2));
        assert_eq!(s.pop(t0), Some(1));
        assert_eq!(s.pop(t0), None);
        assert_eq!(s.next_deadline(), None);
    }

    #[test]
    fn undo_targets() {
        assert_eq!(target(Kind::Session, true, true), Where::SameTab);
        assert_eq!(target(Kind::Session, true, false), Where::NewTab, "its tab is gone: a new tab");
        assert_eq!(target(Kind::Session, false, false), Where::NewTab, "in the window used now");
        assert_eq!(target(Kind::Tab, true, false), Where::SameWindow);
        assert_eq!(target(Kind::Tab, false, false), Where::NewWindow, "its window is gone");
        assert_eq!(target(Kind::Window, true, true), Where::NewWindow);
        assert_eq!(timeout(5.0), Some(Duration::from_secs(5)));
        assert_eq!(timeout(0.0), None, "0 turns Undo Close off");
        assert_eq!(timeout(f64::NAN), None);
    }

    #[test]
    fn waiting_entries_can_be_looked_at() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push("a", t0 + Duration::from_secs(5));
        s.push("b", t0 + Duration::from_secs(1));
        assert_eq!(s.iter().copied().collect::<Vec<_>>(), vec!["a", "b"], "every waiting entry, oldest first");
        s.expire(t0 + Duration::from_secs(2));
        assert_eq!(s.iter().copied().collect::<Vec<_>>(), vec!["a"]);
    }

    #[test]
    fn quit_drops_the_stack() {
        let t0 = Instant::now();
        let mut s = Stack::default();
        s.push("x", t0 + Duration::from_secs(60));
        assert_eq!(s.clear(), vec!["x"], "quitting ends every waiting shell");
        assert!(s.is_empty());
    }
}
