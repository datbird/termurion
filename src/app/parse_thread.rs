//! One persistent parse thread (Parse While Drawing): it parses the panes that parse alone
//! (`Pane::thread_may_parse`) while the main thread draws. Each adopted pane's parse state sits
//! in its `ScreenCell`; the thread takes that lock for one `PARSE_SLICE` at a time and releases
//! it between slices. It never runs what output asks for: the requests, API output, replay frames,
//! titles and bells wait in the cell, and `App::pump_tail` takes them in parse order.
//!
//! A read that starts tmux or SSH integration is cut where the hooks would act: the rest waits
//! in `ParseState::carry`, and the pane goes back to the main thread. A read that only ends in
//! what may begin one keeps that end in `carry` for its next read, as the hooks would. A request that must
//! act before more output parses (`must_act`) stops the pane until the tail has acted.
//!
//! Locks: the thread holds at most one cell, and never takes its queue lock while it holds one.
//! See `screen_cell` for the rule this sets for the main thread.

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use winit::event_loop::EventLoopProxy;

use super::UserEvent;
use crate::exec_permits::{FairnessConfig, StrideState};
use crate::layout::PaneId;
use crate::pane::{PARSE_SLICE, Pane, Pump};
use crate::platform::pty::Read;
use crate::screen::Request;
use crate::screen_cell::{ParseState, ScreenCell};
use crate::trigger_eval::TriggerRequest;

/// The settings each pane takes before its output is read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct PumpPrep {
    pub auto_composer: bool,
    pub smart_logging: bool,
    pub always_line_marks: bool,
}

/// The prompt state machine follows View > Auto Composer before it reads output (the Task 3
/// contract: every pane, new ones included).
pub(super) fn prep_for_pump(p: &mut Pane, prep: &PumpPrep) {
    prep_state(&mut p.state(), prep);
}

fn prep_state(st: &mut ParseState, prep: &PumpPrep) {
    st.own_mut().prompt_state.enabled = prep.auto_composer;
    st.log_compact = (prep.smart_logging, prep.auto_composer);
    // New prompt marks are line-style with Auto Composer or AlwaysUseLineStyleMarks
    // (`S:18934`); marks already made keep their style.
    st.screen.line_style_marks = prep.auto_composer || prep.always_line_marks;
}

/// What one turn of parsing did, for `App::pump_tail`.
#[derive(Debug)]
pub(super) struct Parsed {
    /// Each pane parsed, once, in the order it was parsed.
    pub results: Vec<(PaneId, Pump)>,
    /// Output is still unread.
    pub owed: bool,
    /// The first pane in the rotation that ran out of time (counted from `start`).
    pub first_more: Option<usize>,
    /// Where the rotation started (`App::pump_from`).
    pub start: usize,
    /// The time the tail counts the output at: when the turn started.
    pub at: Instant,
}

impl Parsed {
    pub fn new(start: usize, at: Instant) -> Parsed {
        Parsed { results: Vec::new(), owed: false, first_more: None, start, at }
    }

    /// Records pane number `k` of the rotation.
    pub fn note(&mut self, k: usize, id: PaneId, r: Pump) {
        self.owed |= r.more;
        if r.more && self.first_more.is_none() {
            self.first_more = Some(k);
        }
        self.results.push((id, r));
    }
}

/// Whether a request must act before more of the pane's output parses (in 1.1.12 it acted after
/// the slice that read it). Typing into the session, a coprocess that takes the output from here
/// on, Buffer Input, a profile change (the encoding, the triggers) and a script call that may
/// type: the thread stops the pane until the tail has acted.
pub(super) fn must_act(r: &Request) -> bool {
    match r {
        Request::Trigger(t) => matches!(t, TriggerRequest::SendText(_) | TriggerRequest::Coprocess { .. } | TriggerRequest::BufferInput(_) | TriggerRequest::ProfileSetting { .. } | TriggerRequest::Invoke { .. }),
        Request::SetProfile(_) | Request::SetProfileProperty(_) => true,
        _ => false,
    }
}

/// The shortest time between two posts (a 120 Hz frame). The first batch after a quiet spell
/// posts at once; a batch inside the gap waits for its end, caught up or not. A flood read in
/// small pieces catches up after nearly every one, and a post for each woke the main thread
/// thousands of times a second (Task 14b).
pub(super) const POST_GAP: Duration = Duration::from_micros(8_333);

/// How long a key keeps posts immediate: its echo, and the frame after it, never wait for the gap
/// (a flood's own post may land before the echo, so a one-shot flag was not enough).
pub(super) const TYPED_WINDOW: Duration = Duration::from_millis(50);

/// Inside the typed window, the shortest time between two posts: a held key refreshes the window
/// for as long as it is down, and a post per wake would come back. At most 250 a second, and an
/// echo waits less than a frame.
pub(super) const TYPED_SPACING: Duration = Duration::from_millis(4);

struct Adopted {
    id: PaneId,
    cell: ScreenCell,
    prep: PumpPrep,
    /// Output may be waiting: a notify came, or the last slice ran out of time.
    owed: bool,
    /// Stopped for the main thread (`ParseState::handed_back`) until `resume` or `give_back`.
    stopped: bool,
    /// The source's `signal` (and its end) when a slice last caught up.
    signal: u64,
    /// Whether the pane is currently in a visible tab of a non-minimized, visible window.
    visible: bool,
    /// Virtual run time for weighted stride scheduling when contended.
    vtime: f64,
}

#[derive(Default)]
struct Queue {
    panes: VecDeque<Adopted>,
    /// The pane whose cell the thread holds now.
    busy: Option<PaneId>,
    results: Vec<(PaneId, Pump)>,
    /// A `Parsed` event is on its way and `take_parsed` has not run since.
    posted: bool,
    last_post: Option<Instant>,
    /// When a key last went to a session: posts are immediate for `TYPED_WINDOW` after it.
    typed_at: Option<Instant>,
    /// A pane's signal changed (an exit, a host gone, the end of its output): post at once.
    urgent: bool,
    /// The shortest time between two posts (`POST_GAP`; a test sets a long one).
    gap: Duration,
    fairness: FairnessConfig,
    stride: StrideState,
    visible_panes: Vec<PaneId>,
    stop: bool,
    panic: Option<Box<dyn Any + Send>>,
    dead: bool,
}

impl Queue {
    /// The next pane with output to parse, in turn or by virtual time when contended: never
    /// the one being given back (`leave`) nor one another thread waits for. Returns `(index, contended)`.
    fn pick(&mut self, leave: u64) -> Option<(usize, bool)> {
        self.stride.pick(
            self.fairness.limit_enabled,
            self.panes.iter().enumerate().map(|(i, a)| {
                let active = a.owed && !a.stopped && a.id + 1 != leave;
                let eligible = active && !a.cell.wanted();
                (i, a.vtime, active, eligible)
            }),
        )
    }

    fn wake_pane(&mut self, id: PaneId) -> bool {
        let Some(idx) = self.panes.iter().position(|a| a.id == id) else { return false };
        let a = &mut self.panes[idx];
        if !a.owed {
            a.owed = true;
            if !a.stopped {
                self.stride.wake(&mut a.vtime);
            }
        }
        true
    }

    fn charge_slice(&mut self, id: PaneId, elapsed_ns: u64, fairness: &FairnessConfig) {
        let Some(idx) = self.panes.iter().position(|a| a.id == id) else { return };
        let visible = self.panes[idx].visible;
        let mut vtime = self.panes[idx].vtime;
        let still_active = self.panes[idx].owed && !self.panes[idx].stopped;
        self.stride.charge(
            &mut vtime,
            visible,
            elapsed_ns,
            fairness,
            still_active,
            self.panes.iter().enumerate().filter(|(i, a)| *i != idx && a.owed && !a.stopped).map(|(_, a)| a.vtime),
        );
        self.panes[idx].vtime = vtime;
    }

    fn find(&mut self, id: PaneId) -> Option<&mut Adopted> {
        self.panes.iter_mut().find(|a| a.id == id)
    }

    /// When the results waiting go to the main thread: one `POST_GAP` after the last post, but
    /// at once for a typed echo, a pane stopped for the main thread (the thread has no work
    /// on it, and a trigger on every line would be capped at the gap) or a changed signal (it
    /// changes once per exit or host loss, so it cannot lift the cap). None while there are
    /// none, or a post is on its way.
    fn post_at(&self) -> Option<Instant> {
        if self.results.is_empty() || self.posted || self.dead {
            return None;
        }
        let now = Instant::now();
        let stopped = self.results.iter().any(|(id, _)| self.panes.iter().any(|a| a.id == *id && a.stopped));
        if stopped || self.urgent {
            return Some(now);
        }
        if self.typed_at.is_some_and(|t| now < t + TYPED_WINDOW) {
            return Some(self.last_post.map_or(now, |t| (t + TYPED_SPACING).max(now)));
        }
        Some(self.last_post.map_or(now, |t| t + self.gap))
    }
}

/// Posts the waiting results once their time has come. The queue is unlocked for the post.
fn post_if_due<'a>(s: &'a Shared, mut q: MutexGuard<'a, Queue>) -> MutexGuard<'a, Queue> {
    // `now` after `at`: with no post yet, `at` is the time it was asked.
    let at = q.post_at();
    let now = Instant::now();
    if at.is_some_and(|at| at <= now) {
        q.posted = true;
        q.urgent = false;
        q.last_post = Some(now);
        drop(q);
        (s.post)();
        q = s.lock();
    }
    q
}

struct Shared {
    q: Mutex<Queue>,
    /// The thread waits here for work.
    work: Condvar,
    /// The main thread waits here for a slice to end.
    done: Condvar,
    /// How many `hold_off` guards are out (they nest). Changed under the queue lock, so a release
    /// can never fall between the thread's look at it and its wait.
    pause: AtomicUsize,
    /// The pane being given back, plus one (0: none): its slice ends after the chunk it is in.
    leave: AtomicU64,
    post: Box<dyn Fn() + Send + Sync>,
    /// Test only: the longest one read of this thread took to parse, in nanoseconds.
    #[cfg(test)]
    longest: AtomicU64,
    /// Test only: holds the thread at its wait, after it looked and before it waits.
    #[cfg(test)]
    gate: (Mutex<Gate>, Condvar),
}

#[cfg(test)]
#[derive(Default)]
struct Gate {
    armed: bool,
    arrived: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.q.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Test only: with the gate armed, a hold out and an owed pane, waits there (the queue still
    /// locked) until it opens. Any other pass goes through, so an early arrival parks nothing.
    #[cfg(test)]
    fn at_gate<'a>(&self, q: MutexGuard<'a, Queue>) -> MutexGuard<'a, Queue> {
        let racing = self.pause.load(Ordering::Acquire) > 0 && q.panes.iter().any(|a| a.owed && !a.stopped);
        let (m, cv) = &self.gate;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        if g.armed && racing {
            g.arrived = true;
            cv.notify_all();
            while g.armed {
                g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
        }
        q
    }

    fn wake(&self, id: PaneId) -> bool {
        let mut q = self.lock();
        if !q.wake_pane(id) {
            return false;
        }
        drop(q);
        self.work.notify_one();
        true
    }
}

/// The parse thread. Dropping it stops and joins the thread (at most one chunk).
pub(super) struct ParseThread {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// A pane's notify while the thread may adopt it: `wake` it there, else the main loop's.
#[derive(Clone, Default)]
pub(super) struct Waker(Arc<Mutex<Option<Arc<Shared>>>>);

impl Waker {
    /// True when the thread has the pane (and was woken for it).
    pub fn wake(&self, id: PaneId) -> bool {
        let shared = self.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        shared.is_some_and(|s| s.wake(id))
    }

    pub fn set(&self, t: Option<&ParseThread>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = t.map(|t| t.shared.clone());
    }
}

/// A pane's pty notify (`App::pane_notify`): the parse thread's while it has the pane, else
/// `main`, the main loop's.
pub(super) fn pane_notify(waker: &Waker, main: &crate::platform::pty::Notify, id: PaneId) -> crate::platform::pty::Notify {
    let (waker, main) = (waker.clone(), main.clone());
    Arc::new(move || {
        if !waker.wake(id) {
            main();
        }
    })
}

/// Holds the thread off the cells while the main thread builds a frame (`ParseThread::hold_off`).
pub(super) struct HoldOff(Arc<Shared>);

impl Drop for HoldOff {
    fn drop(&mut self) {
        // Under the queue lock: the thread either has not looked yet or already waits.
        let q = self.0.lock();
        self.0.pause.fetch_sub(1, Ordering::AcqRel);
        drop(q);
        self.0.work.notify_one();
    }
}

impl ParseThread {
    pub fn start(wake: EventLoopProxy<UserEvent>) -> ParseThread {
        let wake = Mutex::new(wake);
        ParseThread::start_with(move || {
            let _ = wake.lock().map(|w| w.send_event(UserEvent::Parsed));
        })
    }

    /// `start` with any post: the tests count them.
    pub fn start_with(post: impl Fn() + Send + Sync + 'static) -> ParseThread {
        ParseThread::start_gap(post, POST_GAP)
    }

    /// `start_with` and the shortest time between two posts: a test makes it long, so a post at
    /// once and a post at the gap's end differ by far more than a scheduling stall.
    pub fn start_gap(post: impl Fn() + Send + Sync + 'static, gap: Duration) -> ParseThread {
        let shared = Arc::new(Shared { q: Mutex::new(Queue { gap, ..Queue::default() }), work: Condvar::new(), done: Condvar::new(), pause: AtomicUsize::new(0), leave: AtomicU64::new(0), post: Box::new(post), #[cfg(test)] longest: AtomicU64::new(0), #[cfg(test)] gate: Default::default() });
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("parse".into())
            .spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&s)));
                if let Err(e) = r {
                    // The main thread re-raises it (`take_parsed`), after the teardown.
                    let mut q = s.lock();
                    q.panic = Some(e);
                    q.dead = true;
                    q.busy = None;
                    drop(q);
                    s.done.notify_all();
                    (s.post)();
                }
            })
            .ok();
        if thread.is_none() {
            crate::rlog!("parse thread: could not start; the main thread parses");
            shared.lock().dead = true;
        }
        ParseThread { shared, thread }
    }

    /// The thread could not start or has panicked: it adopts nothing.
    pub fn is_dead(&self) -> bool {
        self.shared.lock().dead
    }

    /// The thread parses this pane from now on (its read half is already in the cell). A pane
    /// adopted again under the same id replaces the old one.
    pub fn adopt(&self, id: PaneId, cell: ScreenCell, prep: PumpPrep) -> bool {
        if self.has(id) {
            self.give_back(id);
        }
        let mut q = self.shared.lock();
        if q.dead {
            return false;
        }
        let visible = q.visible_panes.contains(&id);
        let vtime = q.stride.new_vtime();
        q.panes.push_back(Adopted { id, cell, prep, owed: true, stopped: false, signal: 0, visible, vtime });
        drop(q);
        self.shared.work.notify_one();
        true
    }

    /// The thread lets go of this pane. Returns once it is not inside the pane's slice: at most
    /// the one chunk it was parsing. Never call it while holding a cell's guard.
    pub fn give_back(&self, id: PaneId) -> bool {
        debug_assert!(crate::screen_cell::none_held(), "a pane is given back under a cell's guard");
        self.shared.leave.store(id + 1, Ordering::Release);
        let mut q = self.shared.lock();
        while q.busy == Some(id) && !q.dead {
            q = self.shared.done.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        let had = q.panes.iter().any(|a| a.id == id);
        q.panes.retain(|a| a.id != id);
        q.results.retain(|(r, _)| *r != id);
        if q.fairness.limit_enabled {
            let busy = q.busy;
            let floor_min = q.panes.iter().filter(|a| (a.owed || busy == Some(a.id)) && !a.stopped).map(|a| a.vtime).reduce(f64::min);
            q.stride.raise_floor(floor_min);
        }
        self.shared.leave.store(0, Ordering::Release);
        // Other panes' results may wait for a post the gap held back: they go now.
        let post = !q.results.is_empty() && !q.posted && !q.dead;
        if post {
            q.posted = true;
            q.urgent = false;
            q.last_post = Some(Instant::now());
        }
        drop(q);
        self.shared.work.notify_one();
        if post {
            (self.shared.post)();
        }
        had
    }

    /// A key went to a session: for `TYPED_WINDOW` every post is immediate, not at the gap's end.
    pub fn note_typed(&self) {
        self.shared.lock().typed_at = Some(Instant::now());
        self.shared.work.notify_one();
    }

    /// The panes the thread has now, with their cells.
    pub fn adopted(&self) -> Vec<(PaneId, ScreenCell)> {
        self.shared.lock().panes.iter().map(|a| (a.id, a.cell.clone())).collect()
    }

    pub fn has(&self, id: PaneId) -> bool {
        self.shared.lock().panes.iter().any(|a| a.id == id)
    }

    /// Nothing of this pane is owed or being parsed: the thread found its source empty last.
    pub fn caught_up(&self, id: PaneId) -> bool {
        let mut q = self.shared.lock();
        let busy = q.busy == Some(id);
        q.find(id).is_some_and(|a| !a.owed && !a.stopped && !busy)
    }

    /// Appends `(index, id)` for every pane in `order` not currently adopted by this thread,
    /// taking the queue lock once.
    pub fn filter_unadopted(&self, order: &[PaneId], out: &mut Vec<(usize, PaneId)>) {
        out.clear();
        let q = self.shared.lock();
        for (k, &id) in order.iter().enumerate() {
            if !q.panes.iter().any(|a| a.id == id) {
                out.push((k, id));
            }
        }
    }

    /// A stopped pane goes on (its requests have acted).
    pub fn resume(&self, id: PaneId) {
        let mut q = self.shared.lock();
        if let Some(idx) = q.panes.iter().position(|a| a.id == id) {
            let q = &mut *q;
            let a = &mut q.panes[idx];
            let was_active = a.owed && !a.stopped;
            a.stopped = false;
            a.owed = true;
            if !was_active {
                q.stride.wake(&mut a.vtime);
            }
        }
        drop(q);
        self.shared.work.notify_one();
    }

    /// Updates which panes are currently visible (called only when the visible set changes).
    pub fn set_visible_panes(&self, visible: &[PaneId]) {
        let mut q = self.shared.lock();
        q.visible_panes.clear();
        q.visible_panes.extend_from_slice(visible);
        for a in q.panes.iter_mut() {
            a.visible = visible.contains(&a.id);
        }
    }

    /// Updates the output-fairness settings (called only when settings change).
    pub fn set_fairness(&self, fairness: FairnessConfig) {
        self.shared.lock().fairness = fairness;
    }

    /// New settings for every pane, from its next slice.
    pub fn set_prep(&self, prep: PumpPrep) {
        for a in self.shared.lock().panes.iter_mut() {
            a.prep = prep;
        }
    }

    /// The pane's notify while it is adopted (the panes' own notifies reach it through `Waker`).
    #[cfg(test)]
    pub fn wake(&self, id: PaneId) {
        self.shared.wake(id);
    }

    /// What the thread parsed since the last call, in parse order (`owed` is the main thread's
    /// own business: the thread drives itself). A panic on the thread is raised here, on the
    /// main thread, after the teardown (`rejoin`).
    pub fn take_parsed(&self) -> Parsed {
        let mut q = self.shared.lock();
        q.posted = false;
        q.urgent = false;
        if let Some(e) = q.panic.take() {
            drop(q);
            super::rejoin::<()>(Err(e));
            unreachable!("rejoin re-raises");
        }
        let mut parsed = Parsed::new(0, Instant::now());
        parsed.results = std::mem::take(&mut q.results);
        parsed
    }

    /// Holds the thread off every cell until the guard drops: it ends its slice after the chunk
    /// it is in. The frame build reads one consistent state of every pane meanwhile. Never call
    /// it while holding a cell's guard.
    pub fn hold_off(&self) -> HoldOff {
        debug_assert!(crate::screen_cell::none_held(), "the parse thread is held off under a cell's guard");
        let mut q = self.shared.lock();
        self.shared.pause.fetch_add(1, Ordering::AcqRel);
        while q.busy.is_some() && !q.dead {
            q = self.shared.done.wait(q).unwrap_or_else(|e| e.into_inner());
        }
        drop(q);
        HoldOff(self.shared.clone())
    }

    /// Test only: returns once every adopted pane's source is empty (or the pane is stopped) and
    /// its results are posted.
    #[cfg(test)]
    pub fn drain_for_test(&self) {
        let end = Instant::now() + Duration::from_secs(120);
        loop {
            {
                let q = self.shared.lock();
                if q.dead || (q.busy.is_none() && q.panes.iter().all(|a| !a.owed || a.stopped) && (q.results.is_empty() || q.posted)) {
                    return;
                }
            }
            assert!(Instant::now() < end, "the parse thread never caught up");
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// Test only: the longest one read of this thread took to parse.
    #[cfg(test)]
    pub fn longest_read_for_test(&self) -> Duration {
        Duration::from_nanos(self.shared.longest.load(Ordering::Relaxed))
    }

    /// Test only: arms the gate before the thread's wait, or opens it.
    #[cfg(test)]
    pub fn gate_for_test(&self, armed: bool) {
        let (m, cv) = &self.shared.gate;
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        g.armed = armed;
        if armed {
            g.arrived = false;
        }
        cv.notify_all();
    }

    /// Test only: waits until the thread stands at the armed gate.
    #[cfg(test)]
    pub fn at_gate_for_test(&self) {
        let (m, cv) = &self.shared.gate;
        let g = m.lock().unwrap_or_else(|e| e.into_inner());
        let (g, _) = cv.wait_timeout_while(g, Duration::from_secs(10), |g| !g.arrived).unwrap_or_else(|e| e.into_inner());
        assert!(g.arrived, "the thread never reached its wait");
    }

    /// Test only: the thread's panic, taken without the teardown.
    #[cfg(test)]
    pub fn take_panic_for_test(&self) -> Option<Box<dyn Any + Send>> {
        self.shared.lock().panic.take()
    }
}

impl Drop for ParseThread {
    fn drop(&mut self) {
        self.shared.lock().stop = true;
        self.shared.pause.fetch_add(1, Ordering::AcqRel);
        self.shared.work.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The thread's loop: the owed panes in turn, one slice each, until stopped.
fn run(s: &Shared) {
    loop {
        let (id, cell, prep, contended, fairness) = {
            let mut q = s.lock();
            let (k, contended) = loop {
                if q.stop {
                    return;
                }
                q = post_if_due(s, q);
                // A post unlocks the queue: a stop set meanwhile has sent its only notify.
                if q.stop {
                    return;
                }
                let held = s.pause.load(Ordering::Acquire) > 0;
                if !held && let Some(picked) = q.pick(s.leave.load(Ordering::Acquire)) {
                    break picked;
                }
                #[cfg(test)]
                {
                    q = s.at_gate(q);
                }
                // An owed pane skipped (held off, given back, or another thread waits for its cell)
                // has output still: look again soon, since its reader may be parked at a full
                // budget and send no notify. That wait may already be over, so this does not ask.
                // Results the gap holds back wake the thread at its end.
                let look = q.panes.iter().any(|a| a.owed && !a.stopped).then_some(Duration::from_micros(200));
                let post = q.post_at().map(|at| at.saturating_duration_since(Instant::now()));
                q = match [look, post].into_iter().flatten().min() {
                    Some(d) => s.work.wait_timeout(q, d).unwrap_or_else(|e| e.into_inner()).0,
                    None => s.work.wait(q).unwrap_or_else(|e| e.into_inner()),
                };
            };
            // Last in the rotation from now on, so a flood in one pane cannot starve the others.
            let mut a = q.panes.remove(k).expect("picked");
            a.owed = false;
            let job = (a.id, a.cell.clone(), a.prep, contended, q.fairness);
            q.panes.push_back(a);
            q.busy = Some(job.0);
            job
        };
        // Held off, given back, or wanted by another thread: the slice ends after its chunk.
        let leaving = || s.pause.load(Ordering::Acquire) > 0 || s.leave.load(Ordering::Acquire) == id + 1 || cell.wanted();
        let billed = contended && fairness.limit_enabled;
        let now = Instant::now();
        let slice_dur = if billed { fairness.time_slice } else { PARSE_SLICE };
        let (r, stopped, signal, replied) = slice(&mut cell.lock_for_parse(), &prep, now + slice_dur, leaving);
        drop(cell);
        let elapsed_ns = if billed { now.elapsed().as_nanos() as u64 } else { 0 };
        #[cfg(test)]
        s.longest.fetch_max(LONGEST_HERE.with(|l| l.replace(0)), Ordering::Relaxed);
        let mut q = s.lock();
        q.busy = None;
        if let Some(a) = q.find(id) {
            a.owed |= r.more;
            a.stopped |= stopped;
            let urgent = replied || signal.is_some_and(|v| std::mem::replace(&mut a.signal, v) != v);
            q.urgent |= urgent;
            // Every slice is told, bytes or none: a wake that found nothing may carry what the
            // main thread reads off the pane (an exit). A flood's are held to the gap with its output.
            match q.results.iter_mut().find(|(p, _)| *p == id) {
                Some((_, was)) => was.changed |= r.changed,
                None => q.results.push((id, Pump { changed: r.changed, more: false })),
            }
        }
        if billed {
            q.charge_slice(id, elapsed_ns, &fairness);
        }
        s.done.notify_all();
        // One post per batch: none while one waits, and at most one per `POST_GAP`.
        drop(post_if_due(s, q));
    }
}

/// The bit a source's end (`Read::Closed`) sets in the signal the thread keeps.
const CLOSED: u64 = 1 << 63;

/// One pane's slice, under its cell's guard: reads until `end`, the source is empty, `leaving`
/// says so (checked after each chunk), or the pane must stop for the main thread (true). Also
/// returns the source's signal when found empty and whether any terminal reply was produced so
/// background tabs do not wait out `POST_GAP`.
fn slice(st: &mut ParseState, prep: &PumpPrep, end: Instant, leaving: impl Fn() -> bool) -> (Pump, bool, Option<u64>, bool) {
    prep_state(st, prep);
    let mut r = Pump::default();
    let mut replied = false;
    // Output that waits behind animation work runs first, alone, and nothing more is read.
    if st.own().work_held() {
        let asked = st.own().requests.len();
        let reply = st.own_mut().resume_work();
        (r.changed, r.more) = (true, true);
        replied = !reply.is_empty();
        st.replies.extend_from_slice(&reply);
        let stop = st.own().requests[asked..].iter().any(must_act);
        st.handed_back |= stop;
        return (r, stop, None, replied);
    }
    loop {
        let mut chunk = match st.source.as_ref().map(|s| (s.try_read(), s)) {
            Some((Read::Data(chunk), _)) => chunk,
            Some((read, s)) => return (r, false, Some(s.signal() | if matches!(read, Read::Closed) { CLOSED } else { 0 }), replied),
            None => return (r, false, None, replied),
        };
        r.changed = true;
        let fresh = chunk.len();
        // The end of the last read that may begin an entry goes first, as the hooks hold it.
        if !st.carry.is_empty() {
            let mut held = std::mem::take(&mut st.carry);
            held.extend_from_slice(&chunk);
            crate::pty_budget::recycle(std::mem::replace(&mut chunk, held));
        }
        let asked = st.own().requests.len();
        #[cfg(test)]
        let started = Instant::now();
        let read = crate::pane::parse_plain(st, chunk, fresh);
        #[cfg(test)]
        LONGEST_HERE.with(|l| l.set(l.get().max(started.elapsed().as_nanos() as u64)));
        if !read.reply.is_empty() {
            replied = true;
            st.replies.extend_from_slice(&read.reply);
        }
        if crate::pane::begins_entry(&read.rest) {
            st.carry = read.rest;
            st.handed_back = true;
            return (r, true, None, replied);
        }
        st.carry = read.rest;
        if st.own().requests[asked..].iter().any(must_act) {
            st.handed_back = true;
            return (r, true, None, replied);
        }
        if st.own().work_held() || Instant::now() >= end || leaving() {
            r.more = true;
            return (r, false, None, replied);
        }
    }
}

/// Which panes the thread has, at the end of a tail (the requests have acted by then): it adopts
/// every pane that may parse there, gives back the ones that may not any more (a coprocess,
/// tmux, SSH, an exit, a read it cut), and lets the other stopped ones go on. A pane closed or
/// replaced is let go too. True when a pane came back: it has output to parse at once.
pub(super) fn reconcile(t: &ParseThread, panes: &mut HashMap<PaneId, Pane>, prep: &PumpPrep) -> bool {
    for (id, cell) in t.adopted() {
        if !panes.get(&id).is_some_and(|p| p.cell().same(&cell)) {
            t.give_back(id);
        }
    }
    let mut back = false;
    for (id, p) in panes.iter_mut() {
        let may = p.thread_may_parse();
        if t.has(*id) {
            if !may {
                t.give_back(*id);
                p.take_source_back();
                back = true;
            } else if std::mem::take(&mut p.state().handed_back) {
                t.resume(*id);
            }
        } else if may && !t.is_dead() && p.lend_source() {
            prep_for_pump(p, prep);
            if !t.adopt(*id, p.cell().clone(), *prep) {
                p.take_source_back();
            }
        }
    }
    back
}

/// The main thread's part of a turn for the thread's panes: what it parsed (and the reports it
/// made, written now), and the exit check of each pane it has. The exit waits for the thread
/// to read the pane to the end, or for the drain cap, as a slice's does (`Pane::after_reads`).
pub(super) fn thread_turn(t: &ParseThread, panes: &mut HashMap<PaneId, Pane>, parsed: &mut Parsed) {
    for (id, r) in t.take_parsed().results {
        if let Some(p) = panes.get_mut(&id) {
            p.flush_thread_replies();
            parsed.results.push((id, r));
        }
    }
    for (id, p) in panes.iter_mut() {
        if t.has(*id) && p.exited.is_none() {
            // Not caught up: output is still unread, and the exit waits for it no longer than
            // `END_DRAIN_CAP` (a background writer that outlives the shell), as a slice's does.
            let r = p.after_reads(false, !t.caught_up(*id));
            if r.changed {
                match parsed.results.iter_mut().find(|(q, _)| q == id) {
                    Some((_, was)) => was.changed = true,
                    None => parsed.results.push((*id, r)),
                }
            }
        }
    }
}

/// Test only: `s` takes `bytes` as one read on a parse thread, as an adopted pane's screen would
/// (the golden, pixel and `metal_` cases feed through here; `feeds_on_thread(false)` feeds
/// directly, the path with Parse While Drawing off).
#[cfg(test)]
pub(crate) fn test_feed(s: &mut crate::screen::Screen, bytes: &[u8]) {
    if !ON_THREAD.with(|o| o.get()) {
        s.feed(bytes);
        return;
    }
    // The settings the screen has already, so the thread's prep changes nothing.
    let prep = PumpPrep { auto_composer: s.prompt_state.enabled, smart_logging: false, always_line_marks: s.line_style_marks };
    assert!(prep.always_line_marks || !prep.auto_composer, "a prompt state machine on with point-style marks has no prep");
    let screen = std::mem::replace(s, crate::screen::Screen::new(1, 1));
    let mut state = ParseState::new(screen);
    state.source = Some(Box::new(crate::pane::ChunkSource::new(vec![bytes.to_vec()])));
    let cell = ScreenCell::new(state);
    let t = ParseThread::start_with(|| {});
    t.adopt(1, cell.clone(), prep);
    t.drain_for_test();
    t.give_back(1);
    drop(t);
    let mut st = cell.lock();
    let carry = std::mem::take(&mut st.carry);
    *s = std::mem::replace(&mut st.screen, crate::screen::Screen::new(1, 1));
    drop(st);
    // A read the thread cut (a tmux or SSH start) goes on as the main thread would take it.
    if !carry.is_empty() {
        s.feed(&carry);
    }
}

// Test only: the longest read of the slice in progress, on the parse thread itself.
#[cfg(test)]
thread_local! {
    static LONGEST_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
thread_local! {
    static ON_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Test only: whether `test_feed` goes through a parse thread on this test's thread.
#[cfg(test)]
pub(crate) fn feeds_on_thread(on: bool) {
    ON_THREAD.with(|o| o.set(on));
}

#[cfg(test)]
mod tests;
