//! Pure model and chart/table builders for the SSH Integration Flow Control Monitor window
//! (`FlowControlMonitor.swift`, `FlowControlHistory.swift`, `FlowControlMonitorRedrawPolicy.swift`,
//! `FlowControlChart.swift`, and `FlowControlMonitorWindowController.swift`).

use std::collections::{HashMap, HashSet, VecDeque};

use crate::conductor::ConductorFlowTelemetry;
use crate::flow_control::{DrainSnapshot, FlowOffReason, FlowSnapshot, RoundTrip, Statistics};

/// Global setting key controlling whether the Flow Control Monitor window is shown.
pub const SETTING_KEY: &str = "ShowSSHFlowControlMonitor";

/// Title of the Flow Control Monitor window.
pub const WINDOW_TITLE: &str = "SSH Integration Flow Control";

/// Minimum spacing between telemetry samples while the monitor is open.
pub const SAMPLE_INTERVAL_SECS: f64 = 0.1;

/// Idle redraw cadence (seconds) so the time axis scrolls smoothly while open.
pub const IDLE_REDRAW_INTERVAL_SECS: f64 = 1.0;

/// Seconds of history kept in the 60-second ring charts.
pub const HISTORY_DURATION_SECS: f64 = 60.0;

/// Safety cap on stored samples per series (protects against clock jumps or rapid synthetic calls).
const MAX_SAMPLES: usize = 2000;

/// Number of recent controller events shown in the monitor window.
const EVENTS_SHOWN: usize = 15;

/// One plotted sample point (`FlowControlHistory.Point`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub time: f64,
    pub value: Option<f64>,
}

/// Min/max range over a trailing span (`FlowControlHistory.Band`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub time: f64,
    pub least: Option<f64>,
    pub most: Option<f64>,
}

/// One recorded sample of a conductor (`FlowControlHistory.Sample`).
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    pub time: f64,
    /// `None` while the conductor had no flow controller (a gap on the chart).
    pub snapshot: Option<FlowSnapshot>,
}

/// Bounded 60-second sample history for one SSH Integration conductor.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowControlHistory {
    pub duration: f64,
    pub samples: VecDeque<Sample>,
}

impl Default for FlowControlHistory {
    fn default() -> Self {
        Self::new(HISTORY_DURATION_SECS)
    }
}

impl FlowControlHistory {
    /// Creates a history retaining `duration` seconds of samples.
    pub fn new(duration: f64) -> Self {
        Self { duration: duration.max(0.0), samples: VecDeque::new() }
    }

    /// Records a flow controller snapshot at `time`.
    pub fn record(&mut self, snapshot: FlowSnapshot, time: f64) {
        self.append(Sample { time, snapshot: Some(snapshot) });
    }

    /// Records a gap (flow control off or restarting) at `time`.
    pub fn record_gap(&mut self, time: f64) {
        self.append(Sample { time, snapshot: None });
    }

    fn append(&mut self, sample: Sample) {
        self.samples.push_back(sample);
        let latest = self.samples.back().map_or(0.0, |s| s.time);
        let horizon = latest - self.duration;
        while self.samples.front().is_some_and(|s| s.time < horizon) {
            self.samples.pop_front();
        }
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
    }

    /// Extracts one metric from each sample, preserving gaps.
    pub fn values(&self, f: impl Fn(&FlowSnapshot) -> Option<f64>) -> Vec<Point> {
        self.samples.iter().map(|s| Point { time: s.time, value: s.snapshot.as_ref().and_then(&f) }).collect()
    }

    /// Computes bytes-per-second rate of a running counter over `span` seconds.
    pub fn rate(&self, span: f64, total: impl Fn(&FlowSnapshot) -> u64) -> Vec<Point> {
        let totals = self.values(|s| Some(total(s) as f64));
        Self::rate_of_totals(&totals, span)
    }

    /// Computes unit-per-second growth rate of running totals, returning `None` across gaps or restarts.
    pub fn rate_of_totals(totals: &[Point], span: f64) -> Vec<Point> {
        let mut points = Vec::new();
        for index in 1..totals.len() {
            let later = totals[index];
            let mut start = index - 1;
            while start > 0 && later.time - totals[start].time < span {
                start -= 1;
            }
            let stretch = &totals[start..=index];
            let mut valid = true;
            let mut prev: Option<f64> = None;
            for p in stretch {
                let Some(v) = p.value.filter(|v| v.is_finite()) else {
                    valid = false;
                    break;
                };
                if prev.is_some_and(|p0| v < p0) {
                    valid = false;
                    break;
                }
                prev = Some(v);
            }
            let dt = later.time - totals[start].time;
            if valid && dt > 0.0 {
                let first = stretch.first().and_then(|p| p.value).unwrap_or(0.0);
                let last = later.value.unwrap_or(0.0);
                points.push(Point { time: later.time, value: Some((last - first) / dt) });
            } else {
                points.push(Point { time: later.time, value: None });
            }
        }
        points
    }

    fn trailing(points: &[Point], span: f64) -> Vec<(f64, Vec<f64>)> {
        let mut start = 0usize;
        let mut out = Vec::with_capacity(points.len());
        for index in 0..points.len() {
            let time = points[index].time;
            while start < index && points[start].time <= time - span {
                start += 1;
            }
            let vals: Vec<f64> = points[start..=index].iter().filter_map(|p| p.value.filter(|v| v.is_finite())).collect();
            out.push((time, vals));
        }
        out
    }

    /// Computes trailing min/max bands over `span` seconds.
    pub fn extremes(points: &[Point], span: f64) -> Vec<Band> {
        Self::trailing(points, span)
            .into_iter()
            .map(|(time, vals)| {
                let least = vals.iter().copied().reduce(f64::min);
                let most = vals.iter().copied().reduce(f64::max);
                Band { time, least, most }
            })
            .collect()
    }

    /// Computes trailing arithmetic mean over `span` seconds.
    pub fn mean(points: &[Point], span: f64) -> Vec<Point> {
        Self::trailing(points, span)
            .into_iter()
            .map(|(time, vals)| {
                let value = (!vals.is_empty()).then(|| vals.iter().sum::<f64>() / vals.len() as f64);
                Point { time, value }
            })
            .collect()
    }
}

/// What the Flow Control Monitor window displays for one SSH Integration conductor.
#[derive(Clone, Debug, PartialEq)]
pub struct Connection {
    pub guid: String,
    pub depth: i32,
    pub name: String,
    /// Why there is no controller; `None` when one is active.
    pub reason_off: Option<String>,
    pub flow_version: u8,
    pub clock_name: Option<String>,
    pub history: FlowControlHistory,
    pub round_trips: Vec<RoundTrip>,
}

/// One live session's telemetry passed into `Monitor::sample`.
pub struct SessionSample<'a> {
    pub session_id: &'a str,
    pub session_name: &'a str,
    pub bytes_received: u64,
    /// Conductor chain, outermost first.
    pub chain: &'a [ConductorFlowTelemetry],
}

/// Complete display model for one render pass of the Flow Control Monitor window.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorModel {
    pub session_name: Option<String>,
    pub has_session: bool,
    pub connections: Vec<Connection>,
    pub received: Vec<Point>,
    pub now: f64,
}

impl Default for MonitorModel {
    fn default() -> Self {
        Self { session_name: None, has_session: false, connections: Vec::new(), received: Vec::new(), now: 0.0 }
    }
}

/// Human-readable status explaining why flow control is off on a conductor, or `None` when on.
pub fn reason_off(t: &ConductorFlowTelemetry) -> Option<String> {
    if t.snapshot.is_some() {
        return None;
    }
    if !t.framing {
        return Some("Off: this connection has no framer.".to_string());
    }
    if t.flow_on_pending {
        return Some("Starting: waiting for the framer to answer \u{201c}flow on\u{201d}.".to_string());
    }
    Some(match t.flow_off_reason {
        Some(FlowOffReason::SettingOff) => "Off: the \u{201c}Pace output from remote hosts\u{201d} advanced setting was off when flow control was decided for this connection.",
        Some(FlowOffReason::NestedOffForTesting) => "Off: flow control for nested connections is turned off for testing.",
        Some(FlowOffReason::ParentDoesNotFrame) => "Off: the connection it is nested in does not frame its output.",
        Some(FlowOffReason::WaitingForParent) => "Off until the connection it is nested in runs flow control version 2.",
        Some(FlowOffReason::Unsupported) => "Off: the framer does not support flow control.",
        Some(FlowOffReason::Aborted) => "Off: \u{201c}flow on\u{201d} was aborted and not sent again.",
        None => "Off: flow control is not running on this connection.",
    }.to_string())
}

/// Observable per-connection fields that trigger an immediate monitor redraw when changed.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnectionActivity {
    pub guid: String,
    pub reason_off: Option<String>,
    pub flow_version: u8,
    pub window: Option<f64>,
    pub granted: Option<u64>,
    pub arrived: Option<u64>,
    pub consumed: Option<u64>,
    pub statistics: Option<Statistics>,
    /// Latest event timestamp and description; notices new events even when the 40-entry ring is full.
    pub last_event: Option<(f64, String)>,
    pub last_round_trip: Option<f64>,
}

/// Observable monitor state that triggers an immediate redraw when changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    pub session_name: Option<String>,
    pub connections: Vec<ConnectionActivity>,
    pub received: Option<f64>,
}

impl Activity {
    /// Captures the observable activity from a sampled `MonitorModel`.
    pub fn from_model(model: &MonitorModel) -> Self {
        let connections = model
            .connections
            .iter()
            .map(|c| {
                let snap = c.history.samples.back().and_then(|s| s.snapshot.as_ref());
                ConnectionActivity {
                    guid: c.guid.clone(),
                    reason_off: c.reason_off.clone(),
                    flow_version: c.flow_version,
                    window: snap.map(|s| s.window),
                    granted: snap.map(|s| s.granted),
                    arrived: snap.map(|s| s.arrived),
                    consumed: snap.map(|s| s.consumed),
                    statistics: snap.map(|s| s.statistics.clone()),
                    last_event: snap.and_then(|s| s.events.last()).map(|e| (e.time, e.description.clone())),
                    last_round_trip: c.round_trips.last().map(|r| r.time),
                }
            })
            .collect();
        let received = model.received.last().and_then(|p| p.value);
        Self { session_name: model.session_name.clone(), connections, received }
    }
}

/// Decides when the Flow Control Monitor window redraws: immediately on data change, otherwise once per `idle_interval` while visible.
#[derive(Clone, Debug)]
pub struct RedrawPolicy {
    pub idle_interval: f64,
    last_activity: Option<Activity>,
    last_redraw: f64,
}

impl Default for RedrawPolicy {
    fn default() -> Self {
        Self { idle_interval: IDLE_REDRAW_INTERVAL_SECS, last_activity: None, last_redraw: f64::NEG_INFINITY }
    }
}

impl RedrawPolicy {
    /// Returns true if the monitor window should redraw at `now` given `visible` and `activity`.
    pub fn should_redraw(&mut self, activity: Activity, visible: bool, now: f64) -> bool {
        if !visible {
            return false;
        }
        if self.last_activity.as_ref() != Some(&activity) || now - self.last_redraw >= self.idle_interval {
            self.last_activity = Some(activity);
            self.last_redraw = now;
            return true;
        }
        false
    }

    /// Forces the next visible sample to redraw (e.g. after becoming visible again).
    pub fn invalidate(&mut self) {
        self.last_activity = None;
    }
}

/// Stateful Flow Control Monitor model: tracks 60s history across active sessions and conductors.
#[derive(Default)]
pub struct Monitor {
    histories: HashMap<String, FlowControlHistory>,
    received: HashMap<String, VecDeque<Point>>,
    pub connections: Vec<Connection>,
    redraw_policy: RedrawPolicy,
    open: bool,
}

impl Monitor {
    /// Creates a new monitor model (closed and idle).
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the monitor is currently active (window open).
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opens or closes the monitor; closing drops cached history so closed idle cost is zero.
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if open {
            self.redraw_policy.invalidate();
        } else {
            self.histories.clear();
            self.received.clear();
            self.connections.clear();
            self.redraw_policy.invalidate();
        }
    }

    /// Synchronizes the monitor with `ShowSSHFlowControlMonitor` without modifying settings.
    pub fn sync_setting(&mut self, enabled: bool) -> bool {
        if self.open == enabled {
            return false;
        }
        self.set_open(enabled);
        true
    }

    /// Closes the monitor because the user closed the window, turning `ShowSSHFlowControlMonitor` off.
    pub fn close_by_user(&mut self, globals: &mut crate::globals::Globals) {
        self.set_open(false);
        globals.set(SETTING_KEY, toml::Value::Boolean(false));
    }

    /// Closes the monitor in code during app shutdown without turning off `ShowSSHFlowControlMonitor`.
    pub fn close_for_quit(&mut self) {
        self.set_open(false);
    }

    /// Marks the monitor as needing a redraw on the next visible sample.
    pub fn invalidate_redraw(&mut self) {
        self.redraw_policy.invalidate();
    }

    /// Records a telemetry sample across all sessions and returns the model for `current_session_id`.
    pub fn sample(&mut self, now: f64, sessions: &[SessionSample<'_>], current_session_id: Option<&str>) -> MonitorModel {
        let mut seen_conductors = HashSet::new();
        let mut seen_sessions = HashSet::new();
        for session in sessions {
            seen_sessions.insert(session.session_id.to_string());
            let totals = self.received.entry(session.session_id.to_string()).or_default();
            totals.push_back(Point { time: now, value: Some(session.bytes_received as f64) });
            while totals.front().is_some_and(|p| p.time < now - HISTORY_DURATION_SECS) {
                totals.pop_front();
            }
            while totals.len() > MAX_SAMPLES {
                totals.pop_front();
            }
            for conductor in session.chain {
                if !seen_conductors.insert(conductor.guid.clone()) {
                    continue;
                }
                let history = self.histories.entry(conductor.guid.clone()).or_default();
                if let Some(snap) = &conductor.snapshot {
                    history.record(snap.clone(), now);
                } else {
                    history.record_gap(now);
                }
            }
        }
        self.histories.retain(|guid, _| seen_conductors.contains(guid));
        self.received.retain(|id, _| seen_sessions.contains(id));

        let current = current_session_id.and_then(|id| sessions.iter().find(|s| s.session_id == id));
        let connections: Vec<Connection> = current
            .map(|s| {
                s.chain
                    .iter()
                    .map(|c| Connection {
                        guid: c.guid.clone(),
                        depth: c.depth,
                        name: if c.name.is_empty() { c.host.clone() } else { c.name.clone() },
                        reason_off: reason_off(c),
                        flow_version: c.flow_version,
                        clock_name: c.flow_clock_name.clone(),
                        history: self.histories.get(&c.guid).cloned().unwrap_or_default(),
                        round_trips: c.round_trips.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.connections = connections.clone();
        let received = current.and_then(|s| self.received.get(s.session_id)).map(|q| q.iter().copied().collect()).unwrap_or_default();
        MonitorModel { session_name: current.map(|s| s.session_name.to_string()), has_session: current.is_some(), connections, received, now }
    }

    /// Evaluates whether the monitor window should redraw for `model`.
    pub fn should_redraw(&mut self, model: &MonitorModel, visible: bool, now: f64) -> bool {
        self.redraw_policy.should_redraw(Activity::from_model(model), visible, now)
    }
}

/// Chart unit and axis formatting (`FlowControlChart.Unit`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Bytes,
    BytesPerSecond,
    Seconds,
}

impl Unit {
    /// Formats a scalar value in this unit.
    pub fn format(self, value: f64) -> String {
        if !value.is_finite() {
            return "-".to_string();
        }
        match self {
            Unit::Bytes => format_bytes(value),
            Unit::BytesPerSecond => format!("{}/s", format_bytes(value)),
            Unit::Seconds => {
                if value < 1.0 {
                    format!("{:.1} ms", value * 1000.0)
                } else {
                    format!("{:.2} s", value)
                }
            }
        }
    }

    /// Rounds `value` up to a clean axis ceiling (KB/MB steps for bytes, 1/2/5 steps for seconds).
    pub fn ceiling(self, value: f64) -> f64 {
        match self {
            Unit::Bytes | Unit::BytesPerSecond => {
                let mut scale = 1.0;
                while value.is_finite() && value / scale >= 1024.0 {
                    scale *= 1024.0;
                }
                round_up(value / scale) * scale
            }
            Unit::Seconds => round_up(value),
        }
    }
}

fn format_bytes(value: f64) -> String {
    if value >= 1024.0 * 1024.0 {
        format!("{:.2} MB", value / (1024.0 * 1024.0))
    } else if value >= 1024.0 {
        format!("{:.1} KB", value / 1024.0)
    } else {
        format!("{:.0} B", value)
    }
}

/// Rounds `value` up to 1, 2, or 5 times a power of ten (minimum 1.0).
pub fn round_up(value: f64) -> f64 {
    if !(value > 0.0 && value.is_finite()) {
        return 1.0;
    }
    let power = 10.0_f64.powf(value.log10().floor());
    for step in [1.0, 2.0, 5.0, 10.0] {
        if step * power >= value {
            return step * power;
        }
    }
    10.0 * power
}

/// Semantic palette color for a chart series (mapped to light/dark UI colors in `flow_monitor_ui`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeriesColor {
    Blue,
    Orange,
    Brown,
    Gray,
    Purple,
    Red,
    Green,
    Teal,
}

/// One plotted series in a `Chart`.
#[derive(Clone, Debug, PartialEq)]
pub struct Series {
    pub label: String,
    pub color: SeriesColor,
    pub points: Vec<Point>,
    pub dashed: bool,
    pub band: Option<Vec<Band>>,
}

/// One 60-second chart model (`FlowControlChart`).
#[derive(Clone, Debug, PartialEq)]
pub struct Chart {
    pub title: String,
    pub unit: Unit,
    pub series: Vec<Series>,
    pub now: f64,
    pub duration: f64,
}

impl Chart {
    /// Latest formatted legend string for `series`.
    pub fn latest_text(&self, series: &Series) -> String {
        if let Some(band) = &series.band {
            return band
                .last()
                .and_then(|last| match (last.least, last.most) {
                    (Some(l), Some(m)) => {
                        if (l - m).abs() < f64::EPSILON {
                            Some(self.unit.format(l))
                        } else {
                            Some(format!("{}-{}", self.unit.format(l), self.unit.format(m)))
                        }
                    }
                    _ => None,
                })
                .unwrap_or_else(|| "-".to_string());
        }
        series.points.last().and_then(|p| p.value).map(|v| self.unit.format(v)).unwrap_or_else(|| "-".to_string())
    }
}

/// Builds the session-wide "Received" chart.
pub fn received_chart(received: &[Point], now: f64) -> Chart {
    Chart {
        title: "Received".to_string(),
        unit: Unit::BytesPerSecond,
        series: vec![Series {
            label: "By the session".to_string(),
            color: SeriesColor::Blue,
            points: FlowControlHistory::rate_of_totals(received, 1.0),
            dashed: false,
            band: None,
        }],
        now,
        duration: HISTORY_DURATION_SECS,
    }
}

/// Builds the round-trips-only chart when flow control has no snapshots yet.
pub fn round_trips_chart(connection: &Connection, now: f64) -> Chart {
    Chart {
        title: "Round trips".to_string(),
        unit: Unit::Seconds,
        series: vec![round_trip_series(connection)],
        now,
        duration: HISTORY_DURATION_SECS,
    }
}

fn round_trip_series(connection: &Connection) -> Series {
    Series {
        label: "Round trips".to_string(),
        color: SeriesColor::Teal,
        points: connection.round_trips.iter().map(|rt| Point { time: rt.time, value: Some(rt.seconds) }).collect(),
        dashed: false,
        band: None,
    }
}

/// Builds the three charts (Credit, Delay, Throughput) for an active connection.
pub fn connection_charts(connection: &Connection, now: f64) -> Vec<Chart> {
    let history = &connection.history;
    let mut credit = vec![
        Series { label: "W".to_string(), color: SeriesColor::Blue, points: history.values(|s| Some(s.window)), dashed: false, band: None },
        Series { label: "Outstanding".to_string(), color: SeriesColor::Orange, points: history.values(|s| Some(s.outstanding as f64)), dashed: false, band: None },
        Series { label: "Not arrived".to_string(), color: SeriesColor::Brown, points: history.values(|s| Some((s.granted.saturating_sub(s.arrived)) as f64)), dashed: false, band: None },
        Series { label: "Floor".to_string(), color: SeriesColor::Gray, points: history.values(|s| Some(s.floor)), dashed: true, band: None },
    ];
    if history.samples.iter().any(|s| s.snapshot.as_ref().is_some_and(|sn| sn.carrier_window.is_some())) {
        credit.push(Series { label: "Carrier W".to_string(), color: SeriesColor::Purple, points: history.values(|s| s.carrier_window), dashed: false, band: None });
    }

    let mut delay = vec![
        Series { label: "Queueing".to_string(), color: SeriesColor::Red, points: Vec::new(), dashed: false, band: Some(FlowControlHistory::extremes(&history.values(|s| s.queueing_delay), 0.5)) },
        Series { label: "RTT min".to_string(), color: SeriesColor::Green, points: history.values(|s| Some(s.rtt_min)), dashed: false, band: None },
        Series { label: "Target".to_string(), color: SeriesColor::Gray, points: history.values(|s| Some(s.target)), dashed: true, band: None },
        Series { label: "Link's cost per KB".to_string(), color: SeriesColor::Brown, points: FlowControlHistory::mean(&history.values(|s| Some(s.delay_baseline.cost_per_kilobyte())), 1.0), dashed: false, band: None },
        round_trip_series(connection),
    ];
    if history.samples.iter().any(|s| s.snapshot.as_ref().is_some_and(|sn| sn.carrier_delay > 0.0)) {
        delay.push(Series { label: "Beyond".to_string(), color: SeriesColor::Purple, points: history.values(|s| Some(s.carrier_delay)), dashed: false, band: None });
    }

    let rate = vec![
        Series { label: "Consumed".to_string(), color: SeriesColor::Blue, points: history.rate(1.0, |s| s.consumed), dashed: false, band: None },
        Series { label: "Arrived".to_string(), color: SeriesColor::Teal, points: history.rate(1.0, |s| s.arrived), dashed: false, band: None },
        Series { label: "Delivery estimate".to_string(), color: SeriesColor::Gray, points: history.values(|s| s.delivery_rate), dashed: true, band: None },
    ];

    vec![
        Chart { title: "Credit".to_string(), unit: Unit::Bytes, series: credit, now, duration: HISTORY_DURATION_SECS },
        Chart { title: "Delay".to_string(), unit: Unit::Seconds, series: delay, now, duration: HISTORY_DURATION_SECS },
        Chart { title: "Throughput".to_string(), unit: Unit::BytesPerSecond, series: rate, now, duration: HISTORY_DURATION_SECS },
    ]
}

/// Summary line for an active flow controller.
pub fn connection_summary(connection: &Connection, snapshot: &FlowSnapshot) -> String {
    let state = if snapshot.quarantined {
        "Quarantined until a reset drain completes"
    } else {
        match snapshot.drain {
            DrainSnapshot::Draining => "Draining",
            DrainSnapshot::Pinging => "Timing the empty path",
            DrainSnapshot::Idle => {
                if snapshot.slow_start {
                    "Slow start"
                } else {
                    "Congestion avoidance"
                }
            }
        }
    };
    let clock = connection.clock_name.as_deref().map(|c| format!(", {c} clock")).unwrap_or_default();
    let measured = match snapshot.measures_to_carrier {
        Some(true) => "; delay measured to the carrying frame",
        Some(false) => "; delay measured on arrival",
        None => "",
    };
    format!("Flow control version {}{clock}. {state}{measured}.", connection.flow_version)
}

/// Monospace statistics block for `snapshot`.
pub fn statistics_text(s: &FlowSnapshot) -> String {
    let bytes = |v: f64| Unit::Bytes.format(v);
    let seconds = |v: f64| Unit::Seconds.format(v);
    let rate = |v: f64| Unit::BytesPerSecond.format(v);
    let dash = || "-".to_string();

    let last_frame = s.last_reading.as_ref().map(|r| format!("{}{}", bytes(r.bytes as f64), if r.exempt { " (echo allowance)" } else { "" })).unwrap_or_else(dash);
    let last_corr = s.last_reading.as_ref().map(|r| seconds(s.delay_baseline.correction(r.bytes))).unwrap_or_else(dash);
    let last_over = s
        .last_reading
        .as_ref()
        .and_then(|r| s.delay_baseline.base.map(|base| seconds(r.one_way_delay - s.delay_baseline.correction(r.bytes) - base)))
        .unwrap_or_else(dash);
    let cost_per_kb = if !s.corrects_for_size {
        "not corrected (measured to the carrying frame)".to_string()
    } else if s.delay_baseline.edge.is_empty() {
        "not corrected (sizes vary too little)".to_string()
    } else {
        seconds(s.delay_baseline.cost_per_kilobyte())
    };

    let rows: Vec<(&str, String)> = vec![
        ("Window (W)", bytes(s.window)),
        ("Outstanding (granted, not consumed)", bytes(s.outstanding as f64)),
        ("Not arrived (unspent, or on the way)", bytes(s.granted.saturating_sub(s.arrived) as f64)),
        ("Backlog (arrived, not consumed)", bytes(s.arrived.saturating_sub(s.consumed) as f64)),
        ("Floor", bytes(s.floor)),
        ("Carrier window", s.carrier_window.map(bytes).unwrap_or_else(dash)),
        ("Granted in all", bytes(s.granted as f64)),
        ("Arrived in all", bytes(s.arrived as f64)),
        ("Consumed in all", bytes(s.consumed as f64)),
        ("RTT min", seconds(s.rtt_min)),
        ("Target", seconds(s.target)),
        ("Queueing delay", s.queueing_delay.map(seconds).unwrap_or_else(dash)),
        ("Last frame", last_frame),
        ("  correction for its size", last_corr),
        ("  delay over the baseline", last_over),
        ("Link's cost per KB", cost_per_kb),
        ("Feedback delay", seconds(s.feedback_delay)),
        ("Delay beyond this hop", seconds(s.carrier_delay)),
        ("Delivery rate", s.delivery_rate.map(rate).unwrap_or_else(dash)),
        ("Baseline window (L)", seconds(s.baseline_window)),
        ("Grants", s.statistics.grants.to_string()),
        ("Heartbeats", s.statistics.heartbeats.to_string()),
        ("Drains", format!("{} ({} reset, {} to take back credit, {} abandoned)", s.statistics.drains, s.statistics.reset_drains, s.statistics.credit_recalls, s.statistics.abandoned_drains)),
        ("Window decreases", s.statistics.decreases.to_string()),
        ("Share caps", s.statistics.cap_decreases.to_string()),
        ("Silences", s.statistics.silences.to_string()),
        ("Safety valves", s.statistics.valves.to_string()),
        ("Round trip samples", s.statistics.round_trip_samples.to_string()),
    ];
    let width = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    rows.into_iter().map(|(k, v)| format!("{k:<pad$}{v}", pad = width + 2)).collect::<Vec<_>>().join("\n")
}

/// Recent controller events list, newest first.
pub fn event_list_text(s: &FlowSnapshot, now: f64) -> String {
    if s.events.is_empty() {
        return "Recent events: none".to_string();
    }
    let mut lines = vec!["Recent events, newest first:".to_string()];
    for ev in s.events.iter().rev().take(EVENTS_SHOWN) {
        lines.push(format!("{:8.2} s  {}", ev.time - now, ev.description));
    }
    lines.join("\n")
}

/// Baseline bucket table (`bucketTable`).
pub fn bucket_table_text(s: &FlowSnapshot) -> String {
    let bytes = |n: usize| Unit::Bytes.format(n as f64);
    let seconds = |v: f64| Unit::Seconds.format(v);
    let baseline = &s.delay_baseline;
    let header = ["Frames", "Seen", "Least at", "Over base", "Correction", "Corrected", "Edge"];
    let rows: Vec<[String; 7]> = baseline
        .buckets
        .iter()
        .map(|b| {
            let range = match b.upper_bound {
                Some(u) => format!("{}-{}", bytes(b.lower_bound), bytes(u)),
                None => format!("{}+", bytes(b.lower_bound)),
            };
            match (b.least_delay, b.least_bytes, baseline.base) {
                (Some(delay), Some(size), Some(base)) => {
                    let corr = baseline.correction(size);
                    [range, b.readings.to_string(), bytes(size), seconds(delay - base), seconds(corr), seconds(delay - corr - base), if b.on_edge { "yes".to_string() } else { String::new() }]
                }
                _ => [range, b.readings.to_string(), "-".into(), "-".into(), "-".into(), "-".into(), String::new()],
            }
        })
        .collect();
    format_table(&header, &rows)
}

/// Per-flow breakdown table (`flowTable`).
pub fn flow_table_text(s: &FlowSnapshot) -> String {
    let bytes = |v: f64| Unit::Bytes.format(v);
    let seconds = |v: f64| Unit::Seconds.format(v);
    let header = ["Flow", "Window", "Outstanding", "Backlog", "Waits", "Cap", "Busy"];
    let rows: Vec<[String; 7]> = s
        .flows
        .iter()
        .map(|f| {
            [
                f.flow.to_string(),
                bytes(f.window),
                bytes(f.outstanding as f64),
                bytes(f.backlog as f64),
                f.consumption_delay.map(seconds).unwrap_or_else(|| "-".into()),
                f.cap.map(bytes).unwrap_or_else(|| "-".into()),
                if f.busy { "yes".into() } else { "no".into() },
            ]
        })
        .collect();
    format_table(&header, &rows)
}

fn format_table<const N: usize>(header: &[&str; N], rows: &[[String; N]]) -> String {
    let mut widths = [0usize; N];
    for i in 0..N {
        widths[i] = header[i].chars().count();
        for r in rows {
            widths[i] = widths[i].max(r[i].chars().count());
        }
    }
    let mut lines = Vec::with_capacity(1 + rows.len());
    let fmt_row = |cols: &[&str; N]| -> String {
        cols.iter().enumerate().map(|(i, c)| format!("{c:<pad$}", pad = widths[i] + 2)).collect()
    };
    lines.push(fmt_row(header));
    for r in rows {
        let refs: [&str; N] = std::array::from_fn(|i| r[i].as_str());
        lines.push(fmt_row(&refs));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow_control::{Flow, FramerFlowController, Parameters};

    fn make_telemetry(depth: i32, guid: &str, name: &str, framing: bool, flow_on_pending: bool, flow_off_reason: Option<FlowOffReason>, snapshot: Option<FlowSnapshot>) -> ConductorFlowTelemetry {
        ConductorFlowTelemetry {
            depth,
            guid: guid.to_string(),
            host: name.to_string(),
            name: name.to_string(),
            framing,
            flow_control_available: true,
            flow_on_pending,
            flow_version: if snapshot.is_some() { 2 } else { 0 },
            flow_clock_name: snapshot.as_ref().map(|_| "monotonic".to_string()),
            flow_off_reason,
            round_trips: Vec::new(),
            snapshot,
        }
    }

    fn make_controller() -> FramerFlowController {
        let mut cmds = Vec::new();
        FramerFlowController::new(0.0, false, Parameters::default(), &mut cmds)
    }

    fn pass(c: &mut FramerFlowController, bytes: usize, at: f64) {
        let mut cmds = Vec::new();
        c.frame_did_arrive(at, Flow::Leader, (at * 1000.0) as i64, bytes, false, false, None, &mut cmds);
        c.flow_did_consume(Flow::Leader, bytes, at);
    }

    /// Active and nested SSH Integration conductors appear outermost first with their depth, host name, and state.
    #[test]
    fn the_monitor_lists_nested_connections() {
        let mut outer_fc = make_controller();
        pass(&mut outer_fc, 2048, 0.2);
        let mut inner_fc = make_controller();
        pass(&mut inner_fc, 512, 0.3);

        let chain = vec![
            make_telemetry(0, "outer-guid", "user@bastion", true, false, None, Some(outer_fc.snapshot(1.0))),
            make_telemetry(1, "inner-guid", "user@app-server", true, false, None, Some(inner_fc.snapshot(1.0))),
            make_telemetry(2, "third-guid", "user@db-host", true, false, Some(FlowOffReason::WaitingForParent), None),
        ];
        let mut monitor = Monitor::new();
        monitor.set_open(true);
        let model = monitor.sample(1.0, &[SessionSample { session_id: "s1", session_name: "zsh", bytes_received: 4096, chain: &chain }], Some("s1"));

        assert!(model.has_session);
        assert_eq!(model.session_name.as_deref(), Some("zsh"));
        assert_eq!(model.connections.len(), 3);
        assert_eq!(model.connections[0].depth, 0);
        assert_eq!(model.connections[0].name, "user@bastion");
        assert_eq!(model.connections[0].reason_off, None);
        assert_eq!(model.connections[1].depth, 1);
        assert_eq!(model.connections[1].name, "user@app-server");
        assert_eq!(model.connections[1].reason_off, None);
        assert_eq!(model.connections[2].depth, 2);
        assert_eq!(model.connections[2].name, "user@db-host");
        assert_eq!(model.connections[2].reason_off.as_deref(), Some("Off until the connection it is nested in runs flow control version 2."));

        let charts = connection_charts(&model.connections[1], 1.0);
        assert_eq!(charts.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), vec!["Credit", "Delay", "Throughput"]);
    }

    /// Closing in code (app quit) preserves `ShowSSHFlowControlMonitor` across restart, and a restarted controller leaves a gap rather than a negative rate.
    #[test]
    fn it_survives_a_restart() {
        let mut globals = crate::globals::Globals::empty(std::path::Path::new("flow-monitor-restart.toml"));
        globals.set(SETTING_KEY, toml::Value::Boolean(true));

        let mut monitor = Monitor::new();
        assert!(monitor.sync_setting(globals.bool(SETTING_KEY)));
        assert!(monitor.is_open());

        // App quits: closes monitor in code without turning off the setting.
        monitor.close_for_quit();
        assert!(!monitor.is_open());
        assert!(globals.bool(SETTING_KEY), "quitting must keep ShowSSHFlowControlMonitor on");

        // Fresh monitor after restart sees the setting still on and reopens.
        let mut restarted = Monitor::new();
        assert!(restarted.sync_setting(globals.bool(SETTING_KEY)));
        assert!(restarted.is_open());

        // Restarted flow controller resets running totals: rate leaves a gap instead of negative throughput.
        let mut first = make_controller();
        pass(&mut first, 5000, 0.1);
        let mut history = FlowControlHistory::default();
        history.record(first.snapshot(0.2), 0.2);

        let mut second = make_controller();
        history.record(second.snapshot(0.4), 0.4);
        pass(&mut second, 400, 0.5);
        history.record(second.snapshot(0.6), 0.6);

        let rates = history.rate(0.0, |s| s.consumed);
        assert_eq!(rates.len(), 2);
        assert_eq!(rates[0].value, None, "restart boundary has no negative rate");
        assert!((rates[1].value.unwrap() - 2000.0).abs() < 1e-6);
    }

    /// A stopped connection whose `flow_off_reason` is `None` must not claim flow control was "never tried".
    #[test]
    fn a_stopped_connection_is_not_never_tried() {
        let stopped = make_telemetry(0, "stopped", "host", true, false, None, None);
        let reason = reason_off(&stopped).expect("stopped connection has an off reason");
        assert_eq!(reason, "Off: flow control is not running on this connection.");
        assert!(!reason.to_lowercase().contains("never"), "{reason}");
    }

    /// Once the 40-event ring is full, a new event still changes `Activity` and triggers an immediate redraw.
    #[test]
    fn it_notices_events_after_the_list_is_full() {
        let mut c = make_controller();
        let mut cmds = Vec::new();
        c.round_trip_did_complete(0.0, 0.05);
        for i in 0..40 {
            let t = 1.0 + (i as f64) * 0.1;
            c.valve_did_open(t, &mut cmds);
        }
        let snap_full = c.snapshot(6.0);
        assert_eq!(snap_full.events.len(), 40);

        let mut monitor = Monitor::new();
        monitor.set_open(true);
        let chain1 = vec![make_telemetry(0, "g1", "h1", true, false, None, Some(snap_full))];
        let m1 = monitor.sample(6.0, &[SessionSample { session_id: "s1", session_name: "zsh", bytes_received: 0, chain: &chain1 }], Some("s1"));
        assert!(monitor.should_redraw(&m1, true, 6.0));
        assert!(!monitor.should_redraw(&m1, true, 6.1), "unchanged sample inside 1s does not redraw");

        // 41st event keeps events.len() == 40, but advances the latest event timestamp.
        c.valve_did_open(6.2, &mut cmds);
        let snap_next = c.snapshot(6.2);
        assert_eq!(snap_next.events.len(), 40);

        let chain2 = vec![make_telemetry(0, "g1", "h1", true, false, None, Some(snap_next))];
        let m2 = monitor.sample(6.2, &[SessionSample { session_id: "s1", session_name: "zsh", bytes_received: 0, chain: &chain2 }], Some("s1"));
        assert!(monitor.should_redraw(&m2, true, 6.2), "must redraw when a new event arrives after the 40-event list is full");
    }

    /// Closing the monitor window as the user turns `ShowSSHFlowControlMonitor` off in settings.
    #[test]
    fn closing_turns_the_setting_off() {
        let mut globals = crate::globals::Globals::empty(std::path::Path::new("flow-monitor-close.toml"));
        globals.set(SETTING_KEY, toml::Value::Boolean(true));

        let mut monitor = Monitor::new();
        monitor.sync_setting(globals.bool(SETTING_KEY));
        assert!(monitor.is_open());

        monitor.close_by_user(&mut globals);
        assert!(!monitor.is_open());
        assert!(!globals.bool(SETTING_KEY));
    }

    #[test]
    fn idle_redraw_and_hidden_window_policy_follow_iterm2() {
        let c = make_controller();
        let mut monitor = Monitor::new();
        monitor.set_open(true);
        let chain = vec![make_telemetry(0, "g1", "h1", true, false, None, Some(c.snapshot(0.0)))];
        let m = monitor.sample(0.0, &[SessionSample { session_id: "s1", session_name: "zsh", bytes_received: 0, chain: &chain }], Some("s1"));

        let mut policy = RedrawPolicy::default();
        let act = Activity::from_model(&m);
        let mut redraws = 0;
        for step in 0..100 {
            let t = (step as f64) * 0.1;
            if policy.should_redraw(act.clone(), true, t) {
                redraws += 1;
            }
        }
        assert_eq!(redraws, 10);

        let mut hidden = RedrawPolicy::default();
        assert!(!hidden.should_redraw(act.clone(), false, 0.0));
        assert!(!hidden.should_redraw(act.clone(), false, 5.0));
        assert!(hidden.should_redraw(act.clone(), true, 5.1));
        hidden.invalidate();
        assert!(hidden.should_redraw(act, true, 5.2));
    }

    #[test]
    fn axis_ceilings_and_history_window_follow_iterm2() {
        assert_eq!(Unit::Bytes.ceiling(50_000.0), 50.0 * 1024.0);
        assert_eq!(Unit::Bytes.ceiling(1500.0), 2.0 * 1024.0);
        assert_eq!(Unit::Bytes.ceiling(3.0 * 1024.0 * 1024.0), 5.0 * 1024.0 * 1024.0);
        assert!((Unit::Seconds.ceiling(0.037) - 0.05).abs() < 1e-12);
        assert_eq!(Unit::Seconds.ceiling(0.0), 1.0);

        let c = make_controller();
        let mut history = FlowControlHistory::default();
        for sec in 0..=120 {
            history.record(c.snapshot(sec as f64), sec as f64);
        }
        assert_eq!(history.samples.front().map(|s| s.time), Some(60.0));
        assert_eq!(history.samples.back().map(|s| s.time), Some(120.0));
        assert_eq!(history.samples.len(), 61);
    }
}
