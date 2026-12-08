//! A pane's parse state behind one lock: the screen, its views and everything that reads the
//! output on its way there. The main thread takes the lock today; a parse thread can share it.
//!
//! Lock order: a thread holds one cell at a time. The one place that holds two, `Pane::relaunch`,
//! takes the fresh pane's cell, then the old one's; nothing else can reach either cell then (both
//! panes are owned by the call). Code that ever holds two shared cells takes them in that order:
//! the cell being filled first, then the cell it takes from.
//!
//! The parse thread (`app::parse_thread`) holds at most one cell at a time and never waits on
//! anything while it holds one: it reads atomics between chunks and takes its own queue lock
//! only after the cell is released. So the main thread must not call a `ParseThread` method that
//! waits (`give_back`, `hold_off`, `drain_for_test`) while it holds a cell's guard.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::platform::pty::Read;
use crate::screen::Screen;

/// The read half of a pane's pty: what a parse thread reads the output from.
pub trait OutputSource: Send + std::any::Any {
    fn try_read(&self) -> Read;
    /// Nothing waits unread in the pty or its reader (an empty queue then holds all there is).
    fn output_settled(&self) -> bool;
    /// The consumer found the queue empty: the next chunk notifies.
    fn rearm_notify(&self);
    /// What the main thread must act on with no output to show it (the program's exit, a host
    /// gone, a password prompt), as a value that changes with it. The parse thread posts at once
    /// when it differs from the last it saw, so no such change waits for an unrelated event.
    fn signal(&self) -> u64;
}

/// What `Pane::pump_until` and the output hooks need, for one pane.
pub struct ParseState {
    /// What the pane shows: its own screen, or a Filter or Zoom view while `live` is set.
    pub screen: Screen,
    /// The pane's own screen while `screen` shows a Filter or Zoom view. Output keeps
    /// going here.
    pub live: Option<Screen>,
    /// The session's Windows code page (0 for UTF-8, which needs no conversion).
    pub encoding: u32,
    /// Decodes the session's output to UTF-8 while `encoding` is set.
    pub decoder: Option<crate::encoding::Decoder>,
    /// The session's log (13q Task 7): written from `pump` (raw reads and cooked screen text),
    /// stopped when the session ends or the pane closes. A restart starts its own.
    pub log: Option<crate::session_log::Logger>,
    /// When logging started: asciicast's clock.
    pub log_started: Option<Instant>,
    /// `smartLoggingWithAutoComposer` and View > Auto Composer, set by the app before each pump
    /// (`PS:15607-15616`).
    pub log_compact: (bool, bool),
    /// Output bytes a second, for the recording cadence (iTerm2's token executor estimate).
    pub throughput: crate::cadence::Throughput,
    /// tmux control mode's entry and line reader.
    pub tmux_hook: crate::tmux_hook::Hook,
    /// SSH integration's entry (the DCS 2000p hook), ahead of the tmux hook.
    pub ssh_hook: crate::ssh_hook::Hook,
    /// The password manager's echo probe (`iTermEchoProbe`): fed the raw output before the
    /// screen sees it, once tmux control mode is found (a gateway never probes).
    pub echo_probe: Option<crate::echo_probe::Probe>,
    /// The bell offer's Suppress All Output: output is dropped until a key is typed.
    pub suppress_output: bool,
    /// Output arrived since the window last looked (idle and new-output tracking).
    pub got_output: bool,
    /// Output or a key since FX detection last ran.
    pub fx_dirty: bool,
    /// The pty's read half while it is split off the pane's `Io` (`Io::split_source`).
    pub source: Option<Box<dyn OutputSource>>,
    /// The rest of a read the parse thread stopped in (a tmux or SSH entry): the main thread
    /// parses it before it reads the pty again.
    pub carry: Vec<u8>,
    /// The parse thread stopped for the main thread: a cut read, or a request that must act
    /// before more output parses.
    pub handed_back: bool,
    /// Reports the parse thread made, for the main thread to write (it writes them before any
    /// other bytes it sends the pane, so the order holds).
    pub replies: Vec<u8>,
    /// The stuck mouse reporting detector, armed by each mouse report written to the program.
    pub stuck: Option<crate::stuck_mouse::Detector>,
    /// What the detector found, for the app to offer.
    pub stuck_seen: Option<crate::stuck_mouse::Turd>,
    /// Total bytes fed to the own screen (for `FlowControlMonitor`).
    pub bytes_received: u64,
    /// Test only: every byte the screen was fed, in order.
    #[cfg(test)]
    pub tap: Option<Vec<u8>>,
}

impl ParseState {
    pub fn new(screen: Screen) -> ParseState {
        ParseState { screen, live: None, encoding: 0, decoder: None, log: None, log_started: None, log_compact: (false, false), throughput: Default::default(), tmux_hook: Default::default(), ssh_hook: Default::default(), echo_probe: None, suppress_output: false, got_output: false, fx_dirty: false, source: None, carry: Vec::new(), handed_back: false, replies: Vec::new(), stuck: None, stuck_seen: None, bytes_received: 0, #[cfg(test)] tap: None }
    }

    /// The pane's own screen, never a view.
    pub fn own(&self) -> &Screen {
        self.live.as_ref().unwrap_or(&self.screen)
    }

    pub fn own_mut(&mut self) -> &mut Screen {
        self.live.as_mut().unwrap_or(&mut self.screen)
    }

    /// The own screen under a view, then what shows: every screen the pane has.
    pub fn screens_mut(&mut self) -> impl Iterator<Item = &mut Screen> {
        self.live.iter_mut().chain(std::iter::once(&mut self.screen))
    }
}

/// One pane's parse state, shared by whoever parses it and whoever draws it. A clone shares
/// the same state (the parse thread keeps one per pane it parses).
#[derive(Clone)]
pub struct ScreenCell(Arc<Shared>);

struct Shared {
    state: Mutex<ParseState>,
    /// Lockers waiting for the cell, the parse thread aside: it ends its slice after the chunk it
    /// is in and does not take the cell again while any wait, so a wait lasts one chunk at most
    /// (`std`'s mutex is not fair, so without this the thread could win every time).
    wanted: AtomicUsize,
}

impl ScreenCell {
    pub fn new(state: ParseState) -> ScreenCell {
        ScreenCell(Arc::new(Shared { state: Mutex::new(state), wanted: AtomicUsize::new(0) }))
    }

    /// Both share one state.
    pub fn same(&self, other: &ScreenCell) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Takes the lock. A second lock of the same cell on one thread would deadlock: debug and
    /// test builds panic instead. The parse thread is told someone waits (`wanted`).
    pub fn lock(&self) -> ParseGuard<'_> {
        #[cfg(any(debug_assertions, test))]
        held::take(self.key());
        self.0.wanted.fetch_add(1, Ordering::AcqRel);
        #[cfg(test)]
        let asked = std::time::Instant::now();
        let guard = self.raw();
        #[cfg(test)]
        waits::note(asked.elapsed());
        self.0.wanted.fetch_sub(1, Ordering::AcqRel);
        ParseGuard { guard, #[cfg(any(debug_assertions, test))] key: self.key() }
    }

    /// The parse thread's lock: it tells nobody, and gives way to `wanted`.
    pub fn lock_for_parse(&self) -> ParseGuard<'_> {
        #[cfg(any(debug_assertions, test))]
        held::take(self.key());
        let guard = self.raw();
        ParseGuard { guard, #[cfg(any(debug_assertions, test))] key: self.key() }
    }

    /// Someone other than the parse thread waits for the cell.
    pub fn wanted(&self) -> bool {
        self.0.wanted.load(Ordering::Acquire) > 0
    }

    fn raw(&self) -> MutexGuard<'_, ParseState> {
        // A panic under the lock (say, inside `feed`) can leave the screen partly updated. The lock
        // is taken anyway: the pane goes on from that state, as it would have without the lock.
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(any(debug_assertions, test))]
    fn key(&self) -> usize {
        Arc::as_ptr(&self.0) as usize
    }
}

/// This thread holds no cell's guard (debug and test builds; release builds say yes): a wait on
/// the parse thread is safe only then.
pub fn none_held() -> bool {
    #[cfg(any(debug_assertions, test))]
    return held::none();
    #[cfg(not(any(debug_assertions, test)))]
    true
}

/// Test only: how long each `lock` on this thread waited, kept while `record` is on.
#[cfg(test)]
pub mod waits {
    use std::cell::RefCell;
    use std::time::Duration;

    thread_local! {
        static WAITS: RefCell<Option<Vec<Duration>>> = const { RefCell::new(None) };
    }

    pub fn record() {
        WAITS.with(|w| *w.borrow_mut() = Some(Vec::new()));
    }

    pub fn take() -> Vec<Duration> {
        WAITS.with(|w| w.borrow_mut().take().unwrap_or_default())
    }

    pub(super) fn note(d: Duration) {
        WAITS.with(|w| {
            if let Some(v) = w.borrow_mut().as_mut() {
                v.push(d);
            }
        });
    }
}

#[cfg(any(debug_assertions, test))]
mod held {
    use std::cell::RefCell;

    thread_local! {
        static HELD: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    }

    pub fn take(key: usize) {
        HELD.with(|h| {
            let mut h = h.borrow_mut();
            assert!(!h.contains(&key), "the pane's screen is locked twice on one thread (pane cell {key:#x}): drop the first guard before taking the second");
            h.push(key);
        });
    }

    pub fn none() -> bool {
        HELD.try_with(|h| h.borrow().is_empty()).unwrap_or(true)
    }

    pub fn give(key: usize) {
        // The thread-local may be gone already when a guard drops at thread exit.
        let _ = HELD.try_with(|h| {
            let mut h = h.borrow_mut();
            if let Some(i) = h.iter().position(|k| *k == key) {
                h.swap_remove(i);
            }
        });
    }
}

/// The lock on one pane's parse state.
pub struct ParseGuard<'a> {
    guard: MutexGuard<'a, ParseState>,
    #[cfg(any(debug_assertions, test))]
    key: usize,
}

impl Drop for ParseGuard<'_> {
    fn drop(&mut self) {
        #[cfg(any(debug_assertions, test))]
        held::give(self.key);
    }
}

impl Deref for ParseGuard<'_> {
    type Target = ParseState;
    fn deref(&self) -> &ParseState {
        &self.guard
    }
}

impl DerefMut for ParseGuard<'_> {
    fn deref_mut(&mut self) -> &mut ParseState {
        &mut self.guard
    }
}

/// The lock held for one screen: what the pane shows, or its own screen (`own`).
pub struct ScreenRef<'a> {
    guard: ParseGuard<'a>,
    own: bool,
}

impl<'a> ScreenRef<'a> {
    /// What the pane shows.
    pub fn shown(guard: ParseGuard<'a>) -> ScreenRef<'a> {
        ScreenRef { guard, own: false }
    }

    /// The pane's own screen, never a view.
    pub fn own(guard: ParseGuard<'a>) -> ScreenRef<'a> {
        ScreenRef { guard, own: true }
    }
}

impl Deref for ScreenRef<'_> {
    type Target = Screen;
    fn deref(&self) -> &Screen {
        if self.own { self.guard.own() } else { &self.guard.screen }
    }
}

impl DerefMut for ScreenRef<'_> {
    fn deref_mut(&mut self) -> &mut Screen {
        if self.own { self.guard.own_mut() } else { &mut self.guard.screen }
    }
}

#[cfg(test)]
pub(crate) mod guard_scan;

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::grid::Dimensions;

    fn cell() -> ScreenCell {
        ScreenCell::new(ParseState::new(Screen::new(10, 3)))
    }

    #[test]
    #[should_panic(expected = "the pane's screen is locked twice on one thread")]
    fn a_second_lock_on_one_thread_panics() {
        let c = cell();
        let _a = c.lock();
        let _b = c.lock();
    }

    #[test]
    fn a_lock_after_the_guard_drops_is_fine() {
        let (a, b) = (cell(), cell());
        drop(a.lock());
        let _a = a.lock();
        // Two cells at once is no double lock.
        let _b = b.lock();
        // Another thread waits for the lock instead of panicking.
        let shared = ScreenCell(a.0.clone());
        drop(_a);
        std::thread::spawn(move || drop(shared.lock())).join().unwrap();
    }

    #[test]
    fn the_cell_is_send_and_the_pane_is_send() {
        fn send<T: Send>() {}
        fn sync<T: Sync>() {}
        send::<ScreenCell>();
        sync::<ScreenCell>();
        send::<crate::pane::Pane>();
    }

    #[test]
    fn own_reads_the_live_screen_under_a_view() {
        let c = cell();
        c.lock().live = Some(Screen::new(20, 4));
        assert_eq!(ScreenRef::own(c.lock()).term().columns(), 20);
        assert_eq!(ScreenRef::shown(c.lock()).term().columns(), 10);
    }

    #[test]
    fn no_statement_locks_the_screen_twice() {
        let mut bad = Vec::new();
        for f in guard_scan::files() {
            let mut at = 0;
            for (n, line) in f.code.split('\n').enumerate() {
                if guard_scan::line_locks(&f, at, at + line.len()) > 1 {
                    bad.push(format!("{}:{}: {}", f.path.display(), n + 1, line.trim()));
                }
                at += line.len() + 1;
            }
        }
        assert!(bad.is_empty(), "these lines lock a pane's screen twice:\n{}", bad.join("\n"));
    }

    /// Every lock call is placed: it has a receiver the scan can name, and every known other
    /// type in the scan's list still has a call (a stale entry could hide a pane).
    #[test]
    fn every_lock_call_is_classified() {
        let bad = guard_scan::unclassified(&guard_scan::files());
        assert!(bad.is_empty(), "the guard scan cannot place these:\n{}", bad.join("\n"));
    }

    /// A guard held over a second lock of its pane: through a lock call, a Pane method that
    /// locks, or an App method or free function that locks, followed transitively.
    #[test]
    fn no_guard_is_held_over_a_second_lock() {
        let bad = guard_scan::relocks();
        assert!(bad.is_empty(), "a pane's screen is locked again while its guard lives:\n{}", bad.join("\n"));
    }

    /// Every free function in `src` that returns a pane's guard is a scan producer, so a wrapper
    /// (`access_screen`) cannot hide a lock from the scans above. The whole signature is read, so a
    /// rustfmt-wrapped one is seen too.
    #[test]
    fn every_guard_returning_function_is_a_producer() {
        let mut bad = Vec::new();
        for f in guard_scan::files() {
            for sig in guard_scan::signatures(&f) {
                if !(sig.ret.contains("ScreenRef") || sig.ret.contains("ParseGuard")) {
                    continue;
                }
                // Methods of `Pane` (`own`, `screen`, ...) are the scan's own lock calls.
                let method = sig.indented && f.name == "src/pane.rs";
                if !method && !guard_scan::PRODUCERS.contains(&sig.name.as_str()) {
                    bad.push(format!("{}:{}: {} returns a guard but is not in guard_scan::PRODUCERS", f.name, sig.line, sig.name));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// The signature read spans lines: a wrapped producer is still found.
    #[test]
    fn a_wrapped_signature_is_read_whole() {
        let f = guard_scan::make("src/app/w.rs".into(), "src/app/w.rs".into(), "pub(super) fn wrapped(\n    p: &Pane,\n) -> crate::screen_cell::ScreenRef<'_> {\n    p.own()\n}\n");
        let sigs = guard_scan::signatures(&f);
        assert_eq!(sigs.len(), 1);
        assert_eq!((sigs[0].line, sigs[0].name.as_str()), (1, "wrapped"));
        assert_eq!(sigs[0].ret.trim(), "-> crate::screen_cell::ScreenRef<'_>");
    }

    /// The lock calls in a piece of source (the frame build's own pieces: every one is a pane).
    fn locks(code: &str) -> usize {
        [".screen()", ".state()", ".own()", ".own_mut()"].iter().map(|m| code.matches(m).count()).sum()
    }

    /// The text of `fn name` in `src`: from its signature to the closing brace at `indent`.
    fn body<'a>(src: &'a str, sig: &str, indent: &str) -> &'a str {
        let from = src.find(sig).unwrap_or_else(|| panic!("{sig}"));
        let end = src[from..].find(&format!("\n{indent}}}\n")).unwrap();
        &src[from..from + end]
    }

    #[test]
    fn the_frame_build_locks_each_pane_once() {
        // The rows are drawn from a `&Screen`: pane_with never takes a lock itself.
        let scene = include_str!("scene.rs");
        let pane_with = body(scene, "pub fn pane_with(", "");
        assert_eq!(locks(pane_with), 0, "pane_with takes a lock");
        assert!(!pane_with.contains(".lock()"), "pane_with takes a lock");
        // The pane's row read, from the row cache to the rows, holds one guard.
        let app = include_str!("app/mod.rs");
        let build = body(app, "fn build_frame(&mut self) -> Frame {", "    ");
        let from = build.find("let mut row_cache = ").expect("the row cache");
        let to = from + build[from..].find("scene::pane_with(").expect("the rows");
        let end = to + build[to..].find(";\n").unwrap();
        let read = &build[from..end];
        let n: usize = read.lines().map(locks).sum();
        assert_eq!(n, 1, "the row read takes one lock per pane:\n{read}");
        assert!(build[to..end].contains("scene::pane_with(&mut frame, &s,"), "the rows read the held screen");
    }
}
