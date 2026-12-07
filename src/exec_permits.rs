//! Weighted virtual-time stride scheduling for `parse_thread` output fairness (iTerm2
//! `ExecutionPermits`, ported onto Termurion's single persistent parser thread).
//!
//! When 2+ active panes compete for `parse_thread`, each slice charges `elapsed_ns / weight` to the
//! picked pane's virtual time (`visible_weight` for visible panes, `1.0` for hidden panes) and
//! raises `floor` to the minimum virtual time among active panes. When `owed_count <= 1` (solo
//! flood) or the limit is disabled, billing and floor updates are skipped completely so solo flood
//! throughput is unchanged.

use std::time::Duration;

use crate::globals::Globals;

pub const MINIMUM_CAPACITY: usize = 2;
pub const DEFAULT_VISIBLE_WEIGHT: f64 = 4.0;
pub const MAX_VISIBLE_WEIGHT: f64 = 100.0;
pub const DEFAULT_TIME_SLICE_SECS: f64 = 0.005;
const MIN_TIME_SLICE_SECS: f64 = 0.0005;
pub const MAX_TIME_SLICE_SECS: f64 = 1.0;

/// Automatic concurrent-execution target for a host with `cores` logical CPUs (`max(2, min(4, cores / 4))`).
pub fn automatic_capacity(cores: usize) -> usize {
    (cores / 4).clamp(MINIMUM_CAPACITY, 4)
}

/// Upper bound shown for the "Sessions processing output at once" slider (`max(2, cores)`).
pub fn maximum_capacity(cores: usize) -> usize {
    cores.max(MINIMUM_CAPACITY)
}

/// Brings a configured non-zero value into `[2, max(2, cores)]` (`ExecutionPermits.clampedCapacity`).
pub fn clamped_capacity(value: i64, cores: usize) -> usize {
    value.clamp(MINIMUM_CAPACITY as i64, maximum_capacity(cores) as i64) as usize
}

/// Resolves a stored setting (`0` means automatic).
pub fn resolved_capacity(configured: i64, cores: usize) -> usize {
    if configured == 0 {
        automatic_capacity(cores)
    } else {
        clamped_capacity(configured, cores)
    }
}

/// Logical CPU count reported by the OS, falling back to `MINIMUM_CAPACITY`.
pub fn host_cores() -> usize {
    std::thread::available_parallelism().map_or(MINIMUM_CAPACITY, |n| n.get())
}

/// Output fairness settings read from `Globals`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FairnessConfig {
    pub limit_enabled: bool,
    pub visible_weight: f64,
    pub time_slice: Duration,
    /// Stored `MaximumConcurrentTokenExecutions` value (`0` = Automatic). Kept for settings parity;
    /// Termurion processes output on one persistent `parse_thread`.
    pub max_concurrent: i64,
}

impl Default for FairnessConfig {
    fn default() -> Self {
        Self {
            limit_enabled: true,
            visible_weight: DEFAULT_VISIBLE_WEIGHT,
            time_slice: Duration::from_secs_f64(DEFAULT_TIME_SLICE_SECS),
            max_concurrent: 0,
        }
    }
}

impl FairnessConfig {
    pub fn from_globals(g: &Globals) -> Self {
        let raw_weight = g.number("VisibleSessionExecutionWeight").unwrap_or(DEFAULT_VISIBLE_WEIGHT);
        let visible_weight = if raw_weight.is_finite() { raw_weight.clamp(1.0, MAX_VISIBLE_WEIGHT) } else { DEFAULT_VISIBLE_WEIGHT };
        let raw_slice = g.number("TokenExecutionTimeSlice").unwrap_or(DEFAULT_TIME_SLICE_SECS);
        let slice_secs = if raw_slice.is_finite() { raw_slice.clamp(MIN_TIME_SLICE_SECS, MAX_TIME_SLICE_SECS) } else { DEFAULT_TIME_SLICE_SECS };
        let time_slice = Duration::try_from_secs_f64(slice_secs).unwrap_or_else(|_| Duration::from_secs_f64(DEFAULT_TIME_SLICE_SECS));
        Self {
            limit_enabled: g.bool("LimitSessionsProcessingOutput"),
            visible_weight,
            time_slice,
            max_concurrent: g.int("MaximumConcurrentTokenExecutions"),
        }
    }
}

/// Pure virtual-time stride state shared across the panes on `parse_thread`.
#[derive(Clone, Debug, Default)]
pub struct StrideState {
    floor: f64,
}

impl StrideState {
    pub fn floor(&self) -> f64 {
        self.floor
    }

    /// Initial virtual time for a newly adopted session.
    pub fn new_vtime(&self) -> f64 {
        self.floor
    }

    /// Clamps `vtime` to `floor` on an `!owed -> owed` (or paused -> active) transition so an
    /// idle session cannot bank credit while keeping any debt it ran up (`vtime > floor`).
    pub fn wake(&self, vtime: &mut f64) {
        if *vtime < self.floor {
            *vtime = self.floor;
        }
    }

    /// Picks the next pane index from `(index, vtime, active, eligible)` tuples and reports
    /// whether the selection is contended (`active_count >= 2`).
    ///
    /// When `limit_enabled` is false, returns the first eligible item (`contended = false`) for
    /// plain round-robin rotation. When `limit_enabled` is true, picks the eligible item with the
    /// minimum `vtime` (breaking ties by queue order).
    pub fn pick<I>(&self, limit_enabled: bool, items: I) -> Option<(usize, bool)>
    where
        I: IntoIterator<Item = (usize, f64, bool, bool)>,
    {
        let mut best: Option<(usize, f64)> = None;
        let mut active_count = 0usize;
        for (idx, vtime, active, eligible) in items {
            if active {
                active_count += 1;
            }
            if !eligible {
                continue;
            }
            if !limit_enabled {
                return Some((idx, false));
            }
            if best.is_none_or(|(_, best_vt)| vtime < best_vt) {
                best = Some((idx, vtime));
            }
        }
        best.map(|(idx, _)| (idx, active_count >= 2))
    }

    /// Bills a contended slice (`elapsed_ns / weight`) and advances `floor` to the minimum
    /// virtual time among active panes (never decreasing).
    pub fn charge<I>(&mut self, vtime: &mut f64, visible: bool, elapsed_ns: u64, config: &FairnessConfig, still_active: bool, other_active_vtimes: I)
    where
        I: IntoIterator<Item = f64>,
    {
        let weight = if visible { config.visible_weight.max(1.0) } else { 1.0 };
        *vtime += (elapsed_ns as f64) / weight;
        let mut min_vt = still_active.then_some(*vtime);
        for other in other_active_vtimes {
            min_vt = Some(min_vt.map_or(other, |m| m.min(other)));
        }
        if let Some(m) = min_vt
            && m > self.floor
        {
            self.floor = m;
        }
    }

    /// Advances `floor` to the minimum active virtual time (used when a waiting session is removed).
    pub fn raise_floor<I>(&mut self, active_vtimes: I)
    where
        I: IntoIterator<Item = f64>,
    {
        if let Some(min_vt) = active_vtimes.into_iter().reduce(f64::min)
            && min_vt > self.floor
        {
            self.floor = min_vt;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct SimPane {
        id: u64,
        visible: bool,
        owed: bool,
        vtime: f64,
        slices: usize,
    }

    impl SimPane {
        fn new(id: u64, visible: bool, stride: &StrideState) -> Self {
            Self { id, visible, owed: true, vtime: stride.new_vtime(), slices: 0 }
        }
    }

    fn run_sim_step(queue: &mut VecDeque<SimPane>, stride: &mut StrideState, cfg: &FairnessConfig, slice_ns: u64) -> Option<u64> {
        let (k, contended) = stride.pick(
            cfg.limit_enabled,
            queue.iter().enumerate().map(|(i, p)| (i, p.vtime, p.owed, p.owed)),
        )?;
        let mut picked = queue.remove(k).unwrap();
        picked.slices += 1;
        let id = picked.id;
        let billed = contended && cfg.limit_enabled;
        if billed {
            let mut vtime = picked.vtime;
            let visible = picked.visible;
            let still_active = picked.owed;
            stride.charge(
                &mut vtime,
                visible,
                slice_ns,
                cfg,
                still_active,
                queue.iter().filter(|p| p.owed).map(|p| p.vtime),
            );
            picked.vtime = vtime;
        }
        queue.push_back(picked);
        Some(id)
    }

    #[test]
    fn visible_sessions_get_four_times_the_slices() {
        let cfg = FairnessConfig::default();
        let mut stride = StrideState::default();
        let mut queue = VecDeque::from([
            SimPane::new(1, true, &stride),
            SimPane::new(2, false, &stride),
        ]);
        for _ in 0..100 {
            run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000);
        }
        let vis = queue.iter().find(|p| p.id == 1).unwrap().slices;
        let hid = queue.iter().find(|p| p.id == 2).unwrap().slices;
        assert_eq!((vis, hid), (80, 20));
    }

    #[test]
    fn solo_session_runs_unbilled_without_drift() {
        let cfg = FairnessConfig::default();
        let mut stride = StrideState::default();
        let mut queue = VecDeque::from([
            SimPane::new(1, true, &stride),
            SimPane { id: 2, visible: false, owed: false, vtime: 0.0, slices: 0 },
        ]);
        for _ in 0..50 {
            assert_eq!(run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000), Some(1));
        }
        let p1 = queue.iter().find(|p| p.id == 1).unwrap();
        assert_eq!(p1.vtime, 0.0, "solo session must not accumulate vtime");
        assert_eq!(stride.floor(), 0.0, "solo session must not advance floor");
        // When pane 2 wakes, both start level at 0.0 and take turns fairly.
        let p2 = queue.iter_mut().find(|p| p.id == 2).unwrap();
        p2.owed = true;
        stride.wake(&mut p2.vtime);
        assert_eq!(p2.vtime, 0.0);
        // Pane 1 is at the back (or equal vtime), pane 2 gets a turn without waiting for solo history.
        assert_eq!(run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000), Some(2));
    }

    #[test]
    fn idle_pane_waking_clamps_to_floor_without_banking_credit() {
        let cfg = FairnessConfig::default();
        let mut stride = StrideState::default();
        let mut queue = VecDeque::from([
            SimPane::new(1, false, &stride),
            SimPane::new(2, false, &stride),
            SimPane { id: 3, visible: false, owed: false, vtime: 0.0, slices: 0 },
        ]);
        for _ in 0..20 {
            run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000);
        }
        let floor = stride.floor();
        assert!(floor > 0.0, "contended sessions must advance the floor");
        // Idle pane 3 wakes up: its vtime is clamped to floor, so it cannot bank credit.
        let p3 = queue.iter_mut().find(|p| p.id == 3).unwrap();
        p3.owed = true;
        stride.wake(&mut p3.vtime);
        assert_eq!(p3.vtime, floor);
        // Going idle with debt (vtime > floor) must not forgive that debt.
        let mut indebted = floor + 10_000_000.0;
        stride.wake(&mut indebted);
        assert_eq!(indebted, floor + 10_000_000.0);
    }

    #[test]
    fn a_session_removed_while_waiting_gives_up_its_place() {
        let cfg = FairnessConfig::default();
        let mut stride = StrideState::default();
        let mut queue = VecDeque::from([
            SimPane::new(1, false, &stride),
            SimPane::new(2, false, &stride),
            SimPane::new(3, false, &stride),
        ]);
        // Run 1 slice of pane 1 so pane 1 has higher vtime than waiting panes 2 and 3.
        assert_eq!(run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000), Some(1));
        // Remove waiting pane 2 while it sits at vtime = 0.0.
        queue.retain(|p| p.id != 2);
        stride.raise_floor(queue.iter().filter(|p| p.owed).map(|p| p.vtime));
        // Pane 3 goes next (vtime = 0.0 < pane 1's 5_000_000.0), then pane 1 and 3 alternate.
        assert_eq!(run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000), Some(3));
        assert!(stride.floor() >= 5_000_000.0);
        assert_eq!(run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000), Some(1));
    }

    #[test]
    fn the_limit_off_uses_plain_round_robin() {
        let cfg = FairnessConfig { limit_enabled: false, ..FairnessConfig::default() };
        let mut stride = StrideState::default();
        let mut queue = VecDeque::from([
            SimPane::new(1, true, &stride),
            SimPane::new(2, false, &stride),
        ]);
        for i in 0..20 {
            let picked = run_sim_step(&mut queue, &mut stride, &cfg, 5_000_000);
            assert_eq!(picked, Some(if i % 2 == 0 { 1 } else { 2 }));
        }
        assert_eq!(queue[0].slices, 10);
        assert_eq!(queue[1].slices, 10);
        assert_eq!(stride.floor(), 0.0);
    }

    #[test]
    fn automatic_capacity_matches_upstream_formula() {
        assert_eq!(automatic_capacity(1), 2);
        assert_eq!(automatic_capacity(4), 2);
        assert_eq!(automatic_capacity(8), 2);
        assert_eq!(automatic_capacity(12), 3);
        assert_eq!(automatic_capacity(16), 4);
        assert_eq!(automatic_capacity(32), 4);
        assert_eq!(resolved_capacity(1, 16), 2);
        assert_eq!(resolved_capacity(-5, 16), 2);
        assert_eq!(resolved_capacity(6, 16), 6);
        assert_eq!(resolved_capacity(64, 16), 16);
        assert_eq!(clamped_capacity(0, 8), MINIMUM_CAPACITY);
        assert_eq!(clamped_capacity(5, 8), 5);
        assert_eq!(clamped_capacity(12, 8), 8);
    }

    #[test]
    fn fairness_config_clamps_extreme_and_non_finite_values() {
        use toml::Value;
        let mut g = Globals::empty(std::path::Path::new("fairness-bounds-test.toml"));

        // Bounded at write point (`Globals::set` -> `BOUNDS`) and defensively in `FairnessConfig::from_globals`
        // even when raw unvalidated values exist via `edit_raw`.
        for bad_slice in [1e20_f64, 60.0, f64::INFINITY, f64::NEG_INFINITY, f64::NAN, -5.0, 0.0] {
            g.set("TokenExecutionTimeSlice", Value::Float(bad_slice));
            let cfg = FairnessConfig::from_globals(&g);
            assert!(cfg.time_slice >= Duration::from_secs_f64(MIN_TIME_SLICE_SECS));
            assert!(cfg.time_slice <= Duration::from_secs_f64(MAX_TIME_SLICE_SECS));

            g.edit_raw(|t| {
                t.insert("TokenExecutionTimeSlice".into(), Value::Float(bad_slice));
            });
            let cfg_raw = FairnessConfig::from_globals(&g);
            assert!(cfg_raw.time_slice >= Duration::from_secs_f64(MIN_TIME_SLICE_SECS));
            assert!(cfg_raw.time_slice <= Duration::from_secs_f64(MAX_TIME_SLICE_SECS));
        }

        for bad_weight in [1e20_f64, f64::INFINITY, f64::NAN, -2.0, 0.0] {
            g.set("VisibleSessionExecutionWeight", Value::Float(bad_weight));
            let cfg = FairnessConfig::from_globals(&g);
            assert!((1.0..=MAX_VISIBLE_WEIGHT).contains(&cfg.visible_weight));

            g.edit_raw(|t| {
                t.insert("VisibleSessionExecutionWeight".into(), Value::Float(bad_weight));
            });
            let cfg_raw = FairnessConfig::from_globals(&g);
            assert!((1.0..=MAX_VISIBLE_WEIGHT).contains(&cfg_raw.visible_weight));
        }

        g.set("MaximumConcurrentTokenExecutions", Value::Integer(-5));
        assert_eq!(g.int("MaximumConcurrentTokenExecutions"), 0);
        g.set("MaximumConcurrentTokenExecutions", Value::Integer(99_999));
        assert_eq!(g.int("MaximumConcurrentTokenExecutions"), 1024);
    }
}
