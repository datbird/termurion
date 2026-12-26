//! The reports iTerm2 answers that alacritty does not: XTVERSION, iTerm2's version query
//! (`CSI 1337 n`), DECRQSS, and XTGETTCAP. Device attributes by emulation level are
//! answered in alacritty_terminal (patch 8).

use alacritty_terminal::grid::Dimensions;

use crate::screen::Screen;

/// Termurion's version, as XTVERSION reports it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The iTerm2 version `CSI 1337 n` reports: the iTerm2 line Termurion follows. iTerm2 answers
/// with its version uppercased (`VT100Output.m:922-927`), so it holds no "n" and does not
/// start with "0"; it2check compares it with the script's ASCII order.
pub const ITERM2_VERSION: &str = "3.7.0";

/// At most this many XTGETTCAP keys are answered in one query.
const MAX_CAPS: usize = 64;

/// A query the scanner caught.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    /// `CSI > q` or `CSI > 0 q`.
    XtVersion,
    /// `CSI 1337 n`.
    ITerm2Version,
    /// `DCS $ q Pt ST`.
    Decrqss(Vec<u8>),
    /// `DCS + q Pt ST`.
    XtGetTcap(Vec<u8>),
    /// `DCS + Q Pt ST` (XTGETXRES).
    XtGetXres(Vec<u8>),
    /// `CSI 16 t`: character cell size in device pixels.
    CellSizePixels,
    /// `CSI ? 996 n`: is the background dark or light?
    ColorScheme,
    /// `CSI ? 2031 h` or `l`: report color scheme changes, or stop.
    ColorSchemeReports(bool),
    /// `CSI Pt ; Pl ; Pb ; Pr # |`: report SGR attributes shared by a rectangle (XTREPORTSGR).
    XtReportSgr(Vec<u16>),
}

/// The color scheme report: `CSI ? 997 ; 1 n` for dark, `; 2 n` for light.
pub fn color_scheme(dark: bool) -> Vec<u8> {
    format!("\x1b[?997;{}n", if dark { 1 } else { 2 }).into_bytes()
}

/// The answer to a query, or nothing.
pub fn answer(screen: &Screen, q: &Query) -> Vec<u8> {
    match q {
        Query::XtVersion => format!("\x1bP>|Termurion {VERSION}\x1b\\"),
        Query::ITerm2Version => format!("\x1b[ITERM2 {ITERM2_VERSION}n"),
        Query::Decrqss(pt) => match decrqss(screen, pt) {
            Some(p) => format!("\x1bP1$r{p}\x1b\\"),
            None => "\x1bP0$r\x1b\\".to_string(),
        },
        Query::XtGetTcap(keys) => match xtgettcap(keys, screen.term_name()) {
            Some(p) => format!("\x1bP1+r{p}\x1b\\"),
            None => "\x1bP0+r\x1b\\".to_string(),
        },
        Query::XtGetXres(names) => match xtgetxres(names) {
            Some(p) => p,
            None => return Vec::new(),
        },
        Query::CellSizePixels => {
            let (w, h) = screen.cell_px();
            format!("\x1b[6;{h};{w}t")
        }
        Query::ColorScheme => return color_scheme(screen.is_dark()),
        Query::ColorSchemeReports(_) => return Vec::new(),
        Query::XtReportSgr(params) => xtreportsgr(screen, params),
    }
    .into_bytes()
}

/// DECRQSS: the setting's current value followed by its name, or None for a setting
/// Termurion does not report.
fn decrqss(screen: &Screen, pt: &[u8]) -> Option<String> {
    let term = screen.term();
    Some(match pt {
        b"m" => format!("{}m", sgr(&term.grid().cursor.template)),
        b"\"p" => match screen.level() / 100 {
            1 => "61\"p".to_string(),
            n => format!("6{n};1\"p"),
        },
        b" q" => {
            use alacritty_terminal::vte::ansi::CursorShape;
            let style = term.cursor_style();
            let n = match style.shape {
                CursorShape::Underline => 3,
                CursorShape::Beam => 5,
                _ => 1,
            } + if style.blinking { 0 } else { 1 };
            format!("{n} q")
        }
        b"\"q" => format!("{}\"q", u8::from(term.decsca_active())),
        b"r" => {
            let r = term.scroll_region();
            format!("{};{}r", r.start.0 + 1, r.end.0)
        }
        b"s" => format!("1;{}s", term.columns()),
        b"t" => format!("{}t", term.screen_lines()),
        _ => return None,
    })
}

/// The SGR parameters that recreate a cell's look, starting with 0.
fn sgr(cell: &alacritty_terminal::term::cell::Cell) -> String {
    use alacritty_terminal::term::cell::Flags;
    let mut out = vec!["0".to_string()];
    for (flag, code) in [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::UNDERLINE, "4"),
        (Flags::DOUBLE_UNDERLINE, "4:2"),
        (Flags::UNDERCURL, "4:3"),
        (Flags::DOTTED_UNDERLINE, "4:4"),
        (Flags::DASHED_UNDERLINE, "4:5"),
        (Flags::BLINK, "5"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
        (Flags::OVERLINE, "53"),
    ] {
        if cell.flags.contains(flag) {
            out.push(code.to_string());
        }
    }
    out.extend(color(cell.fg, 30));
    if let Some(dark) = cell.dark_fg() {
        out.extend(crate::styled_copy::dual_color_code(cell.fg, dark, 38));
    }
    out.extend(color(cell.bg, 40));
    if let Some(dark) = cell.dark_bg() {
        out.extend(crate::styled_copy::dual_color_code(cell.bg, dark, 48));
    }
    out.join(";")
}

/// SGR parameters for a color; `base` is 30 (foreground) or 40 (background).
fn color(c: alacritty_terminal::vte::ansi::Color, base: u16) -> Option<String> {
    use alacritty_terminal::vte::ansi::{Color, NamedColor};
    Some(match c {
        Color::Named(n) => {
            let i = n as usize;
            match i {
                0..=7 => (base + i as u16).to_string(),
                8..=15 => (base + 60 + i as u16 - 8).to_string(),
                _ if matches!(n, NamedColor::Foreground | NamedColor::Background) => return None,
                _ => return None,
            }
        }
        Color::Indexed(i) => format!("{};5;{i}", base + 8),
        Color::Spec(rgb) => format!("{};2;{};{};{}", base + 8, rgb.r, rgb.g, rgb.b),
    })
}

/// XTREPORTSGR (`CSI Pt ; Pl ; Pb ; Pr # |`): report the SGR attributes shared by every cell in
/// the rectangle, counting unoccupied cells too and leaving the direct-color space empty, as xterm
/// does (iTerm2 `ac7cb1f9d`, `bcd7c915d`, `b0f8dda90`).
fn xtreportsgr(screen: &Screen, params: &[u16]) -> String {
    use alacritty_terminal::index::{Column, Line};
    use alacritty_terminal::vte::ansi::Rect1;
    if !screen.trusted {
        return String::new();
    }
    let term = screen.term();
    let top = i64::from(params.first().copied().unwrap_or(0));
    let left = i64::from(params.get(1).copied().unwrap_or(0));
    let bottom = i64::from(params.get(2).copied().unwrap_or(0));
    let right = i64::from(params.get(3).copied().unwrap_or(0));
    let (lines, cols) = (term.screen_lines() as i64, term.columns() as i64);
    let top1 = if top <= 0 { 1 } else { top };
    let left1 = if left <= 0 { 1 } else { left };
    let bottom1 = if bottom <= 0 { lines } else { bottom };
    let right1 = if right <= 0 { cols } else { right };
    if bottom1 < top1 || right1 < left1 {
        return "\x1b[m".to_string();
    }
    // An omitted edge is the screen's, also in origin mode, where the corners then move by the
    // margins and are clamped to them (iTerm2 rectangleInToken).
    let Some((r_top, r_left, r_bottom, r_right)) =
        term.resolve_rect_bounds(Rect1 { top: top1, left: left1, bottom: bottom1, right: right1 })
    else {
        return "\x1b[0m".to_string();
    };
    let grid = term.grid();
    let mut shared: Option<Vec<String>> = None;
    for row in r_top..=r_bottom {
        let line = &grid[Line(row as i32)];
        for col in r_left..=r_right {
            let codes = report_cell_sgr(&line[Column(col)]);
            match &mut shared {
                None => shared = Some(codes),
                Some(cur) => {
                    cur.retain(|c| codes.contains(c));
                    if cur.len() <= 1 {
                        return format!("\x1b[{}m", cur.join(";"));
                    }
                },
            }
        }
    }
    match shared {
        Some(codes) => format!("\x1b[{}m", codes.join(";")),
        None => "\x1b[0m".to_string(),
    }
}

fn report_cell_sgr(cell: &alacritty_terminal::term::cell::Cell) -> Vec<String> {
    use alacritty_terminal::term::cell::Flags;
    use alacritty_terminal::vte::ansi::Color;
    let mut out = vec!["0".to_string()];
    let push_color = |out: &mut Vec<String>, c: Color, base: u16, ext: u16| {
        let push_index = |out: &mut Vec<String>, i: u16| match i {
            0..=7 => out.push((base + i).to_string()),
            8..=15 => out.push((base + 60 + i - 8).to_string()),
            _ => out.push(format!("{ext}:5:{i}")),
        };
        match c {
            Color::Named(n) if (n as usize) < 16 => push_index(out, n as u16),
            Color::Named(_) => {},
            Color::Indexed(i) => push_index(out, u16::from(i)),
            Color::Spec(rgb) => out.push(format!("{ext}:2::{}:{}:{}", rgb.r, rgb.g, rgb.b)),
        }
    };
    push_color(&mut out, cell.fg, 30, 38);
    if let Some(dark) = cell.dark_fg() {
        out.extend(crate::styled_copy::dual_color_code(cell.fg, dark, 38));
    }
    push_color(&mut out, cell.bg, 40, 48);
    if let Some(dark) = cell.dark_bg() {
        out.extend(crate::styled_copy::dual_color_code(cell.bg, dark, 48));
    }
    for (flag, code) in [
        (Flags::BOLD, "1"),
        (Flags::DIM, "2"),
        (Flags::ITALIC, "3"),
        (Flags::UNDERLINE, "4"),
        (Flags::DOUBLE_UNDERLINE, "4:2"),
        (Flags::UNDERCURL, "4:3"),
        (Flags::DOTTED_UNDERLINE, "4:4"),
        (Flags::DASHED_UNDERLINE, "4:5"),
        (Flags::BLINK, "5"),
        (Flags::INVERSE, "7"),
        (Flags::HIDDEN, "8"),
        (Flags::STRIKEOUT, "9"),
        (Flags::OVERLINE, "53"),
    ] {
        if cell.flags.contains(flag) {
            out.push(code.to_string());
        }
    }
    match cell.underline_color() {
        Some(Color::Spec(rgb)) => out.push(format!("58:2::{}:{}:{}", rgb.r, rgb.g, rgb.b)),
        Some(Color::Indexed(i)) => out.push(format!("58:5:{i}")),
        Some(Color::Named(n)) if (n as usize) < 16 => out.push(format!("58:5:{}", n as usize)),
        _ => {},
    }
    if let (Some(light), Some(dark)) = (cell.underline_color(), cell.dark_underline_color()) {
        out.extend(crate::styled_copy::dual_color_code(light, dark, 58));
    }
    out
}

/// XTGETTCAP: `key=value` pairs (hex) for every key asked, or None when any is unknown.
fn xtgettcap(keys: &[u8], term_name: &str) -> Option<String> {
    let mut out = Vec::new();
    for (n, key) in keys.split(|b| *b == b';').enumerate() {
        if n >= MAX_CAPS {
            return None;
        }
        let name = String::from_utf8(unhex(key)?).ok()?;
        let value = match name.as_str() {
            "TN" | "name" => term_name,
            "Co" | "colors" => "256",
            "RGB" => "8/8/8",
            _ => return None,
        };
        out.push(format!("{}={}", hex(name.as_bytes()), hex(value.as_bytes())));
    }
    Some(out.join(";"))
}

/// XTGETXRES: Termurion has no X resources, so answer as xterm answers a name it cannot find.
fn xtgetxres(names: &[u8]) -> Option<String> {
    let n = names.iter().take_while(|b| b.is_ascii_hexdigit()).count();
    if n == 0 {
        return None;
    }
    let hex = std::str::from_utf8(&names[..n]).ok()?;
    let sep = if names.get(n) == Some(&b';') { ";" } else { "" };
    Some(format!("\x1bP0+R{hex}{sep}\x1b\\"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02X}")).collect()
}

fn unhex(s: &[u8]) -> Option<Vec<u8>> {
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use crate::screen::Screen;

    fn ask(s: &mut Screen, q: &[u8]) -> String {
        String::from_utf8(s.feed(q)).unwrap()
    }

    #[test]
    fn device_attributes_follow_the_level() {
        let mut s = Screen::new(80, 24);
        assert_eq!(ask(&mut s, b"\x1b[c"), "\x1b[?64;1;2;4;6;17;18;21;22;52c");
        assert_eq!(ask(&mut s, b"\x1b[>c"), "\x1b[>64;2500;0c");
        assert_eq!(ask(&mut s, b"\x1b[=c"), "\x1bP!|6954726D\x1b\\");
        s.set_level(100);
        assert_eq!(ask(&mut s, b"\x1b[c"), "\x1b[?1;2c");
        assert_eq!(ask(&mut s, b"\x1b[>c"), "\x1b[>0;2500;0c");
        assert_eq!(ask(&mut s, b"\x1b[=c"), "", "DA3 needs VT400");
        s.set_level(200);
        assert_eq!(ask(&mut s, b"\x1b[c"), "\x1b[?62;1;2;4;6;22;28c");
        s.set_level(300);
        assert_eq!(ask(&mut s, b"\x1b[>c"), "\x1b[>32;2500;0c");
        s.set_level(400);
        assert_eq!(ask(&mut s, b"\x1b[>0c"), "\x1b[>41;2500;0c");
    }

    #[test]
    fn decrqss_cursor_follows_permission() {
        use crate::screen::{Look, Screen};
        let look = |allow| Look { cursor_blink: false, blink_change: allow, ..Look::default() };
        let mut s = Screen::with_look(80, 24, crate::palette::Palette::default(), look(false));
        s.feed(b"\x1b[1 q");
        assert_eq!(ask(&mut s, b"\x1bP$q q\x1b\\"), "\x1bP1$r2 q\x1b\\");
        assert_eq!(ask(&mut s, b"\x1b[?12$p"), "\x1b[?12;2$y");
        let mut s = Screen::with_look(80, 24, crate::palette::Palette::default(), look(true));
        s.feed(b"\x1b[1 q");
        assert_eq!(ask(&mut s, b"\x1bP$q q\x1b\\"), "\x1bP1$r1 q\x1b\\");
        assert_eq!(ask(&mut s, b"\x1b[?12$p"), "\x1b[?12;1$y");
    }

    #[test]
    fn xtversion_and_1337n() {
        let mut s = Screen::new(80, 24);
        let v = super::VERSION;
        assert_eq!(ask(&mut s, b"\x1b[>q"), format!("\x1bP>|Termurion {v}\x1b\\"));
        assert_eq!(ask(&mut s, b"\x1b[>0q"), format!("\x1bP>|Termurion {v}\x1b\\"));
        assert_eq!(ask(&mut s, b"\x1b[1337n"), "\x1b[ITERM2 3.7.0n");
        // Split across reads.
        assert_eq!(ask(&mut s, b"\x1b[13"), "");
        assert_eq!(ask(&mut s, b"37n"), "\x1b[ITERM2 3.7.0n");
    }

    #[test]
    fn decrqss_reports_settings() {
        let mut s = Screen::new(80, 24);
        assert_eq!(ask(&mut s, b"\x1bP$qm\x1b\\"), "\x1bP1$r0m\x1b\\");
        s.feed(b"\x1b[1;4;31;48;5;200m");
        assert_eq!(ask(&mut s, b"\x1bP$qm\x1b\\"), "\x1bP1$r0;1;4;31;48;5;200m\x1b\\");
        s.feed(b"\x1b[0;38;2;1;2;3m");
        assert_eq!(ask(&mut s, b"\x1bP$qm\x1b\\"), "\x1bP1$r0;38;2;1;2;3m\x1b\\");
        s.feed(b"\x1b[0;5;7m");
        assert_eq!(ask(&mut s, b"\x1bP$qm\x1b\\"), "\x1bP1$r0;5;7m\x1b\\");
        s.feed(b"\x1b[0;1;53m");
        assert_eq!(ask(&mut s, b"\x1bP$qm\x1b\\"), "\x1bP1$r0;1;53m\x1b\\");
        s.feed(b"\x1b[5;10r");
        assert_eq!(ask(&mut s, b"\x1bP$qr\x1b\\"), "\x1bP1$r5;10r\x1b\\");
        s.feed(b"\x1b[4 q");
        assert_eq!(ask(&mut s, b"\x1bP$q q\x1b\\"), "\x1bP1$r4 q\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP$q\"p\x1b\\"), "\x1bP1$r65;1\"p\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP$q\"q\x1b\\"), "\x1bP1$r0\"q\x1b\\");
        s.feed(b"\x1b[1\"q");
        assert_eq!(ask(&mut s, b"\x1bP$q\"q\x1b\\"), "\x1bP1$r1\"q\x1b\\");
        s.feed(b"\x1b[0\"q");
        assert_eq!(ask(&mut s, b"\x1bP$q\"q\x1b\\"), "\x1bP1$r0\"q\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP$qs\x1b\\"), "\x1bP1$r1;80s\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP$qt\x1b\\"), "\x1bP1$r24t\x1b\\");
        s.set_level(100);
        assert_eq!(ask(&mut s, b"\x1bP$q\"p\x1b\\"), "\x1bP1$r61\"p\x1b\\");
    }

    #[test]
    fn xtgettcap_answers_known_keys() {
        let mut s = Screen::new(80, 24);
        assert_eq!(ask(&mut s, b"\x1bP+q544e;436f\x1b\\"), "\x1bP1+r544E=787465726D2D323536636F6C6F72;436F=323536\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP+q524742\x1b\\"), "\x1bP1+r524742=382F382F38\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP+q6e616d65;636f6c6f7273\x1b\\"), "\x1bP1+r6E616D65=787465726D2D323536636F6C6F72;636F6C6F7273=323536\x1b\\");
        // The profile's Terminal Type is what TN and name report (`T:3307-3318`).
        s.set_term_name("xterm-kitty");
        assert_eq!(s.term_name(), "xterm-kitty");
        assert_eq!(ask(&mut s, b"\x1bP+q544e\x1b\\"), format!("\x1bP1+r544E={}\x1b\\", super::hex(b"xterm-kitty")));
        assert_eq!(ask(&mut s, b"\x1bP+q6e616d65\x1b\\"), format!("\x1bP1+r6E616D65={}\x1b\\", super::hex(b"xterm-kitty")));
    }

    #[test]
    fn bad_queries_reply_errors() {
        let mut s = Screen::new(80, 24);
        assert_eq!(ask(&mut s, b"\x1bP$qzz\x1b\\"), "\x1bP0$r\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP$q\x1b\\"), "\x1bP0$r\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP+q4a4a\x1b\\"), "\x1bP0+r\x1b\\", "unknown key");
        assert_eq!(ask(&mut s, b"\x1bP+qZZ\x1b\\"), "\x1bP0+r\x1b\\", "not hex");
        assert_eq!(ask(&mut s, b"\x1bP+q544\x1b\\"), "\x1bP0+r\x1b\\", "odd length");
        assert_eq!(ask(&mut s, b"\x1bP+qc3\x1b\\"), "\x1bP0+r\x1b\\", "not UTF-8");
        let mut huge = b"\x1bP+q".to_vec();
        for _ in 0..100_000 {
            huge.extend_from_slice(b"544e;");
        }
        huge.extend_from_slice(b"\x1b\\");
        assert_eq!(ask(&mut s, &huge), "\x1bP0+r\x1b\\", "too many keys");
        assert_eq!(ask(&mut s, b"\x1b[>99999q"), "", "XTVERSION takes only 0");
        assert_eq!(ask(&mut s, b"\x1b[>99999999999999999999999q"), "");
        let mut long = b"\x1b[".to_vec();
        long.extend(std::iter::repeat_n(b'1', 100_000));
        long.push(b'n');
        assert_eq!(ask(&mut s, &long), "");
    }

    #[test]
    fn xtgetxres_answers_not_found() {
        let mut s = Screen::new(80, 24);
        assert_eq!(ask(&mut s, b"\x1bP+Q736176654c696e6573;7465726d4e616d65\x1b\\"), "\x1bP0+R736176654c696e6573;\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP+Q6162\x1b\\"), "\x1bP0+R6162\x1b\\");
        assert_eq!(ask(&mut s, b"\x1bP+Q;6162\x1b\\"), "");
        assert_eq!(ask(&mut s, b"\x1bP+Qzz\x1b\\"), "");
        let reply = ask(&mut s, b"\x1bP+Q\x1b\\\x1b[c");
        assert!(!reply.contains("+R"));
        assert!(reply.contains("\x1b[?64;"));
    }

    fn report_cell_sgr(sgr: &str) -> String {
        let mut s = Screen::new(10, 5);
        s.feed(format!("\x1b[1;1H\x1b[{sgr}mx\x1b[0m").as_bytes());
        ask(&mut s, b"\x1b[1;1;1;1#|")
    }

    #[test]
    fn xtreportsgr_counts_empty_cells() {
        let mut s = Screen::new(10, 5);
        assert_eq!(ask(&mut s, b"\x1b[3;3;3;3#|"), "\x1b[0m");
        s.feed(b"\x1b[3;1H\x1b[44m\x1b[K\x1b[0m");
        assert_eq!(ask(&mut s, b"\x1b[3;3;3;3#|"), "\x1b[0;44m");

        let mut s = Screen::new(10, 5);
        s.feed(b"\x1b[2*x\x1b[2;2;3;3;4$r\x1b[*x");
        assert_eq!(ask(&mut s, b"\x1b[2;2;3;3#|"), "\x1b[0;4m");

        let mut s = Screen::new(10, 5);
        s.feed(b"\x1b[1;1H\x1b[1;44mab\x1b[0m\x1b[1;3H\x1b[44m\x1b[K\x1b[0m");
        assert_eq!(ask(&mut s, b"\x1b[1;1;1;5#|"), "\x1b[0;44m");

        assert_eq!(ask(&mut s, b"\x1b[100;1;100;1#|"), "\x1b[0m");
        assert_eq!(ask(&mut s, b"\x1b[3;1;1;1#|"), "\x1b[m");
    }

    /// iTerm2 rectangleInToken: an omitted bottom or right is the screen's edge even in origin
    /// mode; the corners then move by the margins and are clamped to them.
    #[test]
    fn xtreportsgr_omitted_edges_are_the_screens_in_origin_mode() {
        let mut s = Screen::new(10, 12);
        s.feed(b"\x1b[10;1H\x1b[44m\x1b[K\x1b[0m\x1b[5;10r\x1b[?6h");
        // Row 8 of a 6-row region is past it: clamped to the region's last row, which is blue.
        assert_eq!(ask(&mut s, b"\x1b[8;1#|"), "\x1b[0;44m");
        assert_eq!(ask(&mut s, b"\x1b[6;1#|"), "\x1b[0;44m");
        assert_eq!(ask(&mut s, b"\x1b[1;1#|"), "\x1b[0m");
    }

    #[test]
    fn bright_bg_100_107() {
        for i in 0..8 {
            assert_eq!(report_cell_sgr(&format!("{}", 30 + i)), format!("\x1b[0;{}m", 30 + i));
            assert_eq!(report_cell_sgr(&format!("{}", 90 + i)), format!("\x1b[0;{}m", 90 + i));
            assert_eq!(report_cell_sgr(&format!("{}", 40 + i)), format!("\x1b[0;{}m", 40 + i));
            assert_eq!(report_cell_sgr(&format!("{}", 100 + i)), format!("\x1b[0;{}m", 100 + i));
            assert_eq!(report_cell_sgr(&format!("48:5:{}", 8 + i)), format!("\x1b[0;{}m", 100 + i));
        }
    }

    #[test]
    fn direct_color_colon_form_with_empty_colorspace() {
        assert_eq!(report_cell_sgr("38:2::1:2:3"), "\x1b[0;38:2::1:2:3m");
        assert_eq!(report_cell_sgr("48:2::1:2:3"), "\x1b[0;48:2::1:2:3m");
        assert_eq!(report_cell_sgr("38:2:0:1:2:3"), "\x1b[0;38:2::1:2:3m");
        assert_eq!(report_cell_sgr("38;2;1;2;3"), "\x1b[0;38:2::1:2:3m");
    }
}
