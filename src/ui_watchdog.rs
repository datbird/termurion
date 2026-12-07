//! Lightweight Windows UI-thread hang watchdog logging to `host.log`.
//! Tracks the current main-thread phase via lock-free atomics (`PHASE`, `ENTERED_MS`,
//! `MODAL_EXCLUDED_MS`) so instrumentation is zero-allocation and zero-lock, and checks for >=4s
//! stalls on a background thread (`termurion-watchdog`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const STALL_THRESHOLD_MS: u64 = 4000;
pub const CHECK_INTERVAL: Duration = Duration::from_secs(2);

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle = 0,
    Event = 1,
    PumpPanes = 2,
    AboutToWait = 3,
    RenderAcquire = 4,
    RenderDraw = 5,
    RenderPresent = 6,
    SurfaceConfigure = 7,
    SpawnPane = 8,
    Modal = 9,
}

impl Phase {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Event,
            2 => Self::PumpPanes,
            3 => Self::AboutToWait,
            4 => Self::RenderAcquire,
            5 => Self::RenderDraw,
            6 => Self::RenderPresent,
            7 => Self::SurfaceConfigure,
            8 => Self::SpawnPane,
            9 => Self::Modal,
            _ => Self::Idle,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Event => "Event",
            Self::PumpPanes => "PumpPanes",
            Self::AboutToWait => "AboutToWait",
            Self::RenderAcquire => "RenderAcquire",
            Self::RenderDraw => "RenderDraw",
            Self::RenderPresent => "RenderPresent",
            Self::SurfaceConfigure => "SurfaceConfigure",
            Self::SpawnPane => "SpawnPane",
            Self::Modal => "Modal",
        }
    }
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

static PHASE: AtomicU8 = AtomicU8::new(Phase::Idle as u8);
static ENTERED_MS: AtomicU64 = AtomicU64::new(0);
static MODAL_EXCLUDED_MS: AtomicU64 = AtomicU64::new(0);
static MODAL_DEPTH: AtomicU32 = AtomicU32::new(0);
static EPOCH: OnceLock<Instant> = OnceLock::new();

fn wall_now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[cfg(test)]
fn effective_now_ms() -> u64 {
    wall_now_ms().saturating_sub(MODAL_EXCLUDED_MS.load(Ordering::Acquire))
}

/// RAII guard that enters `phase` and restores the previous phase on drop.
pub struct PhaseGuard {
    phase: Phase,
    entered_wall_ms: u64,
    outermost_modal: bool,
    prev_phase: u8,
    prev_entered_ms: u64,
}

impl PhaseGuard {
    pub fn enter(phase: Phase) -> Self {
        let wall_now = wall_now_ms();
        let outermost_modal = if phase == Phase::Modal {
            MODAL_DEPTH.fetch_add(1, Ordering::Relaxed) == 0
        } else {
            false
        };
        let eff_now = wall_now.saturating_sub(MODAL_EXCLUDED_MS.load(Ordering::Acquire));
        let prev_phase = PHASE.load(Ordering::Relaxed);
        let prev_entered_ms = ENTERED_MS.load(Ordering::Relaxed);
        // Write ENTERED_MS before PHASE (Release) so an Acquire reader never sees a new phase with an old timestamp.
        ENTERED_MS.store(eff_now, Ordering::Relaxed);
        PHASE.store(phase as u8, Ordering::Release);
        Self { phase, entered_wall_ms: wall_now, outermost_modal, prev_phase, prev_entered_ms }
    }
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        if self.phase == Phase::Modal {
            MODAL_DEPTH.fetch_sub(1, Ordering::Relaxed);
            if self.outermost_modal {
                let modal_ms = wall_now_ms().saturating_sub(self.entered_wall_ms);
                MODAL_EXCLUDED_MS.fetch_add(modal_ms, Ordering::Release);
            }
        }
        if self.prev_phase == Phase::Idle as u8 {
            PHASE.store(self.prev_phase, Ordering::Release);
            ENTERED_MS.store(self.prev_entered_ms, Ordering::Relaxed);
        } else {
            ENTERED_MS.store(self.prev_entered_ms, Ordering::Relaxed);
            PHASE.store(self.prev_phase, Ordering::Release);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchdogAction {
    None,
    Stalled { phase: Phase, elapsed_ms: u64 },
    Recovered { elapsed_ms: u64 },
}

/// Pure stall-detection state machine. Never fires for `Idle` or `Modal`; fires once when
/// `now_ms - entered_ms >= threshold_ms`; reports recovery when leaving the stalled phase.
pub fn check_stall(phase: Phase, entered_ms: u64, now_ms: u64, threshold_ms: u64, already_reported: bool) -> WatchdogAction {
    let elapsed_ms = now_ms.saturating_sub(entered_ms);
    if matches!(phase, Phase::Idle | Phase::Modal) {
        return if already_reported { WatchdogAction::Recovered { elapsed_ms } } else { WatchdogAction::None };
    }
    if already_reported {
        if elapsed_ms < threshold_ms {
            WatchdogAction::Recovered { elapsed_ms }
        } else {
            WatchdogAction::None
        }
    } else if elapsed_ms >= threshold_ms {
        WatchdogAction::Stalled { phase, elapsed_ms }
    } else {
        WatchdogAction::None
    }
}

/// Starts the `termurion-watchdog` background thread once on Windows non-test builds.
pub fn start() {
    if !crate::platform::IS_WINDOWS || cfg!(test) {
        return;
    }
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new().name("termurion-watchdog".into()).spawn(watchdog_loop);
    });
}

/// Evaluates one watchdog step given the current sample and previous stall `(Phase, entered_ms)`.
fn step_watchdog(
    stalled_since: &mut Option<(Phase, u64)>,
    phase: Phase,
    entered_ms: u64,
    eff_now: u64,
) -> Option<String> {
    if let Some((stalled_phase, since)) = *stalled_since {
        if matches!(phase, Phase::Idle | Phase::Modal) {
            if let WatchdogAction::Recovered { elapsed_ms } = check_stall(phase, since, eff_now, STALL_THRESHOLD_MS, true) {
                *stalled_since = None;
                return Some(format!("ui-watchdog: main thread recovered after {elapsed_ms}ms"));
            }
        } else if (phase, entered_ms) != (stalled_phase, since) {
            let recovered_ms = eff_now.saturating_sub(since);
            *stalled_since = None;
            if let WatchdogAction::Stalled { phase, elapsed_ms } = check_stall(phase, entered_ms, eff_now, STALL_THRESHOLD_MS, false) {
                *stalled_since = Some((phase, entered_ms));
                return Some(format!("ui-watchdog: main thread recovered after {recovered_ms}ms; stalled {elapsed_ms}ms in {phase}"));
            }
            return Some(format!("ui-watchdog: main thread recovered after {recovered_ms}ms"));
        } else if let WatchdogAction::Recovered { elapsed_ms } = check_stall(phase, since, eff_now, STALL_THRESHOLD_MS, true) {
            *stalled_since = None;
            return Some(format!("ui-watchdog: main thread recovered after {elapsed_ms}ms"));
        }
    } else if let WatchdogAction::Stalled { phase, elapsed_ms } = check_stall(phase, entered_ms, eff_now, STALL_THRESHOLD_MS, false) {
        *stalled_since = Some((phase, entered_ms));
        return Some(format!("ui-watchdog: main thread stalled {elapsed_ms}ms in {phase}"));
    }
    None
}

fn watchdog_loop() {
    let mut stalled_since: Option<(Phase, u64)> = None;
    loop {
        std::thread::sleep(CHECK_INTERVAL);
        let p1 = PHASE.load(Ordering::Acquire);
        let entered_ms = ENTERED_MS.load(Ordering::Relaxed);
        let modal_excluded = MODAL_EXCLUDED_MS.load(Ordering::Acquire);
        let p2 = PHASE.load(Ordering::Acquire);
        if p1 != p2 {
            continue;
        }
        let phase = Phase::from_u8(p1);
        let eff_now = wall_now_ms().saturating_sub(modal_excluded);
        if let Some(msg) = step_watchdog(&mut stalled_since, phase, entered_ms, eff_now) {
            crate::host_base::log(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset_atomics() {
        PHASE.store(Phase::Idle as u8, Ordering::Release);
        ENTERED_MS.store(0, Ordering::Relaxed);
        MODAL_EXCLUDED_MS.store(0, Ordering::Release);
        MODAL_DEPTH.store(0, Ordering::Relaxed);
    }

    #[test]
    fn check_stall_ignores_idle_and_modal_and_fires_once() {
        for benign in [Phase::Idle, Phase::Modal] {
            assert_eq!(check_stall(benign, 0, 100_000, STALL_THRESHOLD_MS, false), WatchdogAction::None);
            assert_eq!(check_stall(benign, 1_000, 7_500, STALL_THRESHOLD_MS, true), WatchdogAction::Recovered { elapsed_ms: 6_500 });
        }

        // Below 4s threshold: nothing.
        assert_eq!(check_stall(Phase::RenderPresent, 1_000, 4_999, STALL_THRESHOLD_MS, false), WatchdogAction::None);

        // At/above 4s threshold: fires once.
        assert_eq!(check_stall(Phase::RenderPresent, 1_000, 5_000, STALL_THRESHOLD_MS, false), WatchdogAction::Stalled { phase: Phase::RenderPresent, elapsed_ms: 4_000 });
        assert_eq!(check_stall(Phase::RenderPresent, 1_000, 9_000, STALL_THRESHOLD_MS, true), WatchdogAction::None);

        // New phase after a stall reports recovery.
        assert_eq!(check_stall(Phase::Event, 9_100, 9_150, STALL_THRESHOLD_MS, true), WatchdogAction::Recovered { elapsed_ms: 50 });
    }

    #[test]
    fn phase_guard_nests_and_restores_previous_phase() {
        let _test_guard = TEST_LOCK.lock().unwrap();
        reset_atomics();

        {
            let _outer = PhaseGuard::enter(Phase::Event);
            assert_eq!(Phase::from_u8(PHASE.load(Ordering::Acquire)), Phase::Event);
            let outer_ms = ENTERED_MS.load(Ordering::Relaxed);
            {
                let _inner = PhaseGuard::enter(Phase::RenderPresent);
                assert_eq!(Phase::from_u8(PHASE.load(Ordering::Acquire)), Phase::RenderPresent);
            }
            assert_eq!(Phase::from_u8(PHASE.load(Ordering::Acquire)), Phase::Event);
            assert_eq!(ENTERED_MS.load(Ordering::Relaxed), outer_ms);
        }
        assert_eq!(Phase::from_u8(PHASE.load(Ordering::Acquire)), Phase::Idle);
    }

    #[test]
    fn modal_time_is_excluded_across_arbitrary_nesting_depth() {
        let _test_guard = TEST_LOCK.lock().unwrap();
        reset_atomics();

        let _outer = PhaseGuard::enter(Phase::Event);
        let outer_entered = ENTERED_MS.load(Ordering::Relaxed);
        {
            let _mid = PhaseGuard::enter(Phase::PumpPanes);
            let mid_entered = ENTERED_MS.load(Ordering::Relaxed);
            {
                let _modal_outer = PhaseGuard::enter(Phase::Modal);
                assert_eq!(Phase::from_u8(PHASE.load(Ordering::Acquire)), Phase::Modal);
                {
                    let _modal_inner = PhaseGuard::enter(Phase::Modal);
                    std::thread::sleep(Duration::from_millis(30));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            let mid_elapsed = effective_now_ms().saturating_sub(mid_entered);
            assert_eq!(Phase::from_u8(PHASE.load(Ordering::Acquire)), Phase::PumpPanes);
            assert!(mid_elapsed < 25, "nested modal time leaked into mid guard: {mid_elapsed}ms");
        }
        let outer_elapsed = effective_now_ms().saturating_sub(outer_entered);
        assert_eq!(Phase::from_u8(PHASE.load(Ordering::Acquire)), Phase::Event);
        assert!(outer_elapsed < 25, "nested modal time leaked into outer guard: {outer_elapsed}ms");
    }

    #[test]
    fn stalled_since_distinguishes_same_ms_phase_transitions() {
        let mut stalled_since = None;
        let msg = step_watchdog(&mut stalled_since, Phase::RenderPresent, 1_000, 5_000);
        assert_eq!(msg.as_deref(), Some("ui-watchdog: main thread stalled 4000ms in RenderPresent"));
        assert_eq!(stalled_since, Some((Phase::RenderPresent, 1_000)));

        // Different phase with identical entered_ms must still report recovery instead of colliding.
        let rec = step_watchdog(&mut stalled_since, Phase::Event, 1_000, 5_100);
        assert_eq!(rec.as_deref(), Some("ui-watchdog: main thread recovered after 4100ms; stalled 4100ms in Event"));
        assert_eq!(stalled_since, Some((Phase::Event, 1_000)));

        let idle_rec = step_watchdog(&mut stalled_since, Phase::Idle, 0, 5_200);
        assert_eq!(idle_rec.as_deref(), Some("ui-watchdog: main thread recovered after 4200ms"));
        assert_eq!(stalled_since, None);
    }
}
