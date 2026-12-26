//! Screen reader support. Windows answers UI Automation (`uia_win`, a Windows-only module); macOS
//! (VoiceOver) and Linux (Orca, through AT-SPI) are handed an AccessKit tree built by `a11y_text`.
//! The plain data a host is fed is here, so the app builds it on every OS.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use super::Unsupported;
use crate::access;

#[cfg(target_os = "linux")]
use super::linux::a11y as imp;
#[cfg(target_os = "macos")]
use super::macos::a11y as imp;
#[cfg(windows)]
use super::windows::a11y as imp;

pub use imp::{Host, disconnect_all};

/// The least time between two publishes on top of the app's one-a-frame build gap: UI Automation
/// takes one a frame; the AccessKit adapters rebuild their tree on each, so output is folded into
/// one every 100 ms.
#[cfg(windows)]
pub const PUBLISH_GAP: Duration = Duration::ZERO;
#[cfg(not(windows))]
pub const PUBLISH_GAP: Duration = Duration::from_millis(100);

/// One pane as the provider sees it (screen coordinates).
#[derive(Clone, Debug, Default)]
pub struct PaneSnapshot {
    pub id: u64,
    pub text: access::Text,
    /// The selection as text offsets (empty when `.0 == .1`).
    pub selection: (usize, usize),
    /// The selection was dragged from its end toward its start: the anchor is `selection.1`.
    pub selection_backward: bool,
    pub cursor: usize,
    /// (left, top, right, bottom).
    pub rect: (i32, i32, i32, i32),
    /// One cell's width and height in pixels.
    pub cell: (f32, f32),
    /// Where text row `first_visible_row`, column 0 sits on screen.
    pub origin: (i32, i32),
    pub first_visible_row: usize,
    pub visible_rows: usize,
    pub focused: bool,
    /// The pane is at a password prompt (13v2 B5/P12): the text is only the prompt, nothing is
    /// announced, and `Select` and `ScrollIntoView` are refused.
    pub secure: bool,
    /// A browser pane (13x B7): its name ("Browser: <title>"), a Group with no text range and no
    /// caret; WebView2 raises its own UI Automation tree from its child window.
    pub label: Option<String>,
    /// The absolute line of the text's row 0 (history first, from 0).
    pub first_line: i64,
    /// The title the pane's title bar shows, and whether the pane is locked (read on macOS and
    /// Linux; UI Automation names a pane "shell" as iTerm2 does).
    pub title: String,
    pub locked: bool,
}

#[derive(Clone, Debug, Default)]
pub struct WindowSnapshot {
    pub title: String,
    /// (left, top, right, bottom).
    pub rect: (i32, i32, i32, i32),
    pub panes: Vec<PaneSnapshot>,
    /// Every tab's title, and which one is shown (read on macOS and Linux).
    pub tabs: Vec<String>,
    pub active_tab: usize,
}

/// What a client asks of Termurion; posted to the window thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Select { pane: u64, start: usize, end: usize },
    ScrollIntoView { pane: u64, offset: usize },
    /// A client asked the window for its root provider: the window thread publishes a snapshot
    /// now (nothing else would wake it, and nothing is built until a client is there).
    Attach,
    /// Scroll the pane by lines (positive: back into history), as VoiceOver's and Orca's scroll
    /// actions ask (AccessKit's adapters; UI Automation scrolls through ScrollIntoView only).
    ScrollBy { pane: u64, lines: i32 },
    /// A screen reader asked for something a pane cannot do on this OS (the feature's name, as
    /// `Unsupported` takes it); posted once per feature.
    Unsupported(&'static str),
}

/// Features reported through `Request::Unsupported` so far.
static REPORTED: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

/// Hands a routed screen reader action to the window thread; an Unsupported feature only the first
/// time, so a reader that repeats the action does not raise a banner on every key.
pub fn deliver(send: &dyn Fn(Request), r: Option<Request>) {
    let Some(r) = r else { return };
    if let Request::Unsupported(f) = r {
        let mut seen = REPORTED.lock().unwrap_or_else(|e| e.into_inner());
        if seen.contains(&f) {
            return;
        }
        seen.push(f);
    }
    send(r);
}

/// Windows a screen reader reads now (AccessKit adapters, macOS and Linux).
static READERS: AtomicUsize = AtomicUsize::new(0);

/// One window's adapter started (`on`) or stopped being read; counted once each way.
pub fn mark_reading(flag: &AtomicBool, on: bool) {
    if flag.swap(on, Ordering::SeqCst) != on {
        if on {
            READERS.fetch_add(1, Ordering::SeqCst);
        } else {
            // Only after this flag's own increment, so it never goes below zero.
            READERS.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// How many windows a screen reader reads now.
pub fn readers() -> usize {
    READERS.load(Ordering::SeqCst)
}

/// Ok when a screen reader can attach to a window here.
pub fn available() -> Result<(), Unsupported> {
    imp::available()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unsupported_action_is_reported_once() {
        let got = Mutex::new(Vec::new());
        let send = |r: Request| got.lock().unwrap().push(r);
        deliver(&send, None);
        deliver(&send, Some(Request::Unsupported("A test feature")));
        deliver(&send, Some(Request::Unsupported("A test feature")));
        deliver(&send, Some(Request::ScrollBy { pane: 1, lines: 2 }));
        deliver(&send, Some(Request::ScrollBy { pane: 1, lines: 2 }));
        assert_eq!(*got.lock().unwrap(), vec![Request::Unsupported("A test feature"), Request::ScrollBy { pane: 1, lines: 2 }, Request::ScrollBy { pane: 1, lines: 2 }]);
    }

    #[test]
    fn readers_are_counted_once_each_way() {
        let before = readers();
        let a = AtomicBool::new(false);
        mark_reading(&a, true);
        mark_reading(&a, true);
        assert_eq!(readers(), before + 1);
        mark_reading(&a, false);
        mark_reading(&a, false);
        assert_eq!(readers(), before);
        #[cfg(not(windows))]
        assert_eq!(PUBLISH_GAP, Duration::from_millis(100), "output is folded into one publish every 100 ms");
    }
}
