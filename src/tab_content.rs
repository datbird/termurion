//! Rich multi-line tab content settings, layout, evaluation, and collapsed group summaries
//! (iTerm2 `TabContentModel.swift`, `TabContentEvaluator.swift`, `TabGroupContent.swift`,
//! `PSMTabRichLine.swift`, `PSMTabRichContentRenderer.swift`).

use std::collections::{BTreeMap, HashMap, HashSet};

use toml::Value;

use crate::expr::{self, Call, Calls, Ctx, Failure, Outcome};
use crate::interp::StrScope;
use crate::layout::Rect;
use crate::tab_layout::{Run, html_runs_cached};

pub const KEY_SHOW_RICH_TAB_CONTENT: &str = "Show Rich Tab Content";
pub const KEY_TAB_CONTENT_LAYOUT: &str = "Tab Content Layout";
pub const KEY_TAB_CONTENT_MAXIMUM_LINES: &str = "Tab Content Maximum Lines";
pub const KEY_TAB_CONTENT_LINES: &str = "Tab Content Lines";
pub const KEY_SUBTITLE: &str = "Subtitle";
pub const FOLLOWED_PROFILE_GUID_KEY: &str = "Rich Tab Content Profile GUID";

pub const TITLE_ID: &str = "builtin.title";
pub const SUBTITLE_ID: &str = "builtin.subtitle";
pub const DIRECTORY_ID: &str = "builtin.directory";
pub const JOB_ID: &str = "builtin.job";
pub const STATUS_DETAIL_ID: &str = "builtin.statusDetail";
pub const HOST_ID: &str = "builtin.host";
pub const SESSION_NAME_ID: &str = "builtin.sessionName";
pub const PROFILE_NAME_ID: &str = "builtin.profileName";
pub const COMMAND_LINE_ID: &str = "builtin.commandLine";
pub const LAST_COMMAND_ID: &str = "builtin.lastCommand";
pub const BADGE_ID: &str = "builtin.badge";
pub const TMUX_PANE_TITLE_ID: &str = "builtin.tmuxPaneTitle";
pub const CUSTOM_PREFIX: &str = "custom.";

pub const PRESET_GROUPS: [&[&str]; 2] = [
    &[TITLE_ID, SUBTITLE_ID, DIRECTORY_ID, JOB_ID, STATUS_DETAIL_ID],
    &[HOST_ID, SESSION_NAME_ID, PROFILE_NAME_ID, COMMAND_LINE_ID, LAST_COMMAND_ID, BADGE_ID, TMUX_PANE_TITLE_ID],
];

pub const ALL_BUILTIN_IDS: [&str; 12] = [
    TITLE_ID,
    SUBTITLE_ID,
    DIRECTORY_ID,
    JOB_ID,
    STATUS_DETAIL_ID,
    HOST_ID,
    SESSION_NAME_ID,
    PROFILE_NAME_ID,
    COMMAND_LINE_ID,
    LAST_COMMAND_ID,
    BADGE_ID,
    TMUX_PANE_TITLE_ID,
];

pub const MAXIMUM_LINES_MIN: usize = 1;
pub const MAXIMUM_LINES_MAX: usize = 3;
pub const TITLE_SPACING: f32 = 3.0;
pub const VERTICAL_PADDING: f32 = 4.0;
pub const COLLAPSED_NAME_BAND_PAD: f32 = 4.0;
pub const DEFAULT_LINE_FACTOR: f32 = 1.2;

pub mod override_key {
    pub const TEXT: &str = "text";
    pub const COLOR: &str = "color";
    pub const DARK_COLOR: &str = "darkColor";
    pub const SEPARATE_COLORS: &str = "separateColors";
    pub const SECONDARY: &str = "secondary";
    pub const BOLD: &str = "bold";
    pub const ITALIC: &str = "italic";
    pub const TRUNCATION: &str = "truncation";
    pub const COLLAPSES_WHEN_EMPTY: &str = "collapse";
    pub const HTML: &str = "html";
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LineSize {
    Large,
    Regular,
    Small,
}

impl LineSize {
    pub const ALL: [LineSize; 3] = [LineSize::Large, LineSize::Regular, LineSize::Small];

    pub fn storage_value(self) -> &'static str {
        match self {
            LineSize::Large => "large",
            LineSize::Regular => "regular",
            LineSize::Small => "small",
        }
    }

    pub fn from_storage(s: &str) -> Self {
        match s {
            "large" => LineSize::Large,
            "small" => LineSize::Small,
            _ => LineSize::Regular,
        }
    }

    pub fn scale(self) -> f32 {
        match self {
            LineSize::Large => 1.15,
            LineSize::Regular => 1.0,
            LineSize::Small => 0.85,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            LineSize::Large => "Large",
            LineSize::Regular => "Regular",
            LineSize::Small => "Small",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Truncation {
    End,
    Middle,
    Start,
}

impl Truncation {
    pub const ALL: [Truncation; 3] = [Truncation::End, Truncation::Middle, Truncation::Start];

    pub fn storage_value(self) -> &'static str {
        match self {
            Truncation::End => "end",
            Truncation::Middle => "middle",
            Truncation::Start => "start",
        }
    }

    pub fn from_storage(s: &str) -> Option<Self> {
        match s {
            "end" => Some(Truncation::End),
            "middle" => Some(Truncation::Middle),
            "start" => Some(Truncation::Start),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Truncation::End => "At End",
            Truncation::Middle => "In Middle",
            Truncation::Start => "At Start",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotSpec {
    pub id: String,
    pub size: LineSize,
    pub maximum_lines: usize,
}

impl SlotSpec {
    pub fn new(id: impl Into<String>, size: LineSize, maximum_lines: usize) -> Self {
        Self {
            id: id.into(),
            size,
            maximum_lines: maximum_lines.clamp(MAXIMUM_LINES_MIN, MAXIMUM_LINES_MAX),
        }
    }

    pub fn spacing_after(id: &str) -> f32 {
        if id == TITLE_ID { TITLE_SPACING } else { 0.0 }
    }

    pub fn preset(id: &str) -> Self {
        if id == STATUS_DETAIL_ID {
            return Self::new(id, LineSize::Small, 3);
        }
        let size = TabContentLayout::default_layout()
            .slots
            .into_iter()
            .find(|s| s.id == id)
            .map_or(LineSize::Small, |s| s.size);
        Self::new(id, size, 1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabContentLayout {
    pub slots: Vec<SlotSpec>,
}

impl Default for TabContentLayout {
    fn default() -> Self {
        Self::default_layout()
    }
}

impl TabContentLayout {
    pub fn default_layout() -> Self {
        Self {
            slots: vec![
                SlotSpec::new(TITLE_ID, LineSize::Regular, 1),
                SlotSpec::new(SUBTITLE_ID, LineSize::Small, 1),
                SlotSpec::new(DIRECTORY_ID, LineSize::Small, 1),
                SlotSpec::new(JOB_ID, LineSize::Small, 1),
            ],
        }
    }

    pub fn from_toml(v: Option<&Value>) -> Self {
        let mut slots = Vec::new();
        let mut seen = HashSet::new();
        if let Some(arr) = v.and_then(|v| v.as_array()) {
            for entry in arr {
                let Some(t) = entry.as_table() else { continue };
                let Some(id) = t.get("id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
                    continue;
                };
                if !seen.insert(id.to_string()) {
                    continue;
                }
                let size = LineSize::from_storage(t.get("size").and_then(|v| v.as_str()).unwrap_or(""));
                let max_lines = t
                    .get("lines")
                    .and_then(|v| v.as_integer())
                    .map_or(1, |n| n.clamp(MAXIMUM_LINES_MIN as i64, MAXIMUM_LINES_MAX as i64) as usize);
                slots.push(SlotSpec::new(id, size, max_lines));
            }
        }
        if slots.is_empty() { Self::default_layout() } else { Self { slots } }
    }

    pub fn to_toml(&self) -> Value {
        let items: Vec<Value> = self
            .slots
            .iter()
            .map(|slot| {
                let mut t = toml::Table::new();
                t.insert("id".into(), Value::String(slot.id.clone()));
                t.insert("size".into(), Value::String(slot.size.storage_value().into()));
                if slot.maximum_lines != 1 {
                    t.insert("lines".into(), Value::Integer(slot.maximum_lines as i64));
                }
                Value::Table(t)
            })
            .collect();
        Value::Array(items)
    }

    pub fn limited_to_lines(&self, limit: Option<usize>) -> Vec<SlotSpec> {
        let Some(mut remaining) = limit else {
            return self.slots.clone();
        };
        let mut out = Vec::new();
        for slot in &self.slots {
            if remaining == 0 {
                break;
            }
            let lines = slot.maximum_lines.min(remaining);
            out.push(SlotSpec::new(slot.id.clone(), slot.size, lines));
            remaining -= lines;
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineStyle {
    pub text: String,
    pub color: Option<[u8; 3]>,
    pub dark_color: Option<[u8; 3]>,
    pub secondary: bool,
    pub bold: bool,
    pub italic: bool,
    pub truncation: Truncation,
    pub collapses_when_empty: bool,
    pub html: bool,
}

impl Default for LineStyle {
    fn default() -> Self {
        Self::user_added_default()
    }
}

impl LineStyle {
    pub fn user_added_default() -> Self {
        Self {
            text: String::new(),
            color: None,
            dark_color: None,
            secondary: true,
            bold: false,
            italic: false,
            truncation: Truncation::End,
            collapses_when_empty: true,
            html: false,
        }
    }

    pub fn preset(text: &str) -> Self {
        Self { text: text.to_string(), ..Self::user_added_default() }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedLine {
    pub slot_id: String,
    pub size: LineSize,
    pub format: String,
    pub style: LineStyle,
    pub maximum_lines: usize,
}

pub fn built_in_default(id: &str) -> Option<LineStyle> {
    let style = match id {
        TITLE_ID => LineStyle {
            text: "\\(tab.title)".into(),
            color: None,
            dark_color: None,
            secondary: false,
            bold: true,
            italic: false,
            truncation: Truncation::End,
            collapses_when_empty: false,
            html: false,
        },
        SUBTITLE_ID => LineStyle {
            text: String::new(),
            color: None,
            dark_color: None,
            secondary: true,
            bold: false,
            italic: false,
            truncation: Truncation::End,
            collapses_when_empty: false,
            html: false,
        },
        DIRECTORY_ID => LineStyle {
            text: "\\(path)".into(),
            color: None,
            dark_color: None,
            secondary: true,
            bold: false,
            italic: false,
            truncation: Truncation::Middle,
            collapses_when_empty: true,
            html: false,
        },
        JOB_ID => LineStyle {
            text: "\\(iterm2.escape_html(string: jobName?)) <font color=\"\\(statusColor)\">\\(iterm2.escape_html(string: status?))</font>".into(),
            color: None,
            dark_color: None,
            secondary: true,
            bold: false,
            italic: false,
            truncation: Truncation::End,
            collapses_when_empty: true,
            html: true,
        },
        STATUS_DETAIL_ID => LineStyle {
            text: "\\(statusDetail)".into(),
            color: None,
            dark_color: None,
            secondary: true,
            bold: false,
            italic: false,
            truncation: Truncation::End,
            collapses_when_empty: true,
            html: false,
        },
        HOST_ID => LineStyle::preset("\\(hostname)"),
        SESSION_NAME_ID => LineStyle::preset("\\(name)"),
        PROFILE_NAME_ID => LineStyle::preset("\\(profileName)"),
        COMMAND_LINE_ID => LineStyle::preset("\\(commandLine)"),
        LAST_COMMAND_ID => LineStyle::preset("\\(lastCommand)"),
        BADGE_ID => LineStyle::preset("\\(badge)"),
        TMUX_PANE_TITLE_ID => LineStyle::preset("\\(tmuxPaneTitle)"),
        _ => return None,
    };
    Some(style)
}

pub fn decode_color(v: &Value) -> Option<[u8; 3]> {
    let t = v.as_table()?;
    let comp = |a: &str, b: &str| {
        t.get(a)
            .or_else(|| t.get(b))
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
    };
    let byte = |f: f64| (f.clamp(0.0, 1.0) * 255.0).round() as u8;
    let r = byte(comp("r", "Red Component")?);
    let g = byte(comp("g", "Green Component")?);
    let b = byte(comp("b", "Blue Component")?);
    Some([r, g, b])
}

pub fn encode_color(rgb: [u8; 3]) -> Value {
    crate::profile::color_value(crate::palette::rgb(rgb[0], rgb[1], rgb[2]))
}

pub fn resolve_lines(layout: &TabContentLayout, overrides: Option<&toml::Table>, profile_subtitle_format: &str) -> Vec<ResolvedLine> {
    layout
        .slots
        .iter()
        .map(|slot| {
            let mut style = built_in_default(&slot.id).unwrap_or_else(LineStyle::user_added_default);
            if slot.id == SUBTITLE_ID {
                style.text = profile_subtitle_format.to_string();
            }
            if let Some(fields) = overrides.and_then(|m| m.get(&slot.id)).and_then(|v| v.as_table()) {
                apply_override_fields(fields, &mut style);
            }
            ResolvedLine {
                slot_id: slot.id.clone(),
                size: slot.size,
                format: style.text.clone(),
                style,
                maximum_lines: slot.maximum_lines,
            }
        })
        .collect()
}

fn apply_override_fields(fields: &toml::Table, style: &mut LineStyle) {
    if let Some(text) = fields.get(override_key::TEXT).and_then(|v| v.as_str()) {
        style.text = text.to_string();
    }
    if let Some(c) = fields.get(override_key::COLOR).and_then(decode_color) {
        style.color = Some(c);
    }
    if style.color.is_some()
        && fields.get(override_key::SEPARATE_COLORS).and_then(|v| v.as_bool()) == Some(true)
        && let Some(dc) = fields.get(override_key::DARK_COLOR).and_then(decode_color)
    {
        style.dark_color = Some(dc);
    }
    if let Some(sec) = fields.get(override_key::SECONDARY).and_then(|v| v.as_bool()) {
        style.secondary = sec;
    }
    if let Some(b) = fields.get(override_key::BOLD).and_then(|v| v.as_bool()) {
        style.bold = b;
    }
    if let Some(i) = fields.get(override_key::ITALIC).and_then(|v| v.as_bool()) {
        style.italic = i;
    }
    if let Some(t) = fields.get(override_key::TRUNCATION).and_then(|v| v.as_str()).and_then(Truncation::from_storage) {
        style.truncation = t;
    }
    if let Some(c) = fields.get(override_key::COLLAPSES_WHEN_EMPTY).and_then(|v| v.as_bool()) {
        style.collapses_when_empty = c;
    }
    if let Some(h) = fields.get(override_key::HTML).and_then(|v| v.as_bool()) {
        style.html = h;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SegmentKind {
    Literal,
    Job,
    Status,
    StatusColor,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub kind: SegmentKind,
    pub source: String,
}

pub fn escaped_variable(expr: &str) -> Option<&str> {
    let s = expr.trim();
    let s = s.strip_prefix("iterm2.").unwrap_or(s);
    let s = s.strip_prefix("escape_html")?;
    let s = s.trim_start().strip_prefix('(')?.strip_suffix(')')?.trim();
    let s = s.strip_prefix("string")?.trim_start().strip_prefix(':')?.trim();
    let s = s.strip_suffix('?').unwrap_or(s).trim();
    let mut chars = s.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
        return None;
    }
    Some(s)
}

fn segment_kind_of_expr(expr: &str) -> SegmentKind {
    match escaped_variable(expr).unwrap_or(expr).trim() {
        "jobName" | "session.jobName" => SegmentKind::Job,
        "status" | "session.status" => SegmentKind::Status,
        "statusColor" | "session.statusColor" => SegmentKind::StatusColor,
        _ => SegmentKind::Other,
    }
}

pub fn split_segments(format: &str) -> Vec<Segment> {
    let pieces = expr::template_pieces(format);
    let mut segments = Vec::with_capacity(pieces.len());
    let mut joined_len = 0usize;
    for (is_expr, text) in pieces {
        if is_expr {
            let kind = segment_kind_of_expr(&text);
            let source = format!("\\({text})");
            joined_len += source.len();
            segments.push(Segment { kind, source });
        } else {
            joined_len += text.len();
            segments.push(Segment { kind: SegmentKind::Literal, source: text });
        }
    }
    if joined_len != format.len() || segments.iter().map(|s| s.source.as_str()).collect::<String>() != format {
        return vec![Segment { kind: SegmentKind::Other, source: format.to_string() }];
    }
    segments
}

/// Evaluates pure `iterm2.*` built-ins synchronously (`iterm2.escape_html`, `count`, `urlEncode`,
/// `with_alpha`). Any other function call fails with `CALLS_NOT_ALLOWED`.
pub struct PureCalls;

impl Calls for PureCalls {
    fn call(&mut self, call: &Call, args: &BTreeMap<String, serde_json::Value>) -> Outcome {
        let ns_ok = matches!(call.namespace.as_deref(), None | Some("iterm2"));
        if !ns_ok {
            return Outcome::Failed(Failure::plain(expr::CALLS_NOT_ALLOWED));
        }
        match call.name.as_str() {
            "escape_html" => Outcome::Done(crate::builtin_fns::escape_html(args.get("string"))),
            "count" => match crate::builtin_fns::count(args.get("array")) {
                Ok(v) => Outcome::Done(v),
                Err(e) => Outcome::Failed(Failure::plain(e)),
            },
            "urlEncode" => match crate::builtin_fns::url_encode(args.get("string")) {
                Ok(v) => Outcome::Done(v),
                Err(e) => Outcome::Failed(Failure::plain(e)),
            },
            "with_alpha" => {
                let color = args.get("color").and_then(|v| v.as_str()).unwrap_or("");
                let alpha = args.get("alpha").and_then(|v| v.as_f64()).unwrap_or(1.0);
                match crate::builtin_fns::with_alpha(color, alpha) {
                    Ok(v) => Outcome::Done(v),
                    Err(e) => Outcome::Failed(Failure::plain(e)),
                }
            }
            _ => Outcome::Failed(Failure::plain(expr::CALLS_NOT_ALLOWED)),
        }
    }
}

pub fn escape_html_str(s: &str) -> String {
    let serde_json::Value::String(out) = crate::builtin_fns::escape_html(Some(&serde_json::Value::String(s.to_string()))) else {
        return String::new();
    };
    out
}

pub fn unescape_html_str(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

pub fn html_plain_text(html: &str) -> String {
    html_runs_cached(html).iter().map(|r| r.text.as_str()).collect()
}

pub fn evaluate_template(template: &str, html: bool, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    if !template.contains("\\(") {
        return template.to_string();
    }
    let scope = StrScope { lookup, matches: &[] };
    let cx = Ctx { invocation: template, lax: true };
    let mut calls = PureCalls;
    let res = match expr::parse_template(template) {
        Ok(parts) => match expr::eval_template(&parts, &scope, &mut calls, &cx) {
            Outcome::Done(v) => Ok(expr::to_text(&v)),
            Outcome::Failed(f) => Err(f.reason),
            Outcome::Pending => Err(expr::CALLS_NOT_ALLOWED.into()),
        },
        Err(e) => Err(e),
    };
    match res {
        Ok(s) => crate::inert_files::display_text(&s, usize::MAX, true),
        Err(e) => {
            // A parse error can quote the template, which may hold program text.
            let msg = crate::inert_files::display_text(&format!("Error: {e}"), usize::MAX, true);
            if html { escape_html_str(&msg) } else { msg }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SegmentValue {
    pub kind: SegmentKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvaluatedLine {
    pub slot_id: String,
    pub size: LineSize,
    pub format: String,
    pub style: LineStyle,
    pub maximum_lines: usize,
    pub values: Vec<SegmentValue>,
}

impl EvaluatedLine {
    pub fn evaluate(line: &ResolvedLine, lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let values = split_segments(&line.format)
            .into_iter()
            .map(|seg| {
                let text = match seg.kind {
                    SegmentKind::Literal => seg.source,
                    _ => evaluate_template(&seg.source, line.style.html, lookup),
                };
                SegmentValue { kind: seg.kind, text }
            })
            .collect();
        Self {
            slot_id: line.slot_id.clone(),
            size: line.size,
            format: line.format.clone(),
            style: line.style.clone(),
            maximum_lines: line.maximum_lines,
            values,
        }
    }

    pub fn flattened(&self, raw: &str) -> String {
        if self.maximum_lines == 1 {
            return raw.replace("\r\n", " ").replace(['\r', '\n'], " ");
        }
        let mut rows: Vec<String> = Vec::new();
        let mut pending_markup = String::new();
        for row in raw.replace("\r\n", "\n").split(['\n', '\r']).map(str::trim) {
            let visible_blank = if self.style.html {
                html_plain_text(row).trim().is_empty()
            } else {
                row.trim().is_empty()
            };
            if visible_blank {
                if self.style.html {
                    pending_markup.push_str(row);
                }
                continue;
            }
            rows.push(format!("{pending_markup}{row}"));
            pending_markup.clear();
        }
        if !pending_markup.is_empty() {
            if let Some(last) = rows.last_mut() {
                last.push_str(&pending_markup);
            } else {
                rows.push(pending_markup);
            }
        }
        rows.join("\n")
    }

    pub fn text(&self) -> String {
        let joined: String = self.values.iter().map(|v| v.text.as_str()).collect();
        self.flattened(&joined)
    }

    pub fn rich_line_with_text(&self, text: String) -> RichLine {
        RichLine {
            text,
            scale: self.size.scale(),
            bold: self.style.bold,
            italic: self.style.italic,
            color: self.style.color,
            dark_color: self.style.dark_color,
            secondary: self.style.secondary,
            truncation: self.style.truncation,
            collapses_when_empty: self.style.collapses_when_empty,
            maximum_lines: self.maximum_lines.max(1),
            html: self.style.html,
            spacing_after: SlotSpec::spacing_after(&self.slot_id),
            uses_markup_colors: true,
        }
    }

    pub fn rich_line(&self) -> RichLine {
        self.rich_line_with_text(self.text())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RichLine {
    pub text: String,
    pub scale: f32,
    pub bold: bool,
    pub italic: bool,
    pub color: Option<[u8; 3]>,
    pub dark_color: Option<[u8; 3]>,
    pub secondary: bool,
    pub truncation: Truncation,
    pub collapses_when_empty: bool,
    pub maximum_lines: usize,
    pub html: bool,
    pub spacing_after: f32,
    pub uses_markup_colors: bool,
}

impl RichLine {
    pub fn visible_text(&self) -> String {
        if self.html { html_plain_text(&self.text) } else { self.text.clone() }
    }

    pub fn is_blank(&self) -> bool {
        self.visible_text().trim().is_empty()
    }

    pub fn line_without_color(&self) -> Self {
        Self {
            color: None,
            dark_color: None,
            uses_markup_colors: false,
            ..self.clone()
        }
    }

    pub fn color_for(&self, dark: bool) -> Option<[u8; 3]> {
        if dark { self.dark_color.or(self.color) } else { self.color }
    }

    pub fn styled_runs(&self, text: &str) -> Vec<Run> {
        if text.is_empty() {
            return Vec::new();
        }
        if !self.html {
            return vec![Run {
                text: text.to_string(),
                bold: self.bold,
                italic: self.italic,
                underline: false,
                color: None,
                highlight: false,
            }];
        }
        html_runs_cached(text)
            .iter()
            .map(|r| Run {
                text: r.text.clone(),
                bold: r.bold || self.bold,
                italic: r.italic || self.italic,
                underline: r.underline,
                color: if self.uses_markup_colors { r.color } else { None },
                highlight: false,
            })
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TabContentConfig {
    pub enabled: bool,
    pub layout: TabContentLayout,
    pub line_limit: Option<usize>,
    pub overrides: toml::Table,
    pub subtitle_format: String,
    pub followed_guid: Option<String>,
}

impl Default for TabContentConfig {
    fn default() -> Self {
        Self::disabled()
    }
}

impl TabContentConfig {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            layout: TabContentLayout::default_layout(),
            line_limit: None,
            overrides: toml::Table::new(),
            subtitle_format: String::new(),
            followed_guid: None,
        }
    }

    pub fn limited_layout(&self) -> TabContentLayout {
        TabContentLayout { slots: self.layout.limited_to_lines(self.line_limit) }
    }

    pub fn resolved_lines(&self) -> Vec<ResolvedLine> {
        let limited = self.limited_layout();
        resolve_lines(&limited, Some(&self.overrides), &self.subtitle_format)
    }

    pub fn minimum_tab_height(&self, base_font_pt: f32, line_factor: f32) -> f32 {
        if !self.enabled {
            return 0.0;
        }
        required_height(&self.layout, self.line_limit, base_font_pt, line_factor)
    }

    pub fn evaluate_lines(&self, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<EvaluatedLine> {
        if !self.enabled {
            return Vec::new();
        }
        self.resolved_lines().iter().map(|l| EvaluatedLine::evaluate(l, lookup)).collect()
    }
}

pub fn line_font_size(base_font_pt: f32, scale: f32) -> f32 {
    ((base_font_pt * scale * 2.0).round() / 2.0).max(1.0)
}

pub fn single_line_height(scale: f32, base_font_pt: f32, line_factor: f32) -> f32 {
    (line_font_size(base_font_pt, scale) * line_factor.max(0.5)).ceil()
}

pub fn line_height(line: &RichLine, base_font_pt: f32, line_factor: f32) -> f32 {
    single_line_height(line.scale, base_font_pt, line_factor) * (line.maximum_lines.max(1) as f32)
}

pub fn content_height(lines: &[RichLine], base_font_pt: f32, line_factor: f32) -> f32 {
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let after = if i + 1 < lines.len() { l.spacing_after.max(0.0) } else { 0.0 };
            line_height(l, base_font_pt, line_factor) + after
        })
        .sum()
}

pub fn required_height(layout: &TabContentLayout, max_lines: Option<usize>, base_font_pt: f32, line_factor: f32) -> f32 {
    let lines: Vec<RichLine> = layout
        .limited_to_lines(max_lines)
        .into_iter()
        .map(|slot| RichLine {
            text: String::new(),
            scale: slot.size.scale(),
            bold: false,
            italic: false,
            color: None,
            dark_color: None,
            secondary: false,
            truncation: Truncation::End,
            collapses_when_empty: false,
            maximum_lines: slot.maximum_lines,
            html: false,
            spacing_after: SlotSpec::spacing_after(&slot.id),
            uses_markup_colors: true,
        })
        .collect();
    (content_height(&lines, base_font_pt, line_factor) + VERTICAL_PADDING * 2.0).ceil()
}

fn height_of_lines_that_fit(lines: &[RichLine], available: f32, base_font_pt: f32, line_factor: f32) -> f32 {
    let mut used = 0.0f32;
    for (i, line) in lines.iter().enumerate() {
        let single = single_line_height(line.scale, base_font_pt, line_factor);
        let before = if i > 0 { lines[i - 1].spacing_after.max(0.0) } else { 0.0 };
        for row in 0..line.maximum_lines.max(1) {
            let gap = if row == 0 { before } else { 0.0 };
            if used + gap + single > available + 0.001 {
                return used;
            }
            used += gap + single;
        }
    }
    used
}

pub fn layout_lines(lines: &[RichLine], rect: Rect, base_font_pt: f32, line_factor: f32) -> Vec<Option<Rect>> {
    let fit_h = height_of_lines_that_fit(lines, rect.h, base_font_pt, line_factor);
    let mut y = rect.y + ((rect.h - fit_h) / 2.0).floor().max(0.0);
    let mut out = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let spacing = if i + 1 < lines.len() { line.spacing_after.max(0.0) } else { 0.0 };
        let lh = line_height(line, base_font_pt, line_factor) + spacing;
        if line.is_blank() {
            out.push(None);
            if !line.collapses_when_empty {
                y += lh;
            }
            continue;
        }
        let single = single_line_height(line.scale, base_font_pt, line_factor);
        let avail_rows = ((rect.y + rect.h - y) / single).floor().max(0.0) as usize;
        let fit_rows = line.maximum_lines.max(1).min(avail_rows);
        if fit_rows < 1 {
            out.push(None);
            y += lh;
            continue;
        }
        out.push(Some(Rect { x: rect.x, y, w: rect.w, h: single * fit_rows as f32 }));
        y += lh;
    }
    out
}

pub fn first_line_mid_y(lines: &[RichLine], rect: Rect, base_font_pt: f32, line_factor: f32) -> f32 {
    let Some(first) = lines.first() else {
        return rect.y + rect.h / 2.0;
    };
    let fit_h = height_of_lines_that_fit(lines, rect.h, base_font_pt, line_factor);
    let top = rect.y + ((rect.h - fit_h) / 2.0).floor().max(0.0);
    top + single_line_height(first.scale, base_font_pt, line_factor) / 2.0
}

pub fn preferred_width(lines: &[RichLine], base_font_pt: f32, measure: &dyn Fn(&str, f32, bool) -> f32) -> f32 {
    lines
        .iter()
        .map(|l| {
            let pt = line_font_size(base_font_pt, l.scale);
            l.visible_text()
                .split(['\n', '\r'])
                .map(|row| measure(row, pt, l.bold).ceil())
                .fold(0.0f32, f32::max)
        })
        .fold(0.0f32, f32::max)
}

pub fn name_band_height(
    preferred: f32,
    minimum: f32,
    available: f32,
    lines: &[RichLine],
    base_font_pt: f32,
    line_factor: f32,
    bottom_padding: f32,
) -> f32 {
    let spare = available - content_height(lines, base_font_pt, line_factor) - bottom_padding;
    preferred.min(spare).max(minimum)
}

pub fn truncate_middle(text: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if width <= 0.0 {
        return String::new();
    }
    if measure(text) <= width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let with = |keep: usize| -> String {
        let left = keep.div_ceil(2);
        let right = keep - left;
        let mut s: String = chars[..left].iter().collect();
        s.push('\u{2026}');
        s.extend(&chars[chars.len() - right..]);
        s
    };
    let (mut lo, mut hi) = (0usize, chars.len().saturating_sub(1));
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if measure(&with(mid)) <= width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let best = with(lo);
    if lo == 0 && measure(&best) > width { String::new() } else { best }
}

pub fn truncate_line(text: &str, width: f32, how: Truncation, measure: &dyn Fn(&str) -> f32) -> String {
    match how {
        Truncation::End => crate::tab_layout::truncate(text, width, crate::tab_layout::Truncation::Tail, measure),
        Truncation::Start => crate::tab_layout::truncate(text, width, crate::tab_layout::Truncation::Head, measure),
        Truncation::Middle => truncate_middle(text, width, measure),
    }
}

pub fn wrap_plain_rows(text: &str, width: f32, max_rows: usize, measure: &dyn Fn(&str) -> f32) -> Vec<String> {
    if max_rows == 0 || width <= 0.0 {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let paras: Vec<&str> = text.split('\n').collect();
    'outer: for (p_idx, para) in paras.iter().enumerate() {
        let words: Vec<&str> = para.split_whitespace().collect();
        if words.is_empty() {
            if rows.len() < max_rows {
                rows.push(String::new());
            }
            continue;
        }
        let mut cur = String::new();
        for (w_idx, word) in words.iter().enumerate() {
            let candidate = if cur.is_empty() { (*word).to_string() } else { format!("{cur} {word}") };
            if measure(&candidate) <= width || cur.is_empty() {
                cur = candidate;
            } else {
                if rows.len() + 1 >= max_rows {
                    let rest = words[w_idx..].join(" ");
                    let last = format!("{cur} {rest}");
                    rows.push(truncate_line(&last, width, Truncation::End, measure));
                    break 'outer;
                }
                rows.push(cur);
                cur = (*word).to_string();
            }
        }
        if rows.len() + 1 >= max_rows && p_idx + 1 < paras.len() {
            let trimmed = truncate_line(&cur, width, Truncation::End, measure);
            rows.push(trimmed);
            break;
        }
        rows.push(truncate_line(&cur, width, Truncation::End, measure));
        if rows.len() >= max_rows {
            break;
        }
    }
    rows
}

// ---------------------------------------------------------------------------
// Collapsed tab group summary (TabGroupContent.swift)
// ---------------------------------------------------------------------------

const EXCLUDED_GROUP_SLOTS: [&str; 2] = [TITLE_ID, SUBTITLE_ID];

pub fn group_shows_rich_content(config: &TabContentConfig, minimal: bool) -> bool {
    if minimal || !config.enabled {
        return false;
    }
    config
        .limited_layout()
        .slots
        .iter()
        .any(|s| !EXCLUDED_GROUP_SLOTS.contains(&s.id.as_str()))
}

pub fn group_sizing_lines(config: &TabContentConfig, minimal: bool) -> Vec<RichLine> {
    if !group_shows_rich_content(config, minimal) {
        return Vec::new();
    }
    combine_group_lines(&config.limited_layout(), &[], &|_| 0)
}

pub fn combine_group_lines(
    layout: &TabContentLayout,
    members: &[&[EvaluatedLine]],
    status_priority: &dyn Fn(&str) -> i64,
) -> Vec<RichLine> {
    layout
        .slots
        .iter()
        .filter(|slot| !EXCLUDED_GROUP_SLOTS.contains(&slot.id.as_str()))
        .map(|slot| {
            let lines: Vec<&EvaluatedLine> = members
                .iter()
                .filter_map(|m| m.iter().find(|l| l.slot_id == slot.id))
                .collect();
            let Some(first) = lines.first().copied() else {
                let style = built_in_default(&slot.id).unwrap_or_else(LineStyle::user_added_default);
                let resolved = ResolvedLine {
                    slot_id: slot.id.clone(),
                    size: slot.size,
                    format: style.text.clone(),
                    style,
                    maximum_lines: slot.maximum_lines,
                };
                return EvaluatedLine {
                    slot_id: resolved.slot_id,
                    size: resolved.size,
                    format: resolved.format,
                    style: resolved.style,
                    maximum_lines: resolved.maximum_lines,
                    values: Vec::new(),
                }
                .rich_line();
            };
            first.rich_line_with_text(combined_group_text(&lines, status_priority))
        })
        .collect()
}

fn identical_or_empty<'a>(items: impl IntoIterator<Item = String>) -> String {
    let mut iter = items.into_iter();
    let Some(first) = iter.next() else {
        return String::new();
    };
    if iter.all(|x| x == first) { first } else { String::new() }
}

fn combined_group_text(lines: &[&EvaluatedLine], status_priority: &dyn Fn(&str) -> i64) -> String {
    let html = lines[0].style.html;
    if !lines.iter().all(|l| l.style.html == html) {
        let visible = identical_or_empty(lines.iter().map(|l| l.rich_line().visible_text().trim().to_string()));
        return if html { escape_html_str(&visible) } else { visible };
    }
    if !lines.iter().all(|l| l.format == lines[0].format) {
        return identical_or_empty(lines.iter().map(|l| l.text()));
    }
    let values = &lines[0].values;
    let color_index = values.iter().position(|v| v.kind == SegmentKind::StatusColor);
    let status_colors: Option<Vec<String>> = if html && values.iter().any(|v| v.kind == SegmentKind::Status) {
        color_index.map(|idx| lines.iter().map(|l| l.values[idx].text.clone()).collect())
    } else {
        None
    };
    let pieces: Vec<String> = (0..values.len())
        .map(|i| {
            let texts: Vec<&str> = lines.iter().map(|l| l.values[i].text.as_str()).collect();
            match values[i].kind {
                SegmentKind::Literal => texts[0].to_string(),
                SegmentKind::Job => combine_jobs(&texts),
                SegmentKind::Status => combine_statuses(&texts, status_colors.as_deref(), &|s| {
                    if html { status_priority(&unescape_html_str(s)) } else { status_priority(s) }
                }),
                SegmentKind::StatusColor => {
                    if status_colors.is_some() {
                        String::new()
                    } else {
                        identical_or_empty(texts.iter().map(|s| (*s).to_string()))
                    }
                }
                SegmentKind::Other => identical_or_empty(texts.iter().map(|s| (*s).to_string())),
            }
        })
        .collect();
    lines[0].flattened(&pieces.join(""))
}

fn combine_jobs(texts: &[&str]) -> String {
    let mut seen = HashSet::new();
    let mut names: Vec<String> = Vec::new();
    for t in texts {
        let trimmed = t.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            names.push(trimmed.to_string());
        }
    }
    names.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| a.cmp(b)));
    names.join(", ")
}

fn combine_statuses(texts: &[&str], colors: Option<&[String]>, priority: &dyn Fn(&str) -> i64) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut color_of: HashMap<String, String> = HashMap::new();
    for (i, raw) in texts.iter().enumerate() {
        let t = raw.trim();
        if t.is_empty() {
            continue;
        }
        if !counts.contains_key(t) {
            order.push(t.to_string());
        }
        *counts.entry(t.to_string()).or_insert(0) += 1;
        if !color_of.contains_key(t)
            && let Some(c) = colors.and_then(|cs| cs.get(i)).filter(|c| !c.is_empty())
        {
            color_of.insert(t.to_string(), c.clone());
        }
    }
    let mut ranked: Vec<(usize, String)> = order.into_iter().enumerate().collect();
    ranked.sort_by(|(ia, sa), (ib, sb)| {
        priority(sa)
            .cmp(&priority(sb))
            .then_with(|| counts[sb].cmp(&counts[sa]))
            .then_with(|| ia.cmp(ib))
    });
    ranked
        .into_iter()
        .map(|(_, status)| {
            let text = format!("{} {status}", counts[&status]);
            match color_of.get(&status) {
                Some(color) => format!("<font color=\"{}\">{text}</font>", escape_html_str(color)),
                None => text,
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// Per-window followed profile snapshot + arrangement persistence
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabContentProfileSnapshot {
    pub followed_guid: Option<String>,
    pub show: bool,
    pub layout: Option<Value>,
    pub max_lines: Option<i64>,
    pub lines: Option<Value>,
    pub subtitle: Option<String>,
}

impl TabContentProfileSnapshot {
    pub fn followable_guid(profile: &crate::profile::Profile, exists: &dyn Fn(&str) -> bool) -> Option<String> {
        let guid = profile.guid();
        if !guid.is_empty() && exists(&guid) {
            return Some(guid);
        }
        if let Some(orig) = profile.values.get("Original Guid").and_then(|v| v.as_str()).filter(|g| !g.is_empty() && exists(g)) {
            return Some(orig.to_string());
        }
        (!guid.is_empty()).then_some(guid)
    }

    pub fn from_profile(profile: &crate::profile::Profile, followed_guid: Option<String>) -> Self {
        Self {
            followed_guid: followed_guid.or_else(|| {
                let g = profile.guid();
                (!g.is_empty()).then_some(g)
            }),
            show: profile.bool(KEY_SHOW_RICH_TAB_CONTENT),
            layout: profile.values.get(KEY_TAB_CONTENT_LAYOUT).cloned(),
            max_lines: profile.values.get(KEY_TAB_CONTENT_MAXIMUM_LINES).and_then(|v| v.as_integer()),
            lines: profile.values.get(KEY_TAB_CONTENT_LINES).cloned(),
            subtitle: profile.values.get(KEY_SUBTITLE).and_then(|v| v.as_str()).map(str::to_string),
        }
    }

    pub fn to_config(&self) -> TabContentConfig {
        let line_limit = self.max_lines.and_then(|n| (n > 0).then_some(n as usize));
        let overrides = self.lines.as_ref().and_then(|v| v.as_table()).cloned().unwrap_or_default();
        TabContentConfig {
            enabled: self.show,
            layout: TabContentLayout::from_toml(self.layout.as_ref()),
            line_limit,
            overrides,
            subtitle_format: self.subtitle.clone().unwrap_or_default(),
            followed_guid: self.followed_guid.clone(),
        }
    }

    pub fn write_to_table(&self, t: &mut toml::Table) {
        if let Some(guid) = &self.followed_guid {
            t.insert(FOLLOWED_PROFILE_GUID_KEY.into(), Value::String(guid.clone()));
        }
        t.insert(KEY_SHOW_RICH_TAB_CONTENT.into(), Value::Boolean(self.show));
        if let Some(layout) = &self.layout {
            t.insert(KEY_TAB_CONTENT_LAYOUT.into(), layout.clone());
        }
        if let Some(max_lines) = self.max_lines {
            t.insert(KEY_TAB_CONTENT_MAXIMUM_LINES.into(), Value::Integer(max_lines));
        }
        if let Some(lines) = &self.lines {
            t.insert(KEY_TAB_CONTENT_LINES.into(), lines.clone());
        }
        if let Some(sub) = &self.subtitle {
            t.insert(KEY_SUBTITLE.into(), Value::String(sub.clone()));
        }
    }

    pub fn from_arrangement(t: &toml::Table) -> Option<Self> {
        let followed_guid = t
            .get(FOLLOWED_PROFILE_GUID_KEY)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let has_any = followed_guid.is_some()
            || t.contains_key(KEY_SHOW_RICH_TAB_CONTENT)
            || t.contains_key(KEY_TAB_CONTENT_LAYOUT)
            || t.contains_key(KEY_TAB_CONTENT_MAXIMUM_LINES)
            || t.contains_key(KEY_TAB_CONTENT_LINES);
        if !has_any {
            return None;
        }
        Some(Self {
            followed_guid,
            show: t.get(KEY_SHOW_RICH_TAB_CONTENT).and_then(|v| v.as_bool()).unwrap_or(false),
            layout: t.get(KEY_TAB_CONTENT_LAYOUT).cloned(),
            max_lines: t.get(KEY_TAB_CONTENT_MAXIMUM_LINES).and_then(|v| v.as_integer()),
            lines: t.get(KEY_TAB_CONTENT_LINES).cloned(),
            subtitle: t.get(KEY_SUBTITLE).and_then(|v| v.as_str()).map(str::to_string),
        })
    }

    pub fn reload_from_store(&mut self, store: &crate::store::Store) -> bool {
        let Some(guid) = self.followed_guid.clone() else {
            return false;
        };
        let Some(live) = store.get(&guid) else {
            return false;
        };
        let updated = Self::from_profile(live, Some(guid));
        if updated != *self {
            *self = updated;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_layout_has_four_builtin_slots_with_exact_scales() {
        let layout = TabContentLayout::default_layout();
        let ids: Vec<&str> = layout.slots.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec![TITLE_ID, SUBTITLE_ID, DIRECTORY_ID, JOB_ID]);
        assert_eq!(LineSize::Large.scale(), 1.15);
        assert_eq!(LineSize::Regular.scale(), 1.0);
        assert_eq!(LineSize::Small.scale(), 0.85);
        assert_eq!(layout.slots[0].size, LineSize::Regular);
        assert_eq!(layout.slots[1].size, LineSize::Small);
        assert_eq!(layout.slots[2].size, LineSize::Small);
        assert_eq!(layout.slots[3].size, LineSize::Small);

        assert_eq!(ALL_BUILTIN_IDS.len(), 12);
        assert_eq!(SlotSpec::preset(STATUS_DETAIL_ID).maximum_lines, 3);
        assert_eq!(SlotSpec::spacing_after(TITLE_ID), 3.0);
        assert_eq!(SlotSpec::spacing_after(JOB_ID), 0.0);

        let lines = resolve_lines(&layout, None, "my sub");
        assert_eq!(lines[0].format, "\\(tab.title)");
        assert!(lines[0].style.bold && !lines[0].style.collapses_when_empty);
        assert_eq!(lines[1].format, "my sub");
        assert!(!lines[1].style.collapses_when_empty);
        assert_eq!(lines[2].format, "\\(path)");
        assert_eq!(lines[2].style.truncation, Truncation::Middle);
        assert!(lines[2].style.collapses_when_empty);
        assert!(lines[3].style.html);
    }

    #[test]
    fn rich_lines_evaluate_status_color_status_detail_and_escape_html() {
        let vars = |name: &str| -> Option<String> {
            match name {
                "tab.title" => Some("build".into()),
                "path" => Some("~/repo".into()),
                "jobName" => Some("<cargo>".into()),
                "status" => Some("Waiting & \"ready\"".into()),
                "statusColor" => Some("#ff8000".into()),
                "statusDetail" => Some("line1\n\nline2".into()),
                _ => None,
            }
        };
        let layout = TabContentLayout {
            slots: vec![
                SlotSpec::new(TITLE_ID, LineSize::Regular, 1),
                SlotSpec::new(JOB_ID, LineSize::Small, 1),
                SlotSpec::preset(STATUS_DETAIL_ID),
            ],
        };
        let cfg = TabContentConfig {
            enabled: true,
            layout,
            line_limit: None,
            overrides: toml::Table::new(),
            subtitle_format: String::new(),
            followed_guid: None,
        };
        let eval = cfg.evaluate_lines(&vars);
        assert_eq!(eval[0].text(), "build");
        assert_eq!(
            eval[1].text(),
            "&lt;cargo&gt; <font color=\"#ff8000\">Waiting &amp; &quot;ready&quot;</font>"
        );
        let rich_job = eval[1].rich_line();
        assert_eq!(rich_job.visible_text(), "<cargo> Waiting & \"ready\"");
        let runs = rich_job.styled_runs(&rich_job.text);
        assert_eq!(runs[0].text, "<cargo> ");
        assert_eq!(runs[0].color, None);
        assert_eq!(runs[1].text, "Waiting & \"ready\"");
        assert_eq!(runs[1].color, Some([0xff, 0x80, 0x00]));
        assert_eq!(eval[2].text(), "line1\nline2");

        // Undefined optional/bare vars evaluate to empty without error.
        let empty = cfg.evaluate_lines(&|_| None);
        assert!(empty[1].rich_line().is_blank());
        assert!(empty[2].rich_line().is_blank());
    }

    #[test]
    fn collapsing_empty_lines_and_max_lines_cap_hold() {
        let mk = |text: &str, collapses: bool, max_lines: usize| RichLine {
            text: text.into(),
            scale: 1.0,
            bold: false,
            italic: false,
            color: None,
            dark_color: None,
            secondary: false,
            truncation: Truncation::End,
            collapses_when_empty: collapses,
            maximum_lines: max_lines,
            html: false,
            spacing_after: 0.0,
            uses_markup_colors: true,
        };
        let rect = Rect { x: 0.0, y: 0.0, w: 120.0, h: 100.0 };
        let full = layout_lines(&[mk("a", true, 1), mk("b", true, 1), mk("c", true, 1)], rect, 12.0, 1.2);
        let collapsed = layout_lines(&[mk("a", true, 1), mk("   ", true, 1), mk("c", true, 1)], rect, 12.0, 1.2);
        assert!(collapsed[1].is_none());
        assert_eq!(collapsed[0], full[0]);
        assert_eq!(collapsed[2].unwrap().y, full[1].unwrap().y);

        let kept = layout_lines(&[mk("a", true, 1), mk("", false, 1), mk("c", true, 1)], rect, 12.0, 1.2);
        assert!(kept[1].is_none());
        assert_eq!(kept[2], full[2]);

        let layout = TabContentLayout {
            slots: vec![
                SlotSpec::new(TITLE_ID, LineSize::Regular, 1),
                SlotSpec::new(DIRECTORY_ID, LineSize::Small, 2),
                SlotSpec::new(JOB_ID, LineSize::Small, 2),
            ],
        };
        let limited = layout.limited_to_lines(Some(2));
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].id, TITLE_ID);
        assert_eq!(limited[1].id, DIRECTORY_ID);
        assert_eq!(limited[1].maximum_lines, 1);

        let h_all = required_height(&layout, None, 12.0, 1.2);
        let h_cap = required_height(&layout, Some(2), 12.0, 1.2);
        assert!(h_all > h_cap);
        assert!(h_cap >= VERTICAL_PADDING * 2.0);
    }

    #[test]
    fn yosemite_collapsed_chip_summarizes_jobs_and_statuses_while_minimal_skips() {
        let layout = TabContentLayout::default_layout();
        let make_member = |job: &str, status: &str, color: &str, path: &str| -> Vec<EvaluatedLine> {
            let resolved = resolve_lines(&layout, None, "sub");
            resolved
                .iter()
                .map(|r| {
                    EvaluatedLine::evaluate(r, &|n| match n {
                        "tab.title" => Some("t".into()),
                        "path" => Some(path.into()),
                        "jobName" => (!job.is_empty()).then(|| job.into()),
                        "status" => (!status.is_empty()).then(|| status.into()),
                        "statusColor" => (!color.is_empty()).then(|| color.into()),
                        _ => None,
                    })
                })
                .collect()
        };
        let m1 = make_member("claude", "Working", "#00ff00", "~/a");
        let m2 = make_member("claude", "Waiting", "#0000ff", "~/a");
        let m3 = make_member("zsh", "Working", "#00ff00", "~/a");
        let refs: [&[EvaluatedLine]; 3] = [&m1, &m2, &m3];
        let lines = combine_group_lines(&layout, &refs, &|s| if s == "Waiting" { 0 } else { 1 });
        // Title and subtitle excluded; directory + job remain.
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].visible_text(), "~/a");
        assert_eq!(lines[1].visible_text(), "claude, zsh 1 Waiting, 2 Working");
        assert_eq!(
            lines[1].text,
            "claude, zsh <font color=\"\"><font color=\"#0000ff\">1 Waiting</font>, <font color=\"#00ff00\">2 Working</font></font>"
        );

        let cfg = TabContentConfig {
            enabled: true,
            layout: layout.clone(),
            line_limit: None,
            overrides: toml::Table::new(),
            subtitle_format: String::new(),
            followed_guid: None,
        };
        assert!(group_shows_rich_content(&cfg, false));
        assert!(!group_shows_rich_content(&cfg, true), "Minimal skips rich lines on collapsed chips");
        assert!(group_sizing_lines(&cfg, true).is_empty());
    }

    #[test]
    fn rich_tab_profile_guid_survives_arrangement_and_profile_deletion() {
        let mut p = crate::profile::Profile::new("Work");
        p.set("Guid", Value::String("GUID-WORK".into()));
        p.set(KEY_SHOW_RICH_TAB_CONTENT, Value::Boolean(true));
        p.set(KEY_TAB_CONTENT_MAXIMUM_LINES, Value::Integer(3));
        p.set(KEY_SUBTITLE, Value::String("\\(hostname)".into()));

        let snap = TabContentProfileSnapshot::from_profile(&p, Some("GUID-WORK".into()));
        let mut arr_win = toml::Table::new();
        snap.write_to_table(&mut arr_win);
        assert_eq!(arr_win.get(FOLLOWED_PROFILE_GUID_KEY).and_then(|v| v.as_str()), Some("GUID-WORK"));

        let mut restored = TabContentProfileSnapshot::from_arrangement(&arr_win).expect("restored snapshot");
        // Empty store simulates the profile having been deleted: snapshot must preserve its values.
        let empty_store = crate::store::Store::fresh(std::path::Path::new("unused.toml"));
        assert!(!restored.reload_from_store(&empty_store));
        let cfg = restored.to_config();
        assert!(cfg.enabled);
        assert_eq!(cfg.line_limit, Some(3));
        assert_eq!(cfg.subtitle_format, "\\(hostname)");
        assert_eq!(cfg.followed_guid.as_deref(), Some("GUID-WORK"));
    }

    /// iTerm2 c9f1ca0f0: a tab title read from the tmux server (set-titles string or window
    /// name) holding a call is shown with calls failing: `PureCalls` answers only the pure
    /// built-ins, and a title used as a variable is never evaluated again.
    #[test]
    fn tmux_server_title_cannot_call() {
        let title = "\\(iterm2.f())";
        let lookup = |n: &str| (n == "tab.title").then(|| title.to_string());
        let shown = evaluate_template(title, false, &lookup);
        assert_eq!(shown, format!("Error: {}", expr::CALLS_NOT_ALLOWED));
        assert_eq!(evaluate_template("\\(tab.title)", false, &lookup), title);
        for t in ["\\(f())", "\\(other.f())", "\\(iterm2.unknown_function())"] {
            assert_eq!(evaluate_template(t, false, &lookup), format!("Error: {}", expr::CALLS_NOT_ALLOWED), "{t}");
        }
    }

    #[test]
    fn a_template_error_is_shown_without_hidden_characters() {
        let lookup = |_: &str| None;
        // A syntax error quotes the expression, hidden characters and all.
        for t in ["\\(1 +\u{7})", "\\(\u{1b}[31m)", "\\(x + \u{202e}*)"] {
            let shown = evaluate_template(t, false, &lookup);
            assert!(shown.starts_with("Error: "), "{t:?}: {shown:?}");
            assert!(!shown.chars().any(crate::inert_files::is_hidden), "{t:?}: {shown:?}");
        }
    }
}
