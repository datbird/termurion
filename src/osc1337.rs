//! Value grammars and replies for the OSC 1337 keys that are not files, marks, or the
//! clipboard: CursorShape, HighlightCursorLine, RequestAttention, ReportCellSize, the window
//! and screen frames, UnicodeVersion, SetColors, SetKeyLabel and its stack, Capabilities, Env.

use alacritty_terminal::vte::ansi::{CursorShape, Rgb};

/// NSString's `boolValue`, which iTerm2 uses: after spaces and an optional sign and zeros,
/// Y, y, T, t, or a digit 1 to 9 is true.
pub fn parse_bool(s: &str) -> bool {
    let t = s.trim_start();
    let t = t.strip_prefix(['+', '-']).unwrap_or(t);
    let t = t.trim_start_matches('0');
    t.chars().next().is_some_and(|c| matches!(c, 'Y' | 'y' | 'T' | 't' | '1'..='9'))
}

/// `CursorShape=N`: 0 block, 1 bar, 2 underline; a non-number counts as 0; others ignored.
pub fn cursor_shape(value: &str) -> Option<CursorShape> {
    match value.trim().parse::<i64>().unwrap_or(0) {
        0 => Some(CursorShape::Block),
        1 => Some(CursorShape::Beam),
        2 => Some(CursorShape::Underline),
        _ => None,
    }
}

/// iTerm2's `%0.2f` with trailing zeros (and a trailing point) removed.
/// How deep the UnicodeVersion and key-label stacks go, and how many labels a pane keeps:
/// past these the oldest go, so output cannot grow them without end.
const STACK_MAX: usize = 64;
const LABELS_MAX: usize = 64;

pub fn number(n: f64) -> String {
    let s = format!("{n:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_string() } else { s.to_string() }
}

/// RequestAttention's values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attention {
    Fireworks,
    /// Flash the taskbar button once.
    Once,
    /// Flash the pane.
    Flash,
    /// Flash the taskbar button until Termurion comes to the front.
    Start,
    /// Stop flashing.
    Stop,
}

pub fn attention(value: &str) -> Attention {
    match value {
        "fireworks" => Attention::Fireworks,
        "once" => Attention::Once,
        "flash" => Attention::Flash,
        v if parse_bool(v) => Attention::Start,
        _ => Attention::Stop,
    }
}

/// A color from SetColors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Rgb(Rgb),
    /// `i:N`: palette entry N.
    Index(u8),
}

/// `RRGGBB` or `RGB`, with an optional `srgb:`, `rgb:`, or `p3:` prefix (p3 treated as
/// sRGB), or `i:N`.
pub fn color(s: &str) -> Option<Color> {
    if let Some(n) = s.strip_prefix("i:") {
        if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return n.parse().ok().map(Color::Index);
    }
    let hex = ["srgb:", "rgb:", "p3:"].iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let v = |t: &str| u8::from_str_radix(t, 16).ok();
    let rgb = match hex.len() {
        6 => Rgb { r: v(&hex[0..2])?, g: v(&hex[2..4])?, b: v(&hex[4..6])? },
        3 => {
            let d = |i: usize| v(&hex[i..i + 1]).map(|x| x * 17);
            Rgb { r: d(0)?, g: d(1)?, b: d(2)? }
        }
        _ => return None,
    };
    Some(Color::Rgb(rgb))
}

/// `SetColors=name=color,name=color`: the pairs, empty names or values skipped.
pub fn set_colors(value: &str) -> Vec<(String, String)> {
    value
        .split(',')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(n, v)| !n.is_empty() && !v.is_empty())
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect()
}

/// UnicodeVersion's state: the pane's version (0 for the profile's) and the push stack.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Unicode {
    pub version: u8,
    stack: Vec<(String, u8)>,
}

impl Unicode {
    /// `N`, `push [label]`, or `pop [label]`.
    pub fn apply(&mut self, value: &str) {
        let (word, label) = value.split_once(' ').unwrap_or((value, ""));
        match word {
            "push" => {
                if self.stack.len() >= STACK_MAX {
                    self.stack.remove(0);
                }
                self.stack.push((label.to_string(), self.version));
            }
            "pop" => {
                while let Some((l, v)) = self.stack.pop() {
                    if label.is_empty() || l == label {
                        self.version = v;
                        break;
                    }
                }
            }
            n => if let Ok(v @ (0 | 8 | 9)) = n.trim().parse::<u8>() { self.version = v },
        }
    }
}

/// SetKeyLabel's labels and the Push/PopKeyLabels stack. Windows has no Touch Bar, so
/// they are kept, not shown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyLabels {
    pub current: std::collections::BTreeMap<String, String>,
    stack: Vec<(String, std::collections::BTreeMap<String, String>)>,
}

impl KeyLabels {
    /// `key=label` (an empty label removes it).
    pub fn set(&mut self, value: &str) {
        let Some((key, label)) = value.split_once('=') else { return };
        if key.is_empty() {
            return;
        }
        if label.is_empty() {
            self.current.remove(key);
        } else if self.current.len() < LABELS_MAX || self.current.contains_key(key) {
            self.current.insert(key.to_string(), label.to_string());
        }
    }

    /// Saves the labels; they are cleared unless the name starts with `.`.
    pub fn push(&mut self, name: &str) {
        if self.stack.len() >= STACK_MAX {
            self.stack.remove(0);
        }
        self.stack.push((name.to_string(), self.current.clone()));
        if !name.starts_with('.') {
            self.current.clear();
        }
    }

    /// Pops to the entry with this name (or the top one for an empty name).
    pub fn pop(&mut self, name: &str) {
        while let Some((n, labels)) = self.stack.pop() {
            if name.is_empty() || n == name {
                self.current = labels;
                break;
            }
        }
    }
}

/// What Termurion can do, for the Capabilities report.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub clipboard_writable: bool,
    pub ambiguous_wide: bool,
    pub unicode_version: u8,
}

/// A profile's "Unicode Version" as a session starts with it: 8, else 9.
pub fn profile_unicode(value: Option<i64>) -> u8 {
    if value == Some(8) { 8 } else { 9 }
}

/// A session's features, iTerm2's one `capabilities` behind both `TERM_FEATURES` and the
/// `Capabilities` reply (`PS:3349`, `:18361-18386`): the clipboard setting, ambiguous width
/// as the profile says, and the session's Unicode version (the one a `UnicodeVersion` sequence set, else
/// the profile's).
pub fn session_features(clipboard_writable: bool, set_version: u8, profile_version: u8, ambiguous_wide: bool) -> Features {
    Features { clipboard_writable, ambiguous_wide, unicode_version: if set_version == 0 { profile_version } else { set_version } }
}

/// `Capabilities=` codes in iTerm2's order, for Termurion's features.
pub fn capabilities(f: Features) -> String {
    let mut out = String::from("T3");
    if f.clipboard_writable {
        out += "Cw";
    }
    // Mouse, DECSCUSR 0 to 6, Unicode.
    out += "MSc7U";
    if f.ambiguous_wide {
        out += "Aw";
    }
    out += &format!("Uw{}", f.unicode_version);
    // Title stack and title set, bracketed paste, focus, strikethrough, overline, synchronized
    // output, hyperlinks, sixel, files. Not yet: DECSLRM, notifications, progress.
    out += "Ts3BFGsGoSyHSxFi";
    out
}

/// A rectangle in Windows virtual-screen pixels (y down) as AppKit points: y up from the
/// bottom of the primary monitor, divided by the scale.
pub fn to_points(x: f64, y: f64, w: f64, h: f64, primary_height_px: f64, scale: f64) -> (f64, f64, f64, f64) {
    (x / scale, (primary_height_px - y - h) / scale, w / scale, h / scale)
}

/// The reverse of `to_points`.
pub fn from_points(x: f64, y: f64, w: f64, h: f64, primary_height_px: f64, scale: f64) -> (f64, f64, f64, f64) {
    let (w, h) = (w * scale, h * scale);
    (x * scale, primary_height_px - y * scale - h, w, h)
}

/// The monitor frames are measured from: the one holding the virtual screen's (0, 0), else the first
/// (as `placement::primary_first`).
pub fn primary_of(monitors: &[Frame]) -> Option<Frame> {
    monitors.iter().copied().find(|m| m.0 <= 0.0 && m.1 <= 0.0 && m.0 + m.2 > 0.0 && m.1 + m.3 > 0.0).or_else(|| monitors.first().copied())
}

/// `to_points` for a primary monitor anywhere in the virtual screen: `primary` is its x, y, width and
/// height in pixels. Windows and macOS put it at the origin; an X11 desktop may not.
pub fn to_points_at(f: Frame, primary: Frame, scale: f64) -> Frame {
    to_points(f.0 - primary.0, f.1 - primary.1, f.2, f.3, primary.3, scale)
}

/// The reverse of `to_points_at`.
pub fn from_points_at(f: Frame, primary: Frame, scale: f64) -> Frame {
    let (x, y, w, h) = from_points(f.0, f.1, f.2, f.3, primary.3, scale);
    (x + primary.0, y + primary.1, w, h)
}

/// Monitors that winit lists in each one's own pixels (macOS: a display's logical origin and size
/// times that display's scale) as one space, points. `(frame in pixels, that monitor's scale)`.
pub fn monitors_in_points(monitors: &[(Frame, f64)]) -> Vec<Frame> {
    monitors.iter().map(|&((x, y, w, h), k)| (x / k, y / k, w / k, h / k)).collect()
}

/// A frame AppKit gives (points, y up from the bottom of the main screen, `main_height` tall) as
/// top-left, y-down points: the space winit's `CGDisplayBounds` uses.
pub fn from_appkit_frame(f: Frame, main_height: f64) -> Frame {
    (f.0, main_height - f.1 - f.3, f.2, f.3)
}

/// Each monitor cut down to the work area (the desktop's strip left by panels and docks), the whole
/// monitor where they do not meet.
pub fn within_work_area(monitors: &[Frame], work: Frame) -> Vec<Frame> {
    monitors
        .iter()
        .map(|m| {
            let (left, top) = (m.0.max(work.0), m.1.max(work.1));
            let (right, bottom) = ((m.0 + m.2).min(work.0 + work.2), (m.1 + m.3).min(work.1 + work.3));
            if right > left && bottom > top { (left, top, right - left, bottom - top) } else { *m }
        })
        .collect()
}

/// The smallest frame a person could drag the window to (`SetWindowFrameRequest.minimumFrameSize`):
/// what its contents need, or the narrowest a titled window's title bar allows, whichever is more.
pub fn minimum_frame_size(content: (f64, f64), title_bar: (f64, f64)) -> (f64, f64) {
    (content.0.max(title_bar.0), content.1.max(title_bar.1))
}

/// A frame in points as the logical position and the logical inner size to hand winit, the frame's
/// decoration (window pixels at `window_scale`) taken off the size. Logical values do not depend on
/// the window's scale when winit reads them, so a move onto a screen of another scale between the two
/// calls cannot double the size.
pub fn logical_request(frame: Frame, decoration_px: (f64, f64), window_scale: f64) -> ((f64, f64), (f64, f64)) {
    ((frame.0, frame.1), ((frame.2 - decoration_px.0 / window_scale).max(1.0), (frame.3 - decoration_px.1 / window_scale).max(1.0)))
}

/// What `Env=` does to the screen's exfiltrated environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvUpdate {
    /// Not a `report=all` request: the stored environment stays.
    Ignore,
    /// Replaces the stored environment wholesale; None after a failed decode, as iTerm2
    /// assigns nil.
    Set(Option<Vec<(String, String)>>),
}

/// iTerm2's `keyValuePair`: split at the first `=`; without one, the value is empty.
pub fn split_pair(s: &str) -> (String, String) {
    match s.split_once('=') {
        Some((k, v)) => (k.to_string(), v.to_string()),
        None => (s.to_string(), String::new()),
    }
}

/// `Env=<params>:<base64>`, as iTerm2's `terminalDidExfiltrateEnvironment` reads it: the
/// params are split on `;` and must hold `report=all`; the payload is decoded (CR and LF
/// dropped, padding optional) and split into `NAME=value` lines on every newline
/// character, so `\r\n` gives an empty line between.
pub fn parse_env(value: &str) -> EnvUpdate {
    let Some((params, payload)) = value.split_once(':') else { return EnvUpdate::Ignore };
    if !params.split(';').map(split_pair).any(|(k, v)| k == "report" && v == "all") {
        return EnvUpdate::Ignore;
    }
    let Some(text) = decode_env(payload) else { return EnvUpdate::Set(None) };
    let newline = |c: char| matches!(c, '\u{a}'..='\u{d}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    EnvUpdate::Set(Some(text.split(newline).map(split_pair).collect()))
}

/// The payload's text: None when it is empty, not base64, or not UTF-8.
fn decode_env(payload: &str) -> Option<String> {
    use base64::Engine;
    let compact: String = payload.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
    let e = &base64::engine::general_purpose::STANDARD;
    let bytes = e.decode(&compact).ok().or_else(|| base64::engine::general_purpose::STANDARD_NO_PAD.decode(compact.trim_end_matches('=')).ok())?;
    if bytes.is_empty() {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// A frame: x, y (top left, y down), width, height.
pub type Frame = (f64, f64, f64, f64);

/// How much of a program-placed window must stay on a screen, in points
/// (`SetWindowFrameRequest.minimumVisibleExtent`).
pub const MIN_VISIBLE_POINTS: f64 = 40.0;

/// `SetWindowFrame=x;y;width;height` (`SetWindowFrameRequest.parse`): exactly four fields,
/// each a finite number, else the sequence is ignored.
pub fn parse_window_frame(value: &str) -> Option<Frame> {
    let mut n = [0.0; 4];
    let mut parts = value.split(';');
    for slot in &mut n {
        *slot = parts.next()?.trim_matches([' ', '\t']).parse::<f64>().ok().filter(|v| v.is_finite())?;
    }
    parts.next().is_none().then_some((n[0], n[1], n[2], n[3]))
}

/// The frame a program asked for, made safe (`SetWindowFrameRequest.clampedFrame`): its size
/// between `min` and the union of the screens, and its top edge plus at least `visible` of it
/// on one screen, else moved onto the nearest. Screens and frame share one space (x right,
/// y down). None for a frame with a number that is not finite.
pub fn clamp_window_frame(requested: Frame, min: (f64, f64), screens: &[Frame], visible: f64) -> Option<Frame> {
    let (x, y, w, h) = requested;
    if ![x, y, w, h].iter().all(|v| v.is_finite()) {
        return None;
    }
    // A negative size is raised, never read as its absolute value.
    let (mut w, mut h) = (w.max(min.0).max(1.0), h.max(min.1).max(1.0));
    let screens: Vec<Frame> = screens.iter().copied().filter(|s| s.2 > 0.0 && s.3 > 0.0).collect();
    let Some(first) = screens.first() else { return Some((x, y, w, h)) };
    let (mut left, mut top, mut right, mut bottom) = (first.0, first.1, first.0 + first.2, first.1 + first.3);
    for s in &screens {
        (left, top, right, bottom) = (left.min(s.0), top.min(s.1), right.max(s.0 + s.2), bottom.max(s.1 + s.3));
    }
    w = min.0.max(w.min(right - left));
    h = min.1.max(h.min(bottom - top));

    let (vis_w, vis_h) = (w.min(visible), h.min(visible));
    // The part of the frame on a screen, as (width, height); zero when they do not meet.
    let overlap = |s: &Frame| {
        let (ow, oh) = ((x + w).min(s.0 + s.2) - x.max(s.0), (y + h).min(s.1 + s.3) - y.max(s.1));
        if ow > 0.0 && oh > 0.0 { (ow, oh) } else { (0.0, 0.0) }
    };
    let reachable = |s: &Frame| overlap(s).0 >= vis_w && y >= s.1 && y <= s.1 + s.3 - vis_h;
    if screens.iter().any(reachable) {
        return Some((x, y, w, h));
    }
    // The screen it overlaps most, else the nearest to its center (not squared: that could
    // overflow for a huge offset).
    let area = |s: &Frame| {
        let (ow, oh) = overlap(s);
        ow * oh
    };
    let best = screens.iter().copied().max_by(|a, b| area(a).total_cmp(&area(b))).filter(|s| area(s) > 0.0);
    let t = best.unwrap_or_else(|| {
        let (cx, cy) = (x + w / 2.0, y + h / 2.0);
        let distance = |s: &Frame| (s.0 - cx).max(0.0).max(cx - (s.0 + s.2)) + (s.1 - cy).max(0.0).max(cy - (s.1 + s.3));
        screens.iter().copied().min_by(|a, b| distance(a).total_cmp(&distance(b))).unwrap_or(screens[0])
    });
    let nx = x.max(t.0 + vis_w - w).min(t.0 + t.2 - vis_w);
    let ny = y.max(t.1).min(t.1 + t.3 - vis_h);
    Some((nx, ny, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{Request, Screen};
    use alacritty_terminal::grid::Dimensions;

    #[test]
    fn mixed_scale_monitors_become_one_space() {
        // A 2x panel at the origin and a 1x external to its left, its top 200 points lower: winit
        // lists the panel in doubled pixels and the external in its own, at a negative origin.
        let panel = ((0.0, 0.0, 2880.0, 1800.0), 2.0);
        let external = ((-1920.0, 200.0, 1920.0, 1080.0), 1.0);
        let screens = monitors_in_points(&[panel, external]);
        assert_eq!(screens, vec![(0.0, 0.0, 1440.0, 900.0), (-1920.0, 200.0, 1920.0, 1080.0)]);
        // A 2x external to the left: its origin was doubled, so halving gives its point origin.
        assert_eq!(monitors_in_points(&[((-2560.0, 0.0, 2560.0, 1440.0), 2.0)]), vec![(-1280.0, 0.0, 1280.0, 720.0)]);
        // The primary is the one at the origin, and a frame is measured from its height in points.
        let primary = primary_of(&screens).unwrap();
        assert_eq!(primary, (0.0, 0.0, 1440.0, 900.0));
        let appkit = (-1000.0, 100.0, 800.0, 500.0);
        let down = from_points_at(appkit, primary, 1.0);
        assert_eq!(down, (-1000.0, 900.0 - 100.0 - 500.0, 800.0, 500.0));
        // On the external (x -1920..0, y 200..1280): reachable, so the clamp leaves it alone.
        assert_eq!(clamp_window_frame(down, (100.0, 50.0), &screens, 40.0), Some(down));
        // The old mistake: reading 2x-pixel positions as one space puts a frame at 2000 "on" the panel.
        let far = (2000.0, 1500.0, 400.0, 300.0);
        let (x, y, ..) = clamp_window_frame(far, (100.0, 50.0), &screens, 40.0).unwrap();
        assert_eq!((x, y), (1440.0 - 40.0, 900.0 - 40.0));
    }

    #[test]
    fn appkit_frames_flip_to_top_left_points() {
        // The main screen is 900 tall; the Dock takes 70 off the bottom and the menu bar 25 off the top.
        assert_eq!(from_appkit_frame((0.0, 70.0, 1440.0, 805.0), 900.0), (0.0, 25.0, 1440.0, 805.0));
        // A screen above the main one sits at negative y.
        assert_eq!(from_appkit_frame((100.0, 900.0, 1920.0, 1080.0), 900.0), (100.0, -1080.0, 1920.0, 1080.0));
    }

    #[test]
    fn monitors_are_cut_to_the_work_area() {
        let (a, b) = ((0.0, 0.0, 1920.0, 1080.0), (1920.0, 0.0, 1920.0, 1080.0));
        // A 30-tall panel along the top of the whole desktop.
        let work = (0.0, 30.0, 3840.0, 1050.0);
        assert_eq!(within_work_area(&[a, b], work), vec![(0.0, 30.0, 1920.0, 1050.0), (1920.0, 30.0, 1920.0, 1050.0)]);
        // A work area that is only one monitor's leaves the other whole.
        assert_eq!(within_work_area(&[a, b], (0.0, 0.0, 1920.0, 1000.0)), vec![(0.0, 0.0, 1920.0, 1000.0), b]);
    }

    #[test]
    fn the_title_bar_sets_a_minimum_width() {
        // SetWindowFrame=0;0;0;0 once gave a 24-point sliver; a titled window stops near 87.
        assert_eq!(minimum_frame_size((24.0, 40.0), (87.0, 0.0)), (87.0, 40.0));
        assert_eq!(minimum_frame_size((300.0, 40.0), (87.0, 0.0)), (300.0, 40.0));
        assert_eq!(clamp_window_frame((0.0, 0.0, 0.0, 0.0), minimum_frame_size((24.0, 40.0), (87.0, 0.0)), &[(0.0, 0.0, 1440.0, 900.0)], 40.0), Some((0.0, 0.0, 87.0, 40.0)));
    }

    #[test]
    fn a_frame_goes_to_winit_in_logical_points() {
        // A 2x window with a 56-pixel title bar: 28 points come off the height, not 56.
        assert_eq!(logical_request((10.0, 20.0, 800.0, 600.0), (0.0, 56.0), 2.0), ((10.0, 20.0), (800.0, 572.0)));
        // The same frame on a 1x window: the bar is 28 pixels, still 28 points.
        assert_eq!(logical_request((10.0, 20.0, 800.0, 600.0), (0.0, 28.0), 1.0), ((10.0, 20.0), (800.0, 572.0)));
        // Never below one point.
        assert_eq!(logical_request((0.0, 0.0, 10.0, 10.0), (200.0, 200.0), 2.0).1, (1.0, 1.0));
    }

    #[test]
    fn primary_monitor_is_the_one_at_the_origin() {
        let (a, b) = ((1920.0, 0.0, 1280.0, 1024.0), (0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(primary_of(&[a, b]), Some(b));
        assert_eq!(primary_of(&[a]), Some(a));
        assert_eq!(primary_of(&[]), None);
        let off = (-1920.0, 0.0, 1920.0, 1080.0);
        assert_eq!(primary_of(&[off, a]), Some(off), "none holds the origin: the first");
    }

    #[test]
    fn frames_are_measured_from_a_primary_anywhere() {
        let at_origin = (0.0, 0.0, 1920.0, 1080.0);
        let f = (100.0, 200.0, 800.0, 600.0);
        let (x, y, w, h) = from_points_at(f, at_origin, 1.0);
        assert_eq!((x, y, w, h), (100.0, 1080.0 - 200.0 - 600.0, 800.0, 600.0));
        assert_eq!(to_points_at((x, y, w, h), at_origin, 1.0), f);
        // A primary at (1000, 50): the same points land 1000 and 50 further along.
        let moved = (1000.0, 50.0, 1920.0, 1080.0);
        let (mx, my, ..) = from_points_at(f, moved, 2.0);
        assert_eq!((mx, my), (1000.0 + 200.0, 50.0 + 1080.0 - 400.0 - 1200.0));
        assert_eq!(to_points_at(from_points_at(f, moved, 2.0), moved, 2.0), f);
    }

    #[test]
    fn window_frame_parses_strictly() {
        assert_eq!(parse_window_frame("1;2;300;400"), Some((1.0, 2.0, 300.0, 400.0)));
        assert_eq!(parse_window_frame(" 1 ; -2.5;3e2;4 "), Some((1.0, -2.5, 300.0, 4.0)));
        for bad in ["", "1;2;3", "1;2;3;4;5", "a;2;3;4", "1;2;3;", "nan;0;10;10", "0;0;inf;10", "0;0;10;-inf", "0;0;NaN;10", "0;0;infinity;10"] {
            assert_eq!(parse_window_frame(bad), None, "{bad:?}");
        }
    }

    const ONE: [Frame; 1] = [(0.0, 0.0, 1920.0, 1080.0)];
    const TWO: [Frame; 2] = [(0.0, 0.0, 1920.0, 1080.0), (1920.0, 0.0, 1280.0, 1024.0)];

    #[test]
    fn window_frame_refuses_numbers_that_are_not_finite() {
        for f in [(f64::NAN, 0.0, 10.0, 10.0), (0.0, f64::INFINITY, 10.0, 10.0), (0.0, 0.0, f64::NEG_INFINITY, 10.0), (0.0, 0.0, 10.0, f64::NAN)] {
            assert_eq!(clamp_window_frame(f, (100.0, 50.0), &ONE, 40.0), None);
        }
    }

    #[test]
    fn window_frame_grows_to_the_minimum() {
        assert_eq!(clamp_window_frame((10.0, 10.0, 1.0, 1.0), (100.0, 50.0), &ONE, 40.0), Some((10.0, 10.0, 100.0, 50.0)));
        // Zero and negative sizes too: a negative size is never read as its absolute value.
        assert_eq!(clamp_window_frame((10.0, 10.0, 0.0, -300.0), (100.0, 50.0), &ONE, 40.0), Some((10.0, 10.0, 100.0, 50.0)));
    }

    #[test]
    fn window_frame_shrinks_to_the_screens() {
        assert_eq!(clamp_window_frame((0.0, 0.0, 1e9, 1e9), (100.0, 50.0), &ONE, 40.0), Some((0.0, 0.0, 1920.0, 1080.0)));
        // Two screens side by side: as wide as both together, as tall as the taller.
        assert_eq!(clamp_window_frame((0.0, 0.0, 1e9, 1e9), (100.0, 50.0), &TWO, 40.0), Some((0.0, 0.0, 3200.0, 1080.0)));
    }

    #[test]
    fn window_frame_off_every_screen_comes_back_to_the_nearest() {
        // Far right of the second screen: back so 40 of it shows, top edge kept on the screen.
        let (x, y, w, h) = clamp_window_frame((50_000.0, 20.0, 400.0, 300.0), (100.0, 50.0), &TWO, 40.0).unwrap();
        assert_eq!((w, h, y), (400.0, 300.0, 20.0));
        assert_eq!(x, 3200.0 - 40.0);
        // Far left and above the first screen.
        let (x, y, ..) = clamp_window_frame((-50_000.0, -9_000.0, 400.0, 300.0), (100.0, 50.0), &TWO, 40.0).unwrap();
        assert_eq!((x, y), (40.0 - 400.0, 0.0));
        // Below the bottom: the top edge must be on screen with 40 to spare.
        let (_, y, ..) = clamp_window_frame((10.0, 5_000.0, 400.0, 300.0), (100.0, 50.0), &ONE, 40.0).unwrap();
        assert_eq!(y, 1080.0 - 40.0);
        // A window on no screen between two that do not touch goes to the nearer.
        let apart = [(0.0, 0.0, 1000.0, 1000.0), (5000.0, 0.0, 1000.0, 1000.0)];
        let (x, ..) = clamp_window_frame((1500.0, 100.0, 300.0, 300.0), (100.0, 50.0), &apart, 40.0).unwrap();
        assert_eq!(x, 1000.0 - 40.0);
        let (x, ..) = clamp_window_frame((4500.0, 100.0, 300.0, 300.0), (100.0, 50.0), &apart, 40.0).unwrap();
        assert_eq!(x, 5000.0 + 40.0 - 300.0);
    }

    #[test]
    fn window_frame_that_is_reachable_passes_unchanged() {
        for f in [(100.0, 100.0, 800.0, 600.0), (-300.0, 10.0, 800.0, 600.0), (1800.0, 10.0, 800.0, 600.0), (2500.0, 500.0, 700.0, 500.0)] {
            assert_eq!(clamp_window_frame(f, (100.0, 50.0), &TWO, 40.0), Some(f), "{f:?}");
        }
    }

    #[test]
    fn window_frame_smaller_than_the_visible_extent_stays_wholly_on_screen() {
        let (x, y, ..) = clamp_window_frame((-20.0, 10.0, 30.0, 30.0), (10.0, 10.0), &ONE, 40.0).unwrap();
        assert_eq!((x, y), (0.0, 10.0));
    }

    #[test]
    fn window_frame_without_screens_only_gets_the_minimum() {
        assert_eq!(clamp_window_frame((5.0, 5.0, 1.0, 1.0), (100.0, 50.0), &[], 40.0), Some((5.0, 5.0, 100.0, 50.0)));
    }

    #[test]
    fn cursor_shape_and_clear_scrollback() {
        assert_eq!(cursor_shape("1"), Some(CursorShape::Beam));
        assert_eq!(cursor_shape("2"), Some(CursorShape::Underline));
        assert_eq!(cursor_shape("x"), Some(CursorShape::Block), "not a number counts as 0");
        assert_eq!(cursor_shape("7"), None);
        let mut s = Screen::with_scrollback(10, 3, 100);
        s.feed(b"\x1b]1337;CursorShape=1\x07");
        assert_eq!(s.term().cursor_style().shape, CursorShape::Beam);
        for i in 0..10 {
            s.feed(format!("line{i}\r\n").as_bytes());
        }
        s.feed(b"$ \x1b]1337;ClearScrollback\x07");
        assert_eq!(s.term().grid().history_size(), 0);
        let row0: String = (0..10).map(|c| s.term().grid()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(c)].c).collect();
        assert_eq!(row0.trim_end(), "$", "the prompt line stays");
    }

    #[test]
    fn set_colors_parse() {
        assert_eq!(set_colors("fg=ff0000,bg=0f0,,x=,=1"), vec![("fg".to_string(), "ff0000".to_string()), ("bg".to_string(), "0f0".to_string())]);
        assert_eq!(color("ff8000"), Some(Color::Rgb(Rgb { r: 255, g: 128, b: 0 })));
        assert_eq!(color("0f0"), Some(Color::Rgb(Rgb { r: 0, g: 255, b: 0 })));
        assert_eq!(color("p3:000080"), Some(Color::Rgb(Rgb { r: 0, g: 0, b: 128 })));
        assert_eq!(color("srgb:010203"), Some(Color::Rgb(Rgb { r: 1, g: 2, b: 3 })));
        assert_eq!(color("i:12"), Some(Color::Index(12)));
        assert_eq!(color("i:300"), None);
        assert_eq!(color("zzz"), None);
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b]1337;SetColors=bg=102030,red=ff0000,selbg=i:4\x07");
        assert_eq!(s.palette.bg, Rgb { r: 0x10, g: 0x20, b: 0x30 });
        assert_eq!(s.palette.ansi[1], Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(s.palette.selection, s.palette.ansi[4]);
        // A profile change keeps what the program set.
        s.set_palette(crate::palette::Palette::default());
        assert_eq!(s.palette.bg, Rgb { r: 0x10, g: 0x20, b: 0x30 });
    }

    #[test]
    fn unicode_version_stack() {
        let mut u = Unicode::default();
        u.apply("9");
        assert_eq!(u.version, 9);
        u.apply("7");
        assert_eq!(u.version, 9, "only 8 or 9");
        u.apply("push outer");
        u.apply("8");
        u.apply("push inner");
        u.apply("0");
        assert_eq!(u.version, 0);
        u.apply("pop outer");
        assert_eq!(u.version, 9, "pops to the labeled entry");
        u.apply("pop");
        assert_eq!(u.version, 9, "empty stack: nothing");
        u.apply("push");
        u.apply("8");
        u.apply("pop");
        assert_eq!(u.version, 9);
    }

    #[test]
    fn key_label_stack() {
        let mut k = KeyLabels::default();
        k.set("F1=Help");
        k.set("status=Busy");
        k.push("vim");
        assert!(k.current.is_empty(), "a push clears");
        k.set("F2=Save");
        k.push(".keep");
        assert_eq!(k.current.get("F2").map(String::as_str), Some("Save"), "a name starting with . keeps them");
        k.pop("vim");
        assert_eq!(k.current.get("F1").map(String::as_str), Some("Help"));
        k.set("F1=");
        assert!(!k.current.contains_key("F1"), "an empty label removes");
        k.set("=x");
        assert!(!k.current.contains_key(""));
    }

    #[test]
    fn one_unicode_version_per_session() {
        assert_eq!(profile_unicode(None), 9);
        assert_eq!(profile_unicode(Some(8)), 8);
        assert_eq!(profile_unicode(Some(9)), 9);
        assert_eq!(profile_unicode(Some(12)), 9, "only iTerm2's two versions");
        assert_eq!(session_features(true, 0, 8, false), Features { clipboard_writable: true, ambiguous_wide: false, unicode_version: 8 }, "the profile's until a sequence sets one");
        assert_eq!(session_features(false, 9, 8, false).unicode_version, 9, "a set version wins");
        assert_eq!(session_features(false, 8, 9, false).unicode_version, 8);
        assert_eq!(session_features(false, 0, 9, false).unicode_version, 9);
    }

    #[test]
    fn capabilities_follow_features() {
        let f = Features { clipboard_writable: true, ambiguous_wide: false, unicode_version: 9 };
        assert_eq!(capabilities(f), "T3CwMSc7UUw9Ts3BFGsGoSyHSxFi");
        let f = Features { clipboard_writable: false, ambiguous_wide: true, unicode_version: 8 };
        assert_eq!(capabilities(f), "T3MSc7UAwUw8Ts3BFGsGoSyHSxFi");
        let mut s = Screen::new(10, 3);
        assert!(String::from_utf8(s.feed(b"\x1b]1337;Capabilities\x07")).unwrap().starts_with("\x1b]1337;Capabilities=T3"));
        // The reply and TERM_FEATURES agree: the profile's version until a sequence sets one.
        s.profile_unicode = 8;
        s.clipboard_allowed = true;
        let want = |v: u8| format!("\x1b]1337;Capabilities={}\x07", capabilities(session_features(true, v, 8, false)));
        assert_eq!(String::from_utf8(s.feed(b"\x1b]1337;Capabilities\x07")).unwrap(), want(0));
        assert!(want(0).contains("Uw8"));
        s.feed(b"\x1b]1337;UnicodeVersion=9\x07");
        assert_eq!(String::from_utf8(s.feed(b"\x1b]1337;Capabilities\x07")).unwrap(), want(9));
        s.trusted = false;
        assert!(s.feed(b"\x1b]1337;Capabilities\x07").is_empty(), "needs trust");
    }

    /// `F` alone is focus reporting; files are `Fi` (iTerm2 `753be4a4e`).
    #[test]
    fn capabilities_report_files_as_fi() {
        let f = Features { clipboard_writable: true, ambiguous_wide: false, unicode_version: 9 };
        assert!(capabilities(f).ends_with("HSxFi"), "{}", capabilities(f));
    }

    #[test]
    fn term_features_report_files_as_fi() {
        let features = capabilities(Features { clipboard_writable: false, ambiguous_wide: false, unicode_version: 9 });
        let facts = crate::session_env::Facts { window: 0, tab: 0, pane: 0, id: "1", profile_name: "P", cookie: None, term_features: &features, lc_terminal: false, path: None, ssh_path: None, ssh_transport: None };
        let var = crate::session_env::vars(&facts).into_iter().find(|v| v.starts_with("TERM_FEATURES="));
        assert!(var.as_deref().is_some_and(|v| v.ends_with("HSxFi")), "{var:?}");
    }

    #[test]
    fn number_format_matches_iterm2() {
        assert_eq!(number(17.0), "17");
        assert_eq!(number(7.5), "7.5");
        assert_eq!(number(2.0), "2");
        assert_eq!(number(8.333333), "8.33");
        assert_eq!(number(0.0), "0");
        assert_eq!(number(-12.25), "-12.25");
        assert!(parse_bool("yes") && parse_bool("True") && parse_bool("1") && parse_bool("  +02"));
        assert!(!parse_bool("no") && !parse_bool("0") && !parse_bool("false") && !parse_bool(""));
    }

    #[test]
    fn frames_flip_to_appkit_points() {
        // A 1600x900 window at (100, 50) on a 2160 px tall primary monitor at 200%.
        assert_eq!(to_points(100.0, 50.0, 1600.0, 900.0, 2160.0, 2.0), (50.0, 605.0, 800.0, 450.0));
        assert_eq!(from_points(50.0, 605.0, 800.0, 450.0, 2160.0, 2.0), (100.0, 50.0, 1600.0, 900.0));
    }

    #[test]
    fn osc133_e_to_h_are_ignored() {
        let mut s = Screen::new(10, 3);
        let reply = s.feed(b"\x1b]133;E;1\x07a\x1b]133;F;1\x07\x1b]133;G;50;x\x07\x1b]133;H;QUIT\x07b");
        assert!(reply.is_empty());
        assert!(s.take_requests().is_empty());
        let row: String = (0..10).map(|c| s.term().grid()[alacritty_terminal::index::Line(0)][alacritty_terminal::index::Column(c)].c).collect();
        assert_eq!(row.trim_end(), "ab");
    }

    #[test]
    fn requests_reach_the_app() {
        let mut s = Screen::new(10, 3);
        s.feed(b"\x1b]1337;HighlightCursorLine\x07\x1b]1337;HighlightCursorLine=no\x07");
        s.feed(b"\x1b]1337;RequestAttention=once\x07\x1b]1337;RequestAttention=fireworks\x07\x1b]1337;RequestAttention=yes\x07\x1b]1337;RequestAttention=no\x07\x1b]1337;RequestAttention=flash\x07");
        s.feed(b"\x1b]1337;StealFocus\x07\x1b]1337;ReportCellSize\x07\x1b]1337;ReportWindowFrame\x07\x1b]1337;ReportScreenFrames\x07");
        s.feed(b"\x1b]1337;SetWindowFrame=1;2;3;4\x07\x1b]1337;SetWindowFrame=1;2;3\x07\x1b]1337;SetColors=tab=ff0000\x07\x1b]1337;SetColors=tab=default\x07");
        assert_eq!(
            s.take_requests(),
            vec![
                Request::CursorGuide(true),
                Request::CursorGuide(false),
                Request::Attention(Attention::Once),
                Request::Attention(Attention::Fireworks),
                Request::Attention(Attention::Start),
                Request::Attention(Attention::Stop),
                Request::Attention(Attention::Flash),
                Request::StealFocus,
                Request::ReportCellSize,
                Request::ReportWindowFrame,
                Request::ReportScreenFrames,
                Request::SetWindowFrame(1.0, 2.0, 3.0, 4.0),
                Request::TabColor(None),
            ]
        );
        s.trusted = false;
        s.feed(b"\x1b]1337;StealFocus\x07\x1b]1337;ReportScreenFrames\x07\x1b]1337;Env=report=all:QT1i\x07");
        assert_eq!(s.take_requests(), vec![], "trusted only");
        assert_eq!(s.env, None, "Env is trusted only");
        s.trusted = true;
        s.feed(b"\x1b]1337;Env=report=all:QT1i\x07\x1b]1337;ExecFailed\x07\x1b]1337;UnicodeVersion=8\x07\x1b]1337;SetKeyLabel=F1=Go\x07");
        assert_eq!(s.env, Some(vec![("A".into(), "b".into())]));
        assert!(s.exec_failed);
        assert_eq!(s.unicode.version, 8);
        assert_eq!(s.key_labels.current.get("F1").map(String::as_str), Some("Go"));
        s.feed(b"\x1b]1337;Env=report=all:!!!!\x07");
        assert_eq!(s.env, None, "a failed decode assigns nil, as iTerm2 does");
    }

    fn set(pairs: &[(&str, &str)]) -> EnvUpdate {
        EnvUpdate::Set(Some(pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()))
    }

    fn rows(s: &Screen) -> Vec<String> {
        let g = s.term().grid();
        (0..g.screen_lines() as i32).map(|l| s.line_text(l)).collect()
    }

    #[test]
    fn handshake_requests_follow_iterm2() {
        use crate::ssh_handshake::{Handshake, FUTURE, OUT_OF_DATE};
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b]1337;it2ssh=a b c d\x07");
        assert_eq!(s.take_requests(), vec![Request::SshWillBegin("a".into())]);
        s.feed(b"\x1b]1337;SendConductor=v=3\x07");
        let h = Handshake { token: "a".into(), unique_id: "b".into(), encoded_ba: "c".into(), ssh_args: "d".into(), inject_shell_integration: true };
        assert_eq!(s.take_requests(), vec![Request::SshSendConductor(h)]);
        s.feed(b"\x1b]1337;it2ssh=a b2 c d\x07\x1b]1337;SendConductor=v=3;si=0\x07");
        let h_no_si = Handshake { token: "a".into(), unique_id: "b2".into(), encoded_ba: "c".into(), ssh_args: "d".into(), inject_shell_integration: false };
        assert_eq!(s.take_requests(), vec![Request::SshWillBegin("a".into()), Request::SshSendConductor(h_no_si)]);
        s.feed(b"\x1b]1337;SendConductor=v=3\x07");
        assert!(s.take_requests().is_empty(), "the flags were taken");
        s.feed(b"\x1b]1337;it2ssh=a b c\x07");
        assert!(s.take_requests().is_empty(), "too few flags");
        s.feed(b"\x1b]1337;SendConductor=v=3\x07");
        assert!(s.take_requests().is_empty(), "no flags");
        assert!(rows(&s).iter().all(|r| r.trim().is_empty()), "nothing shown so far");
        s.feed(b"\x1b]1337;it2ssh=a b c d\x07\x1b]1337;SendConductor=v=2\x07");
        assert_eq!(s.take_requests(), vec![Request::SshWillBegin("a".into())]);
        assert!(rows(&s)[..2].iter().any(|r| r.trim_end() == OUT_OF_DATE));
        s.feed(b"\x1b]1337;SendConductor=v=3\x07");
        assert!(s.take_requests().is_empty(), "a banner clears the flags");
        s.feed(b"\x1b]1337;it2ssh=a b c d\x07\x1b]1337;SendConductor=v=4\x07");
        assert_eq!(s.take_requests(), vec![Request::SshWillBegin("a".into())]);
        assert!(rows(&s).iter().any(|r| r.trim_end() == FUTURE));
    }

    #[test]
    fn end_ssh_request_follows_iterm2() {
        let mut s = Screen::new(80, 24);
        s.trusted = false;
        s.feed(b"\x1b]1337;EndSSH=123\x07");
        assert!(s.take_requests().is_empty(), "EndSSH needs trust");
        s.trusted = true;
        s.feed(b"\x1b]1337;EndSSH=123\x07");
        assert_eq!(s.take_requests(), vec![Request::SshEnd("123".into())]);
        s.feed(b"\x1b]1337;EndSSH=\x07");
        assert!(s.take_requests().is_empty(), "an empty id is ignored");
        s.feed(b"\x1b]1337;it2ssh=a b c d\x07\x1b]1337;EndSSH=1\x07\x1b]1337;SendConductor=v=3\x07");
        assert_eq!(s.take_requests(), vec![Request::SshWillBegin("a".into()), Request::SshEnd("1".into())], "EndSSH clears the flags");
    }

    #[test]
    fn banner_inside_dispatch_is_safe() {
        let mut s = Screen::new(80, 24);
        s.feed(b"\x1b]1337;it2ssh=a b c d\x07\x1b]1337;SendConductor=v=2\x07\x1b]1337;CurrentDir=/tm");
        s.feed(b"p\x07");
        assert!(rows(&s).iter().any(|r| r.trim_end() == crate::ssh_handshake::OUT_OF_DATE));
        assert_eq!(s.shell().cwd.as_deref(), Some("/tmp"), "the OSC split around the banner survived");
        assert!(s.requests.contains(&Request::SshWillBegin("a".into())));
    }

    #[test]
    fn env_follows_iterm2() {
        assert_eq!(
            parse_env("report=all:SE9NRT0vVXNlcnMveApBPWI9YwpOT0VRCg=="),
            set(&[("HOME", "/Users/x"), ("A", "b=c"), ("NOEQ", ""), ("", "")])
        );
        assert_eq!(parse_env("report=all:QT0xDQpCPTI="), set(&[("A", "1"), ("", ""), ("B", "2")]));
        assert_eq!(parse_env("report=all:QT0x4oCoQj0yC0M9Mw=="), set(&[("A", "1"), ("B", "2"), ("C", "3")]));
        assert_eq!(parse_env("x=1;report=all;flag:QT0x"), set(&[("A", "1")]));
        assert_eq!(parse_env("report=all:QT0\r\nx"), set(&[("A", "1")]));
        for v in ["report=some:QT0x", "report:QT0x", "report=all", "QT0x"] {
            assert_eq!(parse_env(v), EnvUpdate::Ignore, "{v}");
        }
        for v in ["report=all:", "report=all:!!!!", "report=all:/w=="] {
            assert_eq!(parse_env(v), EnvUpdate::Set(None), "{v}");
        }
    }

    #[test]
    fn split_pair_follows_iterm2() {
        assert_eq!(split_pair("a=b=c"), ("a".to_string(), "b=c".to_string()));
        assert_eq!(split_pair("x"), ("x".to_string(), String::new()));
        assert_eq!(split_pair("=v"), (String::new(), "v".to_string()));
    }
    #[test]
    fn stacks_and_labels_are_bounded() {
        let mut k = KeyLabels::default();
        for i in 0..1000 {
            k.set(&format!("F{i}=x"));
        }
        assert!(k.current.len() <= 64, "{}", k.current.len());
        for i in 0..1000 {
            k.push(&format!(".n{i}"));
        }
        assert!(k.stack.len() <= 64);
        let mut u = Unicode::default();
        for _ in 0..1000 {
            u.apply("push x");
        }
        assert!(u.stack.len() <= 64);
    }
}

#[cfg(test)]
mod pointer_tests {
    use crate::pointer_shape::Shape;
    use crate::screen::Screen;

    #[test]
    fn osc22_sets_and_resets_the_pointer() {
        let mut s = Screen::new(10, 3);
        assert_eq!(s.pointer, None);
        s.feed(b"\x1b]22;hand2\x07");
        assert_eq!(s.pointer, Some(Shape::PointingHand));
        s.feed(b"\x1b]22;sb_v_double_arrow\x1b\\");
        assert_eq!(s.pointer, Some(Shape::ResizeV));
        // An empty name and an unknown one put the default back (iTerm2's lookup misses).
        s.feed(b"\x1b]22;\x07");
        assert_eq!(s.pointer, None);
        s.feed(b"\x1b]22;xterm\x07\x1b]22;no_such_cursor\x07");
        assert_eq!(s.pointer, None);
        // A hostile name changes nothing but the shape.
        s.feed(b"\x1b]22;arrow\x07");
        s.feed(b"\x1b]22;arrow;calc.exe\x07");
        assert_eq!(s.pointer, None);
        // A terminal reset (RIS) and Terminal State > Reset put it back.
        s.feed(b"\x1b]22;fleur\x07");
        assert_eq!(s.pointer, Some(Shape::Grab));
        s.feed(b"\x1bc");
        assert_eq!(s.pointer, None, "RIS");
        s.feed(b"\x1b]22;fleur\x07");
        s.soft_reset();
        assert_eq!(s.pointer, None, "Reset");
    }
}
