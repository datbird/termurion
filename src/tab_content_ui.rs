//! Live "Rich Tab Content..." editor window (`TabContentEditorWindowController.swift`,
//! `TabContentEditorModel.swift`, `TabContentEditSession.swift`).

use std::collections::HashSet;

use egui::{Color32, RichText};
use toml::Value;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use crate::egui_host::EguiHost;
use crate::tab_content::{
    self, ALL_BUILTIN_IDS, BADGE_ID, COMMAND_LINE_ID, CUSTOM_PREFIX, DIRECTORY_ID, HOST_ID, JOB_ID,
    KEY_SUBTITLE, KEY_TAB_CONTENT_LAYOUT, KEY_TAB_CONTENT_LINES, KEY_TAB_CONTENT_MAXIMUM_LINES,
    LAST_COMMAND_ID, LineSize, LineStyle, MAXIMUM_LINES_MAX, MAXIMUM_LINES_MIN, PRESET_GROUPS,
    PROFILE_NAME_ID, SESSION_NAME_ID, STATUS_DETAIL_ID, SUBTITLE_ID, SlotSpec, TITLE_ID,
    TMUX_PANE_TITLE_ID, TabContentConfig, TabContentLayout, Truncation, decode_color, encode_color,
    override_key, resolve_lines,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    None,
    Changed,
    Ok,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorChoice {
    Normal,
    Secondary,
    Custom([u8; 3]),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditorLine {
    pub slot: SlotSpec,
    pub style: LineStyle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabContentEditorModel {
    pub layout: TabContentLayout,
    pub overrides: toml::Table,
    pub subtitle_format: String,
    pub line_limit: Option<usize>,
    original_layout: TabContentLayout,
    original_line_limit: Option<usize>,
    next_custom_seq: usize,
}

impl TabContentEditorModel {
    pub fn from_config(cfg: &TabContentConfig) -> Self {
        Self::new(cfg.layout.clone(), cfg.overrides.clone(), cfg.subtitle_format.clone(), cfg.line_limit)
    }

    pub fn new(
        layout: TabContentLayout,
        overrides: toml::Table,
        subtitle_format: String,
        line_limit: Option<usize>,
    ) -> Self {
        let line_limit = line_limit.filter(|&n| n > 0);
        Self {
            original_layout: layout.clone(),
            original_line_limit: line_limit,
            layout,
            overrides,
            subtitle_format,
            line_limit,
            next_custom_seq: 1,
        }
    }

    pub fn layout_changed(&self) -> bool {
        self.layout != self.original_layout
    }

    pub fn line_limit_changed(&self) -> bool {
        self.line_limit != self.original_line_limit
    }

    pub fn lines(&self) -> Vec<EditorLine> {
        let resolved = resolve_lines(&self.layout, Some(&self.overrides), &self.subtitle_format);
        self.layout
            .slots
            .iter()
            .zip(resolved)
            .map(|(slot, r)| EditorLine { slot: slot.clone(), style: r.style })
            .collect()
    }

    pub fn is_builtin(id: &str) -> bool {
        ALL_BUILTIN_IDS.contains(&id)
    }

    pub fn display_name(id: &str) -> &'static str {
        match id {
            TITLE_ID => "Title",
            SUBTITLE_ID => "Subtitle",
            DIRECTORY_ID => "Directory",
            JOB_ID => "Job and Status",
            STATUS_DETAIL_ID => "Status Detail",
            HOST_ID => "Host",
            SESSION_NAME_ID => "Session Name",
            PROFILE_NAME_ID => "Profile Name",
            COMMAND_LINE_ID => "Command Line",
            LAST_COMMAND_ID => "Last Command",
            BADGE_ID => "Badge",
            TMUX_PANE_TITLE_ID => "tmux Pane Title",
            _ => "Custom",
        }
    }

    pub fn is_customized(&self, index: usize) -> bool {
        let Some(slot) = self.layout.slots.get(index) else {
            return false;
        };
        self.overrides.contains_key(&slot.id) || *slot != SlotSpec::preset(&slot.id)
    }

    pub fn set_text(&mut self, text: &str, index: usize) {
        let Some(slot) = self.layout.slots.get(index) else { return };
        if slot.id == SUBTITLE_ID {
            self.subtitle_format = text.to_string();
            self.set_field(override_key::TEXT, None, index);
            return;
        }
        self.set_field(override_key::TEXT, Some(Value::String(text.to_string())), index);
    }

    pub fn set_bold(&mut self, value: bool, index: usize) {
        self.set_field(override_key::BOLD, Some(Value::Boolean(value)), index);
    }

    pub fn set_italic(&mut self, value: bool, index: usize) {
        self.set_field(override_key::ITALIC, Some(Value::Boolean(value)), index);
    }

    pub fn set_truncation(&mut self, value: Truncation, index: usize) {
        self.set_field(override_key::TRUNCATION, Some(Value::String(value.storage_value().into())), index);
    }

    pub fn set_collapses_when_empty(&mut self, value: bool, index: usize) {
        self.set_field(override_key::COLLAPSES_WHEN_EMPTY, Some(Value::Boolean(value)), index);
    }

    pub fn set_html(&mut self, value: bool, index: usize) {
        self.set_field(override_key::HTML, Some(Value::Boolean(value)), index);
    }

    pub fn color_choice(&self, index: usize) -> ColorChoice {
        let Some(line) = self.lines().into_iter().nth(index) else {
            return ColorChoice::Normal;
        };
        if let Some(c) = line.style.color {
            return ColorChoice::Custom(c);
        }
        if line.style.secondary { ColorChoice::Secondary } else { ColorChoice::Normal }
    }

    pub fn set_color_choice(&mut self, choice: ColorChoice, index: usize) {
        match choice {
            ColorChoice::Normal => {
                self.remove_custom_colors(index);
                self.set_field(override_key::SECONDARY, Some(Value::Boolean(false)), index);
            }
            ColorChoice::Secondary => {
                self.remove_custom_colors(index);
                self.set_field(override_key::SECONDARY, Some(Value::Boolean(true)), index);
            }
            ColorChoice::Custom(rgb) => {
                self.set_field(override_key::COLOR, Some(encode_color(rgb)), index);
            }
        }
    }

    fn remove_custom_colors(&mut self, index: usize) {
        self.set_field(override_key::COLOR, None, index);
        self.set_field(override_key::DARK_COLOR, None, index);
        self.set_field(override_key::SEPARATE_COLORS, None, index);
    }

    fn field(&self, key: &str, index: usize) -> Option<&Value> {
        let id = &self.layout.slots.get(index)?.id;
        self.overrides.get(id)?.as_table()?.get(key)
    }

    pub fn uses_separate_colors(&self, index: usize) -> bool {
        self.field(override_key::SEPARATE_COLORS, index).and_then(|v| v.as_bool()) == Some(true)
    }

    pub fn dark_color(&self, index: usize) -> Option<[u8; 3]> {
        self.field(override_key::DARK_COLOR, index).and_then(decode_color)
    }

    pub fn set_uses_separate_colors(&mut self, value: bool, index: usize) {
        let ColorChoice::Custom(color) = self.color_choice(index) else {
            return;
        };
        if value && self.dark_color(index).is_none() {
            self.set_dark_color(color, index);
        }
        self.set_field(override_key::SEPARATE_COLORS, value.then_some(Value::Boolean(true)), index);
    }

    pub fn set_dark_color(&mut self, color: [u8; 3], index: usize) {
        self.set_field(override_key::DARK_COLOR, Some(encode_color(color)), index);
    }

    pub fn reset(&mut self, index: usize) {
        let Some(slot) = self.layout.slots.get_mut(index) else { return };
        let id = slot.id.clone();
        self.overrides.remove(&id);
        *slot = SlotSpec::preset(&id);
    }

    fn set_field(&mut self, key: &str, value: Option<Value>, index: usize) {
        let Some(id) = self.layout.slots.get(index).map(|s| s.id.clone()) else { return };
        let mut fields = self
            .overrides
            .get(&id)
            .and_then(|v| v.as_table())
            .cloned()
            .unwrap_or_default();
        if let Some(v) = value
            && !Self::is_default(&v, key, &id)
        {
            fields.insert(key.into(), v);
        } else {
            fields.remove(key);
        }
        if fields.is_empty() {
            self.overrides.remove(&id);
        } else {
            self.overrides.insert(id, Value::Table(fields));
        }
    }

    fn is_default(value: &Value, key: &str, id: &str) -> bool {
        let style = tab_content::built_in_default(id).unwrap_or_else(LineStyle::user_added_default);
        match key {
            override_key::TEXT => id != SUBTITLE_ID && value.as_str() == Some(style.text.as_str()),
            override_key::SECONDARY => value.as_bool() == Some(style.secondary),
            override_key::BOLD => value.as_bool() == Some(style.bold),
            override_key::ITALIC => value.as_bool() == Some(style.italic),
            override_key::TRUNCATION => value.as_str() == Some(style.truncation.storage_value()),
            override_key::COLLAPSES_WHEN_EMPTY => value.as_bool() == Some(style.collapses_when_empty),
            override_key::HTML => value.as_bool() == Some(style.html),
            _ => false,
        }
    }

    pub fn set_size(&mut self, size: LineSize, index: usize) {
        if let Some(slot) = self.layout.slots.get_mut(index) {
            slot.size = size;
        }
    }

    pub fn set_maximum_lines(&mut self, maximum_lines: usize, index: usize) {
        if let Some(slot) = self.layout.slots.get_mut(index) {
            slot.maximum_lines = maximum_lines.clamp(MAXIMUM_LINES_MIN, MAXIMUM_LINES_MAX);
        }
    }

    pub fn set_line_limit(&mut self, limit: Option<usize>) {
        self.line_limit = limit.filter(|&n| n > 0);
    }

    pub fn available_builtins(&self) -> Vec<&'static str> {
        let present: HashSet<&str> = self.layout.slots.iter().map(|s| s.id.as_str()).collect();
        ALL_BUILTIN_IDS.iter().copied().filter(|id| !present.contains(id)).collect()
    }

    pub fn add_builtin(&mut self, id: &str) -> Option<usize> {
        if !self.available_builtins().contains(&id) {
            return None;
        }
        self.layout.slots.push(SlotSpec::preset(id));
        Some(self.layout.slots.len() - 1)
    }

    pub fn add_custom(&mut self) -> usize {
        loop {
            let candidate = format!("{CUSTOM_PREFIX}{}", self.next_custom_seq);
            self.next_custom_seq += 1;
            if !self.layout.slots.iter().any(|s| s.id == candidate) {
                self.layout.slots.push(SlotSpec::new(candidate, LineSize::Small, 1));
                return self.layout.slots.len() - 1;
            }
        }
    }

    pub fn can_remove(&self) -> bool {
        self.layout.slots.len() > 1
    }

    pub fn remove(&mut self, index: usize) {
        if !self.can_remove() || index >= self.layout.slots.len() {
            return;
        }
        let slot = self.layout.slots.remove(index);
        self.overrides.remove(&slot.id);
    }

    pub fn move_slot(&mut self, from: usize, to: usize) {
        if from >= self.layout.slots.len() || to >= self.layout.slots.len() || from == to {
            return;
        }
        let slot = self.layout.slots.remove(from);
        self.layout.slots.insert(to, slot);
    }

    pub fn preview_text(format: &str) -> String {
        let mut out = String::new();
        let mut rest = format;
        while let Some(start) = rest.find("\\(") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let mut depth = 1usize;
            let mut close_at = None;
            for (idx, ch) in after.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            close_at = Some(idx);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = close_at else {
                out.push_str(&rest[start..]);
                return out;
            };
            let expr = after[..end].trim();
            out.push_str(&Self::sample_value(expr));
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        out
    }

    fn sample_value(expr: &str) -> String {
        if let Some(v) = Self::lookup_sample(expr) {
            return v.to_string();
        }
        if let Some(var) = tab_content::escaped_variable(expr) {
            return tab_content::escape_html_str(&Self::sample_value(var));
        }
        let callee = expr.split('(').next().unwrap_or(expr).trim();
        callee.rsplit('.').next().unwrap_or(callee).to_string()
    }

    fn lookup_sample(expr: &str) -> Option<&'static str> {
        match expr {
            "tab.title" => Some("project"),
            "path" | "session.path" => Some("~/project"),
            "jobName" | "session.jobName" => Some("claude"),
            "status" | "session.status" => Some("Working"),
            "session.name" | "name" => Some("project"),
            "hostname" | "session.hostname" => Some("localhost"),
            "username" | "session.username" => Some("user"),
            "profileName" => Some("Default"),
            "commandLine" => Some("claude --resume"),
            "lastCommand" => Some("make test"),
            "badge" => Some("build"),
            "tmuxPaneTitle" => Some("server"),
            "statusColor" | "session.statusColor" => Some("#34c759"),
            "statusDetail" | "session.statusDetail" => {
                Some("Reading the tab bar's layout code to find where rows get their height")
            }
            "note" | "session.note" => Some("Waiting on review"),
            _ => None,
        }
    }
}

/// Snapshot of the initial profile keys for live apply + Cancel revert (`TabContentEditSession.swift`).
#[derive(Clone, Debug)]
pub struct TabContentEditSnapshot {
    pub initial_overrides: toml::Table,
    pub initial_subtitle: String,
    pub originals: [( &'static str, Option<Value> ); 4],
}

impl TabContentEditSnapshot {
    pub const KEYS: [&'static str; 4] = [
        KEY_TAB_CONTENT_LINES,
        KEY_TAB_CONTENT_LAYOUT,
        KEY_TAB_CONTENT_MAXIMUM_LINES,
        KEY_SUBTITLE,
    ];

    pub fn capture(profile: &crate::profile::Profile, model: &TabContentEditorModel) -> Self {
        let originals = [
            (KEY_TAB_CONTENT_LINES, profile.values.get(KEY_TAB_CONTENT_LINES).cloned()),
            (KEY_TAB_CONTENT_LAYOUT, profile.values.get(KEY_TAB_CONTENT_LAYOUT).cloned()),
            (KEY_TAB_CONTENT_MAXIMUM_LINES, profile.values.get(KEY_TAB_CONTENT_MAXIMUM_LINES).cloned()),
            (KEY_SUBTITLE, profile.values.get(KEY_SUBTITLE).cloned()),
        ];
        Self {
            initial_overrides: model.overrides.clone(),
            initial_subtitle: model.subtitle_format.clone(),
            originals,
        }
    }

    pub fn desired(&self, model: &TabContentEditorModel) -> Vec<(&'static str, Option<Value>)> {
        let mut out: Vec<(&'static str, Option<Value>)> = self.originals.to_vec();
        let set = |out: &mut Vec<(&'static str, Option<Value>)>, key: &'static str, val: Value| {
            if let Some(entry) = out.iter_mut().find(|(k, _)| *k == key) {
                entry.1 = Some(val);
            }
        };
        if model.overrides != self.initial_overrides {
            set(&mut out, KEY_TAB_CONTENT_LINES, Value::Table(model.overrides.clone()));
        }
        if model.layout_changed() {
            set(&mut out, KEY_TAB_CONTENT_LAYOUT, model.layout.to_toml());
        }
        if model.line_limit_changed() {
            set(&mut out, KEY_TAB_CONTENT_MAXIMUM_LINES, Value::Integer(model.line_limit.unwrap_or(0) as i64));
        }
        if model.subtitle_format != self.initial_subtitle {
            set(&mut out, KEY_SUBTITLE, Value::String(model.subtitle_format.clone()));
        }
        out
    }

    pub fn revert(&self) -> Vec<(&'static str, Option<Value>)> {
        self.originals.to_vec()
    }
}

pub struct TabContentEditorWindow {
    host: EguiHost,
    pub model: TabContentEditorModel,
    selected: Option<usize>,
    dark: bool,
    limit_field_val: usize,
}

impl TabContentEditorWindow {
    pub fn open(
        event_loop: &ActiveEventLoop,
        shared: &crate::gpu_shared::GpuShared,
        profile_name: &str,
        config: &TabContentConfig,
        dark: bool,
    ) -> Result<Self, String> {
        let title = format!("Rich Tab Content - {profile_name}");
        let host = EguiHost::open(event_loop, shared, &title, 740.0, 560.0)?;
        let model = TabContentEditorModel::from_config(config);
        let total_lines: usize = model.layout.slots.iter().map(|s| s.maximum_lines).sum();
        let limit_field_val = model.line_limit.unwrap_or_else(|| total_lines.clamp(1, 50));
        let selected = (!model.layout.slots.is_empty()).then_some(0);
        Ok(Self {
            host,
            model,
            selected,
            dark,
            limit_field_val,
        })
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

    pub fn redraw(&mut self) -> EditorEvent {
        let mut out = EditorEvent::None;
        let mut changed = false;
        let model = &mut self.model;
        let selected = &mut self.selected;
        let limit_field_val = &mut self.limit_field_val;
        let dark = self.dark;
        self.host.paint(|ui| {
            changed |= paint_editor(ui, model, selected, limit_field_val, dark, &mut out);
        });
        if changed && out == EditorEvent::None {
            out = EditorEvent::Changed;
        }
        out
    }
}

fn to_color32(rgb: [u8; 3]) -> Color32 {
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}

fn from_color32(c: Color32) -> [u8; 3] {
    [c.r(), c.g(), c.b()]
}

pub fn paint_editor(
    ui: &mut egui::Ui,
    model: &mut TabContentEditorModel,
    selected: &mut Option<usize>,
    limit_field_val: &mut usize,
    dark: bool,
    out: &mut EditorEvent,
) -> bool {
    let mut changed = false;
    egui::CentralPanel::default().show(ui, |ui| {
        ui.label(
            RichText::new("These apply to every tab in windows created with this profile, including windows already open. Tabs get taller to fit the lines.")
                .small()
                .weak(),
        );
        ui.add_space(10.0);

        ui.columns(2, |cols| {
            // Left: slot list + add/remove/reorder controls.
            cols[0].group(|ui| {
                ui.set_min_height(240.0);
                let lines = model.lines();
                let mut move_req: Option<(usize, usize)> = None;
                for (i, line) in lines.iter().enumerate() {
                    let is_sel = *selected == Some(i);
                    let name = TabContentEditorModel::display_name(&line.slot.id);
                    let sub = if line.style.text.is_empty() {
                        "(empty)".to_string()
                    } else {
                        line.style.text.clone()
                    };
                    ui.horizontal(|ui| {
                        let resp = ui.selectable_label(is_sel, format!("{name}  ({sub})"));
                        if resp.clicked() {
                            *selected = Some(i);
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if i + 1 < lines.len() && ui.small_button("v").clicked() {
                                move_req = Some((i, i + 1));
                            }
                            if i > 0 && ui.small_button("^").clicked() {
                                move_req = Some((i, i - 1));
                            }
                        });
                    });
                }
                if let Some((from, to)) = move_req {
                    model.move_slot(from, to);
                    *selected = Some(to);
                    changed = true;
                }
            });
            cols[0].horizontal(|ui| {
                ui.menu_button("Add Line...", |ui| {
                    let avail = model.available_builtins();
                    for (g_idx, group) in PRESET_GROUPS.iter().enumerate() {
                        if g_idx > 0 {
                            ui.separator();
                        }
                        for &id in *group {
                            let enabled = avail.contains(&id);
                            if ui
                                .add_enabled(enabled, egui::Button::new(TabContentEditorModel::display_name(id)))
                                .clicked()
                            {
                                if let Some(idx) = model.add_builtin(id) {
                                    *selected = Some(idx);
                                    changed = true;
                                }
                                ui.close();
                            }
                        }
                    }
                    ui.separator();
                    if ui.button("Custom Line").clicked() {
                        let idx = model.add_custom();
                        *selected = Some(idx);
                        changed = true;
                        ui.close();
                    }
                });
                let can_rm = selected.is_some() && model.can_remove();
                if ui.add_enabled(can_rm, egui::Button::new("Remove Line")).clicked()
                    && let Some(idx) = *selected
                {
                    model.remove(idx);
                    *selected = (!model.layout.slots.is_empty())
                        .then(|| idx.min(model.layout.slots.len() - 1));
                    changed = true;
                }
            });

            // Right: selected line properties.
            let right = &mut cols[1];
            if let Some(idx) = (*selected).filter(|&i| i < model.layout.slots.len()) {
                let line = &model.lines()[idx];
                let mut text = line.style.text.clone();
                right.horizontal(|ui| {
                    ui.label("Text:");
                    if ui
                        .add(egui::TextEdit::singleline(&mut text).hint_text("Interpolated string").desired_width(f32::INFINITY))
                        .changed()
                    {
                        model.set_text(&text, idx);
                        changed = true;
                    }
                });

                right.horizontal(|ui| {
                    ui.label("Format:");
                    let is_html = line.style.html;
                    egui::ComboBox::from_id_salt("tab_content_format")
                        .selected_text(if is_html { "HTML" } else { "Plain Text" })
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(!is_html, "Plain Text").clicked() && is_html {
                                model.set_html(false, idx);
                                changed = true;
                            }
                            if ui.selectable_label(is_html, "HTML").clicked() && !is_html {
                                model.set_html(true, idx);
                                changed = true;
                            }
                        });
                });
                right.label(
                    RichText::new("HTML can use <b>, <i>, <u>, and <font color=#rrggbb>. Escape values with iterm2.escape_html(string: name?).")
                        .small()
                        .weak(),
                );

                right.horizontal(|ui| {
                    ui.label("Size:");
                    let cur = line.slot.size;
                    egui::ComboBox::from_id_salt("tab_content_size")
                        .selected_text(cur.label())
                        .show_ui(ui, |ui| {
                            for sz in LineSize::ALL {
                                if ui.selectable_label(cur == sz, sz.label()).clicked() && cur != sz {
                                    model.set_size(sz, idx);
                                    changed = true;
                                }
                            }
                        });
                });

                right.horizontal(|ui| {
                    ui.label("Lines:");
                    let mut max_lines = line.slot.maximum_lines;
                    if ui
                        .add(egui::DragValue::new(&mut max_lines).range(MAXIMUM_LINES_MIN..=MAXIMUM_LINES_MAX))
                        .changed()
                    {
                        model.set_maximum_lines(max_lines, idx);
                        changed = true;
                    }
                });

                right.horizontal(|ui| {
                    ui.label("Style:");
                    let mut bold = line.style.bold;
                    let mut italic = line.style.italic;
                    if ui.checkbox(&mut bold, "Bold").changed() {
                        model.set_bold(bold, idx);
                        changed = true;
                    }
                    if ui.checkbox(&mut italic, "Italic").changed() {
                        model.set_italic(italic, idx);
                        changed = true;
                    }
                });

                let choice = model.color_choice(idx);
                right.horizontal(|ui| {
                    ui.label("Color:");
                    let cur_label = match choice {
                        ColorChoice::Normal => "Normal",
                        ColorChoice::Secondary => "Dimmed",
                        ColorChoice::Custom(_) => "Custom",
                    };
                    egui::ComboBox::from_id_salt("tab_content_color")
                        .selected_text(cur_label)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(matches!(choice, ColorChoice::Normal), "Normal").clicked() {
                                model.set_color_choice(ColorChoice::Normal, idx);
                                changed = true;
                            }
                            if ui.selectable_label(matches!(choice, ColorChoice::Secondary), "Dimmed").clicked() {
                                model.set_color_choice(ColorChoice::Secondary, idx);
                                changed = true;
                            }
                            if ui.selectable_label(matches!(choice, ColorChoice::Custom(_)), "Custom").clicked() {
                                let seed = if dark { [220, 220, 220] } else { [30, 30, 30] };
                                model.set_color_choice(ColorChoice::Custom(seed), idx);
                                changed = true;
                            }
                        });
                    if let ColorChoice::Custom(rgb) = choice {
                        let sep = model.uses_separate_colors(idx);
                        if sep {
                            ui.label("Light:");
                        }
                        let mut c32 = to_color32(rgb);
                        if egui::color_picker::color_edit_button_srgba(ui, &mut c32, egui::color_picker::Alpha::Opaque).changed() {
                            model.set_color_choice(ColorChoice::Custom(from_color32(c32)), idx);
                            changed = true;
                        }
                        if sep {
                            ui.label("Dark:");
                            let mut dc32 = to_color32(model.dark_color(idx).unwrap_or(rgb));
                            if egui::color_picker::color_edit_button_srgba(ui, &mut dc32, egui::color_picker::Alpha::Opaque).changed() {
                                model.set_dark_color(from_color32(dc32), idx);
                                changed = true;
                            }
                        }
                    }
                });
                if matches!(choice, ColorChoice::Custom(_)) {
                    let mut sep = model.uses_separate_colors(idx);
                    if right.checkbox(&mut sep, "Separate light and dark colors").changed() {
                        model.set_uses_separate_colors(sep, idx);
                        changed = true;
                    }
                }

                right.add_enabled_ui(line.slot.maximum_lines == 1, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Truncate:");
                        let cur = line.style.truncation;
                        egui::ComboBox::from_id_salt("tab_content_truncation")
                            .selected_text(cur.label())
                            .show_ui(ui, |ui| {
                                for tr in Truncation::ALL {
                                    if ui.selectable_label(cur == tr, tr.label()).clicked() && cur != tr {
                                        model.set_truncation(tr, idx);
                                        changed = true;
                                    }
                                }
                            });
                    });
                });

                let mut collapse = line.style.collapses_when_empty;
                if right.checkbox(&mut collapse, "When empty, move the lines below up").changed() {
                    model.set_collapses_when_empty(collapse, idx);
                    changed = true;
                }

                if right
                    .add_enabled(model.is_customized(idx), egui::Button::new("Reset to Default"))
                    .clicked()
                {
                    model.reset(idx);
                    changed = true;
                }
            }
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let mut limited = model.line_limit.is_some();
            if ui.checkbox(&mut limited, "Limit lines per tab to:").changed() {
                if limited {
                    let total: usize = model.layout.slots.iter().map(|s| s.maximum_lines).sum();
                    *limit_field_val = (*limit_field_val).max(1).min(total.max(1));
                    model.set_line_limit(Some(*limit_field_val));
                } else {
                    model.set_line_limit(None);
                }
                changed = true;
            }
            ui.add_enabled_ui(model.line_limit.is_some(), |ui| {
                let mut val = model.line_limit.unwrap_or(*limit_field_val);
                if ui.add(egui::DragValue::new(&mut val).range(1..=50)).changed() {
                    *limit_field_val = val;
                    if model.line_limit.is_some() {
                        model.set_line_limit(Some(val));
                        changed = true;
                    }
                }
            });
        });
        ui.label(RichText::new("Lines past the limit are cut off.").small().weak());

        ui.add_space(10.0);
        ui.label("Preview:");
        let limited_slots = model.layout.limited_to_lines(model.line_limit);
        let lines = model.lines();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(240.0);
            for (line, slot) in lines.iter().zip(limited_slots.iter()) {
                let sample = TabContentEditorModel::preview_text(&line.style.text);
                let rich = tab_content::RichLine {
                    text: sample,
                    scale: slot.size.scale(),
                    bold: line.style.bold,
                    italic: line.style.italic,
                    color: line.style.color,
                    dark_color: line.style.dark_color,
                    secondary: line.style.secondary,
                    truncation: line.style.truncation,
                    collapses_when_empty: line.style.collapses_when_empty,
                    maximum_lines: slot.maximum_lines,
                    html: line.style.html,
                    spacing_after: SlotSpec::spacing_after(&slot.id),
                    uses_markup_colors: true,
                };
                if rich.is_blank() && rich.collapses_when_empty {
                    continue;
                }
                let pt = tab_content::line_font_size(11.0, rich.scale);
                let base_color = rich.color_for(dark).map(to_color32).unwrap_or_else(|| {
                    if rich.secondary {
                        ui.visuals().weak_text_color()
                    } else {
                        ui.visuals().text_color()
                    }
                });
                let runs = rich.styled_runs(&rich.text);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if runs.is_empty() {
                        ui.label(RichText::new(" ").size(pt));
                    } else {
                        for r in runs {
                            let mut rt = RichText::new(&r.text).size(pt).color(r.color.map(to_color32).unwrap_or(base_color));
                            if r.bold {
                                rt = rt.strong();
                            }
                            if r.italic {
                                rt = rt.italics();
                            }
                            if r.underline {
                                rt = rt.underline();
                            }
                            ui.label(rt);
                        }
                    }
                });
            }
        });

        ui.add_space(10.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("OK").clicked() {
                *out = EditorEvent::Ok;
            }
            if ui.button("Cancel").clicked() {
                *out = EditorEvent::Cancel;
            }
        });
    });
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_model_covers_all_12_presets_and_live_diffing() {
        let mut model = TabContentEditorModel::new(
            TabContentLayout::default_layout(),
            toml::Table::new(),
            "sub".into(),
            None,
        );
        assert_eq!(model.available_builtins().len(), 8);
        for id in ALL_BUILTIN_IDS {
            assert!(!TabContentEditorModel::display_name(id).is_empty());
        }
        assert_eq!(TabContentEditorModel::display_name(JOB_ID), "Job and Status");
        assert_eq!(TabContentEditorModel::display_name(TMUX_PANE_TITLE_ID), "tmux Pane Title");

        let idx = model.add_builtin(STATUS_DETAIL_ID).expect("add status detail");
        assert_eq!(idx, 4);
        assert!(model.layout_changed());

        model.set_bold(true, idx);
        assert!(model.is_customized(idx));
        model.reset(idx);
        assert!(!model.is_customized(idx));

        model.set_line_limit(Some(3));
        assert!(model.line_limit_changed());
        assert_eq!(model.line_limit, Some(3));

        let custom = model.add_custom();
        model.set_text("\\(jobName)", custom);
        assert_eq!(TabContentEditorModel::preview_text("\\(iterm2.escape_html(string: jobName?))"), "claude");
    }

    #[test]
    fn editor_renders_without_panic() {
        let mut model = TabContentEditorModel::from_config(&TabContentConfig {
            enabled: true,
            ..TabContentConfig::disabled()
        });
        let mut selected = Some(0);
        let mut limit_val = 4;
        let mut out = EditorEvent::None;
        let ctx = egui::Context::default();
        let mut drawn = 0.0;
        let mut raw = ctx.run_ui(egui::RawInput::default(), |ui| {
            let before = ui.min_rect().height();
            paint_editor(ui, &mut model, &mut selected, &mut limit_val, true, &mut out);
            drawn = ui.min_rect().height() - before;
        });
        raw.textures_delta.clear();
        assert!(drawn > 0.0);
    }
}
