//! Turns a porthole's text into styled lines: markdown (pulldown-cmark), JSON (pretty
//! printed, key order kept), or code (syntect, colored from the profile's ANSI colors as
//! iTerm2's highlight templates do); then lays them out at a width.

use std::sync::OnceLock;

use syntect::easy::ScopeRangeIterator;
use syntect::parsing::{ParseState, Scope, ScopeStack};
use syntect::util::LinesWithEndings;

use super::detect::{self, Language};
use crate::palette::{rgb, Palette, Rgb};

/// A local or embedded image referenced in Markdown: rendered as a fixed-size placeholder
/// without touching disk, and loaded only when clicked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageRef {
    pub source: String,
    pub alt: String,
}

/// One row of a Markdown table: styled cells aligned and wrapped by `layout`.
#[derive(Clone, Debug, PartialEq)]
pub struct TableRow {
    pub cells: Vec<Vec<Run>>,
    pub header: bool,
    pub table_id: usize,
}

/// Which font a run uses: the prose font (Segoe UI Variable) or the profile's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    Prose,
    Code,
}

/// Text in one style.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    pub color: Rgb,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub face: Face,
    pub link: Option<String>,
    pub image: Option<ImageRef>,
}

impl Run {
    pub(crate) fn new(text: impl Into<String>, color: Rgb, face: Face) -> Run {
        Run { text: text.into(), color, bold: false, italic: false, underline: false, strike: false, face, link: None, image: None }
    }

    pub(crate) fn same_style(&self, o: &Run) -> bool {
        (self.color, self.bold, self.italic, self.underline, self.strike, self.face, &self.link, &self.image)
            == (o.color, o.bold, o.italic, o.underline, o.strike, o.face, &o.link, &o.image)
    }
}

/// A paragraph, heading, list item, or source line: wrapped as one unit.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub runs: Vec<Run>,
    /// Text size against the terminal font (headings).
    pub scale: f32,
    /// Left indent in cells (lists, quotes).
    pub indent: f32,
    /// A line of a code block: drawn on a shaded band.
    pub code_bg: bool,
    /// A horizontal rule across the width.
    pub rule: bool,
    /// Enclosing blockquote nesting depth (0 outside quotes).
    pub quote_depth: u8,
    /// Cell column where the outermost enclosing blockquote starts.
    pub quote_indent: f32,
    /// Number of leading marker runs whose width forms the hanging indent for wrapped lines.
    pub hang_runs: usize,
    /// Structured cells for a Markdown table row.
    pub table_row: Option<TableRow>,
}

impl Default for Block {
    fn default() -> Block {
        Block { runs: Vec::new(), scale: 1.0, indent: 0.0, code_bg: false, rule: false, quote_depth: 0, quote_indent: 0.0, hang_runs: 0, table_row: None }
    }
}

impl Block {
    pub(crate) fn new(indent: f32) -> Block {
        Block { indent, ..Block::default() }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Doc {
    pub blocks: Vec<Block>,
}

impl Doc {
    /// The document as text: each block's runs joined, the blocks joined with a newline; a
    /// rule is an empty line.
    pub fn plain(&self) -> String {
        let lines: Vec<String> = self.blocks.iter().map(|b| if b.rule { String::new() } else { b.runs.iter().map(|r| r.text.as_str()).collect() }).collect();
        lines.join("\n")
    }
}

pub fn render(text: &str, language: &Language, palette: &Palette, dark: bool) -> Doc {
    render_themed(text, language, palette, dark, &Theme::builtin(palette, dark))
}

/// `render` with a highlight theme of its own.
pub fn render_themed(text: &str, language: &Language, palette: &Palette, dark: bool, theme: &Theme) -> Doc {
    match language {
        Language::Markdown => crate::md_render::render_markdown(text, palette, theme),
        Language::Json => json(text, palette, dark),
        Language::Plain => Doc { blocks: plain_lines(text, palette.fg, 0.0, false) },
        Language::Code(name) => Doc { blocks: code_lines(text, name, palette, theme, 0.0, false) },
    }
}

pub(crate) fn plain_lines(text: &str, fg: Rgb, indent: f32, code_bg: bool) -> Vec<Block> {
    text.lines()
        .map(|l| {
            let mut b = Block::new(indent);
            b.code_bg = code_bg;
            if !l.is_empty() {
                b.runs.push(Run::new(l, fg, Face::Code));
            }
            b
        })
        .collect()
}

/// Syntect scope prefixes to highlight.js class names (iTerm2's themes are written for
/// them), the more specific first. An empty name is the text color.
fn scope_classes() -> &'static [(Scope, &'static str)] {
    static TABLE: OnceLock<Vec<(Scope, &'static str)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let rules: &[(&str, &str)] = &[
            ("comment", "comment"),
            ("string.regexp", "regexp"),
            ("string", "string"),
            ("constant.character", "string"),
            ("markup.inserted", "addition"),
            ("constant.numeric", "number"),
            ("constant.language", "literal"),
            ("support.type", "type"),
            ("support.class", "type"),
            ("support.function", "built_in"),
            ("variable.parameter", "params"),
            ("markup.deleted", "deletion"),
            ("storage.type.function", "keyword"),
            ("storage.type.struct", "keyword"),
            ("storage.type.enum", "keyword"),
            ("storage.type.class", "keyword"),
            ("storage.type.trait", "keyword"),
            ("storage.type.impl", "keyword"),
            ("storage.type.module", "keyword"),
            ("storage.type.type", "keyword"),
            ("storage.type.union", "keyword"),
            ("storage.type.interface", "keyword"),
            ("storage.type.namespace", "keyword"),
            ("storage.type", "type"),
            ("storage.modifier", "keyword"),
            ("keyword.operator", ""),
            ("keyword", "keyword"),
            ("entity.other.attribute-name.id", "selector-id"),
            ("entity.other.attribute-name.class", "selector-class"),
            ("entity.other.attribute-name", "attribute"),
            ("entity.name.tag", "tag"),
            ("entity.name.section", "section"),
            ("entity.name", "title"),
            ("markup.heading", "section"),
            ("markup.underline.link", "link"),
            ("meta.preprocessor", "meta"),
            ("variable.language", "variable"),
            ("markup.bold", "strong"),
            ("markup.italic", "emphasis"),
        ];
        rules.iter().map(|(s, c)| (Scope::new(s).expect("a valid scope"), *c)).collect()
    })
}

fn classify(stack: &ScopeStack) -> &'static str {
    for scope in stack.as_slice().iter().rev() {
        if let Some((_, c)) = scope_classes().iter().find(|(p, _)| p.is_prefix_of(*scope)) {
            return c;
        }
    }
    ""
}

/// Highlight colors by highlight.js class: from a CSS file, or the built-in templates.
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    fg: Rgb,
    classes: std::collections::HashMap<String, (Option<Rgb>, bool, bool)>,
}

/// Termurion's two templates, iTerm2's class groups: `${name}` is a profile color.
const DARK_CSS: &str = "
.hljs { color: ${fg}; }
.hljs-comment, .hljs-quote { color: ${cyan}; }
.hljs-variable, .hljs-template-variable, .hljs-tag, .hljs-name, .hljs-selector-id, .hljs-selector-class, .hljs-regexp, .hljs-link, .hljs-meta { color: ${brightRed}; }
.hljs-number, .hljs-built_in, .hljs-literal, .hljs-type, .hljs-params, .hljs-deletion { color: ${brightBlue}; }
.hljs-title, .hljs-section, .hljs-attribute { color: ${brightYellow}; }
.hljs-string, .hljs-symbol, .hljs-bullet, .hljs-addition { color: ${brightGreen}; }
.hljs-keyword, .hljs-selector-tag { color: ${brightMagenta}; }
.hljs-emphasis { font-style: italic; }
.hljs-strong { font-weight: bold; }
";

const LIGHT_CSS: &str = "
.hljs { color: ${fg}; }
.hljs-comment, .hljs-quote { color: ${brightBlack}; }
.hljs-variable, .hljs-template-variable, .hljs-tag, .hljs-name, .hljs-selector-id, .hljs-selector-class, .hljs-regexp, .hljs-link, .hljs-meta { color: ${red}; }
.hljs-number, .hljs-built_in, .hljs-literal, .hljs-type, .hljs-params, .hljs-deletion { color: ${blue}; }
.hljs-title, .hljs-section, .hljs-attribute { color: ${yellow}; }
.hljs-string, .hljs-symbol, .hljs-bullet, .hljs-addition { color: ${green}; }
.hljs-keyword, .hljs-selector-tag { color: ${magenta}; }
.hljs-emphasis { font-style: italic; }
.hljs-strong { font-weight: bold; }
";

const COLOR_NAMES: [&str; 16] = [
    "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
    "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite",
];

fn parse_hex(v: &str) -> Option<Rgb> {
    let h = v.trim().strip_prefix('#').filter(|h| h.is_ascii())?;
    let n = |s: &str| u8::from_str_radix(s, 16).ok();
    match h.len() {
        3 => {
            let d = |i: usize| n(&h[i..i + 1]).map(|x| x * 17);
            Some(rgb(d(0)?, d(1)?, d(2)?))
        }
        6 => Some(rgb(n(&h[0..2])?, n(&h[2..4])?, n(&h[4..6])?)),
        _ => None,
    }
}

impl Theme {
    /// iTerm2's template for a dark or light background, in the profile's colors.
    pub fn builtin(palette: &Palette, dark: bool) -> Theme {
        Theme::from_css(if dark { DARK_CSS } else { LIGHT_CSS }, palette)
    }

    /// A theme from CSS: `${fg}`, `${bg}`, and the 16 color names fill in from the profile;
    /// rules `.hljs-<class>[, ...] { color; font-weight: bold; font-style: italic }` count,
    /// anything else is ignored.
    pub fn from_css(css: &str, palette: &Palette) -> Theme {
        let hex = |c: Rgb| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b);
        let mut css = css.replace("${fg}", &hex(palette.fg)).replace("${bg}", &hex(palette.bg)).replace("${fontFamily}", "monospace");
        for (i, name) in COLOR_NAMES.iter().enumerate() {
            css = css.replace(&format!("${{{name}}}"), &hex(palette.ansi[i]));
        }
        // Comments out.
        let mut clean = String::new();
        let mut rest = css.as_str();
        while let Some(i) = rest.find("/*") {
            clean.push_str(&rest[..i]);
            rest = rest[i + 2..].split_once("*/").map_or("", |(_, r)| r);
        }
        clean.push_str(rest);
        let mut t = Theme { fg: palette.fg, classes: std::collections::HashMap::new() };
        for rule in clean.split('}') {
            let Some((selectors, body)) = rule.split_once('{') else { continue };
            let (mut color, mut bold, mut italic) = (None, false, false);
            for decl in body.split(';') {
                let Some((k, v)) = decl.split_once(':') else { continue };
                match (k.trim(), v.trim()) {
                    ("color", v) => color = parse_hex(v),
                    ("font-weight", v) => bold = v == "bold" || v.parse::<u32>().is_ok_and(|w| w >= 600),
                    ("font-style", v) => italic = v == "italic",
                    _ => {}
                }
            }
            for sel in selectors.split(',') {
                match sel.trim() {
                    ".hljs" => {
                        if let Some(c) = color {
                            t.fg = c;
                        }
                    }
                    s => {
                        if let Some(class) = s.strip_prefix(".hljs-") {
                            t.classes.insert(class.to_string(), (color, bold, italic));
                        }
                    }
                }
            }
        }
        t
    }

    /// A class's color, bold, and italic.
    pub fn style(&self, class: &str) -> (Rgb, bool, bool) {
        match self.classes.get(class) {
            Some((c, b, i)) => (c.unwrap_or(self.fg), *b, *i),
            None => (self.fg, false, false),
        }
    }
}

/// The theme for a CSS file setting (`nativeRenderingCSSDark` or `...Light`): the built-in
/// template when the setting is empty, and also, with the error, when the file cannot be read.
pub fn load_theme(path: &str, palette: &Palette, dark: bool) -> (Theme, Option<String>) {
    if path.trim().is_empty() {
        return (Theme::builtin(palette, dark), None);
    }
    // A setting (saved, importable): judged before it is read.
    match crate::localfs::judge_io(path).and_then(|p| crate::localfs::read_to_string(&p)) {
        Ok(css) => (Theme::from_css(&css, palette), None),
        Err(e) => (Theme::builtin(palette, dark), Some(format!("Could not read the highlight theme {path}: {e}"))),
    }
}

/// Source lines highlighted with a syntect grammar; plain lines when it has none.
pub(crate) fn code_lines(text: &str, syntax: &str, palette: &Palette, theme: &Theme, indent: f32, code_bg: bool) -> Vec<Block> {
    let set = detect::syntaxes();
    let Some(syntax) = set.find_syntax_by_name(syntax) else { return plain_lines(text, palette.fg, indent, code_bg) };
    let mut state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let mut out = Vec::new();
    for line in LinesWithEndings::from(text) {
        let mut b = Block::new(indent);
        b.code_bg = code_bg;
        let ops = match state.parse_line(line, set) {
            Ok(ops) => ops,
            // A grammar that fails mid-document: the rest shows plain.
            Err(_) => {
                out.extend(plain_lines(line, palette.fg, indent, code_bg));
                continue;
            }
        };
        for (range, op) in ScopeRangeIterator::new(&ops, line) {
            if stack.apply(op).is_err() {
                stack = ScopeStack::new();
            }
            let piece = line[range].trim_end_matches(['\n', '\r']);
            if piece.is_empty() {
                continue;
            }
            let (color, bold, italic) = theme.style(classify(&stack));
            let run = Run { bold, italic, ..Run::new(piece, color, Face::Code) };
            match b.runs.last_mut() {
                Some(last) if last.same_style(&run) => last.text.push_str(&run.text),
                _ => b.runs.push(run),
            }
        }
        out.push(b);
    }
    out
}

pub(crate) fn mix(bg: Rgb, fg: Rgb, t: f32) -> Rgb {
    let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
    rgb(m(bg.r, fg.r), m(bg.g, fg.g), m(bg.b, fg.b))
}

/// JSON pretty printed as iTerm2 does (4 spaces, one member per line), with key order kept
/// and booleans as true and false.
fn json(text: &str, palette: &Palette, dark: bool) -> Doc {
    let (green, red) = if dark { (rgb(102, 255, 102), rgb(255, 102, 102)) } else { (rgb(51, 178, 51), rgb(178, 51, 51)) };
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            let mut b = Block::new(0.0);
            b.runs.push(Run::new(e.to_string(), red, Face::Code));
            return Doc { blocks: vec![b] };
        }
    };
    let colors = JsonColors { green, red, grey: rgb(128, 128, 128), punct: mix(palette.bg, palette.fg, 0.75), fg: palette.fg };
    let mut blocks = Vec::new();
    json_value(&value, 0, None, false, &colors, &mut blocks);
    Doc { blocks }
}

struct JsonColors {
    green: Rgb,
    red: Rgb,
    grey: Rgb,
    punct: Rgb,
    fg: Rgb,
}

fn json_value(v: &serde_json::Value, indent: usize, key: Option<&str>, comma: bool, c: &JsonColors, out: &mut Vec<Block>) {
    use serde_json::Value;
    let start = |out: &mut Vec<Block>| {
        let mut b = Block::new(0.0);
        if indent > 0 {
            b.runs.push(Run::new(" ".repeat(indent), c.fg, Face::Code));
        }
        if let Some(k) = key {
            b.runs.push(Run::new(serde_json::to_string(k).unwrap_or_default(), c.green, Face::Code));
            b.runs.push(Run::new(": ", c.punct, Face::Code));
        }
        out.push(b);
    };
    let end = |out: &mut Vec<Block>, text: &str| {
        let mut b = Block::new(0.0);
        if indent > 0 {
            b.runs.push(Run::new(" ".repeat(indent), c.fg, Face::Code));
        }
        b.runs.push(Run::new(text, c.punct, Face::Code));
        if comma {
            b.runs.push(Run::new(",", c.punct, Face::Code));
        }
        out.push(b);
    };
    let push = |out: &mut Vec<Block>, run: Run| {
        if let Some(b) = out.last_mut() {
            b.runs.push(run);
        }
    };
    match v {
        Value::Object(m) if !m.is_empty() => {
            start(out);
            push(out, Run::new("{", c.punct, Face::Code));
            for (i, (k, val)) in m.iter().enumerate() {
                json_value(val, indent + 4, Some(k), i + 1 < m.len(), c, out);
            }
            end(out, "}");
            return;
        }
        Value::Array(a) if !a.is_empty() => {
            start(out);
            push(out, Run::new("[", c.punct, Face::Code));
            for (i, val) in a.iter().enumerate() {
                json_value(val, indent + 4, None, i + 1 < a.len(), c, out);
            }
            end(out, "]");
            return;
        }
        _ => {}
    }
    start(out);
    let run = match v {
        Value::Object(_) => Run::new("{}", c.punct, Face::Code),
        Value::Array(_) => Run::new("[]", c.punct, Face::Code),
        Value::String(s) => Run::new(serde_json::to_string(s).unwrap_or_default(), c.green, Face::Code),
        Value::Number(n) => Run::new(n.to_string(), c.red, Face::Code),
        Value::Bool(b) => Run::new(b.to_string(), c.red, Face::Code),
        Value::Null => Run::new("null", c.grey, Face::Code),
    };
    push(out, run);
    if comma {
        push(out, Run::new(",", c.punct, Face::Code));
    }
}

/// A laid-out line: its runs, where it starts, and its height.
#[derive(Clone, Debug, PartialEq)]
pub struct VisualLine {
    pub runs: Vec<Run>,
    /// Each run's left edge (from the line's `x`) and width.
    pub spans: Vec<(f32, f32)>,
    pub x: f32,
    pub y: f32,
    pub h: f32,
    pub scale: f32,
    pub code_bg: bool,
    pub rule: bool,
    /// The document block it belongs to (a wrapped paragraph's lines share one).
    pub block: usize,
    pub quote_depth: u8,
    pub quote_x: f32,
    pub quote_step: f32,
    pub table_bg: bool,
    pub table_rule: bool,
    /// True when each run sits at `l.x + spans[i].0` (e.g. table cells) rather than packed left-to-right.
    pub positioned: bool,
}

/// A place in a layout: a visual line and a character in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub lines: Vec<VisualLine>,
    pub height: f32,
    /// The widest line (Wide mode scrolls across it).
    pub width: f32,
}

impl Layout {
    /// The lines that show between `y0` and `y1`.
    pub fn visible(&self, y0: f32, y1: f32) -> &[VisualLine] {
        &self.lines[self.visible_range(y0, y1)]
    }

    /// The indices of those lines.
    pub fn visible_range(&self, y0: f32, y1: f32) -> std::ops::Range<usize> {
        let start = self.lines.partition_point(|l| l.y + l.h <= y0);
        let end = self.lines.partition_point(|l| l.y < y1);
        start..end.max(start)
    }

    /// A visual line's text.
    pub fn line_text(&self, i: usize) -> String {
        self.lines.get(i).map_or(String::new(), |l| l.runs.iter().map(|r| r.text.as_str()).collect())
    }

    /// Each character of a line with the run it is in.
    fn chars(&self, i: usize) -> Vec<(char, &Run)> {
        self.lines.get(i).map_or(Vec::new(), |l| l.runs.iter().flat_map(|r| r.text.chars().map(move |c| (c, r))).collect())
    }

    /// The character at `x`, `y` (from the text's top left); a line's end past its last
    /// character. None below the last line or above the first.
    pub fn position(&self, x: f32, y: f32, measure: &dyn Fn(&str, Face, f32) -> f32) -> Option<Pos> {
        if y < 0.0 {
            return None;
        }
        let line = self.lines.partition_point(|l| l.y + l.h <= y);
        let l = self.lines.get(line)?;
        if l.positioned {
            let mut col = 0;
            for (run, &(sx, sw)) in l.runs.iter().zip(&l.spans) {
                let n = run.text.chars().count();
                let left = l.x + sx;
                if x < left + sw {
                    let mut at = left;
                    for (offset, c) in run.text.chars().enumerate() {
                        let w = measure(&c.to_string(), run.face, l.scale);
                        if x < at + w {
                            return Some(Pos { line, col: col + offset });
                        }
                        at += w;
                    }
                    return Some(Pos { line, col: col + n });
                }
                col += n;
            }
            return Some(Pos { line, col });
        }
        let mut at = l.x;
        let chars = self.chars(line);
        for (col, (c, run)) in chars.iter().enumerate() {
            let w = measure(&c.to_string(), run.face, l.scale);
            if x < at + w {
                return Some(Pos { line, col });
            }
            at += w;
        }
        Some(Pos { line, col: chars.len() })
    }

    /// Where a position's character starts, from the text's left.
    pub fn x_of(&self, pos: Pos, measure: &dyn Fn(&str, Face, f32) -> f32) -> f32 {
        let Some(l) = self.lines.get(pos.line) else { return 0.0 };
        if l.positioned {
            let mut col = 0;
            for (run, &(sx, _)) in l.runs.iter().zip(&l.spans) {
                let n = run.text.chars().count();
                if pos.col <= col + n {
                    let prefix: String = run.text.chars().take(pos.col - col).collect();
                    return l.x + sx + measure(&prefix, run.face, l.scale);
                }
                col += n;
            }
            return l.x + l.spans.last().map_or(0.0, |(sx, sw)| sx + sw);
        }
        l.x + self.chars(pos.line).iter().take(pos.col).map(|(c, r)| measure(&c.to_string(), r.face, l.scale)).sum::<f32>()
    }

    fn ordered(a: Pos, b: Pos) -> (Pos, Pos) {
        if a <= b { (a, b) } else { (b, a) }
    }

    /// The runs of each visual line between two positions, cut to them, and whether each
    /// line ends its paragraph (not a wrap).
    pub fn rows_between(&self, a: Pos, b: Pos) -> Vec<(Vec<Run>, bool)> {
        if self.lines.is_empty() {
            return Vec::new();
        }
        let (a, b) = Self::ordered(a, b);
        let mut out = Vec::new();
        for i in a.line..=b.line.min(self.lines.len().saturating_sub(1)) {
            let (from, to) = (if i == a.line { a.col } else { 0 }, if i == b.line { b.col } else { usize::MAX });
            let mut runs: Vec<Run> = Vec::new();
            let mut col = 0;
            for run in &self.lines[i].runs {
                let n = run.text.chars().count();
                let (s, e) = (from.max(col), to.min(col + n));
                if s < e {
                    let text: String = run.text.chars().skip(s - col).take(e - s).collect();
                    runs.push(Run { text, ..run.clone() });
                }
                col += n;
            }
            let hard = self.lines.get(i + 1).is_none_or(|n| n.block != self.lines[i].block);
            out.push((runs, hard));
        }
        out
    }

    /// The plain text between two positions: wrapped lines join, paragraphs end in a newline.
    pub fn text(&self, a: Pos, b: Pos) -> String {
        let rows = self.rows_between(a, b);
        let n = rows.len();
        let mut out = String::new();
        for (i, (runs, hard)) in rows.into_iter().enumerate() {
            out.extend(runs.iter().map(|r| r.text.as_str()));
            if hard && i + 1 < n {
                out.push('\n');
            }
        }
        out
    }

    /// Matches in the rendered text, line by line.
    pub fn find(&self, re: &regex::Regex) -> Vec<(Pos, Pos)> {
        self.find_in(re, 0..self.lines.len())
    }

    /// Matches in some of the lines (those in view).
    pub fn find_in(&self, re: &regex::Regex, lines: std::ops::Range<usize>) -> Vec<(Pos, Pos)> {
        let mut out = Vec::new();
        for i in lines.start.min(self.lines.len())..lines.end.min(self.lines.len()) {
            let t = self.line_text(i);
            for m in re.find_iter(&t) {
                if m.start() == m.end() {
                    continue;
                }
                let col = |byte: usize| t[..byte].chars().count();
                out.push((Pos { line: i, col: col(m.start()) }, Pos { line: i, col: col(m.end()) }));
            }
        }
        out
    }

    /// The link a character belongs to.
    pub fn link_at(&self, pos: Pos) -> Option<&str> {
        let l = self.lines.get(pos.line)?;
        let mut col = 0;
        for run in &l.runs {
            let n = run.text.chars().count();
            if pos.col < col + n {
                return run.link.as_deref();
            }
            col += n;
        }
        None
    }

    /// The image placeholder at `pos` with its layout rectangle `(x, y, w, h)` in text coordinates.
    pub fn image_span_at(&self, pos: Pos) -> Option<(&ImageRef, f32, f32, f32, f32)> {
        let l = self.lines.get(pos.line)?;
        let mut col = 0;
        for (run, &(sx, sw)) in l.runs.iter().zip(&l.spans) {
            let n = run.text.chars().count();
            if pos.col < col + n {
                return run.image.as_ref().map(|img| (img, l.x + sx, l.y, sw, l.h));
            }
            col += n;
        }
        None
    }
}

/// Pieces of a run's text that wrap as units: words with the spaces after them.
fn tokens(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_space = false;
    for (i, ch) in text.char_indices() {
        if ch == ' ' {
            in_space = true;
        } else if in_space {
            out.push(&text[start..i]);
            start = i;
            in_space = false;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Wraps `runs` to `first_avail`, with wrapped lines starting after `hang_w` within `rest_avail`.
fn wrap_runs(runs: &[Run], scale: f32, first_avail: f32, rest_avail: f32, wide: bool, measure: &dyn Fn(&str, Face, f32) -> f32) -> Vec<(Vec<Run>, f32, bool)> {
    let mut line: Vec<Run> = Vec::new();
    let mut w = 0.0f32;
    let mut lines: Vec<(Vec<Run>, f32, bool)> = Vec::new();
    let mut is_first = true;
    let add = |line: &mut Vec<Run>, run: &Run, text: &str| match line.last_mut() {
        Some(last) if last.same_style(run) => last.text.push_str(text),
        _ => line.push(Run { text: text.to_string(), ..run.clone() }),
    };
    for run in runs {
        let pieces: Vec<&str> = if run.image.is_some() { vec![run.text.as_str()] } else { tokens(&run.text) };
        for tok in pieces {
            let tw = measure(tok, run.face, scale);
            let fit = measure(tok.trim_end(), run.face, scale);
            let avail = if is_first { first_avail } else { rest_avail };
            if !wide && w > 0.0 && w + fit > avail {
                lines.push((std::mem::take(&mut line), w, !is_first));
                w = 0.0;
                is_first = false;
            }
            let avail = if is_first { first_avail } else { rest_avail };
            if !wide && fit > avail {
                let mut piece = String::new();
                for ch in tok.chars() {
                    let mut next = piece.clone();
                    next.push(ch);
                    let cur_avail = if is_first { first_avail } else { rest_avail };
                    if !piece.is_empty() && w + measure(&next, run.face, scale) > cur_avail {
                        add(&mut line, run, &piece);
                        lines.push((std::mem::take(&mut line), w + measure(&piece, run.face, scale), !is_first));
                        w = 0.0;
                        is_first = false;
                        piece.clear();
                    }
                    piece.push(ch);
                }
                let pw = measure(&piece, run.face, scale);
                add(&mut line, run, &piece);
                w += pw;
                continue;
            }
            add(&mut line, run, tok);
            w += tw;
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push((line, w, !is_first));
    }
    lines
}

/// Sizes table columns to fit `avail` when `!wide`, keeping narrow columns intact and wrapping prose columns.
fn fit_table_columns(nat_w: &[f32], avail: f32, cell_w: f32, cell_h: f32, pad: f32, wide: bool) -> Vec<f32> {
    let cols = nat_w.len();
    if cols == 0 {
        return Vec::new();
    }
    let total: f32 = nat_w.iter().sum();
    if wide || total <= avail {
        return nat_w.to_vec();
    }
    let min_col = (4.0 * cell_w + 2.0 * pad).min(avail / cols as f32).max(cell_w);
    let prose_cap = (cell_h * 18.0).max(avail / cols as f32);
    let mut widths: Vec<f32> = nat_w.iter().map(|&w| w.max(min_col)).collect();
    let fixed_sum: f32 = widths.iter().filter(|&&w| w <= prose_cap).sum();
    let wide_sum: f32 = widths.iter().filter(|&&w| w > prose_cap).sum();
    if wide_sum > 0.0 && avail > fixed_sum {
        let budget = (avail - fixed_sum).max(min_col);
        for w in &mut widths {
            if *w > prose_cap {
                *w = (*w * (budget / wide_sum)).max(min_col);
            }
        }
    }
    let cur_sum: f32 = widths.iter().sum();
    if cur_sum > avail && cur_sum > 0.0 {
        let scale = avail / cur_sum;
        for w in &mut widths {
            *w = (*w * scale).max(cell_w);
        }
    }
    widths
}

/// Lays a document out `width` pixels wide (no wrapping when `wide`). `measure` gives a
/// text's width in a face at a scale.
pub fn layout(doc: &Doc, width: f32, cell_h: f32, measure: &dyn Fn(&str, Face, f32) -> f32, wide: bool) -> Layout {
    let cell_w = measure(" ", Face::Code, 1.0).max(1.0);
    let quote_step = 2.0 * cell_w;
    let mut out = Layout::default();
    let mut y = 0.0;
    let mut block = 0usize;
    while block < doc.blocks.len() {
        let b = &doc.blocks[block];
        if let Some(first_tr) = &b.table_row {
            let tid = first_tr.table_id;
            let start = block;
            while block < doc.blocks.len() && doc.blocks[block].table_row.as_ref().is_some_and(|t| t.table_id == tid) {
                block += 1;
            }
            let x = b.indent * cell_w;
            let quote_x = b.quote_indent * cell_w;
            let avail = (width - x).max(cell_w);
            let cols = doc.blocks[start..block].iter().filter_map(|r| r.table_row.as_ref()).map(|t| t.cells.len()).max().unwrap_or(0);
            if cols == 0 {
                continue;
            }
            let pad = (cell_h * 0.4).round().clamp(2.0, cell_w);
            let mut nat_w = vec![0.0f32; cols];
            for rb in &doc.blocks[start..block] {
                if let Some(tr) = &rb.table_row {
                    for (c, cell_runs) in tr.cells.iter().enumerate() {
                        let cw: f32 = cell_runs.iter().map(|r| measure(&r.text, r.face, 1.0)).sum();
                        nat_w[c] = nat_w[c].max(cw + 2.0 * pad);
                    }
                }
            }
            let col_w = fit_table_columns(&nat_w, avail, cell_w, cell_h, pad, wide);
            let table_w: f32 = col_w.iter().sum();
            let mut col_x = vec![0.0f32; cols];
            for c in 1..cols {
                col_x[c] = col_x[c - 1] + col_w[c - 1];
            }
            for (row_idx, rb) in doc.blocks[start..block].iter().enumerate() {
                let b_idx = start + row_idx;
                let Some(tr) = &rb.table_row else { continue };
                let wrapped: Vec<Vec<(Vec<Run>, f32, bool)>> = (0..cols)
                    .map(|c| {
                        let inner = (col_w[c] - 2.0 * pad).max(cell_w);
                        match tr.cells.get(c) {
                            Some(runs) if !runs.is_empty() => wrap_runs(runs, 1.0, inner, inner, wide, measure),
                            _ => vec![(Vec::new(), 0.0, false)],
                        }
                    })
                    .collect();
                let n_lines = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
                let next_is_body = tr.header && doc.blocks[start..block].get(row_idx + 1).and_then(|n| n.table_row.as_ref()).is_some_and(|nt| !nt.header);
                for li in 0..n_lines {
                    let mut runs = Vec::new();
                    let mut spans = Vec::new();
                    for c in 0..cols {
                        if let Some((c_runs, _, _)) = wrapped[c].get(li) {
                            let mut cx = col_x[c] + pad;
                            for r in c_runs {
                                let rw = measure(&r.text, r.face, 1.0);
                                runs.push(r.clone());
                                spans.push((cx, rw));
                                cx += rw;
                            }
                        }
                    }
                    out.width = out.width.max(x + table_w);
                    out.lines.push(VisualLine {
                        runs,
                        spans,
                        x,
                        y,
                        h: cell_h,
                        scale: 1.0,
                        code_bg: false,
                        rule: false,
                        block: b_idx,
                        quote_depth: rb.quote_depth,
                        quote_x,
                        quote_step,
                        table_bg: tr.header,
                        table_rule: next_is_body && li + 1 == n_lines,
                        positioned: true,
                    });
                    y += cell_h;
                }
            }
            continue;
        }
        let x = b.indent * cell_w;
        let quote_x = b.quote_indent * cell_w;
        let first_avail = (width - x).max(cell_w);
        let hang_w = if b.hang_runs > 0 && b.runs.len() >= b.hang_runs {
            let hw: f32 = b.runs[..b.hang_runs].iter().map(|r| measure(&r.text, r.face, b.scale)).sum();
            if hw < first_avail - cell_w { hw } else { 0.0 }
        } else {
            0.0
        };
        let rest_avail = (width - (x + hang_w)).max(cell_w);
        let h = cell_h * b.scale;
        let lines = wrap_runs(&b.runs, b.scale, first_avail, rest_avail, wide, measure);
        for (runs, lw, hung) in lines {
            let lx = x + if hung { hang_w } else { 0.0 };
            out.width = out.width.max(lx + lw);
            let mut at = 0.0;
            let spans = runs
                .iter()
                .map(|r| {
                    let w = measure(&r.text, r.face, b.scale);
                    at += w;
                    (at - w, w)
                })
                .collect();
            out.lines.push(VisualLine {
                runs,
                spans,
                x: lx,
                y,
                h,
                scale: b.scale,
                code_bg: b.code_bg,
                rule: b.rule,
                block,
                quote_depth: b.quote_depth,
                quote_x,
                quote_step,
                table_bg: false,
                table_rule: false,
                positioned: false,
            });
            y += h;
        }
        block += 1;
    }
    out.height = y;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Palette;

    fn text(b: &Block) -> String {
        b.runs.iter().map(|r| r.text.as_str()).collect()
    }

    fn run<'a>(doc: &'a Doc, s: &str) -> &'a Run {
        doc.blocks.iter().flat_map(|b| &b.runs).find(|r| r.text == s).unwrap_or_else(|| panic!("no run {s:?} in {doc:#?}"))
    }

    #[test]
    fn plain_text_follows_the_doc() {
        let p = Palette::default();
        let doc = render("# T\n\nsome **bold** text\n\n- a\n- b", &Language::Markdown, &p, true);
        let joined = doc.blocks.iter().map(text).collect::<Vec<_>>().join("\n");
        assert_eq!(doc.plain(), joined);
        assert_eq!(doc.plain(), "T\n\nsome bold text\n\n\u{2022} a\n\u{2022} b");
        let ruled = Doc { blocks: vec![Block::new(0.0), Block { rule: true, ..Block::new(0.0) }] };
        assert_eq!(ruled.plain(), "\n");
        assert_eq!(Doc::default().plain(), "");
    }

    #[test]
    fn markdown_blocks_and_styles() {
        let p = Palette::default();
        let md = "# Title\n\nSome *em* and **strong** and `code`, [link](https://x.org).\n\n- a\n- b\n\n1. one\n\n> quoted\n\n---\n\n```rust\nfn x() {}\n```\n";
        let doc = render(md, &Language::Markdown, &p, true);
        let blocks: Vec<&Block> = doc.blocks.iter().filter(|b| !b.runs.is_empty() || b.rule).collect();
        assert_eq!((text(blocks[0]).as_str(), blocks[0].scale), ("Title", 2.0));
        assert!(run(&doc, "em").italic);
        assert!(run(&doc, "strong").bold);
        assert_eq!(run(&doc, "code").face, Face::Code);
        assert_eq!(run(&doc, "link").link.as_deref(), Some("https://x.org"));
        assert!(run(&doc, "link").underline);
        assert_eq!(run(&doc, "em").color, p.fg, "prose is the default foreground");
        assert!(blocks.iter().any(|b| text(b) == "\u{2022} a" && b.indent > 0.0), "bullets");
        assert!(blocks.iter().any(|b| text(b) == "1. one"), "numbers");
        assert!(blocks.iter().any(|b| text(b) == "quoted" && b.indent > 0.0), "quotes are indented");
        assert!(blocks.iter().any(|b| b.rule), "a rule");
        let code = blocks.iter().find(|b| b.code_bg).expect("a code block");
        assert_eq!(text(code), "fn x() {}");
        assert_eq!(code.runs[0].color, p.ansi[13], "fenced code is highlighted by its info string");
    }

    #[test]
    fn json_keeps_order_and_bools() {
        let p = Palette::default();
        let doc = render("{\"b\":true,\"a\":[1,null]}", &Language::Json, &p, true);
        let lines: Vec<String> = doc.blocks.iter().map(text).collect();
        assert_eq!(lines, vec!["{", "    \"b\": true,", "    \"a\": [", "        1,", "        null", "    ]", "}"]);
        assert_eq!(run(&doc, "\"b\"").color, crate::palette::rgb(102, 255, 102), "keys green");
        assert_eq!(run(&doc, "true").color, crate::palette::rgb(255, 102, 102), "true, not 1");
        assert_eq!(run(&doc, "null").color, crate::palette::rgb(128, 128, 128));
        let light = render("[1]", &Language::Json, &p, false);
        assert_eq!(run(&light, "1").color, crate::palette::rgb(178, 51, 51));
    }

    #[test]
    fn json_error_shows_red() {
        let p = Palette::default();
        let doc = render("{bad", &Language::Json, &p, true);
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].runs[0].color, crate::palette::rgb(255, 102, 102));
        assert!(!text(&doc.blocks[0]).is_empty());
    }

    #[test]
    fn code_colors_from_palette() {
        let p = Palette::default();
        let rust = Language::Code("Rust".into());
        let dark = render("fn main() {} // hi", &rust, &p, true);
        assert_eq!(run(&dark, "fn").color, p.ansi[13], "keywords bright magenta on dark");
        assert!(dark.blocks[0].runs.iter().any(|r| r.text.contains("hi") && r.color == p.ansi[6]), "comments cyan on dark");
        let light = render("fn main() {} // hi", &rust, &p, false);
        assert_eq!(run(&light, "fn").color, p.ansi[5]);
        assert!(light.blocks[0].runs.iter().any(|r| r.text.contains("hi") && r.color == p.ansi[8]));
        let plain = render("a\nb", &Language::Plain, &p, true);
        assert_eq!(plain.blocks.iter().map(text).collect::<Vec<_>>(), vec!["a", "b"]);
    }

    fn measure(s: &str, _: Face, scale: f32) -> f32 {
        s.chars().count() as f32 * 10.0 * scale
    }

    #[test]
    fn wraps_to_width_unless_wide() {
        let p = Palette::default();
        let doc = render("aaa bbb ccc", &Language::Markdown, &p, true);
        let l = layout(&doc, 75.0, 20.0, &measure, false);
        let lines: Vec<String> = l.lines.iter().map(|v| v.runs.iter().map(|r| r.text.as_str()).collect()).collect();
        assert_eq!(lines, vec!["aaa bbb ", "ccc"]);
        assert_eq!(l.height, 40.0);
        let w = layout(&doc, 75.0, 20.0, &measure, true);
        assert_eq!(w.lines.len(), 1);
        assert_eq!(w.width, 110.0, "wide: the longest line's width");
        let long = render("abcdefghij", &Language::Plain, &p, true);
        assert_eq!(layout(&long, 45.0, 20.0, &measure, false).lines.len(), 3, "a word longer than the width breaks");
    }

    #[test]
    fn layout_is_bounded_by_the_view() {
        let p = Palette::default();
        let md: String = (0..5000).map(|i| format!("Line {i} with *some* words in it.\n\n")).collect();
        let t = std::time::Instant::now();
        let doc = render(&md, &Language::Markdown, &p, true);
        let l = layout(&doc, 800.0, 20.0, &measure, false);
        assert!(t.elapsed() < std::time::Duration::from_secs(3), "{:?}", t.elapsed());
        assert!(l.lines.len() >= 5000);
        let seen = l.visible(1000.0, 1100.0);
        assert!(!seen.is_empty() && seen.len() <= 6, "only the lines in view: {}", seen.len());
        assert!(seen.iter().all(|v| v.y + v.h > 1000.0 && v.y < 1100.0));
    }

    #[test]
    fn porthole_copy_uses_rendered_text() {
        let p = Palette::default();
        let doc = render("# Title\n\nsome **bold** words here", &Language::Markdown, &p, true);
        let l = layout(&doc, 100.0, 20.0, &measure, false);
        let texts: Vec<String> = (0..l.lines.len()).map(|i| l.line_text(i)).collect();
        assert_eq!(texts, vec!["Title", "", "some bold ", "words here"]);
        let end = Pos { line: 3, col: 10 };
        assert_eq!(l.text(Pos { line: 0, col: 0 }, end), "Title\n\nsome bold words here", "wrapped lines of one paragraph join");
        assert_eq!(l.text(end, Pos { line: 2, col: 5 }), "bold words here", "either order");
        let rows = l.rows_between(Pos { line: 2, col: 5 }, Pos { line: 2, col: 9 });
        assert_eq!(rows.len(), 1);
        assert!(rows[0].0.iter().any(|r| r.text == "bold" && r.bold), "styles kept for Copy with Styles");
        assert_eq!(l.position(15.0, 65.0, &measure), Some(Pos { line: 2, col: 1 }), "x 15 is in the second character");
        assert_eq!(l.position(999.0, 65.0, &measure), Some(Pos { line: 2, col: 10 }), "past the end: the line's end");
        assert_eq!(l.position(0.0, 999.0, &measure), None);
        assert_eq!(l.x_of(Pos { line: 2, col: 5 }, &measure), 50.0);
    }

    #[test]
    fn find_sees_rendered_text() {
        let p = Palette::default();
        let doc = render("# Heading\n\nfind **me** and me", &Language::Markdown, &p, true);
        let l = layout(&doc, 1000.0, 20.0, &measure, false);
        let re = regex::Regex::new("me").unwrap();
        let hits = l.find(&re);
        assert_eq!(hits.len(), 2, "markdown markers are not searched: {hits:?}");
        assert_eq!(hits[0], (Pos { line: 2, col: 5 }, Pos { line: 2, col: 7 }));
        let link = render("[here](https://x.org)", &Language::Markdown, &p, true);
        let ll = layout(&link, 1000.0, 20.0, &measure, false);
        assert_eq!(ll.link_at(Pos { line: 0, col: 1 }), Some("https://x.org"));
        assert_eq!(ll.link_at(Pos { line: 0, col: 9 }), None);
    }

    #[test]
    fn css_placeholders_and_rules() {
        let p = Palette::default();
        let css = ".hljs { color: ${fg}; background: ${bg}; }\n/* a comment */\n.hljs-keyword,\n.hljs-selector-tag { color: ${red}; font-weight: bold }\n.hljs-string{color:#0f0;font-style:italic}\n.hljs-number { color: #123456 }";
        let t = Theme::from_css(css, &p);
        assert_eq!(t.style("keyword"), (p.ansi[1], true, false));
        assert_eq!(t.style("selector-tag"), (p.ansi[1], true, false));
        assert_eq!(t.style("string"), (crate::palette::rgb(0, 255, 0), false, true), "#rgb and italic");
        assert_eq!(t.style("number"), (crate::palette::rgb(0x12, 0x34, 0x56), false, false));
        assert_eq!(t.style("title"), (p.fg, false, false), "unnamed classes use the text color");
        let doc = render_themed("fn main() {}", &Language::Code("Rust".into()), &p, true, &t);
        assert_eq!(run(&doc, "fn").color, p.ansi[1]);
        assert!(run(&doc, "fn").bold);
    }

    #[test]
    fn bad_css_falls_to_template() {
        let p = Palette::default();
        let (t, err) = load_theme("C:\\no\\such\\file.css", &p, true);
        assert!(err.is_some_and(|e| e.contains("file.css")));
        assert_eq!(t, Theme::builtin(&p, true));
        let (t, err) = load_theme("", &p, false);
        assert!(err.is_none());
        assert_eq!(t, Theme::builtin(&p, false));
        assert_eq!(Theme::builtin(&p, true).style("keyword"), (p.ansi[13], false, false), "the dark template");
        assert_eq!(Theme::builtin(&p, false).style("comment"), (p.ansi[8], false, false), "the light template");
    }

    #[test]
    fn empty_layouts_and_bad_css_do_not_crash() {
        let p = Palette::default();
        let l = layout(&Doc::default(), 100.0, 20.0, &measure, false);
        let a = Pos { line: 0, col: 0 };
        assert!(l.rows_between(a, a).is_empty());
        assert_eq!(l.text(a, a), "");
        let t = Theme::from_css(".hljs-keyword { color: #\u{20ac}1; }", &p);
        assert_eq!(t.style("keyword").0, p.fg);
    }

    #[test]
    fn long_words_break_in_linear_time() {
        let p = Palette::default();
        let word = "x".repeat(200_000);
        let doc = render(&word, &Language::Plain, &p, true);
        let t = std::time::Instant::now();
        let l = layout(&doc, 800.0, 20.0, &measure, false);
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "{:?}", t.elapsed());
        assert_eq!(l.lines.len(), 2500);
    }

    #[test]
    fn find_in_a_range_of_lines() {
        let p = Palette::default();
        let doc = render("me\nme\nme\nme", &Language::Plain, &p, true);
        let l = layout(&doc, 100.0, 20.0, &measure, false);
        let re = regex::Regex::new("me").unwrap();
        assert_eq!(l.find_in(&re, 1..3).len(), 2);
        assert_eq!(l.find_in(&re, 3..99).len(), 1);
    }
}
