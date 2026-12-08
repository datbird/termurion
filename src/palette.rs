//! Maps terminal colors to RGB, starting from iTerm2's default colors.

use alacritty_terminal::term::cell::Flags;
pub use alacritty_terminal::vte::ansi::Rgb;
use alacritty_terminal::vte::ansi::{Color, NamedColor};

pub const fn rgb(r: u8, g: u8, b: u8) -> Rgb {
    Rgb { r, g, b }
}

/// The color space a palette's 8-bit values are in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    #[default]
    Srgb,
    DisplayP3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    /// What the 8-bit colors below mean. Everything but a wide-gamut output stays `Srgb`.
    pub encoding: Encoding,
    pub ansi: [Rgb; 16],
    pub fg: Rgb,
    pub bg: Rgb,
    pub bold: Rgb,
    pub cursor: Rgb,
    pub cursor_text: Rgb,
    pub selection: Rgb,
    /// None keeps a selected cell's own text color, iTerm2's default.
    pub selected_text: Option<Rgb>,
    /// iTerm2's "Use bright colors for bold text".
    pub bright_bold: bool,
    /// Opacity of faint (dim) text over its background.
    pub faint_alpha: f32,
    /// Find matches' background.
    pub match_bg: Rgb,
    /// Links and URLs under the pointer.
    pub link: Rgb,
    /// iTerm2's Minimum Contrast, 0 to 1 (0 leaves text colors alone).
    pub min_contrast: f32,
    /// The harmonized 256-color table (indexes 16 to 255) when "Harmonize 256 Colors" is on;
    /// None keeps the standard cube and grays.
    pub cube: Option<Box<[Rgb; 240]>>,
    /// The profile's Underline Color when "Use Underline Color" is on (the SGR 58 color wins).
    pub underline_color: Option<Rgb>,
}

impl Default for Palette {
    /// iTerm2's stock default profile colors, from the schema.
    fn default() -> Self {
        Palette::from_profile(&crate::profile::Profile::stock(), true)
    }
}

fn dim(c: Rgb) -> Rgb {
    let d = |v: u8| (v as u16 * 2 / 3) as u8;
    rgb(d(c.r), d(c.g), d(c.b))
}

impl Palette {
    /// The palette a profile describes. `dark` picks the Dark variants when the
    /// profile keeps separate Light and Dark colors.
    pub fn from_profile(p: &crate::profile::Profile, dark: bool) -> Palette {
        Palette::from_profile_encoded(p, dark, Encoding::Srgb)
    }

    /// `from_profile` with each color converted into `encoding` (out-of-gamut P3 survives).
    pub fn from_profile_encoded(p: &crate::profile::Profile, dark: bool, encoding: Encoding) -> Palette {
        let c = |k: &str| p.color_for_as(k, dark, encoding);
        let mut ansi = [rgb(0, 0, 0); 16];
        for (i, slot) in ansi.iter_mut().enumerate() {
            *slot = c(&format!("Ansi {i} Color"));
        }
        let fg = c("Foreground Color");
        let bg = c("Background Color");
        let cube = p.bool_for("Harmonize 256 Colors", dark).then(|| {
            let base8: [Rgb; 8] = std::array::from_fn(|i| ansi[i]);
            Box::new(crate::contrast::harmonized_256(base8, bg, fg))
        });
        Palette {
            encoding,
            ansi,
            fg,
            bg,
            bold: if p.bool_for("Use Bright Bold", dark) { c("Bold Color") } else { fg },
            cursor: c("Cursor Color"),
            cursor_text: c("Cursor Text Color"),
            selection: c("Selection Color"),
            selected_text: p.bool("Use Selected Text Color").then(|| c("Selected Text Color")),
            bright_bold: p.bool_for("Brighten Bold Text", dark),
            faint_alpha: p.float("Faint Text Alpha") as f32,
            match_bg: c("Match Background Color"),
            link: c("Link Color"),
            min_contrast: p.float_for("Minimum Contrast", dark) as f32,
            cube,
            underline_color: p.bool_for("Use Underline Color", dark).then(|| c("Underline Color")),
        }
    }

    /// A 256-color index: 16 ANSI colors, a 6x6x6 cube, then 24 grays.
    pub fn indexed(&self, i: u8) -> Rgb {
        if let (Some(table), 16..) = (&self.cube, i) {
            return table[i as usize - 16];
        }
        match i {
            0..=15 => self.ansi[i as usize],
            16..=231 => {
                let i = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                rgb(level(i / 36), level(i / 6 % 6), level(i % 6))
            }
            _ => {
                let v = 8 + (i - 232) * 10;
                rgb(v, v, v)
            }
        }
    }

    fn named(&self, n: NamedColor) -> Rgb {
        let i = n as usize;
        match n {
            NamedColor::Foreground => self.fg,
            NamedColor::Background => self.bg,
            NamedColor::Cursor => self.cursor,
            NamedColor::BrightForeground => self.bold,
            NamedColor::DimForeground => dim(self.fg),
            _ if i < 16 => self.ansi[i],
            _ => dim(self.ansi[i - NamedColor::DimBlack as usize]),
        }
    }

    pub fn color(&self, c: Color) -> Rgb {
        match c {
            Color::Spec(rgb) => rgb,
            Color::Indexed(i) => self.indexed(i),
            Color::Named(n) => self.named(n),
        }
    }

    /// Whether the palette's background has perceived brightness < 0.5 (dual-mode dark variant).
    pub fn is_dark(&self) -> bool {
        (0.299 * self.bg.r as f32 + 0.587 * self.bg.g as f32 + 0.114 * self.bg.b as f32) < 128.0
    }

    /// Resolves `(fg, bg)` for `c`, picking the dual-mode dark variant when `is_dark()` holds.
    pub fn cell_of(&self, c: &alacritty_terminal::term::cell::Cell) -> (Rgb, Rgb) {
        self.cell_of_flags(c, c.flags)
    }

    /// Like `cell_of`, using explicit `flags`.
    pub fn cell_of_flags(&self, c: &alacritty_terminal::term::cell::Cell, flags: Flags) -> (Rgb, Rgb) {
        let dark = self.is_dark();
        let fg = if dark { c.dark_fg().unwrap_or(c.fg) } else { c.fg };
        let bg = if dark { c.dark_bg().unwrap_or(c.bg) } else { c.bg };
        self.cell(fg, bg, flags)
    }

    /// Resolves a cell's raw background color, picking the dual-mode dark variant when `is_dark()`.
    pub fn cell_bg_of(&self, c: &alacritty_terminal::term::cell::Cell) -> Rgb {
        let bg = if self.is_dark() { c.dark_bg().unwrap_or(c.bg) } else { c.bg };
        self.color(bg)
    }

    /// Resolves a cell's SGR 58 underline color, picking the dual-mode dark variant when `is_dark()`.
    pub fn underline_of(&self, c: &alacritty_terminal::term::cell::Cell) -> Option<Rgb> {
        let u = if self.is_dark() {
            c.dark_underline_color().or_else(|| c.underline_color())
        } else {
            c.underline_color()
        }?;
        Some(self.color(u))
    }

    /// The (foreground, background) a cell draws with.
    pub fn cell(&self, fg: Color, bg: Color, flags: Flags) -> (Rgb, Rgb) {
        let bold = flags.contains(Flags::BOLD);
        let mut f = match fg {
            Color::Named(NamedColor::Foreground) if bold => self.bold,
            Color::Named(n) if bold && self.bright_bold && (n as usize) < 8 => self.ansi[n as usize + 8],
            Color::Indexed(i) if bold && self.bright_bold && i < 8 => self.ansi[i as usize + 8],
            c => self.color(c),
        };
        let mut b = self.color(bg);
        if flags.contains(Flags::DIM) {
            let a = self.faint_alpha;
            let mix = |f: u8, b: u8| (f as f32 * a + b as f32 * (1.0 - a)).round() as u8;
            f = rgb(mix(f.r, b.r), mix(f.g, b.g), mix(f.b, b.b));
        }
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut f, &mut b);
        }
        if flags.contains(Flags::HIDDEN) {
            f = b;
        }
        (f, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p3_encoding_keeps_p3_red_saturated() {
        let with = |c: (f64, f64, f64), enc| {
            let mut t = toml::Table::new();
            for (k, v) in [("r", c.0), ("g", c.1), ("b", c.2), ("a", 1.0)] {
                t.insert(k.into(), toml::Value::Float(v));
            }
            let mut p = crate::profile::Profile::default();
            p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
            p.set("Ansi 1 Color", toml::Value::Table(t));
            Palette::from_profile_encoded(&p, true, enc)
        };
        let red = crate::import::p3_to_srgb_extended(1.0, 0.0, 0.0);
        assert_eq!(with(red, Encoding::DisplayP3).ansi[1], rgb(255, 0, 0));
        assert_eq!(with(red, Encoding::DisplayP3).encoding, Encoding::DisplayP3);
        assert_eq!(with(red, Encoding::Srgb).encoding, Encoding::Srgb);
        // An orange outside sRGB: P3 keeps it exactly, sRGB clips the red channel.
        let orange = crate::import::p3_to_srgb_extended(1.0, 0.5, 0.0);
        assert_eq!(with(orange, Encoding::DisplayP3).ansi[1], rgb(255, 128, 0));
        assert_ne!(with(orange, Encoding::Srgb).ansi[1], rgb(255, 128, 0));
        assert_eq!(with(orange, Encoding::Srgb).ansi[1].r, 255);
    }

    #[test]
    fn p3_encoding_follows_the_light_dark_variant_and_srgb_is_unchanged() {
        let col = |c: (f64, f64, f64)| {
            let mut t = toml::Table::new();
            for (k, v) in [("r", c.0), ("g", c.1), ("b", c.2), ("a", 1.0)] {
                t.insert(k.into(), toml::Value::Float(v));
            }
            toml::Value::Table(t)
        };
        let mut p = crate::profile::Profile::default();
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        p.set("Ansi 1 Color (Dark)", col(crate::import::p3_to_srgb_extended(1.0, 0.5, 0.0)));
        p.set("Ansi 1 Color (Light)", col((0.2, 0.4, 0.6)));
        let dark = Palette::from_profile_encoded(&p, true, Encoding::DisplayP3);
        assert_eq!(dark.ansi[1], rgb(255, 128, 0));
        // An in-gamut sRGB color is untouched by the default encoding.
        assert_eq!(Palette::from_profile(&p, false).ansi[1], rgb(51, 102, 153));
        assert_eq!(Palette::from_profile_encoded(&p, false, Encoding::Srgb), Palette::from_profile(&p, false));
    }

    #[test]
    fn named_red_is_itermish() {
        assert_eq!(Palette::default().color(Color::Named(NamedColor::Red)), rgb(0xb4, 0x3c, 0x2a));
    }

    #[test]
    fn palette_reads_minimum_contrast_for_the_mode() {
        let mut p = crate::profile::Profile::default();
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        p.set("Minimum Contrast (Dark)", toml::Value::Float(0.75));
        p.set("Minimum Contrast (Light)", toml::Value::Float(0.25));
        assert_eq!(Palette::from_profile(&p, true).min_contrast, 0.75);
        assert_eq!(Palette::from_profile(&p, false).min_contrast, 0.25);
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        p.set("Minimum Contrast", toml::Value::Float(0.5));
        assert_eq!(Palette::from_profile(&p, true).min_contrast, 0.5);
    }

    #[test]
    fn harmonize_follows_the_profile() {
        let mut p = crate::profile::Profile::default();
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        let off = Palette::from_profile(&p, true);
        assert_eq!(off.indexed(16), rgb(0, 0, 0));
        assert_eq!(off.indexed(21), rgb(0, 0, 255));
        p.set("Harmonize 256 Colors", toml::Value::Boolean(true));
        let on = Palette::from_profile(&p, true);
        let close = |a: Rgb, b: Rgb| a.r.abs_diff(b.r) <= 1 && a.g.abs_diff(b.g) <= 1 && a.b.abs_diff(b.b) <= 1;
        assert!(close(on.indexed(16), on.bg), "{:?} vs {:?}", on.indexed(16), on.bg);
        assert!(close(on.indexed(231), on.fg));
        assert!(close(on.indexed(196), on.ansi[1]));
        assert_eq!(on.indexed(5), on.ansi[5], "the ANSI colors stay");
        // The dark and light variants each get their own table.
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(true));
        p.set("Harmonize 256 Colors (Light)", toml::Value::Boolean(false));
        p.set("Harmonize 256 Colors (Dark)", toml::Value::Boolean(true));
        assert!(Palette::from_profile(&p, true).cube.is_some());
        assert!(Palette::from_profile(&p, false).cube.is_none());
    }

    #[test]
    fn palette_reads_the_profile() {
        let mut p = crate::profile::Profile::default();
        // The stock profile keeps separate Light and Dark colors; test the single set.
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        p.set("Ansi 4 Color", crate::profile::color_value(rgb(1, 2, 3)));
        p.set("Brighten Bold Text", toml::Value::Boolean(false));
        let pal = Palette::from_profile(&p, true);
        assert_eq!(pal.ansi[4], rgb(1, 2, 3));
        assert!(!pal.bright_bold);
        assert!(pal.selected_text.is_some());
        p.set("Use Selected Text Color", toml::Value::Boolean(false));
        assert_eq!(Palette::from_profile(&p, true).selected_text, None);
    }

    #[test]
    fn faint_text_uses_the_profile_alpha() {
        let mut p = crate::profile::Profile::default();
        p.set("Faint Text Alpha", toml::Value::Float(0.5));
        let pal = Palette::from_profile(&p, true);
        let (fg, _) = pal.cell(Color::Named(NamedColor::Foreground), Color::Named(NamedColor::Background), Flags::DIM);
        let half = |f: u8, b: u8| (f as f32 * 0.5 + b as f32 * 0.5).round() as u8;
        assert_eq!(fg, rgb(half(pal.fg.r, pal.bg.r), half(pal.fg.g, pal.bg.g), half(pal.fg.b, pal.bg.b)));
    }

    #[test]
    fn indexed_cube_and_grays() {
        let p = Palette::default();
        assert_eq!(p.indexed(16), rgb(0, 0, 0));
        assert_eq!(p.indexed(196), rgb(255, 0, 0));
        assert_eq!(p.indexed(231), rgb(255, 255, 255));
        assert_eq!(p.indexed(232), rgb(8, 8, 8));
        assert_eq!(p.indexed(255), rgb(238, 238, 238));
    }

    #[test]
    fn dim_named_is_two_thirds() {
        let p = Palette::default();
        let red = p.ansi[1];
        let d = |v: u8| (v as u16 * 2 / 3) as u8;
        assert_eq!(p.color(Color::Named(NamedColor::DimRed)), rgb(d(red.r), d(red.g), d(red.b)));
    }

    #[test]
    fn bold_uses_bright_colors() {
        let p = Palette::default();
        let (fg, _) = p.cell(Color::Named(NamedColor::Red), Color::Named(NamedColor::Background), Flags::BOLD);
        assert_eq!(fg, p.ansi[9]);
        let (fg, _) = p.cell(Color::Named(NamedColor::Foreground), Color::Named(NamedColor::Background), Flags::BOLD);
        assert_eq!(fg, p.bold);
    }

    #[test]
    fn inverse_swaps_and_hidden_hides() {
        let p = Palette::default();
        let (fg, bg) = p.cell(Color::Named(NamedColor::Foreground), Color::Named(NamedColor::Background), Flags::INVERSE);
        assert_eq!((fg, bg), (p.bg, p.fg));
        let (fg, bg) = p.cell(Color::Named(NamedColor::Foreground), Color::Named(NamedColor::Background), Flags::HIDDEN);
        assert_eq!(fg, bg);
    }

    #[test]
    fn spec_colors_pass_through() {
        assert_eq!(Palette::default().color(Color::Spec(rgb(1, 2, 3))), rgb(1, 2, 3));
    }

    #[test]
    fn underline_color_follows_the_profile() {
        let mut p = crate::profile::Profile::default();
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        assert_eq!(Palette::from_profile(&p, true).underline_color, None);
        p.set("Use Underline Color", toml::Value::Boolean(true));
        p.set("Underline Color", crate::profile::color_value(rgb(9, 8, 7)));
        assert_eq!(Palette::from_profile(&p, true).underline_color, Some(rgb(9, 8, 7)));
    }
}
