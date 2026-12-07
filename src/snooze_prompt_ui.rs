//! Custom snooze duration dialog (`SnoozeDurationPrompt.swift` in upstream `99efdd29c`).

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use crate::egui_host::EguiHost;
use crate::snooze::{self, CUSTOM_HOURS_LABEL, CUSTOM_MINUTES_LABEL, CUSTOM_PROMPT_BODY, CUSTOM_PROMPT_TITLE};

/// What `SnoozePromptWindow::redraw` answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnoozePromptResult {
    Open,
    Cancel,
    /// Valid total duration in minutes (1..=10139).
    Ok(u32),
}

/// Modal-style egui dialog asking `"Snooze For How Long?"` with Hours and Minutes fields.
pub struct SnoozePromptWindow {
    host: EguiHost,
    hours: String,
    minutes: String,
    first: bool,
}

fn prompt_body(ui: &mut egui::Ui, hours: &mut String, minutes: &mut String, first: &mut bool) -> SnoozePromptResult {
    let mut out = SnoozePromptResult::Open;
    ui.label(CUSTOM_PROMPT_BODY);
    ui.add_space(6.0);
    let mut enter = false;
    egui::Grid::new("snooze_duration_grid").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(CUSTOM_HOURS_LABEL);
        });
        let h_resp = ui.add(egui::TextEdit::singleline(hours).desired_width(60.0));
        if *first {
            h_resp.request_focus();
            let mut state = egui::TextEdit::load_state(ui.ctx(), h_resp.id).unwrap_or_default();
            let end = egui::text::CCursor::new(hours.chars().count());
            state.cursor.set_char_range(Some(egui::text::CCursorRange::two(egui::text::CCursor::new(0), end)));
            state.store(ui.ctx(), h_resp.id);
            *first = false;
        }
        if h_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            enter = true;
        }
        ui.end_row();

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(CUSTOM_MINUTES_LABEL);
        });
        let m_resp = ui.add(egui::TextEdit::singleline(minutes).desired_width(60.0));
        if m_resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            enter = true;
        }
        ui.end_row();
    });
    ui.add_space(6.0);
    let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
    ui.horizontal(|ui| {
        if ui.button("OK").clicked() || enter {
            let h = hours.trim().parse::<i64>().unwrap_or(-1);
            let m = minutes.trim().parse::<i64>().unwrap_or(-1);
            if let Some(interval) = snooze::custom_duration_interval(h, m) {
                out = SnoozePromptResult::Ok((interval.as_secs() / 60) as u32);
            } else {
                crate::platform::clock::beep();
            }
        }
        if ui.button("Cancel").clicked() || escape {
            out = SnoozePromptResult::Cancel;
        }
    });
    out
}

impl SnoozePromptWindow {
    /// Opens the dialog seeded with `remembered_minutes`.
    pub fn open(event_loop: &ActiveEventLoop, gpu: &crate::gpu_shared::GpuShared, remembered_minutes: i64) -> Result<Self, String> {
        let (h, m) = snooze::custom_duration_fields(remembered_minutes);
        let host = EguiHost::open_dialog(event_loop, gpu, CUSTOM_PROMPT_TITLE, 360.0, 165.0)?;
        Ok(Self { host, hours: h.to_string(), minutes: m.to_string(), first: true })
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    pub fn focus(&self) {
        self.host.focus();
    }

    pub fn event(&mut self, event: &WindowEvent) -> bool {
        self.host.event(event)
    }

    pub fn redraw(&mut self) -> SnoozePromptResult {
        let mut out = SnoozePromptResult::Open;
        let (hours, minutes, first) = (&mut self.hours, &mut self.minutes, &mut self.first);
        self.host.paint_dialog(|ui| out = prompt_body(ui, hours, minutes, first));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snooze_prompt_layout_settles() {
        let (mut h, mut m, mut first) = ("1".to_string(), "30".to_string(), false);
        let hs = crate::dialog_frame::settle(360.0, 165.0, 30, &mut |ui| {
            prompt_body(ui, &mut h, &mut m, &mut first);
        });
        let last = &hs[hs.len() - 5..];
        assert!(last.windows(2).all(|w| w[0] == w[1]), "height settles: {hs:?}");
    }
}
