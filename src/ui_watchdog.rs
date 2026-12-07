//! Lightweight Windows UI-thread hang watchdog logging to `host.log`.
//! Tracks the current main-thread phase via two lock-free atomics (`PHASE`, `ENTERED_MS`) so
//! instrumentation is zero-allocation and zero-lock, and checks for >=4s stalls on a background
//! thread (`termurion-watchdog`).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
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
static EPOCH: OnceLock<Instant> = OnceLock::new();

fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// RAII guard that enters `phase` and restores the previous phase on drop.
pub struct PhaseGuard {
    phase: Phase,
    entered_ms: u64,
    prev_phase: u8,
    prev_entered_ms: u64,
}

impl PhaseGuard {
    pub fn enter(phase: Phase) -> Self {
        let now = now_ms();
        let prev_phase = PHASE.load(Ordering::Relaxed);
        let prev_entered_ms = ENTERED_MS.load(Ordering::Relaxed);
        // Write ENTERED_MS before PHASE so a reader never pairs a new phase with an old timestamp.
        ENTERED_MS.store(now, Ordering::Relaxed);
        PHASE.store(phase as u8, Ordering::Relaxed);
        Self { phase, entered_ms: now, prev_phase, prev_entered_ms }
    }
}

impl Drop for PhaseGuard {
    fn drop(&mut self) {
        if self.prev_phase == Phase::Idle as u8 {
            PHASE.store(self.prev_phase, Ordering::Relaxed);
            ENTERED_MS.store(self.prev_entered_ms, Ordering::Relaxed);
            return;
        }
        let restore_entered = if self.phase == Phase::Modal && self.prev_phase != Phase::Modal as u8 {
            // Do not charge native modal dialog time against the enclosing UI phase.
            let modal_ms = now_ms().saturating_sub(self.entered_ms);
            self.prev_entered_ms.saturating_add(modal_ms)
        } else {
            self.prev_entered_ms
        };
        ENTERED_MS.store(restore_entered, Ordering::Relaxed);
        PHASE.store(self.prev_phase, Ordering::Relaxed);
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

fn watchdog_loop() {
    let mut stalled_since: Option<u64> = None;
    loop {
        std::thread::sleep(CHECK_INTERVAL);
        let p1 = PHASE.load(Ordering::Relaxed);
        let entered_ms = ENTERED_MS.load(Ordering::Relaxed);
        let p2 = PHASE.load(Ordering::Relaxed);
        if p1 != p2 {
            continue;
        }
        let phase = Phase::from_u8(p1);
        let now = now_ms();
        if let Some(since) = stalled_since {
            if matches!(phase, Phase::Idle | Phase::Modal) {
                if let WatchdogAction::Recovered { elapsed_ms } = check_stall(phase, since, now, STALL_THRESHOLD_MS, true) {
                    crate::host_base::log(&format!("ui-watchdog: main thread recovered after {elapsed_ms}ms"));
                    stalled_since = None;
                }
            } else if entered_ms != since {
                let elapsed_ms = now.saturating_sub(since);
                crate::host_base::log(&format!("ui-watchdog: main thread recovered after {elapsed_ms}ms"));
                stalled_since = None;
                if let WatchdogAction::Stalled { phase, elapsed_ms } = check_stall(phase, entered_ms, now, STALL_THRESHOLD_MS, false) {
                    crate::host_base::log(&format!("ui-watchdog: main thread stalled {elapsed_ms}ms in {phase}"));
                    stalled_since = Some(entered_ms);
                }
            } else if let WatchdogAction::Recovered { elapsed_ms } = check_stall(phase, since, now, STALL_THRESHOLD_MS, true) {
                crate::host_base::log(&format!("ui-watchdog: main thread recovered after {elapsed_ms}ms"));
                stalled_since = None;
            }
        } else if let WatchdogAction::Stalled { phase, elapsed_ms } = check_stall(phase, entered_ms, now, STALL_THRESHOLD_MS, false) {
            crate::host_base::log(&format!("ui-watchdog: main thread stalled {elapsed_ms}ms in {phase}"));
            stalled_since = Some(entered_ms);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Guard against parallel test interference on the process-wide atomics by resetting inside a mutex.
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _test_guard = LOCK.lock().unwrap();
        PHASE.store(Phase::Idle as u8, Ordering::Relaxed);
        ENTERED_MS.store(0, Ordering::Relaxed);

        {
            let _outer = PhaseGuard::enter(Phase::Event);
            assert_eq!(Phase::from_u8(PHASE.load(Ordering::Relaxed)), Phase::Event);
            let outer_ms = ENTERED_MS.load(Ordering::Relaxed);
            {
                let _inner = PhaseGuard::enter(Phase::RenderPresent);
                assert_eq!(Phase::from_u8(PHASE.load(Ordering::Relaxed)), Phase::RenderPresent);
            }
            assert_eq!(Phase::from_u8(PHASE.load(Ordering::Relaxed)), Phase::Event);
            assert_eq!(ENTERED_MS.load(Ordering::Relaxed), outer_ms);
        }
        assert_eq!(Phase::from_u8(PHASE.load(Ordering::Relaxed)), Phase::Idle);
    }

    #[test]
    fn modal_time_does_not_age_enclosing_phase() {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _test_guard = LOCK.lock().unwrap();
        PHASE.store(Phase::Idle as u8, Ordering::Relaxed);
        ENTERED_MS.store(0, Ordering::Relaxed);

        let _outer = PhaseGuard::enter(Phase::Event);
        let before = ENTERED_MS.load(Ordering::Relaxed);
        {
            let _modal = PhaseGuard::enter(Phase::Modal);
            assert_eq!(Phase::from_u8(PHASE.load(Ordering::Relaxed)), Phase::Modal);
            std::thread::sleep(Duration::from_millis(25));
        }
        let after = ENTERED_MS.load(Ordering::Relaxed);
        assert_eq!(Phase::from_u8(PHASE.load(Ordering::Relaxed)), Phase::Event);
        assert!(after >= before + 20, "modal duration should advance outer entered_ms ({before} -> {after})");
    }
}
