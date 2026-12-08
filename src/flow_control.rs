//! SSH Integration flow control (`FramerFlowController`, `FrameDelayBaseline`, `FramerFlowLedger`,
//! and `FramerRecoveryRefusals`): credit-based pacing between Termurion and `framer.py` (version 2).
//!
//! Pure logic and bounded thread-safe ledger/refusal helpers. Every remote-supplied number, queue,
//! and credit grant is strictly bounded against hostile remotes (OOM, integer overflow, NaN
//! poisoning, zero-credit deadlock, and recovery spoofing).

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

pub const FLOW_FLAG_LIMITED: i32 = 1;
pub const FLOW_FLAG_EXEMPT: i32 = 2;
pub const IT2_FLOW: i32 = -1;

const MAX_DEPTH: usize = crate::ssh_hook::MAX_DEPTH as usize;
const LEVELS: usize = MAX_DEPTH + 1;

/// Hard upper bounds against hostile remotes.
const MAX_FLOWS: usize = 512;
const MAX_ENDED_FLOWS: usize = 4096;
const MAX_UNCONSUMED_ENTRIES: usize = 65_536;
const MAX_UNANSWERED_DRAINS: usize = 64;
const MAX_RECENT_READINGS: usize = 4096;
const MAX_WAITS_ENTRIES: usize = 4096;
const MAX_LIMITED_HISTORY: usize = 4096;
const MAX_CARRIER_EXCESSES: usize = 4096;
const MAX_LEDGER_EVENTS: usize = 65_536;
const MAX_ABANDONED_IDS: usize = 256;
const MAX_SINGLE_FRAME_BYTES: usize = crate::conductor_parser::MAX_HELD;
const EVENTS_KEPT: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flow {
    Leader,
    It2,
    Pane(i32),
}

impl Ord for Flow {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let key = |f: &Flow| -> (u8, i32) {
            match f {
                Flow::Leader => (0, 0),
                Flow::It2 => (1, 0),
                Flow::Pane(pid) => (2, *pid),
            }
        };
        key(self).cmp(&key(other))
    }
}

impl PartialOrd for Flow {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Flow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Flow::Leader => write!(f, "leader"),
            Flow::It2 => write!(f, "it2"),
            Flow::Pane(pid) => write!(f, "pane {pid}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowCommand {
    /// Add credit to a flow. Zero bytes is a heartbeat. Has no reply.
    Grant { flow: Flow, bytes: usize },
    /// Zero the framer's credit across every flow.
    Drain,
    /// Time a round trip across an empty path.
    Ping,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Parameters {
    pub initial_credit: usize,
    pub absolute_cap: f64,
    pub growth_divisor: f64,
    pub step_minimum: f64,
    pub grant_threshold_divisor: f64,
    pub minimum_grant_interval: f64,
    pub grant_interval_rtt_divisor: f64,
    pub minimum_target: f64,
    pub floor_time: f64,
    pub floor_minimum: f64,
    pub floor_maximum: f64,
    pub minimum_baseline_window: f64,
    pub drain_repeat: f64,
    pub heartbeat_interval: f64,
    pub heartbeat_evidence: f64,
    pub default_rtt: f64,
    pub drain_deadline_minimum: f64,
    pub drain_deadline_rtts: f64,
    pub silence_minimum: f64,
    pub silence_multiplier: f64,
    pub rate_bound_multiplier: f64,
    pub minimum_rate_interval: f64,
    pub frame_size: usize,
    pub excess_queueing_factor: f64,
    pub excess_credit_factor: f64,
    pub excess_credit_minimum: f64,
}

impl Default for Parameters {
    fn default() -> Self {
        Self {
            initial_credit: 8 * 1024,
            absolute_cap: 4.0 * 1024.0 * 1024.0,
            growth_divisor: 16.0,
            step_minimum: 4.0 * 1024.0,
            grant_threshold_divisor: 4.0,
            minimum_grant_interval: 0.020,
            grant_interval_rtt_divisor: 4.0,
            minimum_target: 0.025,
            floor_time: 0.025,
            floor_minimum: 2.0 * 1024.0,
            floor_maximum: 16.0 * 1024.0,
            minimum_baseline_window: 10.0,
            drain_repeat: 9.0,
            heartbeat_interval: 1.0,
            heartbeat_evidence: 5.0,
            default_rtt: 0.100,
            drain_deadline_minimum: 2.0,
            drain_deadline_rtts: 4.0,
            silence_minimum: 2.0,
            silence_multiplier: 4.0,
            rate_bound_multiplier: 2.0,
            minimum_rate_interval: 0.25,
            frame_size: 4096,
            excess_queueing_factor: 4.0,
            excess_credit_factor: 4.0,
            excess_credit_minimum: 64.0 * 1024.0,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Statistics {
    pub grants: u64,
    pub heartbeats: u64,
    pub drains: u64,
    pub reset_drains: u64,
    pub abandoned_drains: u64,
    pub silences: u64,
    pub valves: u64,
    pub decreases: u64,
    pub round_trip_samples: u64,
    pub cap_decreases: u64,
    pub credit_recalls: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlowEvent {
    pub time: f64,
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainSnapshot {
    Idle,
    Draining,
    Pinging,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DelayReading {
    pub bytes: usize,
    pub exempt: bool,
    pub one_way_delay: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlowStateSnapshot {
    pub flow: Flow,
    pub window: f64,
    pub outstanding: usize,
    pub backlog: usize,
    pub consumption_delay: Option<f64>,
    pub cap: Option<f64>,
    pub busy: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlowSnapshot {
    pub window: f64,
    pub outstanding: usize,
    pub granted: u64,
    pub arrived: u64,
    pub consumed: u64,
    pub floor: f64,
    pub carrier_window: Option<f64>,
    pub rtt_min: f64,
    pub target: f64,
    pub feedback_delay: f64,
    pub carrier_delay: f64,
    pub queueing_delay: Option<f64>,
    pub delay_baseline: BaselineEvaluation,
    pub corrects_for_size: bool,
    pub last_reading: Option<DelayReading>,
    pub delivery_rate: Option<f64>,
    pub baseline_window: f64,
    pub slow_start: bool,
    pub drain: DrainSnapshot,
    pub quarantined: bool,
    pub measures_to_carrier: Option<bool>,
    pub statistics: Statistics,
    pub flows: Vec<FlowStateSnapshot>,
    pub events: Vec<FlowEvent>,
}

/// What a flow control decision leaves on a conductor (`Conductor+Flow.swift`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowOffReason {
    SettingOff,
    NestedOffForTesting,
    ParentDoesNotFrame,
    WaitingForParent,
    Unsupported,
    Aborted,
}

/// Command round trip sample for the Flow Control Monitor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RoundTrip {
    pub time: f64,
    pub seconds: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BaselineParameters {
    pub bucket_sizes: [usize; 7],
    pub minimum_readings: usize,
    pub maximum_cost_per_byte: f64,
}

impl Default for BaselineParameters {
    fn default() -> Self {
        Self {
            bucket_sizes: [0, 128, 256, 512, 1024, 2048, 4096],
            minimum_readings: 1,
            maximum_cost_per_byte: 1.0 / 1024.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BaselineBucket {
    pub lower_bound: usize,
    pub upper_bound: Option<usize>,
    pub readings: usize,
    pub least_delay: Option<f64>,
    pub least_bytes: Option<usize>,
    pub on_edge: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BaselineEvaluation {
    pub buckets: Vec<BaselineBucket>,
    pub edge: Vec<(f64, f64)>,
    pub base: Option<f64>,
    maximum_cost_per_byte: f64,
}

impl BaselineEvaluation {
    pub fn correction(&self, bytes: usize) -> f64 {
        if self.edge.len() < 2 {
            return 0.0;
        }
        let x = bytes as f64;
        let slope = |i: usize| -> f64 {
            let dx = self.edge[i + 1].0 - self.edge[i].0;
            if dx > 0.0 {
                ((self.edge[i + 1].1 - self.edge[i].1) / dx).max(0.0).min(self.maximum_cost_per_byte)
            } else {
                0.0
            }
        };
        if x <= self.edge[0].0 {
            return (x - self.edge[0].0) * slope(0);
        }
        let mut cost = 0.0;
        for i in 0..(self.edge.len() - 1) {
            let end = self.edge[i + 1].0;
            if x <= end || i == self.edge.len() - 2 {
                return cost + (x - self.edge[i].0) * slope(i);
            }
            cost += (end - self.edge[i].0) * slope(i);
        }
        cost
    }

    pub fn cost_per_kilobyte(&self) -> f64 {
        (self.correction(4096) - self.correction(1024)) / 3.0
    }
}

#[derive(Clone, Debug)]
struct BaselineHalf {
    slot: i64,
    start: f64,
    readings: usize,
    least: Option<(f64, usize)>,
}

#[derive(Clone, Debug)]
pub struct FrameDelayBaseline {
    pub parameters: BaselineParameters,
    halves: [Vec<BaselineHalf>; 7],
}

impl Default for FrameDelayBaseline {
    fn default() -> Self {
        Self::new(BaselineParameters::default())
    }
}

impl FrameDelayBaseline {
    pub fn new(parameters: BaselineParameters) -> Self {
        Self {
            parameters,
            halves: Default::default(),
        }
    }

    pub fn reset(&mut self) {
        self.halves = Default::default();
    }

    fn bucket_index(&self, bytes: usize) -> usize {
        self.parameters.bucket_sizes.iter().rposition(|&b| b <= bytes).unwrap_or(0)
    }

    pub fn add(&mut self, delay: f64, bytes: usize, now: f64, window: f64) {
        if !delay.is_finite() || !now.is_finite() || !window.is_finite() {
            return;
        }
        let index = self.bucket_index(bytes);
        let half = (window / 2.0).max(0.001);
        let slot_f = (now / half).floor();
        if !slot_f.is_finite() || slot_f < i64::MIN as f64 || slot_f > i64::MAX as f64 {
            return;
        }
        let slot = slot_f as i64;
        let mut list: Vec<BaselineHalf> = self.halves[index].drain(..).filter(|h| now - h.start < window + half).collect();
        if list.last().is_none_or(|h| h.slot != slot) {
            list.push(BaselineHalf { slot, start: (slot as f64) * half, readings: 0, least: None });
        }
        if list.len() > 2 {
            let drain_n = list.len() - 2;
            list.drain(..drain_n);
        }
        if let Some(last) = list.last_mut() {
            last.readings = last.readings.saturating_add(1);
            if last.least.is_none_or(|(d, _)| delay < d) {
                last.least = Some((delay, bytes));
            }
        }
        self.halves[index] = list;
    }

    pub fn evaluate(&self, now: f64, window: f64, corrects: bool) -> BaselineEvaluation {
        let mut buckets = Vec::with_capacity(self.parameters.bucket_sizes.len());
        for (index, &lower_bound) in self.parameters.bucket_sizes.iter().enumerate() {
            let upper_bound = self.parameters.bucket_sizes.get(index + 1).map(|v| v.saturating_sub(1));
            let live: Vec<&BaselineHalf> = self.halves[index].iter().filter(|h| now - h.start < window).collect();
            let readings = live.iter().map(|h| h.readings).fold(0usize, usize::saturating_add);
            let mut least_delay: Option<f64> = None;
            let mut least_bytes: Option<usize> = None;
            for half in live {
                if let Some((d, b)) = half.least
                    && least_delay.is_none_or(|cur| d < cur)
                {
                    least_delay = Some(d);
                    least_bytes = Some(b);
                }
            }
            buckets.push(BaselineBucket { lower_bound, upper_bound, readings, least_delay, least_bytes, on_edge: false });
        }
        let mut edge: Vec<(f64, f64)> = Vec::new();
        let mut edge_buckets: Vec<usize> = Vec::new();
        if corrects {
            let candidates: Vec<usize> = (0..buckets.len())
                .filter(|&i| buckets[i].readings >= self.parameters.minimum_readings && buckets[i].least_delay.is_some())
                .collect();
            for index in candidates {
                let point = (buckets[index].least_bytes.unwrap_or(0) as f64, buckets[index].least_delay.unwrap_or(0.0));
                while edge.len() >= 2 {
                    let a = edge[edge.len() - 2];
                    let b = edge[edge.len() - 1];
                    let cross = (b.0 - a.0) * (point.1 - a.1) - (b.1 - a.1) * (point.0 - a.0);
                    if cross > 0.0 {
                        break;
                    }
                    edge.pop();
                    edge_buckets.pop();
                }
                edge.push(point);
                edge_buckets.push(index);
            }
            let mut spaced: Vec<((f64, f64), usize)> = Vec::new();
            for (point, bucket) in edge.into_iter().zip(edge_buckets.into_iter()) {
                while let Some(last) = spaced.last() {
                    if point.0 >= 2.0 * last.0.0 {
                        break;
                    }
                    if point.1 < last.0.1 {
                        spaced.pop();
                    } else {
                        break;
                    }
                }
                if spaced.last().is_some_and(|last| point.0 < 2.0 * last.0.0) {
                    continue;
                }
                spaced.push((point, bucket));
            }
            edge = spaced.iter().map(|(p, _)| *p).collect();
            edge_buckets = spaced.iter().map(|(_, b)| *b).collect();
            if let (Some(first), Some(last)) = (edge.first(), edge.last())
                && last.0 - first.0 < last.0 / 2.0
            {
                edge.clear();
                edge_buckets.clear();
            }
        }
        for &index in &edge_buckets {
            buckets[index].on_edge = true;
        }
        let mut evaluation = BaselineEvaluation {
            buckets,
            edge,
            base: None,
            maximum_cost_per_byte: self.parameters.maximum_cost_per_byte,
        };
        let counted: Vec<usize> = if evaluation.edge.is_empty() { (0..evaluation.buckets.len()).collect() } else { edge_buckets };
        evaluation.base = counted
            .into_iter()
            .filter_map(|index| {
                let d = evaluation.buckets[index].least_delay?;
                let b = evaluation.buckets[index].least_bytes?;
                Some(d - evaluation.correction(b))
            })
            .fold(None, |acc, v| Some(acc.map_or(v, |m| m.min(v))));
        evaluation
    }
}

#[derive(Clone, Debug)]
struct WindowedExtreme {
    keeps_minimum: bool,
    current: Option<f64>,
    current_start: Option<f64>,
    previous: Option<f64>,
    previous_start: Option<f64>,
}

impl WindowedExtreme {
    fn new(keeps_minimum: bool) -> Self {
        Self {
            keeps_minimum,
            current: None,
            current_start: None,
            previous: None,
            previous_start: None,
        }
    }

    fn reset(&mut self) {
        self.current = None;
        self.current_start = None;
        self.previous = None;
        self.previous_start = None;
    }

    fn add(&mut self, value: f64, now: f64, window: f64) {
        if !value.is_finite() || !now.is_finite() || !window.is_finite() {
            return;
        }
        self.rotate(now, window);
        self.current = Some(self.better(self.current, value));
    }

    fn value(&mut self, now: f64, window: f64) -> Option<f64> {
        if !now.is_finite() || !window.is_finite() {
            return self.current;
        }
        self.rotate(now, window);
        if let (Some(previous), Some(previous_start)) = (self.previous, self.previous_start)
            && now - previous_start <= window
        {
            return Some(self.better(self.current, previous));
        }
        self.current
    }

    fn rotate(&mut self, now: f64, window: f64) {
        let Some(start) = self.current_start else {
            self.current_start = Some(now);
            return;
        };
        if now - start >= (window / 2.0).max(0.001) {
            self.previous = self.current;
            self.previous_start = Some(start);
            self.current = None;
            self.current_start = Some(now);
        }
    }

    fn better(&self, a: Option<f64>, b: f64) -> f64 {
        match a {
            Some(a) if self.keeps_minimum => a.min(b),
            Some(a) => a.max(b),
            None => b,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum DrainState {
    Idle,
    Draining,
    Pinging,
}

#[derive(Clone, Copy, Debug)]
struct Unconsumed {
    time: f64,
    bytes: usize,
    exempt: bool,
}

#[derive(Clone, Debug)]
struct FlowState {
    granted: u64,
    arrived: u64,
    consumed: u64,
    window: f64,
    last_limited_arrival: f64,
    last_arrival: f64,
    busy: bool,
    unconsumed: VecDeque<Unconsumed>,
    waits: VecDeque<(f64, f64)>,
    cap: Option<f64>,
    last_cap_decrease: f64,
}

impl FlowState {
    fn new(window: f64) -> Self {
        Self {
            granted: 0,
            arrived: 0,
            consumed: 0,
            window,
            last_limited_arrival: f64::NEG_INFINITY,
            last_arrival: f64::NEG_INFINITY,
            busy: false,
            unconsumed: VecDeque::new(),
            waits: VecDeque::new(),
            cap: None,
            last_cap_decrease: f64::NEG_INFINITY,
        }
    }

    fn outstanding(&self) -> usize {
        usize::try_from(self.granted.saturating_sub(self.consumed)).unwrap_or(usize::MAX)
    }

    fn backlog(&self) -> usize {
        usize::try_from(self.arrived.saturating_sub(self.consumed)).unwrap_or(usize::MAX)
    }
}

#[derive(Clone, Debug)]
pub struct FramerFlowController {
    pub parameters: Parameters,
    statistics: Statistics,
    window: f64,
    flows: BTreeMap<Flow, FlowState>,
    ended_flows: VecDeque<Flow>,
    ended_set: HashSet<Flow>,
    delays: FrameDelayBaseline,
    round_trip: WindowedExtreme,
    rate: WindowedExtreme,
    last_round_trip: f64,
    last_rate: Option<f64>,
    last_reading: Option<DelayReading>,
    events: Vec<FlowEvent>,
    recent: VecDeque<(f64, f64, usize)>,
    pub carrier_window: Option<f64>,
    measures_to_carrier: Option<bool>,
    carrier_base: WindowedExtreme,
    carrier_delay: f64,
    carrier_excesses: VecDeque<(f64, f64)>,
    slow_start: bool,
    last_doubling: f64,
    last_tick: f64,
    last_arrival: f64,
    last_arrival_was_limited: bool,
    last_limited_arrival: f64,
    last_decrease: f64,
    last_grant: f64,
    rate_start: Option<f64>,
    rate_bytes: u64,
    rate_was_limited: bool,
    drain_state: DrainState,
    drain_is_reset: bool,
    drain_sent_at: f64,
    window_before_drain: f64,
    busy_before_drain: HashSet<Flow>,
    unanswered_drains: VecDeque<BTreeMap<Flow, u64>>,
    last_drain_end: f64,
    last_drain_length: f64,
    limited_history: VecDeque<(f64, f64)>,
    quarantined: bool,
    quarantine_end: f64,
}

impl FramerFlowController {
    pub fn new(now: f64, recovering: bool, parameters: Parameters, out: &mut Vec<FlowCommand>) -> Self {
        let window = parameters.initial_credit as f64;
        let mut flows = BTreeMap::new();
        flows.insert(Flow::Leader, FlowState::new(window));
        let last_round_trip = parameters.default_rtt.max(0.001);
        let mut c = Self {
            parameters,
            statistics: Statistics::default(),
            window,
            flows,
            ended_flows: VecDeque::new(),
            ended_set: HashSet::new(),
            delays: FrameDelayBaseline::default(),
            round_trip: WindowedExtreme::new(true),
            rate: WindowedExtreme::new(false),
            last_round_trip,
            last_rate: None,
            last_reading: None,
            events: Vec::new(),
            recent: VecDeque::new(),
            carrier_window: None,
            measures_to_carrier: None,
            carrier_base: WindowedExtreme::new(true),
            carrier_delay: 0.0,
            carrier_excesses: VecDeque::new(),
            slow_start: true,
            last_doubling: now,
            last_tick: now,
            last_arrival: now,
            last_arrival_was_limited: false,
            last_limited_arrival: f64::NEG_INFINITY,
            last_decrease: f64::NEG_INFINITY,
            last_grant: now,
            rate_start: None,
            rate_bytes: 0,
            rate_was_limited: false,
            drain_state: DrainState::Idle,
            drain_is_reset: false,
            drain_sent_at: 0.0,
            window_before_drain: window,
            busy_before_drain: HashSet::new(),
            unanswered_drains: VecDeque::new(),
            last_drain_end: now,
            last_drain_length: last_round_trip,
            limited_history: VecDeque::new(),
            quarantined: false,
            quarantine_end: f64::NEG_INFINITY,
        };
        if recovering {
            c.begin_drain(now, true, false, out);
        } else if let Some(leader) = c.flows.get_mut(&Flow::Leader) {
            leader.granted = c.parameters.initial_credit as u64;
        }
        c
    }

    pub fn window(&self) -> f64 {
        self.window
    }

    pub fn window_of(&self, flow: Flow) -> Option<f64> {
        self.flows.get(&flow).map(|s| s.window)
    }

    pub fn outstanding_of(&self, flow: Flow) -> Option<usize> {
        self.flows.get(&flow).map(FlowState::outstanding)
    }

    pub fn granted_to(&self, flow: Flow) -> Option<u64> {
        self.flows.get(&flow).map(|s| s.granted)
    }

    pub fn backlog_of(&self, flow: Flow) -> Option<usize> {
        self.flows.get(&flow).map(FlowState::backlog)
    }

    pub fn granted(&self) -> u64 {
        self.flows.values().fold(0u64, |acc, s| acc.saturating_add(s.granted))
    }

    pub fn arrived(&self) -> u64 {
        self.flows.values().fold(0u64, |acc, s| acc.saturating_add(s.arrived))
    }

    pub fn consumed(&self) -> u64 {
        self.flows.values().fold(0u64, |acc, s| acc.saturating_add(s.consumed))
    }

    pub fn outstanding(&self) -> usize {
        usize::try_from(self.granted().saturating_sub(self.consumed())).unwrap_or(usize::MAX)
    }

    pub fn is_draining(&self) -> bool {
        !matches!(self.drain_state, DrainState::Idle)
    }

    pub fn quarantined(&self) -> bool {
        self.quarantined
    }

    pub fn statistics(&self) -> &Statistics {
        &self.statistics
    }

    pub fn events(&self) -> &[FlowEvent] {
        &self.events
    }

    fn baseline_window(&self) -> f64 {
        self.parameters.minimum_baseline_window.max(2.0 * (self.parameters.drain_repeat + 1.0) * self.last_drain_length)
    }

    fn rtt_min(&mut self, now: f64) -> f64 {
        let w = self.baseline_window();
        self.round_trip.value(now, w).unwrap_or(self.last_round_trip).max(0.001)
    }

    fn rtt_min_peek(&self, now: f64) -> f64 {
        let mut copy = self.round_trip.clone();
        copy.value(now, self.baseline_window()).unwrap_or(self.last_round_trip).max(0.001)
    }

    pub fn target(&mut self, now: f64) -> f64 {
        self.parameters.minimum_target.max(self.rtt_min(now))
    }

    fn target_peek(&self, now: f64) -> f64 {
        self.parameters.minimum_target.max(self.rtt_min_peek(now))
    }

    pub fn feedback_delay(&mut self, now: f64) -> f64 {
        (self.rtt_min(now) + self.carrier_delay).max(0.001)
    }

    fn feedback_delay_peek(&self, now: f64) -> f64 {
        (self.rtt_min_peek(now) + self.carrier_delay).max(0.001)
    }

    pub fn delivery_rate(&mut self, now: f64) -> Option<f64> {
        let w = self.baseline_window();
        self.rate.value(now, w).or(self.last_rate)
    }

    fn delivery_rate_peek(&self, now: f64) -> Option<f64> {
        let mut copy = self.rate.clone();
        copy.value(now, self.baseline_window()).or(self.last_rate)
    }

    pub fn floor(&mut self, now: f64) -> f64 {
        let Some(rate) = self.delivery_rate(now) else {
            return self.parameters.initial_credit as f64;
        };
        (rate * self.parameters.floor_time).max(self.parameters.floor_minimum).min(self.parameters.floor_maximum)
    }

    fn floor_peek(&self, now: f64) -> f64 {
        let Some(rate) = self.delivery_rate_peek(now) else {
            return self.parameters.initial_credit as f64;
        };
        (rate * self.parameters.floor_time).max(self.parameters.floor_minimum).min(self.parameters.floor_maximum)
    }

    pub fn tick_interval(&mut self, now: f64) -> f64 {
        self.parameters.minimum_grant_interval.max(self.rtt_min(now) / self.parameters.grant_interval_rtt_divisor)
    }

    fn tick_interval_peek(&self, now: f64) -> f64 {
        self.parameters.minimum_grant_interval.max(self.rtt_min_peek(now) / self.parameters.grant_interval_rtt_divisor)
    }

    fn corrects_for_size(&self) -> bool {
        self.measures_to_carrier != Some(true)
    }

    pub fn queueing_delay(&mut self, now: f64) -> Option<f64> {
        let rtt = self.rtt_min(now);
        let busy_h = self.busy_horizon(now);
        let bw = self.baseline_window();
        let horizon = now - rtt;
        let last = self.recent.back().copied();
        let last_round: Vec<(f64, f64, usize)> = self.recent.iter().copied().filter(|(t, _, _)| *t >= horizon).collect();
        let readings = if !last_round.is_empty() {
            last_round
        } else if let Some(last) = last
            && last.0 >= now - busy_h
        {
            vec![last]
        } else {
            Vec::new()
        };
        if let Some(last) = last {
            let keep_from = horizon.min(last.0);
            while self.recent.front().is_some_and(|(t, _, _)| *t < keep_from) {
                self.recent.pop_front();
            }
        }
        let baseline = self.delays.evaluate(now, bw, self.corrects_for_size());
        let base = baseline.base?;
        let least = readings.into_iter().map(|(_, d, b)| d - baseline.correction(b)).fold(None, |acc: Option<f64>, v| Some(acc.map_or(v, |m| m.min(v))))?;
        Some((least - base).max(0.0))
    }

    fn queueing_delay_peek(&self, now: f64) -> Option<f64> {
        let rtt = self.rtt_min_peek(now);
        let busy_h = self.busy_horizon_peek(now);
        let bw = self.baseline_window();
        let horizon = now - rtt;
        let last = self.recent.back().copied();
        let last_round: Vec<(f64, f64, usize)> = self.recent.iter().copied().filter(|(t, _, _)| *t >= horizon).collect();
        let readings = if !last_round.is_empty() {
            last_round
        } else if let Some(last) = last
            && last.0 >= now - busy_h
        {
            vec![last]
        } else {
            Vec::new()
        };
        let baseline = self.delays.evaluate(now, bw, self.corrects_for_size());
        let base = baseline.base?;
        let least = readings.into_iter().map(|(_, d, b)| d - baseline.correction(b)).fold(None, |acc: Option<f64>, v| Some(acc.map_or(v, |m| m.min(v))))?;
        Some((least - base).max(0.0))
    }

    pub fn consumption_delay(&mut self, flow: Flow, now: f64) -> Option<f64> {
        let horizon = now - self.rtt_min(now);
        let state = self.flows.get_mut(&flow)?;
        while state.waits.front().is_some_and(|(t, _)| *t < horizon) {
            state.waits.pop_front();
        }
        if let Some((_, least)) = state.waits.iter().find(|(t, _)| *t >= horizon) {
            return Some(*least);
        }
        state.unconsumed.front().map(|u| (now - u.time).max(0.0))
    }

    fn consumption_delay_peek(&self, flow: Flow, now: f64) -> Option<f64> {
        let horizon = now - self.rtt_min_peek(now);
        let state = self.flows.get(&flow)?;
        if let Some((_, least)) = state.waits.iter().find(|(t, _)| *t >= horizon) {
            return Some(*least);
        }
        state.unconsumed.front().map(|u| (now - u.time).max(0.0))
    }

    pub fn snapshot(&self, now: f64) -> FlowSnapshot {
        let drain = match self.drain_state {
            DrainState::Idle => DrainSnapshot::Idle,
            DrainState::Draining => DrainSnapshot::Draining,
            DrainState::Pinging => DrainSnapshot::Pinging,
        };
        let flows = self
            .flows
            .iter()
            .map(|(flow, state)| FlowStateSnapshot {
                flow: *flow,
                window: state.window,
                outstanding: state.outstanding(),
                backlog: state.backlog(),
                consumption_delay: self.consumption_delay_peek(*flow, now),
                cap: state.cap,
                busy: state.busy,
            })
            .collect();
        FlowSnapshot {
            window: self.window,
            outstanding: self.outstanding(),
            granted: self.granted(),
            arrived: self.arrived(),
            consumed: self.consumed(),
            floor: self.floor_peek(now),
            carrier_window: self.carrier_window,
            rtt_min: self.rtt_min_peek(now),
            target: self.target_peek(now),
            feedback_delay: self.feedback_delay_peek(now),
            carrier_delay: self.carrier_delay,
            queueing_delay: self.queueing_delay_peek(now),
            delay_baseline: self.delays.evaluate(now, self.baseline_window(), self.corrects_for_size()),
            corrects_for_size: self.corrects_for_size(),
            last_reading: self.last_reading.clone(),
            delivery_rate: self.delivery_rate_peek(now),
            baseline_window: self.baseline_window(),
            slow_start: self.slow_start,
            drain,
            quarantined: self.quarantined,
            measures_to_carrier: self.measures_to_carrier,
            statistics: self.statistics.clone(),
            flows,
            events: self.events.clone(),
        }
    }

    pub fn wants_ticks(&self, now: f64) -> bool {
        if self.is_draining() || now - self.last_arrival <= self.parameters.heartbeat_evidence {
            return true;
        }
        self.flows.values().any(|state| {
            if state.arrived != state.consumed {
                return true;
            }
            let top_up = state.window - state.outstanding() as f64;
            top_up > 0.0 && top_up >= state.window / self.parameters.grant_threshold_divisor
        })
    }

    pub fn flow_did_start(&mut self, flow: Flow, now: f64, out: &mut Vec<FlowCommand>) {
        if self.ended_set.remove(&flow) {
            self.ended_flows.retain(|f| *f != flow);
        }
        if self.flows.contains_key(&flow) || self.flows.len() >= MAX_FLOWS {
            return;
        }
        let floor = self.floor(now);
        self.flows.insert(flow, FlowState::new(floor));
        if !self.is_draining() {
            self.distribute(now, 0.0);
            self.top_up(flow, now, false, out);
        }
    }

    pub fn flow_did_end(&mut self, flow: Flow) {
        if flow == Flow::Leader {
            return;
        }
        self.flows.remove(&flow);
        if self.ended_set.insert(flow) {
            if self.ended_flows.len() >= MAX_ENDED_FLOWS
                && let Some(evicted) = self.ended_flows.pop_front()
            {
                self.ended_set.remove(&evicted);
            }
            self.ended_flows.push_back(flow);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn frame_did_arrive(&mut self, now: f64, flow: Flow, send_ms: i64, bytes: usize, limited: bool, exempt: bool, carrier_ms: Option<i64>, out: &mut Vec<FlowCommand>) {
        if !now.is_finite() || self.ended_set.contains(&flow) {
            return;
        }
        let bytes = bytes.min(MAX_SINGLE_FRAME_BYTES);
        if !self.flows.contains_key(&flow) {
            if matches!(flow, Flow::Pane(_)) || self.flows.len() >= MAX_FLOWS {
                return;
            }
            let floor = self.floor(now);
            self.flows.insert(flow, FlowState::new(floor));
        }
        if let Some(state) = self.flows.get_mut(&flow) {
            if !exempt {
                state.arrived = state.arrived.saturating_add(bytes as u64);
            }
            if state.unconsumed.len() >= MAX_UNCONSUMED_ENTRIES
                && let Some(oldest) = state.unconsumed.pop_front()
            {
                // Bound memory while preserving accounting so credit cannot deadlock.
                if !oldest.exempt {
                    state.consumed = state.consumed.saturating_add(oldest.bytes as u64);
                }
            }
            state.unconsumed.push_back(Unconsumed { time: now, bytes, exempt });
            state.last_arrival = now;
            if limited {
                state.last_limited_arrival = now;
            }
        }
        let silence = now - self.last_arrival;
        let was_flooding = self.last_arrival_was_limited;
        self.last_arrival = now;
        self.last_arrival_was_limited = limited;
        if limited {
            self.last_limited_arrival = now;
        }
        if self.quarantined {
            return;
        }
        let silence_thresh = self.silence_threshold(now);
        if matches!(self.drain_state, DrainState::Idle) && silence > silence_thresh && was_flooding {
            self.statistics.silences += 1;
            self.reset(now, &format!("No frame for {silence:.2} s after window-limited ones (threshold {silence_thresh:.2} s)"), out);
            return;
        }
        if let Some(rate_start) = self.rate_start {
            if !exempt {
                self.rate_bytes = self.rate_bytes.saturating_add(bytes as u64);
            }
            if limited {
                self.rate_was_limited = true;
            }
            let min_span = self.rtt_min(now).max(self.parameters.minimum_rate_interval);
            if now - rate_start >= min_span {
                self.take_rate_sample(now, rate_start);
            }
        } else {
            self.rate_start = Some(now);
        }
        let received = carrier_ms.map(|ms| (ms as f64) / 1000.0).unwrap_or(now);
        let carried = carrier_ms.is_some();
        if let Some(prev_carried) = self.measures_to_carrier
            && prev_carried != carried
        {
            self.measures_to_carrier = Some(carried);
            let reason = if carried { "Delays are now measured to the carrying frame" } else { "Delays are now measured on arrival" };
            self.reset(now, reason, out);
            return;
        }
        self.measures_to_carrier = Some(carried);
        if carrier_ms.is_some() {
            let lag = now - received;
            let bw = self.baseline_window();
            self.carrier_base.add(lag, now, bw);
            let base = self.carrier_base.value(now, bw).unwrap_or(lag);
            let excess = (lag - base).max(0.0);
            let horizon = now - 2.0 * self.rtt_min(now);
            while self.carrier_excesses.front().is_some_and(|(t, _)| *t < horizon) {
                self.carrier_excesses.pop_front();
            }
            if self.carrier_excesses.len() >= MAX_CARRIER_EXCESSES {
                self.carrier_excesses.pop_front();
            }
            self.carrier_excesses.push_back((now, excess));
            self.carrier_delay = self.carrier_excesses.iter().map(|(_, e)| *e).fold(excess, f64::max);
        }
        let owd = received - (send_ms as f64) / 1000.0;
        if owd.is_finite() {
            self.last_reading = Some(DelayReading { bytes, exempt, one_way_delay: owd });
            let bw = self.baseline_window();
            self.delays.add(owd, bytes, now, bw);
            while self.recent.front().is_some_and(|(t, _, _)| *t < now - bw) {
                self.recent.pop_front();
            }
            if self.recent.len() >= MAX_RECENT_READINGS {
                self.recent.pop_front();
            }
            self.recent.push_back((now, owd, bytes));
        }
    }

    pub fn flow_did_consume(&mut self, flow: Flow, bytes: usize, now: f64) {
        let Some(state) = self.flows.get_mut(&flow) else {
            return;
        };
        let mut remaining = bytes;
        let mut oldest: Option<f64> = None;
        while remaining > 0 {
            let Some(head) = state.unconsumed.front_mut() else {
                break;
            };
            oldest = oldest.or(Some(head.time));
            let taken = head.bytes.min(remaining);
            remaining -= taken;
            if !head.exempt {
                state.consumed = state.consumed.saturating_add(taken as u64);
            }
            head.bytes -= taken;
            if head.bytes == 0 {
                state.unconsumed.pop_front();
            }
        }
        if let Some(oldest) = oldest {
            let wait = (now - oldest).max(0.0);
            while state.waits.back().is_some_and(|(_, w)| *w >= wait) {
                state.waits.pop_back();
            }
            if state.waits.len() >= MAX_WAITS_ENTRIES {
                state.waits.pop_front();
            }
            state.waits.push_back((now, wait));
        }
    }

    pub fn round_trip_did_complete(&mut self, sent_at: f64, now: f64) {
        if self.quarantined || sent_at < self.quarantine_end || !sent_at.is_finite() || !now.is_finite() {
            return;
        }
        self.take_round_trip_sample(now - sent_at, now);
    }

    pub fn drain_did_reply(&mut self, now: f64, out: &mut Vec<FlowCommand>) {
        let Some(granted_when_sent) = self.unanswered_drains.pop_front() else {
            return;
        };
        self.record(&format!("Drain replied after {:.2} s", (now - self.drain_sent_at).max(0.0)), now);
        let keys: Vec<Flow> = self.flows.keys().copied().collect();
        for flow in keys {
            let (arrived, old_granted) = {
                let state = &self.flows[&flow];
                (state.arrived, state.granted)
            };
            let sent_granted = granted_when_sent.get(&flow).copied().unwrap_or(0);
            let delta_since_sent = old_granted.saturating_sub(sent_granted);
            let corrected = arrived.saturating_add(delta_since_sent);
            if let Some(state) = self.flows.get_mut(&flow) {
                state.granted = corrected;
            }
            let shift = corrected as i128 - old_granted as i128;
            for drain in &mut self.unanswered_drains {
                if let Some(entry) = drain.get_mut(&flow) {
                    let next = (*entry as i128 + shift).clamp(0, u64::MAX as i128) as u64;
                    *entry = next;
                }
            }
        }
        if matches!(self.drain_state, DrainState::Draining) && self.unanswered_drains.is_empty() {
            self.send_ping(out);
        }
    }

    pub fn ping_did_reply(&mut self, round_trip: f64, now: f64, out: &mut Vec<FlowCommand>) {
        if !matches!(self.drain_state, DrainState::Pinging) {
            self.round_trip_did_complete(now - round_trip, now);
            return;
        }
        let rtt = round_trip.max(0.0);
        self.record(&format!("Ping replied in {rtt:.3} s"), now);
        self.quarantined = false;
        self.quarantine_end = now;
        self.take_round_trip_sample(rtt, now);
        self.end_drain(now, out);
    }

    pub fn valve_did_open(&mut self, now: f64, out: &mut Vec<FlowCommand>) {
        self.statistics.valves += 1;
        self.record("The framer's safety valve opened", now);
        if matches!(self.drain_state, DrainState::Idle) {
            self.begin_drain(now, false, true, out);
        }
    }

    pub fn reset(&mut self, now: f64, reason: &str, out: &mut Vec<FlowCommand>) {
        let suffix = if self.is_draining() { " (during a drain)" } else { "" };
        self.record(&format!("{reason}: reset{suffix}"), now);
        self.delays.reset();
        self.recent.clear();
        self.carrier_base.reset();
        self.carrier_delay = 0.0;
        self.carrier_excesses.clear();
        self.rate_bytes = 0;
        self.rate_start = None;
        self.rate_was_limited = false;
        self.last_arrival_was_limited = false;
        if matches!(self.drain_state, DrainState::Idle) {
            self.begin_drain(now, true, true, out);
        } else {
            self.drain_is_reset = true;
            self.quarantined = true;
        }
    }

    pub fn tick(&mut self, now: f64, out: &mut Vec<FlowCommand>) {
        if !now.is_finite() {
            return;
        }
        let rtt = self.rtt_min(now);
        let elapsed = (now - self.last_tick).clamp(0.0, rtt);
        self.last_tick = now;
        let window_limited = now - self.last_limited_arrival <= self.active_horizon(now);
        let bw = self.baseline_window();
        while self.limited_history.front().is_some_and(|(t, _)| *t < now - bw) {
            self.limited_history.pop_front();
        }
        if self.limited_history.len() >= MAX_LIMITED_HISTORY {
            self.limited_history.pop_front();
        }
        self.limited_history.push_back((now, if window_limited { elapsed } else { 0.0 }));
        if self.is_draining() {
            self.check_drain_deadline(now, out);
            return;
        }
        self.adjust_window(now, elapsed, window_limited);
        if !self.quarantined && self.credit_is_excessive(now) {
            self.statistics.credit_recalls += 1;
            self.begin_drain(now, false, true, out);
            return;
        }
        if !self.quarantined && self.drain_is_due(now) {
            self.begin_drain(now, false, true, out);
            return;
        }
        self.distribute(now, elapsed);
        let mut granted = false;
        let keys: Vec<Flow> = self.flows.keys().copied().collect();
        for flow in keys {
            granted = self.top_up(flow, now, false, out) || granted;
        }
        if !granted && self.heartbeat_is_due(now) {
            self.statistics.heartbeats += 1;
            self.grant(Flow::Leader, 0, now, out);
        }
    }

    fn record(&mut self, description: &str, now: f64) {
        self.events.push(FlowEvent { time: now, description: description.to_string() });
        if self.events.len() > EVENTS_KEPT {
            let extra = self.events.len() - EVENTS_KEPT;
            self.events.drain(..extra);
        }
    }

    fn active_horizon(&mut self, now: f64) -> f64 {
        self.rtt_min(now).max(2.0 * self.tick_interval(now))
    }

    fn active_horizon_peek(&self, now: f64) -> f64 {
        self.rtt_min_peek(now).max(2.0 * self.tick_interval_peek(now))
    }

    fn busy_horizon(&mut self, now: f64) -> f64 {
        let busy = self.flows.values().filter(|s| s.busy).count().max(1);
        let frames = self.delivery_rate(now).filter(|r| *r > 0.0).map(|r| 2.0 * ((busy * self.parameters.frame_size) as f64) / r).unwrap_or(0.0);
        self.active_horizon(now).max(self.rtt_min(now) + self.target(now)) + frames
    }

    fn busy_horizon_peek(&self, now: f64) -> f64 {
        let busy = self.flows.values().filter(|s| s.busy).count().max(1);
        let frames = self.delivery_rate_peek(now).filter(|r| *r > 0.0).map(|r| 2.0 * ((busy * self.parameters.frame_size) as f64) / r).unwrap_or(0.0);
        self.active_horizon_peek(now).max(self.rtt_min_peek(now) + self.target_peek(now)) + frames
    }

    fn top_up(&mut self, flow: Flow, now: f64, force: bool, out: &mut Vec<FlowCommand>) -> bool {
        let Some(state) = self.flows.get(&flow) else {
            return false;
        };
        let top_up = state.window - state.outstanding() as f64;
        if !top_up.is_finite() || top_up <= 0.0 {
            return false;
        }
        if !force && top_up < state.window / self.parameters.grant_threshold_divisor {
            return false;
        }
        let max_grant = self.parameters.absolute_cap.max(0.0);
        let grant_bytes = (top_up.min(max_grant)) as usize;
        if grant_bytes == 0 {
            return false;
        }
        self.grant(flow, grant_bytes, now, out);
        true
    }

    fn distribute(&mut self, now: f64, elapsed: f64) {
        let floor = self.floor(now);
        let horizon = self.busy_horizon(now);
        let keys: Vec<Flow> = self.flows.keys().copied().collect();
        for flow in &keys {
            self.adjust_cap(*flow, now, elapsed, horizon, floor);
        }
        for flow in &keys {
            if let Some(state) = self.flows.get_mut(flow) {
                state.busy = now - state.last_limited_arrival <= horizon || (state.busy && now - state.last_arrival <= horizon);
            }
        }
        let mut active: Vec<Flow> = keys.iter().copied().filter(|f| self.flows[f].busy).collect();
        if active.is_empty() {
            active = keys.clone();
        }
        let mut pool = self.window;
        for flow in &keys {
            if !active.contains(flow)
                && let Some(state) = self.flows.get_mut(flow)
            {
                state.window = floor;
            }
        }
        active.sort_by(|a, b| {
            let ca = self.flows[a].cap.unwrap_or(f64::INFINITY);
            let cb = self.flows[b].cap.unwrap_or(f64::INFINITY);
            ca.total_cmp(&cb)
        });
        let mut idx = 0;
        while idx < active.len() {
            let remaining_count = (active.len() - idx) as f64;
            let share = pool / remaining_count;
            let flow = active[idx];
            let Some(cap) = self.flows[&flow].cap else {
                break;
            };
            if cap >= share {
                break;
            }
            let capped = floor.max(cap);
            if let Some(state) = self.flows.get_mut(&flow) {
                state.window = capped;
            }
            pool = (pool - capped).max(0.0);
            idx += 1;
        }
        let remaining_count = (active.len() - idx) as f64;
        if remaining_count > 0.0 {
            let each = floor.max(pool / remaining_count);
            for &flow in &active[idx..] {
                if let Some(state) = self.flows.get_mut(&flow) {
                    state.window = each;
                }
            }
        }
    }

    fn adjust_cap(&mut self, flow: Flow, now: f64, elapsed: f64, horizon: f64, floor: f64) {
        let Some(delay) = self.consumption_delay(flow, now) else {
            return;
        };
        let rtt = self.rtt_min(now);
        let target = self.target(now);
        let Some(state) = self.flows.get_mut(&flow) else {
            return;
        };
        if delay > target {
            if now - state.last_cap_decrease >= rtt {
                let current = state.cap.unwrap_or(state.window).min(state.window);
                let factor = (delay / target - 1.0).clamp(0.0, 0.5);
                state.cap = Some(floor.max(current * (1.0 - factor)));
                state.last_cap_decrease = now;
                self.statistics.cap_decreases += 1;
            }
        } else if let Some(cap) = state.cap
            && now - state.last_limited_arrival <= horizon
        {
            let step = self.parameters.step_minimum.max(cap / self.parameters.growth_divisor);
            let grown = cap + step * (elapsed / rtt);
            state.cap = if grown >= self.window { None } else { Some(grown) };
        }
    }

    fn silence_threshold(&mut self, now: f64) -> f64 {
        self.parameters.silence_minimum.max(self.parameters.silence_multiplier * (self.rtt_min(now) + self.target(now)))
    }

    fn adjust_window(&mut self, now: f64, elapsed: f64, window_limited: bool) {
        let rtt = self.feedback_delay(now);
        let target = self.target(now);
        let bw = self.baseline_window();
        if !self.slow_start && now - self.last_arrival > bw {
            self.record("Idle longer than L: slow start again", now);
            self.slow_start = true;
            self.last_doubling = now;
        }
        if let Some(dq) = self.queueing_delay(now) {
            if self.slow_start {
                if dq > target / 2.0 {
                    self.slow_start = false;
                } else if window_limited && now - self.last_doubling >= rtt {
                    self.window *= 2.0;
                    self.last_doubling = now;
                }
            }
            if !self.slow_start {
                if dq < target {
                    if window_limited {
                        let step = self.parameters.step_minimum.max(self.window / self.parameters.growth_divisor);
                        self.window += step * (elapsed / rtt);
                    }
                } else if dq > target && now - self.last_decrease >= rtt {
                    let factor = (dq / target - 1.0).clamp(0.0, 0.5);
                    self.window *= 1.0 - factor;
                    self.last_decrease = now;
                    self.statistics.decreases += 1;
                }
            }
        }
        self.clamp_window(now);
    }

    fn clamp_window(&mut self, now: f64) {
        let mut upper = self.parameters.absolute_cap;
        if let Some(rate) = self.delivery_rate(now) {
            let rtt = self.rtt_min(now);
            let target = self.target(now);
            upper = upper.min(self.parameters.rate_bound_multiplier * rate * (rtt + target));
        }
        if let Some(carrier_window) = self.carrier_window {
            let rate = self.delivery_rate(now).unwrap_or(0.0);
            let target = self.target(now);
            upper = upper.min(carrier_window + rate * target);
        }
        let floor = self.floor(now);
        if !self.window.is_finite() {
            self.window = floor;
        }
        self.window = self.window.min(upper).max(floor);
    }

    fn heartbeat_is_due(&self, now: f64) -> bool {
        if (self.outstanding() as f64) < self.window / 2.0 || now - self.last_grant < self.parameters.heartbeat_interval {
            return false;
        }
        let backlog = self.arrived().saturating_sub(self.consumed()) as f64;
        now - self.last_limited_arrival <= self.parameters.heartbeat_evidence || backlog >= self.window / 4.0
    }

    fn credit_is_excessive(&mut self, now: f64) -> bool {
        let not_arrived = self.granted().saturating_sub(self.arrived()) as f64;
        if not_arrived <= self.parameters.excess_credit_factor * self.window || not_arrived - self.window < self.parameters.excess_credit_minimum {
            return false;
        }
        let Some(dq) = self.queueing_delay(now) else {
            return false;
        };
        let target = self.target(now);
        if dq <= self.parameters.excess_queueing_factor * target {
            return false;
        }
        self.record(
            &format!(
                "Queueing {:.0} ms against a target of {:.0} ms, with {:.0} KB not arrived for a window of {:.0} KB: drain to take back credit",
                dq * 1000.0,
                target * 1000.0,
                not_arrived / 1024.0,
                self.window / 1024.0
            ),
            now,
        );
        true
    }

    fn drain_is_due(&self, now: f64) -> bool {
        let since = now - self.last_drain_end;
        if since <= 0.0 || since < self.parameters.drain_repeat * self.last_drain_length {
            return false;
        }
        let span = since.min(self.baseline_window());
        let limited: f64 = self.limited_history.iter().map(|(_, s)| *s).sum();
        limited > 0.5 * span
    }

    fn grant(&mut self, flow: Flow, bytes: usize, now: f64, out: &mut Vec<FlowCommand>) {
        let bytes = bytes.min(self.parameters.absolute_cap as usize);
        if let Some(state) = self.flows.get_mut(&flow) {
            state.granted = state.granted.saturating_add(bytes as u64);
        }
        self.last_grant = now;
        self.statistics.grants += 1;
        out.push(FlowCommand::Grant { flow, bytes });
    }

    fn take_round_trip_sample(&mut self, seconds: f64, now: f64) {
        if !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        self.statistics.round_trip_samples += 1;
        let bw = self.baseline_window();
        self.round_trip.add(seconds, now, bw);
        self.last_round_trip = self.rtt_min(now);
    }

    fn take_rate_sample(&mut self, now: f64, since: f64) {
        let elapsed = now - since;
        if elapsed > 0.0 {
            let sample = (self.rate_bytes as f64) / elapsed;
            let estimate = self.delivery_rate(now);
            if sample.is_finite() && sample > 0.0 && (self.rate_was_limited || estimate.is_some_and(|e| sample > e)) {
                let bw = self.baseline_window();
                self.rate.add(sample, now, bw);
                self.last_rate = self.delivery_rate(now);
            }
        }
        self.rate_start = Some(now);
        self.rate_bytes = 0;
        self.rate_was_limited = false;
    }

    fn begin_drain(&mut self, now: f64, reset: bool, send_command: bool, out: &mut Vec<FlowCommand>) {
        self.statistics.drains += 1;
        if reset {
            self.statistics.reset_drains += 1;
            self.quarantined = true;
        }
        self.record(
            if reset { "Reset drain began: no samples until it completes, which has no deadline" } else { "Drain began" },
            now,
        );
        self.drain_state = DrainState::Draining;
        self.drain_is_reset = reset;
        self.drain_sent_at = now;
        self.window_before_drain = self.window;
        self.busy_before_drain = self.flows.iter().filter_map(|(f, s)| s.busy.then_some(*f)).collect();
        if self.unanswered_drains.len() >= MAX_UNANSWERED_DRAINS {
            self.unanswered_drains.pop_front();
        }
        self.unanswered_drains.push_back(self.flows.iter().map(|(f, s)| (*f, s.granted)).collect());
        if send_command {
            out.push(FlowCommand::Drain);
        }
    }

    fn send_ping(&mut self, out: &mut Vec<FlowCommand>) {
        self.drain_state = DrainState::Pinging;
        out.push(FlowCommand::Ping);
    }

    fn check_drain_deadline(&mut self, now: f64, out: &mut Vec<FlowCommand>) {
        if self.drain_is_reset {
            return;
        }
        let deadline = self.parameters.drain_deadline_minimum.max(self.parameters.drain_deadline_rtts * self.rtt_min(now));
        if now - self.drain_sent_at > deadline {
            self.statistics.abandoned_drains += 1;
            self.record(&format!("Drain abandoned after {:.2} s", (now - self.drain_sent_at).max(0.0)), now);
            self.end_drain(now, out);
        }
    }

    fn end_drain(&mut self, now: f64, out: &mut Vec<FlowCommand>) {
        self.record(&format!("Drain ended after {:.2} s; granting again", (now - self.drain_sent_at).max(0.0)), now);
        self.drain_state = DrainState::Idle;
        self.last_drain_length = (now - self.drain_sent_at).max(0.001);
        self.last_drain_end = now;
        self.limited_history.clear();
        self.window = self.window_before_drain;
        self.drain_is_reset = false;
        for flow in self.busy_before_drain.drain() {
            if let Some(state) = self.flows.get_mut(&flow) {
                state.last_limited_arrival = now;
                state.last_arrival = now;
            }
        }
        self.clamp_window(now);
        self.distribute(now, 0.0);
        let keys: Vec<Flow> = self.flows.keys().copied().collect();
        for flow in keys {
            self.top_up(flow, now, true, out);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LedgerEvent {
    Arrived {
        time: f64,
        flow_code: i32,
        send_ms: i64,
        bytes: usize,
        flags: i32,
        carrier_ms: Option<i64>,
    },
    Executed {
        time: f64,
        bytes: usize,
    },
}

#[derive(Default)]
struct DepthLedger {
    active: bool,
    events: VecDeque<LedgerEvent>,
    wake_pending: bool,
    owner: u64,
}

type Waker = Arc<dyn Fn() + Send + Sync>;
type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Thread-safe arrival/consumption ledger shared between the SSH hook parser and the conductor.
pub struct FlowLedger {
    active_mask: AtomicU16,
    depths: Mutex<[DepthLedger; LEVELS]>,
    waker: Mutex<Option<Waker>>,
    clock: ClockFn,
}

impl std::fmt::Debug for FlowLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlowLedger").field("active_mask", &self.active_mask.load(Ordering::Relaxed)).finish()
    }
}

impl Default for FlowLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl FlowLedger {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(|| crate::ssh_clock::monotonic(std::time::Instant::now())))
    }

    pub fn with_clock(clock: ClockFn) -> Self {
        Self {
            active_mask: AtomicU16::new(0),
            depths: Mutex::new(std::array::from_fn(|_| DepthLedger::default())),
            waker: Mutex::new(None),
            clock,
        }
    }

    pub fn set_waker(&self, waker: Option<Waker>) {
        if let Ok(mut guard) = self.waker.lock() {
            *guard = waker;
        }
    }

    pub fn is_active(&self, depth: i32) -> bool {
        let Ok(d) = usize::try_from(depth) else { return false };
        d < LEVELS && (self.active_mask.load(Ordering::Relaxed) & (1u16 << d)) != 0
    }

    pub fn activate(&self, depth: i32, owner: u64) {
        let Ok(d) = usize::try_from(depth) else { return };
        if d >= LEVELS {
            return;
        }
        let mut depths = self.depths.lock().unwrap_or_else(|e| e.into_inner());
        depths[d] = DepthLedger { active: true, events: VecDeque::new(), wake_pending: false, owner };
        self.active_mask.fetch_or(1u16 << d, Ordering::Release);
    }

    pub fn deactivate(&self, depth: i32, owner: Option<u64>) {
        let Ok(d) = usize::try_from(depth) else { return };
        if d >= LEVELS {
            return;
        }
        let mut depths = self.depths.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = owner
            && depths[d].owner != id
        {
            return;
        }
        depths[d] = DepthLedger::default();
        self.active_mask.fetch_and(!(1u16 << d), Ordering::Release);
    }

    pub fn record_arrived(&self, depth: i32, flow_code: i32, send_ms: i64, bytes: usize, flags: i32, carrier_ms: Option<i64>) {
        if !self.is_active(depth) {
            return;
        }
        let time = (self.clock)();
        self.record(depth, LedgerEvent::Arrived { time, flow_code, send_ms, bytes, flags, carrier_ms });
    }

    pub fn record_executed(&self, depth: i32, bytes: usize) {
        if !self.is_active(depth) {
            return;
        }
        let time = (self.clock)();
        self.record(depth, LedgerEvent::Executed { time, bytes });
    }

    pub fn take_events(&self, depth: i32) -> Vec<LedgerEvent> {
        let Ok(d) = usize::try_from(depth) else { return Vec::new() };
        if d >= LEVELS {
            return Vec::new();
        }
        let mut depths = self.depths.lock().unwrap_or_else(|e| e.into_inner());
        if !depths[d].active {
            return Vec::new();
        }
        depths[d].wake_pending = false;
        depths[d].events.drain(..).collect()
    }

    fn record(&self, depth: i32, event: LedgerEvent) {
        let Ok(d) = usize::try_from(depth) else { return };
        if d >= LEVELS {
            return;
        }
        let should_wake = {
            let mut depths = self.depths.lock().unwrap_or_else(|e| e.into_inner());
            let state = &mut depths[d];
            if !state.active {
                return;
            }
            if state.events.len() >= MAX_LEDGER_EVENTS {
                state.events.pop_front();
            }
            state.events.push_back(event);
            let wake = !state.wake_pending;
            state.wake_pending = true;
            wake
        };
        if !should_wake {
            return;
        }
        // Called with the lock free: a wake may set or clear the waker.
        let waker = self.waker.lock().ok().and_then(|g| g.clone());
        if let Some(waker) = waker {
            waker();
        }
    }
}

/// Remembers abandoned SSH Integration connections so their late framer output cannot trigger
/// recovery or start stale hooks (`FramerRecoveryRefusals.swift`).
#[derive(Clone, Debug, Default)]
pub struct FramerRecoveryRefusals {
    lowest_refused_parent_depth: Option<i32>,
    abandoned_ids: VecDeque<String>,
    abandoned_set: HashSet<String>,
}

impl FramerRecoveryRefusals {
    pub fn refuse(&mut self, parent_depth: i32, abandoned_client_ids: &[String]) {
        if parent_depth < -1 {
            return;
        }
        self.lowest_refused_parent_depth = Some(self.lowest_refused_parent_depth.map_or(parent_depth, |cur| cur.min(parent_depth)));
        for id in abandoned_client_ids {
            if id.is_empty() || self.abandoned_set.contains(id) {
                continue;
            }
            if self.abandoned_ids.len() >= MAX_ABANDONED_IDS
                && let Some(old) = self.abandoned_ids.pop_front()
            {
                self.abandoned_set.remove(&old);
            }
            self.abandoned_set.insert(id.clone());
            self.abandoned_ids.push_back(id.clone());
        }
    }

    pub fn has_refusal(&self) -> bool {
        self.lowest_refused_parent_depth.is_some()
    }

    pub fn is_refused(&self, parent_depth: i32) -> bool {
        self.lowest_refused_parent_depth.is_some_and(|lowest| parent_depth >= lowest)
    }

    pub fn can_accept_hook(&self, parent_depth: i32, client_unique_id: Option<&str>) -> bool {
        let Some(lowest) = self.lowest_refused_parent_depth else {
            return true;
        };
        if parent_depth > lowest {
            return false;
        }
        if let Some(id) = client_unique_id
            && self.abandoned_set.contains(id)
        {
            return false;
        }
        true
    }

    pub fn should_accept_hook(&mut self, parent_depth: i32, client_unique_id: Option<&str>) -> bool {
        if !self.can_accept_hook(parent_depth, client_unique_id) {
            return false;
        }
        self.lowest_refused_parent_depth = None;
        true
    }

    pub fn clear(&mut self) {
        self.lowest_refused_parent_depth = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A waker that clears the ledger's waker (the hook is let go from inside a wake) runs with the
    /// waker's lock free. It hung when the lock was held over the call.
    #[test]
    fn a_waker_runs_with_its_lock_free() {
        let ledger = Arc::new(FlowLedger::new());
        let weak = Arc::downgrade(&ledger);
        let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let w2 = woke.clone();
        ledger.set_waker(Some(Arc::new(move || {
            w2.fetch_add(1, Ordering::SeqCst);
            if let Some(l) = weak.upgrade() {
                l.set_waker(None);
            }
        })));
        ledger.activate(1, 7);
        ledger.record_executed(1, 10);
        assert_eq!(woke.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn baseline_corrects_for_frame_size_and_clamps_slope() {
        let mut baseline = FrameDelayBaseline::default();
        // 128-byte frame at 10ms, 4096-byte frame at 50ms -> ~10ms/KB slope.
        baseline.add(0.010, 128, 1.0, 10.0);
        baseline.add(0.050, 4096, 1.0, 10.0);
        let eval = baseline.evaluate(2.0, 10.0, true);
        assert!(eval.base.is_some());
        assert!(eval.correction(4096) > eval.correction(128));
        assert!(eval.cost_per_kilobyte() > 0.0);

        // NaN or Inf delays are ignored safely.
        baseline.add(f64::NAN, 128, 3.0, 10.0);
        baseline.add(f64::INFINITY, 128, 3.0, 10.0);
        assert!(baseline.evaluate(3.0, 10.0, true).base.is_some());
    }

    #[test]
    fn controller_caps_grants_and_survives_hostile_frames() {
        let mut cmds = Vec::new();
        let mut fc = FramerFlowController::new(0.0, false, Parameters::default(), &mut cmds);
        assert!(cmds.is_empty());
        // Hostile huge frame, negative send_ms, i64::MAX send_ms.
        fc.frame_did_arrive(1.0, Flow::Leader, i64::MAX, usize::MAX, true, false, None, &mut cmds);
        fc.frame_did_arrive(1.05, Flow::Leader, i64::MIN, 4096, true, false, None, &mut cmds);
        fc.flow_did_consume(Flow::Leader, usize::MAX, 1.05);
        fc.tick(1.1, &mut cmds);
        assert!(fc.window().is_finite());
        assert!(fc.window() >= 2048.0);
        for cmd in &cmds {
            if let FlowCommand::Grant { bytes, .. } = cmd {
                assert!(*bytes <= fc.parameters.absolute_cap as usize);
            }
        }
    }

    #[test]
    fn slow_consumer_flow_is_capped_without_stalling_leader() {
        let mut cmds = Vec::new();
        let mut fc = FramerFlowController::new(0.0, false, Parameters::default(), &mut cmds);
        fc.flow_did_start(Flow::Pane(42), 0.0, &mut cmds);
        // Pane falls behind (arrived, never consumed) while leader consumes immediately.
        for i in 1..=20 {
            let t = i as f64 * 0.05;
            fc.frame_did_arrive(t, Flow::Pane(42), (t * 1000.0) as i64, 4096, true, false, None, &mut cmds);
            fc.frame_did_arrive(t, Flow::Leader, (t * 1000.0) as i64, 4096, true, false, None, &mut cmds);
            fc.flow_did_consume(Flow::Leader, 4096, t);
            fc.tick(t, &mut cmds);
        }
        let snap = fc.snapshot(1.0);
        let pane = snap.flows.iter().find(|f| f.flow == Flow::Pane(42)).unwrap();
        let leader = snap.flows.iter().find(|f| f.flow == Flow::Leader).unwrap();
        assert!(pane.cap.is_some(), "slow pane gets capped");
        assert!(leader.cap.is_none(), "fast leader is uncapped");
    }

    #[test]
    fn recovery_refusals_block_abandoned_depths_and_ids() {
        let mut r = FramerRecoveryRefusals::default();
        r.refuse(0, &["u1".into()]);
        assert!(r.is_refused(0));
        assert!(r.is_refused(1));
        assert!(!r.is_refused(-1));
        assert!(!r.should_accept_hook(1, Some("new")));
        assert!(!r.should_accept_hook(0, Some("u1")));
        assert!(r.should_accept_hook(0, Some("new")));
        assert!(!r.has_refusal());
    }

    #[test]
    fn unregistered_channel_3_pid_flood_is_ignored() {
        let mut cmds = Vec::new();
        let mut fc = FramerFlowController::new(0.0, false, Parameters::default(), &mut cmds);
        for pid in 1..=1000 {
            fc.frame_did_arrive(0.1, Flow::Pane(pid), 100, 4096, true, false, None, &mut cmds);
        }
        let snap = fc.snapshot(0.1);
        assert!(snap.flows.iter().all(|f| !matches!(f.flow, Flow::Pane(_))));
        assert_eq!(snap.arrived, 0);
        assert_eq!(snap.consumed, 0);
        assert!(!fc.wants_ticks(10.0));
    }
}
