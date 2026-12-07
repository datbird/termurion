//! What output asks of the window: focus, attention, frames, the cursor guide, the tab color.

use std::time::{Duration, Instant};

#[cfg(not(target_os = "macos"))]
use winit::dpi::{PhysicalPosition, PhysicalSize};

use super::*;
use crate::chrome::ResizePermission;
use crate::osc1337::{self, Attention};
use crate::screen::Request;

/// How long the pointer rests on a tab before its tooltip shows.
pub(super) const TIP_DELAY: Duration = Duration::from_millis(500);

/// The Tab Color picker's no-color entry (iTerm2's "Default" swatch, index 0 of
/// `ColorsMenuItemView`).
pub(super) const NO_COLOR: &str = "Default";

/// The Tab Color picker's entry that opens Windows' color dialog.
pub(super) const CHOOSE_COLOR: &str = "Choose Color\u{2026}";

/// The session values a picked tab color writes (`PTYSession setTabColorByUI:`): "Use Tab
/// Color" and "Tab Color", or "Use Tab Color" off for none. With `separate` (the profile's
/// "Use Separate Colors for Light and Dark Mode") the Dark and Light variants are written
/// too, so the pick shows in both modes (`allTabColorKeysForBaseKey:`).
pub(super) fn tab_color_values(color: Option<crate::palette::Rgb>, separate: bool) -> Vec<(String, Option<toml::Value>)> {
    let keys = |base: &str| -> Vec<String> {
        if separate { vec![base.to_string(), format!("{base} (Dark)"), format!("{base} (Light)")] } else { vec![base.to_string()] }
    };
    let mut values: Vec<(String, Option<toml::Value>)> = keys("Use Tab Color").into_iter().map(|k| (k, Some(toml::Value::Boolean(color.is_some())))).collect();
    if let Some(c) = color {
        let v = crate::settings_ui::value_of_rgb([c.r, c.g, c.b]);
        values.extend(keys("Tab Color").into_iter().map(|k| (k, Some(v.clone()))));
    }
    values
}

/// The session values `SetColors=badge=...` writes (`screenSetColor:profileKey:` on the badge
/// key): "Badge Color" at alpha 1 (iTerm2 writes the color dictionary whole), and with
/// `separate` the Dark and Light variants too, as the tab color does.
pub(super) fn badge_color_values(color: crate::palette::Rgb, separate: bool) -> Vec<(String, Option<toml::Value>)> {
    let mut v = match crate::profile::color_value(color) {
        toml::Value::Table(t) => t,
        other => return vec![("Badge Color".to_string(), Some(other))],
    };
    v.insert("a".into(), toml::Value::Float(1.0));
    let value = toml::Value::Table(v);
    let keys = if separate { vec!["Badge Color".to_string(), "Badge Color (Dark)".into(), "Badge Color (Light)".into()] } else { vec!["Badge Color".to_string()] };
    keys.into_iter().map(|k| (k, Some(value.clone()))).collect()
}

/// The tooltip of a tab (`PT:8701-8723`): "Name", "Profile" and "Command" lines, the name
/// the tab's label (`tab_label`) without HTML when `html`, the profile the saved original's
/// name for a session copy (`original_name`) else the profile's own, and "None" for no
/// command. None when `disabled`.
pub(super) fn tip_text(disabled: bool, label: &str, html: bool, profile_name: &str, original_name: Option<&str>, command: &str) -> Option<String> {
    if disabled {
        return None;
    }
    let name = crate::tab_layout::plain_title(label, html);
    Some(crate::tab_layout::tooltip(&name, original_name.unwrap_or(profile_name), Some(command).filter(|c| !c.is_empty())))
}

/// A tab's label as iTerm2 keeps it (`PTYTab labelForActiveSession`, `TAB:735-751`): the
/// title, a line break and the subtitle, the break kept when the subtitle is empty.
pub(super) fn tab_label(title: &str, subtitle: &str) -> String {
    format!("{title}\n{subtitle}")
}

/// A session profile's own name, and its saved original's name when it is a session copy
/// whose original still exists (iTerm2 looks the Guid up in the saved profiles, then the
/// copy's "Original Guid").
fn tip_profile_names(store: &crate::store::Store, guid: &str) -> (String, Option<String>) {
    let own = store.get(guid).map(|p| p.name()).unwrap_or_default();
    let shared = store.shared_guid(guid);
    let original = (shared != guid).then(|| store.get(&shared)).flatten().map(|p| p.name());
    (own, original)
}

/// The sessions that take a title a program set in `from` (`tabDidSetWindowTitle:to:`,
/// `PT:15578-15584`): every other pane of its window when SeparateWindowTitlePerTab
/// (`separate`) is off, else none.
pub(super) fn share_targets(panes_in_window: &[PaneId], from: PaneId, separate: bool) -> Vec<PaneId> {
    if !crate::wintitle::shares_title(separate) {
        return Vec::new();
    }
    panes_in_window.iter().copied().filter(|&p| p != from).collect()
}

/// How long RequestAttention's pane flash and fireworks last.
pub(super) const FLASH_DURATION: Duration = Duration::from_millis(300);
pub(super) const FIREWORKS: Duration = Duration::from_millis(1200);

impl App {
    pub(super) fn window_request(&mut self, pane: PaneId, r: Request) {
        match r {
            Request::Trigger(t) => self.trigger_request(pane, t),
            Request::Bell { count } => self.ring_bell(pane, count),
            Request::Osc7Disabled => self.osc7_disabled(),
            Request::Notify { title, message } => self.terminal_alert(pane, title, message),
            Request::WindowTitle(title) => self.share_window_title(pane, title),
            Request::SetBadge(t) => self.set_badge(pane, Some(t)),
            Request::BadgeRefused => self.set_badge(pane, None),
            Request::HostChanged(left_on) => self.host_changed(pane, left_on),
            Request::HostMoved { previous, current, mode, title } => self.host_moved(pane, previous, current, mode, title),
            Request::ShellIntegrationReported { version, shell } => self.shell_integration_reported(pane, version, shell),
            // The bar appeared or went (the Progress Bar Changed trigger fired with it).
            Request::Progress(_) => self.redraw_pane_window(pane),
            Request::ProgramStatusAnnounce(records) => self.program_status_announced(pane, records),
            Request::CommandEnded { code, mark } => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    p.fx_signal.command_ended(Instant::now());
                }
                // Read the output only for a consumer that will use it (2,000 rows at most).
                if self.streaming_chats.is_empty() && !self.codecierge_reads(pane) {
                    return;
                }
                let Some(f) = self.panes.get(&pane).and_then(|p| p.own().finished_command(mark)) else { return };
                self.stream_command(pane, code, f.clone());
                self.codecierge_command_exited(pane, f, code);
            }
            Request::CommandAborted(f) => {
                self.stream_command(pane, None, (*f).clone());
                self.codecierge_command_exited(pane, *f, None);
            }
            Request::CursorGuide(on) => {
                self.show_guide.insert(pane, on);
                self.redraw();
            }
            Request::Attention(a) => self.attention(pane, a),
            Request::Disinter => self.disinter(pane),
            Request::StealFocus => {
                let allow = files_ui::ask("A control sequence attempted to activate a session. Allow it?");
                self.steal_asked = Some(Instant::now());
                if allow {
                    self.reveal(pane);
                }
            }
            Request::ReportCellSize => {
                let scale = self.scale() as f64;
                let (w, h) = self.pane_cell(pane);
                let reply = format!(
                    "\x1b]1337;ReportCellSize={};{};{}\x1b\\",
                    osc1337::number(h as f64 / scale),
                    osc1337::number(w as f64 / scale),
                    osc1337::number(scale)
                );
                self.reply(pane, reply.as_bytes());
            }
            Request::ReportWindowFrame => {
                let Some((x, y, w, h)) = self.window_points() else { return };
                let n = osc1337::number;
                let reply = format!("\x1b]1337;WindowFrame={};{};{};{}\x1b\\", n(x), n(y), n(w), n(h));
                self.reply(pane, reply.as_bytes());
            }
            Request::ReportScreenFrames => {
                // Frames are measured from the primary monitor; unknown, so no answer.
                let Some(space) = self.frame_space() else { return };
                let n = osc1337::number;
                let frames: Vec<String> = space
                    .screens
                    .iter()
                    .map(|&f| {
                        let (x, y, w, h) = osc1337::to_points_at(f, space.primary, space.scale);
                        format!("{},{},{},{}", n(x), n(y), n(w), n(h))
                    })
                    .collect();
                let reply = format!("\x1b]1337;ScreenFrames={}\x1b\\", frames.join(";"));
                self.reply(pane, reply.as_bytes());
            }
            Request::SetWindowFrame(x, y, w, h) => self.set_window_frame(pane, x, y, w, h),
            Request::TabColor(c) => {
                match c {
                    Some(c) => self.tab_colors.insert(pane, c),
                    None => self.tab_colors.remove(&pane),
                };
                self.redraw();
            }
            Request::BadgeColor(c) => {
                let Some(pr) = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)) else { return };
                let separate = pr.bool("Use Separate Colors for Light and Dark Mode");
                self.set_session_values(pane, &badge_color_values(crate::palette::rgb(c.r, c.g, c.b), separate));
            }
            Request::ColorPreset(name) => self.escape_preset(pane, &name),
            Request::NamedColor(name, c) => {
                if let Some(p) = self.panes.get_mut(&pane) {
                    p.screen().set_named_color(&name, c);
                    self.redraw();
                }
            }
            Request::AskClearHistory => self.ask_clear_history(pane),
            Request::AskDecrqcra => self.ask_decrqcra(pane),
            Request::SavedClearHistory(allowed) => self.announcement_answered_by_saved(crate::emu::CLEAR_HISTORY_KEY, crate::emu::CLEAR_HISTORY_TEXT, if allowed { crate::emu::ALWAYS_ALLOW } else { crate::emu::ALWAYS_DENY }),
            Request::SavedDecrqcra(yes) => self.announcement_answered_by_saved(crate::emu::DECRQCRA_ID, crate::emu::DECRQCRA_TEXT, if yes { "Yes" } else { "No" }),
            Request::PromptShown => self.agent_resume_prompt(pane),
            Request::Print(job) => self.print_request(pane, job),
            Request::HistoryRebased { below, by, api_from } => {
                // A command the AI is running names its first row in the API numbering.
                if let Some(run) = self.ai_execs.get_mut(&pane) {
                    run.start_line = super::ai_exec_app::rebased_start(run.start_line, api_from, by);
                }
                // The Captured Output tool's Clear line names a row the same way an entry does.
                if let Some(st) = self.belt.tools.get_mut(&crate::toolbelt::ToolId::CapturedOutput)
                    && st.cleared_pane == Some(pane) && st.cleared.abs_line != i64::MIN && st.cleared.abs_line < below {
                        st.cleared.abs_line -= by;
                    }
            }
            Request::SetProfile(name) => self.set_profile_request(pane, name),
            Request::SetProfileProperty(pairs) => self.set_property_request(pane, pairs),
            Request::SetBackgroundImageFile(value) => self.set_background_request(pane, value),
            Request::OpenUrl(value) => self.open_url_request(pane, value),
            Request::ReportVariable(value) => self.report_variable_request(pane, value),
            Request::RequestUpload(value) => self.upload_request(pane, value),
            Request::SshWillBegin | Request::SshSendConductor(_) | Request::SshEnd(_) => self.ssh_request(pane, r),
            Request::ClipboardWrite(_) | Request::ClipboardRead(_) => {}
            Request::OfferKeyReportingReset => self.offer_key_reporting_reset(pane),
            Request::DismissKeyReportingOffer => self.dismiss_key_reporting_offer(pane),
        }
    }

    fn reply(&mut self, pane: PaneId, bytes: &[u8]) {
        if let Some(p) = self.panes.get_mut(&pane) {
            p.reply(bytes);
        }
    }

    fn attention(&mut self, pane: PaneId, a: Attention) {
        use crate::platform::window::Flash;
        match a {
            // The taskbar flashes share the per-window floor with the Bounce trigger (B6).
            Attention::Once => self.flash_taskbar_raw(Flash::Once),
            Attention::Start => self.flash_taskbar_raw(Flash::UntilFront),
            Attention::Stop => self.flash_taskbar_raw(Flash::Stop),
            // Always the whole pane, whatever TraditionalVisualBell says (`PS:17176-17178`),
            // through the one visual floor.
            Attention::Flash => self.start_flash(pane, crate::bell::Visual::FullFlash, Instant::now()),
            Attention::Fireworks => {
                let at = self.panes.get(&pane).map(|p| {
                    let own = p.own();
                    let g = own.term().grid();
                    (g.cursor.point.column.0, (g.cursor.point.line.0 + g.display_offset() as i32).max(0) as usize)
                });
                if let Some(at) = at {
                    self.fireworks.insert(pane, (Instant::now(), at));
                    self.redraw();
                }
            }
        }
    }

    /// StealFocus: the pane's tab comes forward, the pane takes focus, and the window comes
    /// to the front (Windows may only flash its taskbar button instead).
    fn reveal(&mut self, pane: PaneId) {
        if let Some(t) = self.tabs.iter().position(|t| t.layout.panes().contains(&pane)) {
            self.select_tab(t);
            self.tabs[t].set_focused(pane);
        }
        self.bring_forward();
        if let Some(hwnd) = self.hwnd() {
            if !crate::platform::window::set_foreground(hwnd) {
                self.attention(pane, Attention::Once);
            }
        }
        self.relayout();
    }

    /// The window's frame in AppKit points (y up from the bottom of the primary monitor).
    fn window_points(&self) -> Option<(f64, f64, f64, f64)> {
        let g = self.gpu.as_ref()?;
        let pos = g.window.outer_position().ok()?;
        let size = g.window.outer_size();
        let space = self.frame_space()?;
        let (x, y, w, h) = (pos.x as f64 / space.unit, pos.y as f64 / space.unit, size.width as f64 / space.unit, size.height as f64 / space.unit);
        Some(osc1337::to_points_at((x, y, w, h), space.primary, space.scale))
    }

    /// The space SetWindowFrame and the reports measure in (see `FrameSpace`); None when the
    /// primary monitor is unknown.
    fn frame_space(&self) -> Option<FrameSpace> {
        let g = self.gpu.as_ref()?;
        let window_scale = g.window.scale_factor();
        let monitors = || g.window.available_monitors().map(|m| ((m.position().x as f64, m.position().y as f64, m.size().width as f64, m.size().height as f64), m.scale_factor())).collect::<Vec<_>>();
        // macOS: winit gives each display's origin and size in that display's own pixels, so a 2x
        // panel and a 1x external are not one space. Points are: everything is measured in them.
        #[cfg(target_os = "macos")]
        {
            let full = osc1337::monitors_in_points(&monitors());
            let primary = osc1337::primary_of(&full)?;
            // The visible frames leave out the menu bar and Dock, as upstream clamps to them.
            let screens = crate::platform::display::visible_screens().filter(|v| !v.is_empty()).unwrap_or(full);
            Some(FrameSpace { screens, primary, unit: window_scale, scale: 1.0 })
        }
        // Windows and X11 list every monitor in one pixel space.
        #[cfg(not(target_os = "macos"))]
        {
            let (screens, primary) = match primary_height() {
                Some(h) => (work_areas(), (0.0, 0.0, 0.0, h)),
                None => {
                    let px: Vec<osc1337::Frame> = monitors().into_iter().map(|(f, _)| f).collect();
                    let primary = osc1337::primary_of(&px)?;
                    // X11: keep clear of the panels (`_NET_WORKAREA`); with none published, whole monitors.
                    match crate::platform::display::desktop_work_area() {
                        Some(work) => (osc1337::within_work_area(&px, work), primary),
                        None => (px, primary),
                    }
                }
            };
            Some(FrameSpace { screens, primary, unit: 1.0, scale: window_scale })
        }
    }

    /// A program in `pane` set or reset its title: with SeparateWindowTitlePerTab off every
    /// other session of the window (the current one, entered for the request) takes it.
    /// `set_title` asks nothing back, so two panes never answer each other.
    fn share_window_title(&mut self, pane: PaneId, title: Option<String>) {
        let window: Vec<PaneId> = self.tabs.iter().flat_map(|t| t.layout.panes()).collect();
        let targets = share_targets(&window, pane, self.globals.bool("SeparateWindowTitlePerTab"));
        for id in targets {
            if let Some(p) = self.panes.get_mut(&id) {
                p.own_mut().set_title(title.clone());
            }
        }
        self.tools_changed();
        self.redraw();
        // The tab's title follows the session's: checked once for the batch.
        super::tab::note_changed(pane);
    }

    fn set_window_frame(&mut self, pane: PaneId, x: f64, y: f64, w: f64, h: f64) {
        // Only a pane the permission allows: the focused pane of the focused window when
        // the profile refuses unfocused sessions (`PS:15717-15726`).
        let focused = self.focused && self.focused_id() == Some(pane);
        let permission = self.profile_of(pane).map_or(ResizePermission::Allowed, |p| {
            crate::chrome::resize_permission(p.bool("Disable Window Resizing"), p.bool("Disable Window Resizing by Unfocused Sessions"), focused)
        });
        let Some(g) = &self.gpu else { return };
        if g.window.fullscreen().is_some() {
            return;
        }
        // A refusal is announced on the session, with Allow Once (`askToEnableTerminalInitiatedResizing:`).
        if permission != ResizePermission::Allowed {
            return self.ask_to_resize(pane, permission, (x, y, w, h));
        }
        self.apply_window_frame(x, y, w, h);
    }

    /// Moves and sizes the window to a frame in points, as the program asked (`reallySetPointSize:`).
    pub(super) fn apply_window_frame(&mut self, x: f64, y: f64, w: f64, h: f64) {
        let Some(g) = &self.gpu else { return };
        // Without the primary monitor the frame cannot be placed, so it is left alone.
        let Some(space) = self.frame_space() else { return };
        let (x, y, w, h) = osc1337::from_points_at((x, y, w, h), space.primary, space.scale);
        // The frame includes the title bar and borders; the inner size leaves them out.
        let (outer, inner) = (g.window.outer_size(), g.window.inner_size());
        let (dw, dh) = (outer.width.saturating_sub(inner.width) as f64, outer.height.saturating_sub(inner.height) as f64);
        // The frame came from program output: at least two cells each way (what a tab needs) plus
        // the frame, and the title bar's own floor; no bigger than the screens; part of it on one.
        let cell = self.cell();
        // A titled window cannot be dragged narrower than its title bar needs (`00ff77e7`).
        let floor = if cfg!(target_os = "macos") && !g.window.is_decorated() { None } else { crate::platform::display::min_track_size() }.unwrap_or((0.0, 0.0));
        let min = osc1337::minimum_frame_size(((dw + 2.0 * cell.0 as f64) / space.unit, (dh + 2.0 * cell.1 as f64) / space.unit), floor);
        let Some((x, y, w, h)) = osc1337::clamp_window_frame((x, y, w, h), min, &space.screens, osc1337::MIN_VISIBLE_POINTS * space.scale) else { return };
        // Wayland lets a program size its window but never place it: there the position is unknown.
        let placeable = g.window.outer_position().is_ok();
        if !placeable {
            crate::dlog!("SetWindowFrame: this display server does not let a window place itself, so only the size is applied");
        }
        // macOS: the frame is in points, and winit turns pixels into points with the window's scale as
        // each call runs, which a move to another screen changes in between. Hand it points.
        #[cfg(target_os = "macos")]
        {
            let ((lx, ly), (lw, lh)) = osc1337::logical_request((x, y, w, h), (dw, dh), g.window.scale_factor());
            if placeable {
                g.window.set_outer_position(winit::dpi::LogicalPosition::new(lx, ly));
            }
            let _ = crate::platform::caption::request_inner_size(&g.window, winit::dpi::LogicalSize::new(lw, lh));
        }
        #[cfg(not(target_os = "macos"))]
        {
            let (x, y, w, h) = (x * space.unit, y * space.unit, w * space.unit, h * space.unit);
            if placeable {
                g.window.set_outer_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
            }
            let _ = crate::platform::caption::request_inner_size(&g.window, PhysicalSize::new((w - dw).max(1.0).round() as u32, (h - dh).max(1.0).round() as u32));
        }
    }

    /// Active status of `t` (awake panes beat snoozed panes; focused pane first, else highest
    /// priority across panes) and the user's status priority patterns.
    pub(super) fn resolved_tab_status(&self, t: &Tab) -> (Option<crate::tabstatus::Status>, Vec<crate::status_tool::Pattern>) {
        let panes = t.layout.panes();
        let patterns = self.status_patterns();
        let st = self.resolved_tab_status_with(&panes, t.focused(), &patterns);
        (st, patterns)
    }

    pub(super) fn resolved_tab_status_with(&self, panes: &[PaneId], focused: PaneId, patterns: &[crate::status_tool::Pattern]) -> Option<crate::tabstatus::Status> {
        let entries: Vec<(PaneId, Option<crate::tabstatus::Status>, bool)> = panes
            .iter()
            .map(|&id| {
                let (st, snoozed) = self.panes.get(&id).map_or((None, false), |p| {
                    let own = p.own();
                    let active = own.tab_status.is_active().then(|| own.tab_status.clone());
                    let sn = active.is_some() && self.snoozes.is_snoozed(id, own.tab_status_gen);
                    (active, sn)
                });
                (id, st, snoozed)
            })
            .collect();
        let refs: Vec<(PaneId, Option<&crate::tabstatus::Status>, bool)> = entries.iter().map(|(id, st, sn)| (*id, st.as_ref(), *sn)).collect();
        crate::snooze::resolve_tab_status(focused, &refs, |s| crate::status_tool::priority(s.status.as_deref(), patterns)).cloned()
    }

    /// Panes in `t` with an active status (eligible for snooze).
    pub(super) fn tab_snoozable_panes(&self, t: &Tab) -> Vec<PaneId> {
        t.layout
            .panes()
            .into_iter()
            .filter(|id| self.panes.get(id).is_some_and(|p| p.own().tab_status.is_active()))
            .collect()
    }

    /// True when `t` has at least one active status and every active status in `t` is snoozed.
    pub(super) fn is_tab_snoozed(&self, t: &Tab) -> bool {
        let panes = self.tab_snoozable_panes(t);
        self.snoozes.all_snoozed(&panes, |id| self.panes.get(&id).filter(|p| p.own().tab_status.is_active()).map(|p| p.own().tab_status_gen))
    }

    /// Most urgent attention indicator among members of collapsed group `group_id`.
    pub(super) fn collapsed_group_attention(&self, group_id: &str, looks: &[scene::TabLook]) -> Option<scene::ChipAttention> {
        use crate::snooze::{AttentionCandidate, TabIconKind, most_urgent_attention_iter};
        let mut patterns_cache: Option<Vec<crate::status_tool::Pattern>> = None;
        let is_member = |t: &Tab| t.group.as_ref().is_some_and(|g| g.is_in(group_id));
        let candidates = self.tabs.iter().enumerate().filter(|(_, t)| is_member(t)).map(|(i, t)| {
            let look = &looks[i];
            let panes = t.layout.panes();
            let is_dead = self.panes.get(&t.focused()).is_some_and(|p| p.exited.is_some());
            let ringing_bell = panes.iter().any(|id| self.bell_icons.contains(id));
            let kind = if look.dot.is_some() {
                if look.snoozed { TabIconKind::None } else { TabIconKind::Status }
            } else {
                match look.icon {
                    Some(scene::TabIcon::Dead) => TabIconKind::Dead,
                    Some(scene::TabIcon::Bell) => TabIconKind::Bell,
                    Some(scene::TabIcon::NewOutput) => TabIconKind::NewOutput,
                    Some(scene::TabIcon::Idle) => TabIconKind::Idle,
                    None => TabIconKind::None,
                }
            };
            let status_priority = if kind == TabIconKind::Status {
                let patterns = patterns_cache.get_or_insert_with(|| self.status_patterns());
                let st = self.resolved_tab_status_with(&panes, t.focused(), patterns);
                crate::status_tool::priority(st.as_ref().and_then(|s| s.status.as_deref()), patterns)
            } else {
                0
            };
            AttentionCandidate { kind, status_priority, is_dead, ringing_bell }
        });
        let result = most_urgent_attention_iter(candidates)?;
        let (member_idx, _) = self.tabs.iter().enumerate().filter(|(_, t)| is_member(t)).nth(result.index)?;
        match result.kind {
            TabIconKind::Status => looks[member_idx].dot.map(scene::ChipAttention::Status),
            TabIconKind::Dead => Some(scene::ChipAttention::Icon(scene::TabIcon::Dead)),
            TabIconKind::Bell => Some(scene::ChipAttention::Icon(scene::TabIcon::Bell)),
            TabIconKind::NewOutput => Some(scene::ChipAttention::Icon(scene::TabIcon::NewOutput)),
            TabIconKind::Idle => Some(scene::ChipAttention::Icon(scene::TabIcon::Idle)),
            TabIconKind::None => None,
        }
    }

    /// A tab's title, subtitle (the status joined in), colors, icon, spinner, number, pin,
    /// group and its focused session's icon picture for the tab bar.
    pub(super) fn tab_look(&self, t: &Tab) -> scene::TabLook {
        let (st, patterns) = self.resolved_tab_status(t);
        self.tab_look_with(t, st.as_ref(), &patterns)
    }

    pub(super) fn tab_look_with(&self, t: &Tab, st: Option<&crate::tabstatus::Status>, patterns: &[crate::status_tool::Pattern]) -> scene::TabLook {
        // Edit Tab Title's (or the profile's) title evaluated; an empty one shows the session's.
        let title = crate::tab_layout::tab_title(self.tmux_tab_label(t.focused()), self.tab_title_text(t), || self.session_title(t.focused()));
        let panes = t.layout.panes();
        // The status text in its display form (`localizedStatusForDisplay`) joins the subtitle
        // line (`TAB:740-751`); when "Show status on tabs" is off, both the text and dot hide.
        let show_on_tabs = self.globals.bool(crate::status_tool::SUBTITLE_KEY);
        let status = st.and_then(|s| s.status.as_deref().filter(|t| !t.is_empty())).map(crate::status_tool::display_status);
        let subtitle = crate::tab_layout::subtitle_text(&self.subtitle_text(t.focused()), status.as_deref(), show_on_tabs);
        let subtitle_color = st.filter(|_| show_on_tabs && status.is_some()).and_then(|s| s.display_text_color(patterns));
        let dot = st.filter(|_| show_on_tabs).and_then(|s| s.display_dot_color(patterns));
        let snoozed = self.is_tab_snoozed(t);
        // A program's (or tmux's saved) tab color, else the profile's.
        let color = self.pane_tab_color(t.focused());
        let dead = self.panes.get(&t.focused()).is_some_and(|p| p.exited.is_some());
        let bell = panes.iter().any(|id| self.bell_icons.contains(id));
        let (new_output, idle) = self.activity_icons(&panes);
        let icon = scene::tab_icon(dot.is_some(), dead, bell, new_output, idle);
        let index = self.tabs.iter().position(|x| x.id == t.id);
        let foreground = index == Some(self.active);
        let hide = self.globals.bool("HideActivityIndicator");
        let state = |id: &PaneId| self.panes.get(id).map_or(crate::progress::Progress::Stopped, |p| p.screen().progress);
        let others: Vec<PaneId> = panes.iter().copied().filter(|id| *id != t.focused()).collect();
        let pstate = crate::progress::tab_progress(state(&t.focused()), &others.iter().map(state).collect::<Vec<_>>());
        let penabled = self.profile_of(t.focused()).is_none_or(|p| p.bool("Enable Progress Bars"));
        let ind = crate::progress::tab_indicator(hide, foreground, self.any_processing(&panes), penabled, pstate);
        let processing = ind == crate::progress::TabIndicator::Spinner;
        let paused_indicator = ind == crate::progress::TabIndicator::Pause;
        scene::TabLook { title, subtitle, subtitle_color, dot, snoozed, color, icon, processing, paused_indicator, number: index.map_or(0, |i| self.tab_display_number(i)), close_pressed: false, dragged: false, pinned: t.pinned, group: t.group.as_ref().map(|g| (g.name.clone(), g.color)), hidden: t.group.as_ref().is_some_and(|g| g.hidden()), icon_image: self.tab_icon_for(t.focused()), progress: self.tab_progress_look(t), previewed: self.tab_switcher_previewed_tab() == Some(t.id), multi_selected: self.multi_selected.len() >= 2 && self.multi_selected.contains(&t.id) }
    }

    /// Colors every pane of the tab (None: no color), as iTerm2's Tab Color does for each
    /// session of the tab (`PT:14655-14674`). The pick replaces a program's tab color for
    /// those panes, which would otherwise win over the profile's.
    pub(super) fn set_tab_color_for(&mut self, tab: usize, color: Option<crate::palette::Rgb>) {
        let Some(t) = self.tabs.get(tab) else { return };
        for pane in t.layout.panes() {
            self.tab_colors.remove(&pane);
            let separate = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).is_some_and(|p| p.bool("Use Separate Colors for Light and Dark Mode"));
            self.set_session_values(pane, &tab_color_values(color, separate));
        }
    }

    /// A tab's tooltip text (`PT tabView:toolTipForTabViewItem:`): its title without HTML, its
    /// focused session's profile and the command it started with. None with
    /// `DisableTabBarTooltips` or no such tab.
    pub(super) fn tab_tip_text(&self, tab: usize) -> Option<String> {
        let t = self.tabs.get(tab)?;
        let pane = self.panes.get(&t.focused())?;
        let (own, original) = tip_profile_names(&self.store, &pane.profile);
        let look = self.tab_look(t);
        tip_text(self.globals.bool("DisableTabBarTooltips"), &tab_label(&look.title, &look.subtitle), self.globals.bool("HTMLTabTitles"), &own, original.as_deref(), &pane.command)
    }

    /// A session's subtitle: its profile's Subtitle over the session's variables, as the badge.
    pub(super) fn subtitle_text(&self, pane: PaneId) -> String {
        let Some(p) = self.panes.get(&pane) else { return String::new() };
        let template = self.store.get(&p.profile).map(|pr| pr.string("Subtitle")).unwrap_or_default();
        let s = p.own();
        crate::badge::text(&template, &|n| s.trigger_var(n, 0))
    }

    /// Forgets pane flashes and fireworks that are over.
    pub(super) fn prune_attention(&mut self) {
        let now = Instant::now();
        self.flashes.retain(|_, t| now - *t < FLASH_DURATION);
        self.bell_indicators.retain(|_, (t, _)| now - *t < FLASH_DURATION);
        self.fireworks.retain(|_, (t, _)| now - *t < FIREWORKS);
    }

    /// Draws RequestAttention's pane flash and fireworks; says when to draw again.
    pub(super) fn draw_attention(&self, frame: &mut Frame, pane: PaneId, inner: Rect, cell: (f32, f32)) -> Option<Instant> {
        let now = Instant::now();
        // 13w seam S10: a browser pane's web view (a child window) covers its text area, so its
        // flash and bell icon draw on the scene-drawn toolbar strip instead.
        let showing = self.flashes.contains_key(&pane) || self.bell_indicators.contains_key(&pane);
        let inner = if showing && self.is_browser_pane(pane) { self.browser_flash_rect(pane).unwrap_or(inner) } else { inner };
        let mut next = None;
        let colors = self.panes.get(&pane).map(|p| p.screen_colors());
        let fg = colors.map(|c| c.1);
        if let (Some(t), Some(fg)) = (self.flashes.get(&pane).copied(), fg) {
            let age = now - t;
            if age < FLASH_DURATION {
                let initial = self.globals.number("IndicatorFlashInitialAlpha").unwrap_or(0.5) as f32;
                scene::pane_flash(frame, inner, fg, crate::bell::flash_alpha(age.as_secs_f32(), initial));
                next = Some(now + Duration::from_millis(16));
            }
        }
        if let (Some((t, fades)), Some((bg, _, _))) = (self.bell_indicators.get(&pane).copied(), colors) {
            let age = now - t;
            if age < FLASH_DURATION {
                let alpha = if fades { crate::bell::indicator_alpha(age.as_secs_f32()) } else { 1.0 };
                scene::bell_indicator(frame, inner, scene::filler_dark(bg), alpha, self.scale(), cell);
                // A fixed-alpha frame needs one more wake, at its end.
                next = Some(now + if fades { Duration::from_millis(16) } else { FLASH_DURATION - age });
            }
        }
        if let Some((t, (col, row))) = self.fireworks.get(&pane).copied() {
            let age = now - t;
            if age < FIREWORKS {
                let center = (inner.x + (col as f32 + 0.5) * cell.0, inner.y + (row as f32 + 0.5) * cell.1);
                scene::fireworks(frame, center, age.as_secs_f32() / FIREWORKS.as_secs_f32(), cell);
                next = Some(now + Duration::from_millis(16));
            }
        }
        next
    }

    /// Initializes the window's followed rich tab content profile (`init_tab_content_profile`).
    pub(super) fn init_tab_content_profile(&mut self, guid: Option<&str>) {
        let profile = guid.and_then(|g| self.store.get(g)).unwrap_or_else(|| self.store.default_profile());
        let followed = crate::tab_content::TabContentProfileSnapshot::followable_guid(profile, &|id| self.store.get(id).is_some());
        self.tab_content_profile = crate::tab_content::TabContentProfileSnapshot::from_profile(profile, followed);
        self.tab_content_config = self.tab_content_profile.to_config();
        self.tab_bar_cache = None;
    }

    /// Adopts the first tab's focused session profile when restoring an older arrangement
    /// without `"Rich Tab Content Profile GUID"`.
    pub(super) fn adopt_tab_content_profile_from_first_session_if_needed(&mut self) {
        if self.tab_content_profile.followed_guid.is_some() {
            return;
        }
        let guid = self.tabs.first().and_then(|t| self.panes.get(&t.focused())).map(|p| p.profile.clone());
        if let Some(g) = guid {
            self.init_tab_content_profile(Some(&g));
        }
    }

    /// Reloads rich tab content configurations across the active and parked windows, leaving
    /// deleted profiles on their preserved snapshot and invalidating the kept scene on change.
    pub(super) fn reload_tab_content_configurations(&mut self) {
        if self.tab_content_profile.reload_from_store(&self.store) {
            self.tab_content_config = self.tab_content_profile.to_config();
            self.tab_bar_cache = None;
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
        }
        for (_, s) in self.windows.parked_mut() {
            if s.tab_content_profile.reload_from_store(&self.store) {
                s.tab_content_config = s.tab_content_profile.to_config();
                s.tab_bar_cache = None;
                if let Some(g) = s.gpu.as_mut() {
                    g.scene.invalidate();
                }
            }
        }
    }

    /// Returns the non-expanded theme tab bar height used as header height for group chips.
    pub(super) fn rich_tab_header_height(&self) -> f32 {
        if !self.tab_content_config.enabled {
            return 0.0;
        }
        self.theme_bar_height(self.compact_window(), self.tab_position(), self.fs().tab_layout.height)
    }

    /// Evaluates rich tab lines and collapsed group chip summaries for the current frame.
    pub(super) fn prepare_rich_tab_lines(&mut self) {
        if !self.tab_content_config.enabled {
            self.rich_tab_lines.clear();
            self.rich_chip_lines.clear();
            return;
        }
        let minimal = self.tab_style() == crate::tab_theme::TabStyle::Minimal;
        let show_group = crate::tab_content::group_shows_rich_content(&self.tab_content_config, minimal);
        let limited = self.tab_content_config.limited_layout();
        let mut evaluated_tabs: Vec<Vec<crate::tab_content::EvaluatedLine>> = Vec::with_capacity(self.tabs.len());
        self.rich_tab_lines.clear();
        for t in &self.tabs {
            let pane = t.focused();
            let mut vars = self.variables_with(pane, false);
            if let Some(title) = vars.tab.get("title").cloned() {
                vars.session.insert("title", title);
            }
            let eval = self.tab_content_config.evaluate_lines(&|name| {
                crate::prompted::variable(name, &vars).or_else(|| name.strip_prefix("session.").and_then(|n| crate::prompted::variable(n, &vars)))
            });
            self.rich_tab_lines.push(eval.iter().map(|l| l.rich_line()).collect());
            evaluated_tabs.push(eval);
        }
        self.rich_chip_lines.clear();
        if !show_group {
            return;
        }
        let patterns = self.status_patterns();
        let priority = |status: &str| crate::status_tool::priority(Some(status), &patterns) as i64;
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for t in &self.tabs {
            let Some(g) = t.group.as_ref().filter(|g| !g.id.is_empty()) else {
                continue;
            };
            if let Some(p) = g.parent.as_ref().filter(|p| p.collapsed)
                && seen.insert(p.id.clone())
            {
                let members: Vec<&[crate::tab_content::EvaluatedLine]> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x.group.as_ref().and_then(|xg| xg.parent.as_ref()).is_some_and(|xp| xp.id == p.id))
                    .map(|(idx, _)| evaluated_tabs[idx].as_slice())
                    .collect();
                let combined = crate::tab_content::combine_group_lines(&limited, &members, &priority);
                self.rich_chip_lines.push((p.id.clone(), combined));
            }
            if g.collapsed
                && !g.parent.as_ref().is_some_and(|p| p.collapsed)
                && seen.insert(g.id.clone())
            {
                let members: Vec<&[crate::tab_content::EvaluatedLine]> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, x)| x.group.as_ref().is_some_and(|xg| xg.id == g.id))
                    .map(|(idx, _)| evaluated_tabs[idx].as_slice())
                    .collect();
                let combined = crate::tab_content::combine_group_lines(&limited, &members, &priority);
                self.rich_chip_lines.push((g.id.clone(), combined));
            }
        }
    }

    fn apply_tab_content_pairs(&mut self, guid: &str, pairs: &[(&'static str, Option<toml::Value>)]) {
        let Some(profile) = self.store.get_mut(guid) else { return };
        for (k, v) in pairs {
            match v {
                Some(val) => profile.set(k, val.clone()),
                None => {
                    profile.values.remove(*k);
                }
            }
        }
        self.apply_edit(crate::settings_ui::Edit::Changed(guid.to_string()));
        self.redraw_all();
    }

    /// Opens the live Rich Tab Content editor for `guid` (brings an already-open editor for the
    /// same profile to the front).
    pub(super) fn open_tab_content_setup(&mut self, guid: String, event_loop: &ActiveEventLoop) {
        if let Some(s) = self.tab_content_setup.as_ref() {
            if s.guid == guid {
                s.win.focus();
                return;
            }
            self.tab_content_setup = None;
        }
        let Some(profile) = self.store.get(&guid) else { return };
        let snap = crate::tab_content::TabContentProfileSnapshot::from_profile(profile, Some(guid.clone()));
        let cfg = snap.to_config();
        let model = crate::tab_content_ui::TabContentEditorModel::from_config(&cfg);
        let snapshot = crate::tab_content_ui::TabContentEditSnapshot::capture(profile, &model);
        let name = profile.name();
        let Some(g) = self.gpu.as_ref() else { return };
        match crate::tab_content_ui::TabContentEditorWindow::open(event_loop, &g.shared(), &name, &cfg, self.dark()) {
            Ok(win) => self.tab_content_setup = Some(TabContentSetup { win, guid, snapshot }),
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// Handles window events for the live Rich Tab Content editor (live apply on edit, keep on OK,
    /// revert on Cancel/close).
    pub(super) fn tab_content_setup_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        let Some(s) = self.tab_content_setup.as_mut() else { return false };
        if s.win.id() != window {
            return false;
        }
        let what = match event {
            WindowEvent::CloseRequested => crate::tab_content_ui::EditorEvent::Cancel,
            WindowEvent::RedrawRequested => s.win.redraw(),
            other => {
                s.win.event(other);
                crate::tab_content_ui::EditorEvent::None
            }
        };
        match what {
            crate::tab_content_ui::EditorEvent::None => {}
            crate::tab_content_ui::EditorEvent::Changed => {
                let guid = s.guid.clone();
                let pairs = s.snapshot.desired(&s.win.model);
                self.apply_tab_content_pairs(&guid, &pairs);
            }
            crate::tab_content_ui::EditorEvent::Ok => self.tab_content_setup = None,
            crate::tab_content_ui::EditorEvent::Cancel => {
                if let Some(s) = self.tab_content_setup.take() {
                    let revert = s.snapshot.revert();
                    self.apply_tab_content_pairs(&s.guid, &revert);
                }
            }
        }
        true
    }
}

/// Live Rich Tab Content editor window plus its target profile GUID and initial key snapshot.
pub(super) struct TabContentSetup {
    pub(super) win: crate::tab_content_ui::TabContentEditorWindow,
    pub(super) guid: String,
    pub(super) snapshot: crate::tab_content_ui::TabContentEditSnapshot,
}

/// The space a frame in points is placed in: the monitors and primary monitor as one list, how many
/// window pixels make one unit, and how many units make one AppKit point. Windows and X11 measure in
/// pixels (a unit is a pixel, a point is the window's scale); macOS measures in points, because its
/// displays each count their own pixels.
struct FrameSpace {
    screens: Vec<osc1337::Frame>,
    primary: osc1337::Frame,
    unit: f64,
    scale: f64,
}

/// The primary monitor's height in pixels (it sits at the virtual screen's origin). macOS measures
/// in points from its own screen list instead.
#[cfg(not(target_os = "macos"))]
fn primary_height() -> Option<f64> {
    crate::platform::display::primary_height()
}

/// Each monitor's work area (without the taskbar) in virtual-screen pixels.
pub(super) fn work_areas() -> Vec<(f64, f64, f64, f64)> {
    crate::platform::display::work_areas()
}

#[cfg(test)]
mod tests {
    use super::tip_text;

    /// With SeparateWindowTitlePerTab off every other session of the window takes a
    /// program's title (`PT:15578-15584`).
    #[test]
    fn shared_window_title_follows_iterm2() {
        use super::share_targets;
        assert_eq!(share_targets(&[1, 2, 3], 2, false), vec![1, 3]);
        assert_eq!(share_targets(&[1, 2, 3], 2, true), Vec::<u64>::new());
    }

    #[test]
    fn tab_color_follows_iterm2() {
        use super::{CHOOSE_COLOR, NO_COLOR, tab_color_values};
        use crate::settings_ui::value_of_rgb;
        let c = crate::palette::rgb(0x5f, 0xa3, 0xf8);
        let v = value_of_rgb([0x5f, 0xa3, 0xf8]);
        assert_eq!(tab_color_values(Some(c), false), vec![("Use Tab Color".to_string(), Some(toml::Value::Boolean(true))), ("Tab Color".to_string(), Some(v.clone()))]);
        assert_eq!(tab_color_values(None, false), vec![("Use Tab Color".to_string(), Some(toml::Value::Boolean(false)))]);
        // With separate light and dark colors the pick goes to both modes too
        // (`PTYSession setTabColorByUI:`, `allTabColorKeysForBaseKey:`).
        let t = |k: &str| (k.to_string(), Some(toml::Value::Boolean(true)));
        let col = |k: &str| (k.to_string(), Some(v.clone()));
        assert_eq!(tab_color_values(Some(c), true), vec![t("Use Tab Color"), t("Use Tab Color (Dark)"), t("Use Tab Color (Light)"), col("Tab Color"), col("Tab Color (Dark)"), col("Tab Color (Light)")]);
        let f = |k: &str| (k.to_string(), Some(toml::Value::Boolean(false)));
        assert_eq!(tab_color_values(None, true), vec![f("Use Tab Color"), f("Use Tab Color (Dark)"), f("Use Tab Color (Light)")]);
        assert_eq!(NO_COLOR, "Default");
        assert_eq!(CHOOSE_COLOR, "Choose Color\u{2026}");
    }

    /// TWEAKS 4a: SetColors badge writes the session's badge color at alpha 1 (as iTerm2 does).
    #[test]
    fn badge_color_follows_iterm2() {
        use super::badge_color_values;
        let c = crate::palette::rgb(0x10, 0x20, 0x30);
        let one = badge_color_values(c, false);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, "Badge Color");
        let p = {
            let mut p = crate::profile::Profile::default();
            p.set("Badge Color", one[0].1.clone().unwrap());
            p
        };
        assert_eq!(p.color("Badge Color"), c);
        assert!((p.alpha_for("Badge Color", false) - 1.0).abs() < 1e-6, "iTerm2 writes the color dictionary at alpha 1");
        let all: Vec<String> = badge_color_values(c, true).into_iter().map(|(k, _)| k).collect();
        assert_eq!(all, ["Badge Color", "Badge Color (Dark)", "Badge Color (Light)"]);
    }

    #[test]
    fn tooltips_follow_iterm2() {
        use super::tab_label;
        // The name is the tab's label: the title, a line break and the subtitle, the line
        // blank when there is no subtitle (`TAB:735-751`).
        assert_eq!(tab_label("zsh", "~/src"), "zsh\n~/src");
        assert_eq!(tab_label("zsh", ""), "zsh\n");
        // `DisableTabBarTooltips` shows none (`PT:8701-8703`).
        assert_eq!(tip_text(true, "zsh\n", false, "Default", None, "zsh -l"), None);
        // The name, the profile and the command, one per line.
        assert_eq!(tip_text(false, "zsh\n", false, "Default", None, "zsh -l").as_deref(), Some("Name: zsh\n\nProfile: Default\nCommand: zsh -l"));
        assert_eq!(tip_text(false, "zsh\n~/src", false, "Default", None, "zsh -l").as_deref(), Some("Name: zsh\n~/src\nProfile: Default\nCommand: zsh -l"));
        // The label's HTML is removed when HTML titles are on, kept as typed when off.
        assert_eq!(tip_text(false, "<b>x</b>\n", true, "Default", None, "cmd").as_deref(), Some("Name: x\n\nProfile: Default\nCommand: cmd"));
        assert_eq!(tip_text(false, "<b>x</b>\n", false, "Default", None, "cmd").as_deref(), Some("Name: <b>x</b>\n\nProfile: Default\nCommand: cmd"));
        // A session copy names its saved original; a copy whose original is gone its own name.
        assert_eq!(tip_text(false, "t\n", false, "Default (copy)", Some("Default"), "cmd").as_deref(), Some("Name: t\n\nProfile: Default\nCommand: cmd"));
        assert_eq!(tip_text(false, "t\n", false, "Mine", None, "cmd").as_deref(), Some("Name: t\n\nProfile: Mine\nCommand: cmd"));
        // No command reads "None".
        assert_eq!(tip_text(false, "t\n", false, "Default", None, "").as_deref(), Some("Name: t\n\nProfile: Default\nCommand: None"));
    }

    #[test]
    fn tooltip_profile_names_follow_iterm2() {
        use crate::profile::Profile;
        use crate::session_profile::{ORIGINAL_GUID, divorce};
        let mut saved = Profile::default();
        saved.set("Guid", toml::Value::String("saved".into()));
        saved.set("Name", toml::Value::String("Work".into()));
        let mut store = crate::store::Store::fresh(std::path::Path::new("profiles-test.toml"));
        store.add(saved.clone());
        // A saved profile: its own name.
        assert_eq!(super::tip_profile_names(&store, "saved"), ("Work".to_string(), None));
        // A session copy: its original's name.
        let mut copy = divorce(&saved, "copy".into());
        copy.profile.set("Name", toml::Value::String("Work edited".into()));
        store.sessions.push(copy);
        assert_eq!(super::tip_profile_names(&store, "copy"), ("Work edited".to_string(), Some("Work".to_string())));
        // A copy whose original is gone: its own name.
        let mut orphan = divorce(&saved, "orphan".into());
        orphan.profile.set(ORIGINAL_GUID, toml::Value::String("gone".into()));
        store.sessions.push(orphan);
        assert_eq!(super::tip_profile_names(&store, "orphan"), ("Work".to_string(), None));
        // An unknown Guid: no name.
        assert_eq!(super::tip_profile_names(&store, "nothing"), (String::new(), None));
    }
}
