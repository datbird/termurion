//! Floating SSH Integration Flow Control Monitor window (`EguiHost` + `flow_monitor::Monitor`).
//! Redraws immediately on telemetry changes or on a 1-second cadence ONLY while open; causes zero
//! idle wakeups when closed; closing via `CloseRequested` or Shortcut+W flips
//! `ShowSSHFlowControlMonitor` off, whereas closing on app quit leaves it on across restarts.

use std::time::{Duration, Instant};

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::App;
use crate::egui_host::EguiHost;
use crate::flow_monitor::{
    self, Band, Chart, IDLE_REDRAW_INTERVAL_SECS, Monitor, MonitorModel, Point, SAMPLE_INTERVAL_SECS, SeriesColor, SessionSample, SETTING_KEY, WINDOW_TITLE,
};
use crate::menus::ChordKey;

const INITIAL_W: f64 = 660.0;
const INITIAL_H: f64 = 820.0;
const MIN_W: f64 = 420.0;
const MIN_H: f64 = 300.0;
const CHART_HEIGHT: f32 = 130.0;
const AXIS_WIDTH: f32 = 64.0;
const MARGIN: f32 = 16.0;
const GAP: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FlowMonitorEvent {
    None,
    Close,
    BecameVisible,
}

pub(super) struct FlowMonitorWindow {
    host: EguiHost,
    model: MonitorModel,
    keys: crate::shortcut_key::WindowKeys,
    occluded: bool,
}

impl FlowMonitorWindow {
    pub(super) fn open(event_loop: &ActiveEventLoop, gpu: &crate::gpu_shared::GpuShared, dark: Option<bool>) -> Result<Self, String> {
        let host = EguiHost::open(event_loop, gpu, WINDOW_TITLE, INITIAL_W, INITIAL_H)?;
        host.window.set_min_inner_size(Some(winit::dpi::LogicalSize::new(MIN_W, MIN_H)));
        host.follow_theme(dark);
        Ok(Self { host, model: MonitorModel::default(), keys: Default::default(), occluded: false })
    }

    pub(super) fn id(&self) -> WindowId {
        self.host.id()
    }

    pub(super) fn follow_theme(&self, dark: Option<bool>) {
        self.host.follow_theme(dark);
    }

    pub(super) fn set_model(&mut self, model: MonitorModel) {
        self.model = model;
        self.host.request_redraw();
    }

    pub(super) fn is_visible(&self) -> bool {
        !self.occluded && !self.host.window.is_minimized().unwrap_or(false) && self.host.window.is_visible().unwrap_or(true)
    }

    pub(super) fn event(&mut self, event: &WindowEvent) -> FlowMonitorEvent {
        if matches!(event, WindowEvent::CloseRequested) {
            return FlowMonitorEvent::Close;
        }
        if let Some(c) = self.keys.chord(event)
            && is_close_chord(&c)
        {
            return FlowMonitorEvent::Close;
        }
        if let WindowEvent::Occluded(occ) = event {
            self.occluded = *occ;
            self.host.event(event);
            if !*occ {
                return FlowMonitorEvent::BecameVisible;
            }
            return FlowMonitorEvent::None;
        }
        self.host.event(event);
        FlowMonitorEvent::None
    }

    pub(super) fn redraw(&mut self) {
        let model = self.model.clone();
        self.host.paint(|ui| draw_body(ui, &model));
    }
}

fn is_close_chord(c: &crate::menus::Chord) -> bool {
    c.cmd && !c.alt && !c.shift && !c.ctrl && matches!(c.key, ChordKey::Char('w'))
}

/// App-wide Flow Control Monitor state (`App::flow_monitor`).
#[derive(Default)]
pub(super) struct State {
    pub(super) monitor: Monitor,
    pub(super) window: Option<FlowMonitorWindow>,
    pub(super) open_failed: bool,
    pub(super) last_sample: Option<Instant>,
    pub(super) next_idle_redraw: Option<Instant>,
}

impl State {
    fn close_from_setting(&mut self) {
        self.window = None;
        self.last_sample = None;
        self.next_idle_redraw = None;
        self.monitor.set_open(false);
    }

    fn close_by_user(&mut self, globals: &mut crate::globals::Globals) {
        self.window = None;
        self.last_sample = None;
        self.next_idle_redraw = None;
        self.monitor.close_by_user(globals);
    }

    /// Next timer wakeup (`Some` with 1-second cadence only while open and visible; `None` when closed).
    pub(super) fn next_wakeup(&self) -> Option<Instant> {
        let w = self.window.as_ref()?;
        if !w.is_visible() {
            return None;
        }
        self.next_idle_redraw
    }
}

impl App {
    /// Syncs theme changes onto the open Flow Control Monitor window, if any.
    pub(super) fn flow_monitor_follow_theme(&self) {
        if let Some(w) = &self.flow_monitor.window {
            w.follow_theme(self.panel_theme());
        }
    }

    /// Dispatches events for the Flow Control Monitor window. Returns false for other windows.
    pub(super) fn flow_monitor_event(&mut self, id: WindowId, event: &WindowEvent) -> bool {
        let Some(w) = self.flow_monitor.window.as_mut() else {
            return false;
        };
        if w.id() != id {
            return false;
        }
        match w.event(event) {
            FlowMonitorEvent::Close => {
                self.flow_monitor.close_by_user(&mut self.globals);
                if self.key_aux == Some(id) {
                    self.key_aux = None;
                }
                self.globals_changed(false);
                if let Some(s) = self.settings.as_ref() {
                    s.request_redraw();
                }
                return true;
            }
            FlowMonitorEvent::BecameVisible => {
                self.flow_monitor.monitor.invalidate_redraw();
                self.flow_monitor.last_sample = None;
            }
            FlowMonitorEvent::None => {}
        }
        if matches!(event, WindowEvent::RedrawRequested)
            && let Some(w) = self.flow_monitor.window.as_mut()
        {
            w.redraw();
        }
        true
    }

    /// Synchronizes the Flow Control Monitor window with `ShowSSHFlowControlMonitor` and samples
    /// active telemetry ONLY while open. Returns `None` when closed (zero idle wakeups).
    pub(super) fn flow_monitor_tick(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        let want = self.globals.bool(SETTING_KEY);
        if !want {
            if self.flow_monitor.window.is_some() || self.flow_monitor.monitor.is_open() {
                self.flow_monitor.close_from_setting();
            }
            self.flow_monitor.open_failed = false;
            return None;
        }

        let mut just_opened = false;
        if self.flow_monitor.window.is_none() {
            if self.flow_monitor.open_failed || self.gpu.is_none() || self.resident {
                return None;
            }
            let look = self.panel_theme();
            let Some(shared) = self.gpu.as_ref().map(super::Gpu::shared) else {
                return None;
            };
            match FlowMonitorWindow::open(event_loop, &shared, look) {
                Ok(w) => {
                    self.flow_monitor.window = Some(w);
                    self.flow_monitor.monitor.set_open(true);
                    self.flow_monitor.last_sample = None;
                    self.flow_monitor.next_idle_redraw = None;
                    just_opened = true;
                }
                Err(e) => {
                    self.flow_monitor.open_failed = true;
                    self.banners.set("window", format!("Could not open the window: {e}"));
                    return None;
                }
            }
        }

        let now_inst = Instant::now();
        let sample_due = just_opened
            || self.flow_monitor.next_idle_redraw.is_some_and(|d| now_inst >= d)
            || self.flow_monitor.last_sample.is_none_or(|t| now_inst.duration_since(t) >= Duration::from_secs_f64(SAMPLE_INTERVAL_SECS));

        if sample_due {
            let now_mono = crate::ssh_clock::monotonic(now_inst);
            let current_id = (!self.resident).then(|| self.tabs.get(self.active).map(|t| t.focused())).flatten().filter(|id| self.panes.contains_key(id));
            let pane_ids: Vec<crate::layout::PaneId> = self.panes.keys().copied().collect();
            let mut collected = Vec::with_capacity(pane_ids.len());
            for id in pane_ids {
                let bytes = self.panes.get(&id).map_or(0, |p| p.bytes_received());
                let name = self.session_label(id).0;
                let chain = self.panes.get(&id).and_then(|p| p.conductor.as_deref()).map(|c| c.chain_flow_telemetry(now_mono)).unwrap_or_default();
                collected.push((id.to_string(), name, bytes, chain));
            }
            let samples: Vec<SessionSample<'_>> = collected
                .iter()
                .map(|(sid, sname, bytes, chain)| SessionSample { session_id: sid, session_name: sname, bytes_received: *bytes, chain })
                .collect();
            let current_str = current_id.map(|id| id.to_string());
            let model = self.flow_monitor.monitor.sample(now_mono, &samples, current_str.as_deref());
            self.flow_monitor.last_sample = Some(now_inst);

            let visible = self.flow_monitor.window.as_ref().is_some_and(FlowMonitorWindow::is_visible);
            if self.flow_monitor.monitor.should_redraw(&model, visible, now_mono) {
                if let Some(w) = self.flow_monitor.window.as_mut() {
                    w.set_model(model);
                }
                self.flow_monitor.next_idle_redraw = Some(now_inst + Duration::from_secs_f64(IDLE_REDRAW_INTERVAL_SECS));
            } else if visible && self.flow_monitor.next_idle_redraw.is_none_or(|d| now_inst >= d) {
                self.flow_monitor.next_idle_redraw = Some(now_inst + Duration::from_secs_f64(IDLE_REDRAW_INTERVAL_SECS));
            }
        }

        self.flow_monitor.next_wakeup()
    }
}

fn draw_body(ui: &mut egui::Ui, model: &MonitorModel) {
    egui::CentralPanel::default().show(ui, |ui| {
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.add_space(MARGIN * 0.5);
            if !model.has_session {
                ui.label(egui::RichText::new("No current session.").color(ui.visuals().weak_text_color()));
                return;
            }
            let session_title = format!("Session: {}", model.session_name.as_deref().unwrap_or(""));
            ui.label(egui::RichText::new(session_title).strong());
            if model.connections.is_empty() {
                ui.add_space(4.0);
                ui.label(egui::RichText::new("This session has no SSH Integration connection.").color(ui.visuals().weak_text_color()));
                return;
            }

            ui.add_space(GAP);
            draw_chart(ui, &flow_monitor::received_chart(&model.received, model.now));

            for conn in &model.connections {
                ui.add_space(GAP);
                ui.separator();
                ui.add_space(GAP * 0.5);
                ui.label(egui::RichText::new(format!("Depth {}: {}", conn.depth, conn.name)).strong());
                let latest = conn.history.samples.back().and_then(|s| s.snapshot.as_ref());
                if let Some(reason) = &conn.reason_off {
                    ui.label(egui::RichText::new(reason).color(ui.visuals().weak_text_color()));
                } else if let Some(snap) = latest {
                    ui.label(egui::RichText::new(flow_monitor::connection_summary(conn, snap)).color(ui.visuals().weak_text_color()));
                }

                if !conn.history.samples.iter().any(|s| s.snapshot.is_some()) {
                    if !conn.round_trips.is_empty() {
                        ui.add_space(GAP);
                        draw_chart(ui, &flow_monitor::round_trips_chart(conn, model.now));
                    }
                    continue;
                }

                for chart in flow_monitor::connection_charts(conn, model.now) {
                    ui.add_space(GAP);
                    draw_chart(ui, &chart);
                }

                if let Some(snap) = latest {
                    ui.add_space(GAP);
                    ui.add(egui::Label::new(egui::RichText::new(flow_monitor::statistics_text(snap)).monospace().small()).selectable(true));
                    ui.add_space(GAP);
                    ui.add(egui::Label::new(egui::RichText::new(flow_monitor::event_list_text(snap, model.now)).monospace().small()).selectable(true));
                    ui.add_space(GAP);
                    ui.add(egui::Label::new(egui::RichText::new(flow_monitor::bucket_table_text(snap)).monospace().small()).selectable(true));
                    ui.add_space(GAP);
                    ui.add(egui::Label::new(egui::RichText::new(flow_monitor::flow_table_text(snap)).monospace().small()).selectable(true));
                }
            }
            ui.add_space(MARGIN);
        });
    });
}

fn draw_chart(ui: &mut egui::Ui, chart: &Chart) {
    let width = ui.available_width().max(120.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, CHART_HEIGHT), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }

    let painter = ui.painter();
    let dark = ui.visuals().dark_mode;
    let small_font = egui::TextStyle::Small.resolve(ui.style());
    let line_h = ui.fonts_mut(|f| f.row_height(&small_font)).ceil().max(12.0);
    let label_color = ui.visuals().weak_text_color();
    let grid_color = ui.visuals().widgets.noninteractive.bg_stroke.color;

    // Header: chart title + colored series legend.
    let mut legend_x = rect.min.x;
    let title_galley = painter.layout_no_wrap(chart.title.clone(), small_font.clone(), ui.visuals().strong_text_color());
    let title_w = title_galley.size().x;
    painter.galley(egui::pos2(legend_x, rect.min.y), title_galley, ui.visuals().strong_text_color());
    legend_x += (AXIS_WIDTH + 4.0).max(title_w + 12.0);
    for s in &chart.series {
        let color = series_color(s.color, dark);
        let text = format!("{} {}", s.label, chart.latest_text(s));
        let galley = painter.layout_no_wrap(text, small_font.clone(), color);
        if legend_x + galley.size().x > rect.max.x {
            break;
        }
        let w = galley.size().x;
        painter.galley(egui::pos2(legend_x, rect.min.y), galley, color);
        legend_x += w + 12.0;
    }

    let plot = egui::Rect::from_min_max(
        egui::pos2(rect.min.x + AXIS_WIDTH, rect.min.y + line_h + 4.0),
        egui::pos2(rect.max.x, rect.max.y - line_h - 4.0),
    );
    if plot.width() <= 1.0 || plot.height() <= 1.0 {
        return;
    }
    painter.rect_filled(plot, 0.0, ui.visuals().extreme_bg_color);
    painter.rect_stroke(plot, 0.0, egui::Stroke::new(1.0, grid_color), egui::StrokeKind::Inside);

    let mut min_v = f64::INFINITY;
    let mut max_v = f64::NEG_INFINITY;
    let mut any_value = false;
    for s in &chart.series {
        for p in &s.points {
            if let Some(v) = p.value.filter(|v| v.is_finite()) {
                min_v = min_v.min(v);
                max_v = max_v.max(v);
                any_value = true;
            }
        }
        if let Some(band) = &s.band {
            for b in band {
                for v in [b.least, b.most].into_iter().flatten().filter(|v| v.is_finite()) {
                    min_v = min_v.min(v);
                    max_v = max_v.max(v);
                    any_value = true;
                }
            }
        }
    }

    if !any_value {
        painter.text(plot.center(), egui::Align2::CENTER_CENTER, "No data yet", small_font, label_color);
        return;
    }

    let ceiling = chart.unit.ceiling(max_v.max(0.0));
    let bottom = if min_v < 0.0 { -chart.unit.ceiling(-min_v) } else { 0.0 };
    let span = (ceiling - bottom).max(1e-9);
    let y_of = |v: f64| -> f32 { plot.max.y - (((v - bottom) / span) as f32) * plot.height() };
    let x_of = |t: f64| -> f32 { plot.min.x + (((t - (chart.now - chart.duration)) / chart.duration) as f32) * plot.width() };

    let grid_values = if bottom < 0.0 { [bottom, 0.0, ceiling] } else { [0.0, ceiling * 0.5, ceiling] };
    for (idx, val) in grid_values.iter().enumerate() {
        let gy = y_of(*val);
        if idx == 1 {
            painter.line_segment([egui::pos2(plot.min.x, gy), egui::pos2(plot.max.x, gy)], egui::Stroke::new(1.0, grid_color));
        }
        let text = chart.unit.format(*val);
        let galley = painter.layout_no_wrap(text, small_font.clone(), label_color);
        let ly = (gy - galley.size().y * 0.5).clamp(plot.min.y, (plot.max.y - galley.size().y).max(plot.min.y));
        let lx = (plot.min.x - galley.size().x - 4.0).max(rect.min.x);
        painter.galley(egui::pos2(lx, ly), galley, label_color);
    }

    let x_ticks = [(-chart.duration, format!("-{} s", chart.duration as i32)), (-chart.duration * 0.5, format!("-{} s", (chart.duration * 0.5) as i32)), (0.0, "now".to_string())];
    for (offset, label) in x_ticks {
        let galley = painter.layout_no_wrap(label, small_font.clone(), label_color);
        let cx = x_of(chart.now + offset);
        let lx = (cx - galley.size().x * 0.5).clamp(plot.min.x, (plot.max.x - galley.size().x).max(plot.min.x));
        painter.galley(egui::pos2(lx, plot.max.y + 2.0), galley, label_color);
    }

    let clipped = painter.with_clip_rect(plot);
    for s in &chart.series {
        let color = series_color(s.color, dark);
        if let Some(band) = &s.band {
            draw_band(&clipped, band, color, &x_of, &y_of);
        } else {
            draw_points(&clipped, &s.points, color, s.dashed, &x_of, &y_of);
        }
    }
}

fn draw_points(painter: &egui::Painter, points: &[Point], color: egui::Color32, dashed: bool, x_of: &dyn Fn(f64) -> f32, y_of: &dyn Fn(f64) -> f32) {
    let stroke = egui::Stroke::new(1.5, color);
    let mut run = Vec::new();
    let flush = |pts: &mut Vec<egui::Pos2>| {
        if pts.len() >= 2 {
            if dashed {
                draw_dashed_polyline(painter, pts, stroke, 4.0, 3.0);
            } else {
                painter.add(egui::Shape::line(std::mem::take(pts), stroke));
            }
        }
        pts.clear();
    };
    for p in points {
        if let Some(v) = p.value.filter(|v| v.is_finite()) {
            run.push(egui::pos2(x_of(p.time), y_of(v)));
        } else {
            flush(&mut run);
        }
    }
    flush(&mut run);
}

fn draw_dashed_polyline(painter: &egui::Painter, pts: &[egui::Pos2], stroke: egui::Stroke, dash: f32, gap: f32) {
    let mut drawing = true;
    let mut left = dash;
    for pair in pts.windows(2) {
        let mut a = pair[0];
        let b = pair[1];
        let mut rem = a.distance(b);
        if rem <= 1e-4 {
            continue;
        }
        let dir = (b - a) / rem;
        while rem > 1e-4 {
            let step = rem.min(left);
            let next = a + dir * step;
            if drawing {
                painter.line_segment([a, next], stroke);
            }
            a = next;
            rem -= step;
            left -= step;
            if left <= 1e-4 {
                drawing = !drawing;
                left = if drawing { dash } else { gap };
            }
        }
    }
}

fn draw_band(painter: &egui::Painter, band: &[Band], color: egui::Color32, x_of: &dyn Fn(f64) -> f32, y_of: &dyn Fn(f64) -> f32) {
    let fill = egui::Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 90);
    let edge_stroke = egui::Stroke::new(0.75, color);
    let mut run: Vec<(f32, f32, f32)> = Vec::new();
    let flush = |pts: &mut Vec<(f32, f32, f32)>| {
        if pts.len() >= 2 {
            let mut mesh = egui::Mesh::default();
            for (i, &(x, y_low, y_high)) in pts.iter().enumerate() {
                mesh.colored_vertex(egui::pos2(x, y_high), fill);
                mesh.colored_vertex(egui::pos2(x, y_low), fill);
                if i > 0 {
                    let base = ((i - 1) * 2) as u32;
                    mesh.add_triangle(base, base + 1, base + 2);
                    mesh.add_triangle(base + 1, base + 3, base + 2);
                }
            }
            painter.add(egui::Shape::mesh(mesh));
            let top: Vec<egui::Pos2> = pts.iter().map(|&(x, _, y_high)| egui::pos2(x, y_high)).collect();
            let bot: Vec<egui::Pos2> = pts.iter().map(|&(x, y_low, _)| egui::pos2(x, y_low)).collect();
            painter.add(egui::Shape::line(top, edge_stroke));
            painter.add(egui::Shape::line(bot, edge_stroke));
        }
        pts.clear();
    };
    for b in band {
        if let (Some(least), Some(most)) = (b.least.filter(|v| v.is_finite()), b.most.filter(|v| v.is_finite())) {
            run.push((x_of(b.time), y_of(least), y_of(most)));
        } else {
            flush(&mut run);
        }
    }
    flush(&mut run);
}

fn series_color(color: SeriesColor, dark: bool) -> egui::Color32 {
    match (color, dark) {
        (SeriesColor::Blue, true) => egui::Color32::from_rgb(0x4f, 0xa3, 0xff),
        (SeriesColor::Blue, false) => egui::Color32::from_rgb(0x00, 0x7a, 0xff),
        (SeriesColor::Orange, true) => egui::Color32::from_rgb(0xff, 0x9f, 0x0a),
        (SeriesColor::Orange, false) => egui::Color32::from_rgb(0xff, 0x95, 0x00),
        (SeriesColor::Brown, true) => egui::Color32::from_rgb(0xac, 0x8e, 0x68),
        (SeriesColor::Brown, false) => egui::Color32::from_rgb(0xa2, 0x84, 0x5e),
        (SeriesColor::Gray, true) => egui::Color32::from_rgb(0x98, 0x98, 0x9d),
        (SeriesColor::Gray, false) => egui::Color32::from_rgb(0x8e, 0x8e, 0x93),
        (SeriesColor::Purple, true) => egui::Color32::from_rgb(0xbf, 0x5a, 0xf2),
        (SeriesColor::Purple, false) => egui::Color32::from_rgb(0xaf, 0x52, 0xde),
        (SeriesColor::Red, true) => egui::Color32::from_rgb(0xff, 0x45, 0x3a),
        (SeriesColor::Red, false) => egui::Color32::from_rgb(0xff, 0x3b, 0x30),
        (SeriesColor::Green, true) => egui::Color32::from_rgb(0x32, 0xd7, 0x4b),
        (SeriesColor::Green, false) => egui::Color32::from_rgb(0x28, 0xcd, 0x41),
        (SeriesColor::Teal, true) => egui::Color32::from_rgb(0x64, 0xd2, 0xff),
        (SeriesColor::Teal, false) => egui::Color32::from_rgb(0x30, 0xb0, 0xc7),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conductor::ConductorFlowTelemetry;
    use crate::flow_control::{Flow, FramerFlowController, Parameters};
    use crate::flow_monitor::FlowControlHistory;
    use crate::menus::Chord;

    #[test]
    fn charts_and_body_render_without_panicking() {
        let mut cmds = Vec::new();
        let mut fc = FramerFlowController::new(0.0, false, Parameters::default(), &mut cmds);
        fc.round_trip_did_complete(0.0, 0.05);
        let mut hist = FlowControlHistory::default();
        for step in 1..=20 {
            let t = (step as f64) * 0.5;
            fc.frame_did_arrive(t, Flow::Leader, ((t - 0.03) * 1000.0) as i64, 400, true, false, None, &mut cmds);
            fc.flow_did_consume(Flow::Leader, 400, t);
            hist.record(fc.snapshot(t), t);
        }
        let telemetry = ConductorFlowTelemetry {
            depth: 0,
            guid: "g1".into(),
            host: "host".into(),
            name: "host".into(),
            framing: true,
            flow_control_available: true,
            flow_on_pending: false,
            flow_version: 2,
            flow_clock_name: Some("monotonic".into()),
            flow_off_reason: None,
            round_trips: vec![],
            snapshot: Some(fc.snapshot(10.0)),
        };
        let mut monitor = Monitor::new();
        monitor.set_open(true);
        let model = monitor.sample(10.0, &[SessionSample { session_id: "s1", session_name: "zsh", bytes_received: 8000, chain: &[telemetry] }], Some("s1"));

        let ctx = egui::Context::default();
        let mut shapes = 0usize;
        for _ in 0..2 {
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(660.0, 820.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| draw_body(ui, &model));
            out.textures_delta.clear();
            shapes = out.shapes.len();
        }
        assert!(shapes > 10, "monitor body should emit chart and text shapes");
    }

    #[test]
    fn closed_monitor_schedules_no_wakeup_and_shortcut_w_closes() {
        let state = State::default();
        assert_eq!(state.next_wakeup(), None, "closed monitor has zero wakeups");

        assert!(is_close_chord(&Chord { key: ChordKey::Char('w'), cmd: true, alt: false, shift: false, ctrl: false }));
        assert!(!is_close_chord(&Chord { key: ChordKey::Char('w'), cmd: true, alt: true, shift: false, ctrl: false }));
        assert!(!is_close_chord(&Chord { key: ChordKey::Char('q'), cmd: true, alt: false, shift: false, ctrl: false }));
    }

    #[test]
    fn close_event_requests_settings_redraw() {
        let src = include_str!("flow_monitor_ui.rs").split("#[cfg(test)]").next().unwrap();
        let body = &src[src.find("fn flow_monitor_event(").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        assert!(body.contains("self.settings.as_ref()") && body.contains("request_redraw()"));
    }
}
