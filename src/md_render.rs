//! CommonMark/GFM Markdown rendering for portholes and AI chat (`iTerm2`
//! `MarkdownPreprocessor` + `MarkdownPortholeStyler` semantics): YAML front matter stripping,
//! footnote collection, inline HTML tags, bare URL links, blockquote bars, styled tables sized
//! to the viewport, hanging nested lists, and fixed-size local image placeholders that never
//! touch disk during layout.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use crate::palette::{Palette, Rgb};
use crate::porthole::detect::{self, Language};
use crate::porthole::render::{code_lines, mix, plain_lines, Block, Doc, Face, ImageRef, Run, TableRow, Theme};

const HEADING_SCALES: [f32; 6] = [2.0, 1.5, 1.3, 1.0, 0.8, 0.7];

/// Strips YAML front matter (`---` on the first line through the next `---` or `...`).
/// A leading thematic break with no closing fence is left untouched.
pub fn strip_front_matter(text: &str) -> &str {
    let first_end = text.find('\n').map_or(text.len(), |i| i);
    if text[..first_end].trim() != "---" || first_end == text.len() {
        return text;
    }
    let mut offset = first_end + 1;
    while offset <= text.len() {
        let rest = &text[offset..];
        let line_len = rest.find('\n').map_or(rest.len(), |i| i);
        let trimmed = rest[..line_len].trim();
        let next = if offset + line_len < text.len() { offset + line_len + 1 } else { text.len() + 1 };
        if trimmed == "---" || trimmed == "..." {
            return if next <= text.len() { &text[next..] } else { "" };
        }
        offset = next;
    }
    text
}

fn heading_index(level: HeadingLevel) -> usize {
    match level {
        HeadingLevel::H1 => 0,
        HeadingLevel::H2 => 1,
        HeadingLevel::H3 => 2,
        HeadingLevel::H4 => 3,
        HeadingLevel::H5 => 4,
        HeadingLevel::H6 => 5,
    }
}

fn superscript(label: &str) -> String {
    const DIGITS: [char; 10] = ['\u{2070}', '\u{00B9}', '\u{00B2}', '\u{00B3}', '\u{2074}', '\u{2075}', '\u{2076}', '\u{2077}', '\u{2078}', '\u{2079}'];
    if !label.is_empty() && label.bytes().all(|b| b.is_ascii_digit()) {
        return label.bytes().map(|b| DIGITS[(b - b'0') as usize]).collect();
    }
    format!("[{label}]")
}

/// True when `source` names a remote URL (scheme other than `file` or `data`), so it becomes
/// a link rather than an image placeholder and is never fetched.
pub fn is_remote_image(source: &str) -> bool {
    let s = source.trim();
    let Some((scheme, _)) = s.split_once(':') else { return false };
    if scheme.len() <= 1 || !scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        return false;
    }
    !scheme.eq_ignore_ascii_case("file") && !scheme.eq_ignore_ascii_case("data")
}

fn image_label(source: &str, alt: &str) -> String {
    let alt = alt.trim();
    if !alt.is_empty() {
        return alt.to_string();
    }
    let s = source.trim();
    if s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("data:")) {
        return "Image".to_string();
    }
    let clean = s.split(['?', '#']).next().unwrap_or(s).trim_end_matches(['/', '\\']);
    clean.rsplit(['/', '\\']).next().filter(|p| !p.is_empty()).unwrap_or("Image").to_string()
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s.as_bytes()[i] == b'&'
            && let Some(semi) = s[i + 1..].find(';').filter(|&l| l > 0 && l <= 16)
        {
            let name = &s[i + 1..i + 1 + semi];
            let decoded: Option<char> = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
            } else if let Some(dec) = name.strip_prefix('#') {
                dec.parse::<u32>().ok().and_then(char::from_u32)
            } else {
                match name {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{00A0}'),
                    "copy" => Some('\u{00A9}'),
                    "reg" => Some('\u{00AE}'),
                    "trade" => Some('\u{2122}'),
                    "ndash" => Some('\u{2013}'),
                    "mdash" => Some('\u{2014}'),
                    "hellip" => Some('\u{2026}'),
                    _ => None,
                }
            };
            if let Some(ch) = decoded {
                out.push(ch);
                i += 1 + semi + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn attr_value(attrs: &str, name: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(name) {
        let idx = from + pos;
        let before_ok = idx == 0 || attrs[..idx].ends_with(|c: char| c.is_ascii_whitespace());
        let after = idx + name.len();
        if before_ok && let Some(rest) = attrs[after..].trim_start().strip_prefix('=') {
            let rest = rest.trim_start();
            let val = if let Some(q) = rest.strip_prefix('"') {
                q.split('"').next().unwrap_or("")
            } else if let Some(q) = rest.strip_prefix('\'') {
                q.split('\'').next().unwrap_or("")
            } else {
                rest.split_whitespace().next().unwrap_or("")
            };
            return Some(decode_entities(val));
        }
        from = after;
    }
    None
}

#[derive(Clone, Copy)]
struct StyleState {
    italic: u32,
    bold: u32,
    strike: u32,
    html_code: u32,
    heading: bool,
    quote: u32,
    quote_indent: f32,
    fg: Rgb,
    bg: Rgb,
    link_color: Rgb,
}

impl StyleState {
    fn text_color(self) -> Rgb {
        if self.quote > 0 { mix(self.bg, self.fg, 0.75) } else { self.fg }
    }

    fn make_run(self, text: &str, face: Face, link: &Option<String>) -> Run {
        Run {
            text: text.to_string(),
            color: self.text_color(),
            bold: (self.bold + u32::from(self.heading)) > 0,
            italic: self.italic > 0,
            underline: link.is_some(),
            strike: self.strike > 0,
            face: if self.html_code > 0 { Face::Code } else { face },
            link: link.clone(),
            image: None,
        }
    }
}

struct TableBuilder {
    rows: Vec<Vec<Vec<Run>>>,
    head: usize,
    indent: f32,
    quote_depth: u8,
    quote_indent: f32,
}

struct FootnoteCollector {
    label: String,
    blocks: Vec<Block>,
    cur: Option<Block>,
    item_open: bool,
    quote_base: u32,
    list_base: usize,
}

struct State {
    out: Vec<Block>,
    cur: Option<Block>,
    st: StyleState,
    link: Option<String>,
    html_link: Option<String>,
    lists: Vec<Option<u64>>,
    item_open: bool,
    code: Option<(String, String)>,
    table: Option<TableBuilder>,
    next_table_id: usize,
    pending_image: Option<(String, String)>,
    footnotes: Vec<(String, Vec<Block>)>,
    active_footnote: Option<FootnoteCollector>,
    in_ignored_html: bool,
    palette: Palette,
    theme: Theme,
}

impl State {
    fn new(palette: &Palette, theme: &Theme) -> Self {
        State {
            out: Vec::new(),
            cur: None,
            st: StyleState {
                italic: 0,
                bold: 0,
                strike: 0,
                html_code: 0,
                heading: false,
                quote: 0,
                quote_indent: 0.0,
                fg: palette.fg,
                bg: palette.bg,
                link_color: palette.link,
            },
            link: None,
            html_link: None,
            lists: Vec::new(),
            item_open: false,
            code: None,
            table: None,
            next_table_id: 1,
            pending_image: None,
            footnotes: Vec::new(),
            active_footnote: None,
            in_ignored_html: false,
            palette: palette.clone(),
            theme: theme.clone(),
        }
    }

    fn effective_link(&self) -> Option<String> {
        self.link.clone().or_else(|| self.html_link.clone())
    }

    fn current_indent(&self) -> f32 {
        (self.st.quote * 2) as f32 + (self.lists.len() as f32 * 2.0)
    }

    fn new_block(&self, indent: f32) -> Block {
        Block {
            indent,
            quote_depth: self.st.quote.min(u8::MAX as u32) as u8,
            quote_indent: if self.st.quote > 0 { self.st.quote_indent } else { 0.0 },
            ..Block::default()
        }
    }

    fn finish(&mut self) {
        if let Some(b) = self.cur.take() {
            self.out.push(b);
        }
    }

    fn spacer(&mut self) {
        if self.out.last().is_some_and(|b| !b.runs.is_empty() || b.rule || b.table_row.is_some()) {
            self.out.push(self.new_block(self.current_indent()));
        }
    }

    fn push_run(&mut self, run: Run) {
        if let Some(cell) = self.table.as_mut().and_then(|t| t.rows.last_mut()).and_then(|r| r.last_mut()) {
            match cell.last_mut() {
                Some(last) if last.same_style(&run) => last.text.push_str(&run.text),
                _ => cell.push(run),
            }
            return;
        }
        let indent = self.current_indent();
        let q_depth = self.st.quote.min(u8::MAX as u32) as u8;
        let q_ind = if self.st.quote > 0 { self.st.quote_indent } else { 0.0 };
        let b = self.cur.get_or_insert_with(|| Block { indent, quote_depth: q_depth, quote_indent: q_ind, ..Block::default() });
        match b.runs.last_mut() {
            Some(last) if b.hang_runs == 0 && last.same_style(&run) => last.text.push_str(&run.text),
            _ => b.runs.push(run),
        }
    }

    fn emit_text(&mut self, text: &str, face: Face) {
        let link = self.effective_link();
        if link.is_some() || self.st.html_code > 0 || face == Face::Code {
            let run = self.st.make_run(text, face, &link);
            self.push_run(run);
            return;
        }
        let mut cursor = 0;
        while let Some((start, end, url)) = next_bare_url(text, cursor) {
            if start > cursor {
                let run = self.st.make_run(&text[cursor..start], face, &None);
                self.push_run(run);
            }
            let run = self.st.make_run(url, face, &Some(url.to_string()));
            self.push_run(run);
            cursor = end;
        }
        if cursor < text.len() {
            let run = self.st.make_run(&text[cursor..], face, &None);
            self.push_run(run);
        }
    }

    fn emit_image(&mut self, source: &str, alt: &str) {
        let source = source.trim();
        let label = image_label(source, alt);
        if is_remote_image(source) {
            let run = self.st.make_run(&label, Face::Prose, &Some(source.to_string()));
            self.push_run(run);
        } else {
            let run = Run {
                text: format!("[Image: {label}]"),
                color: self.st.link_color,
                bold: false,
                italic: false,
                underline: false,
                strike: false,
                face: Face::Prose,
                link: None,
                image: Some(ImageRef { source: source.to_string(), alt: alt.to_string() }),
            };
            self.push_run(run);
        }
    }

    fn emit_hard_break(&mut self) {
        if self.table.is_some() {
            self.emit_text(" ", Face::Prose);
            return;
        }
        let prev = self.cur.as_ref().map(|b| (b.indent, b.quote_depth, b.quote_indent, b.scale));
        self.finish();
        if let Some((indent, quote_depth, quote_indent, scale)) = prev {
            self.cur = Some(Block { indent, quote_depth, quote_indent, scale, ..Block::default() });
        } else {
            self.cur = Some(self.new_block(self.current_indent()));
        }
    }

    fn handle_html(&mut self, raw: &str) {
        let mut rest = raw;
        while !rest.is_empty() {
            if self.in_ignored_html {
                if let Some(end) = rest.to_ascii_lowercase().find("</script>").or_else(|| rest.to_ascii_lowercase().find("</style>")) {
                    let close = rest[end..].find('>').map_or(rest.len(), |i| end + i + 1);
                    self.in_ignored_html = false;
                    rest = &rest[close..];
                } else {
                    break;
                }
                continue;
            }
            if let Some(start) = rest.find('<') {
                if start > 0 {
                    let plain = decode_entities(&rest[..start]);
                    if !plain.trim().is_empty() || self.cur.as_ref().is_some_and(|b| !b.runs.is_empty()) {
                        self.emit_text(&plain, Face::Prose);
                    }
                }
                let after = &rest[start..];
                if after.starts_with("<!--") {
                    if let Some(end) = after[4..].find("-->") {
                        rest = &after[4 + end + 3..];
                    } else {
                        break;
                    }
                    continue;
                }
                let Some(gt) = after.find('>') else {
                    self.emit_text(&decode_entities(after), Face::Prose);
                    break;
                };
                let tag_body = after[1..gt].trim();
                rest = &after[gt + 1..];
                self.apply_html_tag(tag_body, rest.trim().is_empty());
            } else {
                let plain = decode_entities(rest);
                if !plain.trim().is_empty() {
                    self.emit_text(&plain, Face::Prose);
                }
                break;
            }
        }
    }

    fn apply_html_tag(&mut self, tag_body: &str, at_end_of_chunk: bool) {
        let closing = tag_body.starts_with('/');
        let inner = tag_body.strip_prefix('/').unwrap_or(tag_body).trim_end_matches('/').trim();
        let name_end = inner.find(|c: char| c.is_ascii_whitespace()).unwrap_or(inner.len());
        let tag = inner[..name_end].to_ascii_lowercase();
        let attrs = &inner[name_end..];
        match tag.as_str() {
            "script" | "style" if !closing => self.in_ignored_html = true,
            "br" if !closing => {
                // Avoid leaving an empty trailing block if <br> sits right at the end of a paragraph chunk.
                if !at_end_of_chunk {
                    self.emit_hard_break();
                }
            }
            "b" | "strong" => {
                if closing {
                    self.st.bold = self.st.bold.saturating_sub(1);
                } else {
                    self.st.bold += 1;
                }
            }
            "i" | "em" => {
                if closing {
                    self.st.italic = self.st.italic.saturating_sub(1);
                } else {
                    self.st.italic += 1;
                }
            }
            "del" | "s" | "strike" => {
                if closing {
                    self.st.strike = self.st.strike.saturating_sub(1);
                } else {
                    self.st.strike += 1;
                }
            }
            "code" => {
                if closing {
                    self.st.html_code = self.st.html_code.saturating_sub(1);
                } else {
                    self.st.html_code += 1;
                }
            }
            "a" => {
                if closing {
                    self.html_link = None;
                } else if let Some(href) = attr_value(attrs, "href") {
                    self.html_link = Some(href);
                }
            }
            "img" if !closing => {
                if let Some(src) = attr_value(attrs, "src") {
                    let alt = attr_value(attrs, "alt").unwrap_or_default();
                    self.emit_image(&src, &alt);
                }
            }
            _ => {}
        }
    }
}

fn next_bare_url(s: &str, from: usize) -> Option<(usize, usize, &str)> {
    let sub = &s[from..];
    let rel = sub.find("https://").into_iter().chain(sub.find("http://")).min()?;
    let start = from + rel;
    if start > 0 {
        let prev = s[..start].chars().next_back()?;
        if prev.is_alphanumeric() || matches!(prev, '_' | '=' | '/' | '<' | '\'' | '"') {
            return next_bare_url(s, start + 7);
        }
    }
    let rest = &s[start..];
    let raw_end = rest.find(|c: char| c.is_whitespace() || c == '<' || c == '>').unwrap_or(rest.len());
    let mut url = &rest[..raw_end];
    while let Some(last) = url.chars().next_back() {
        let trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '"' | '\'' | ']' => true,
            ')' => url.chars().filter(|&c| c == ')').count() > url.chars().filter(|&c| c == '(').count(),
            _ => false,
        };
        if trim {
            url = &url[..url.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    if url.len() <= "http://".len() {
        return next_bare_url(s, start + raw_end.max(1));
    }
    Some((start, start + url.len(), url))
}

/// Renders Markdown into `porthole::render::Doc` (shared by portholes and AI chat).
pub fn render_markdown(text: &str, palette: &Palette, theme: &Theme) -> Doc {
    let stripped = strip_front_matter(text.trim());
    let mut state = State::new(palette, theme);
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_FOOTNOTES;

    for event in Parser::new_ext(stripped.trim(), opts) {
        if let Some((_, ref mut alt)) = state.pending_image {
            match event {
                Event::End(TagEnd::Image) => {
                    let (source, alt) = state.pending_image.take().unwrap();
                    state.emit_image(&source, &alt);
                }
                Event::Text(t) | Event::Code(t) => alt.push_str(&t),
                Event::SoftBreak | Event::HardBreak => alt.push(' '),
                _ => {}
            }
            continue;
        }

        match event {
            Event::Start(Tag::FootnoteDefinition(label)) => {
                state.finish();
                let saved_out = std::mem::take(&mut state.out);
                let saved_cur = state.cur.take();
                let saved_item = state.item_open;
                state.item_open = false;
                state.active_footnote = Some(FootnoteCollector {
                    label: label.to_string(),
                    blocks: saved_out,
                    cur: saved_cur,
                    item_open: saved_item,
                    quote_base: state.st.quote,
                    list_base: state.lists.len(),
                });
            }
            Event::End(TagEnd::FootnoteDefinition) => {
                state.finish();
                let def_blocks = std::mem::take(&mut state.out);
                if let Some(fc) = state.active_footnote.take() {
                    state.out = fc.blocks;
                    state.cur = fc.cur;
                    state.item_open = fc.item_open;
                    state.st.quote = fc.quote_base;
                    state.lists.truncate(fc.list_base);
                    state.footnotes.push((fc.label, def_blocks));
                }
            }
            Event::FootnoteReference(label) => {
                let sup = superscript(&label);
                state.emit_text(&sup, Face::Prose);
            }
            Event::Start(Tag::Heading { level, .. }) => {
                state.item_open = false;
                state.finish();
                let mut b = state.new_block(state.current_indent());
                b.scale = HEADING_SCALES[heading_index(level)];
                state.cur = Some(b);
                state.st.heading = true;
            }
            Event::End(TagEnd::Heading(_)) => {
                state.st.heading = false;
                state.finish();
                state.spacer();
            }
            Event::Start(Tag::Paragraph) => {
                if state.item_open {
                    state.item_open = false;
                } else {
                    state.finish();
                    let ind = state.current_indent();
                    state.cur = Some(state.new_block(ind));
                }
            }
            Event::End(TagEnd::Paragraph) => {
                state.finish();
                if state.lists.is_empty() {
                    state.spacer();
                }
            }
            Event::Start(Tag::BlockQuote(_)) => {
                state.item_open = false;
                state.finish();
                if state.st.quote == 0 {
                    state.st.quote_indent = state.lists.len() as f32 * 2.0;
                }
                state.st.quote += 1;
            }
            Event::End(TagEnd::BlockQuote(_)) => {
                state.finish();
                state.st.quote = state.st.quote.saturating_sub(1);
                if state.lists.is_empty() {
                    state.spacer();
                }
            }
            Event::Start(Tag::List(first)) => {
                state.item_open = false;
                state.finish();
                state.lists.push(first);
            }
            Event::End(TagEnd::List(_)) => {
                state.item_open = false;
                state.finish();
                state.lists.pop();
                if state.lists.is_empty() {
                    state.spacer();
                }
            }
            Event::Start(Tag::Item) => {
                state.finish();
                let depth = state.lists.len().saturating_sub(1);
                let mut b = state.new_block((state.st.quote * 2) as f32 + depth as f32 * 2.0 + 1.0);
                let marker = match state.lists.last_mut() {
                    Some(Some(n)) => {
                        let m = format!("{n}. ");
                        *n += 1;
                        m
                    }
                    _ => match depth {
                        0 => "\u{2022} ".to_string(),
                        1 => "\u{25E6} ".to_string(),
                        _ => "\u{25AA} ".to_string(),
                    },
                };
                b.runs.push(Run::new(marker, state.st.text_color(), Face::Prose));
                b.hang_runs = 1;
                state.cur = Some(b);
                state.item_open = true;
            }
            Event::End(TagEnd::Item) => {
                state.item_open = false;
                state.finish();
            }
            Event::TaskListMarker(done) => {
                if let Some(b) = state.cur.as_mut() {
                    b.runs.push(Run::new(if done { "[x] " } else { "[ ] " }, state.st.text_color(), Face::Code));
                    b.hang_runs = b.runs.len();
                }
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                state.item_open = false;
                state.finish();
                let info = match kind {
                    CodeBlockKind::Fenced(i) => i.split_whitespace().next().unwrap_or("").to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                state.code = Some((info, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((info, body)) = state.code.take() {
                    let body = body.strip_suffix('\n').unwrap_or(&body);
                    let lang = detect::for_type_hint(&info).and_then(|c| c.into_iter().next()).unwrap_or_else(|| detect::guess(body, &[]));
                    let ind = state.current_indent();
                    let q_depth = state.st.quote.min(u8::MAX as u32) as u8;
                    let q_ind = if state.st.quote > 0 { state.st.quote_indent } else { 0.0 };
                    let mut lines = match &lang {
                        Language::Code(name) => code_lines(body, name, &state.palette, &state.theme, ind, true),
                        _ => plain_lines(body, state.st.fg, ind, true),
                    };
                    for b in &mut lines {
                        b.quote_depth = q_depth;
                        b.quote_indent = q_ind;
                    }
                    state.out.extend(lines);
                    state.spacer();
                }
            }
            Event::Start(Tag::Emphasis) => state.st.italic += 1,
            Event::End(TagEnd::Emphasis) => state.st.italic = state.st.italic.saturating_sub(1),
            Event::Start(Tag::Strong) => state.st.bold += 1,
            Event::End(TagEnd::Strong) => state.st.bold = state.st.bold.saturating_sub(1),
            Event::Start(Tag::Strikethrough) => state.st.strike += 1,
            Event::End(TagEnd::Strikethrough) => state.st.strike = state.st.strike.saturating_sub(1),
            Event::Start(Tag::Link { dest_url, .. }) => state.link = Some(dest_url.to_string()),
            Event::End(TagEnd::Link) => state.link = None,
            Event::Start(Tag::Image { dest_url, .. }) => {
                state.pending_image = Some((dest_url.to_string(), String::new()));
            }
            Event::Start(Tag::Table(_)) => {
                state.item_open = false;
                state.finish();
                let ind = state.current_indent();
                let q_depth = state.st.quote.min(u8::MAX as u32) as u8;
                let q_ind = if state.st.quote > 0 { state.st.quote_indent } else { 0.0 };
                state.table = Some(TableBuilder { rows: Vec::new(), head: 0, indent: ind, quote_depth: q_depth, quote_indent: q_ind });
            }
            Event::Start(Tag::TableHead) | Event::Start(Tag::TableRow) => {
                if let Some(t) = state.table.as_mut() {
                    t.rows.push(Vec::new());
                }
            }
            Event::End(TagEnd::TableHead) => {
                if let Some(t) = state.table.as_mut() {
                    t.head = t.rows.len();
                }
            }
            Event::Start(Tag::TableCell) => {
                if let Some(row) = state.table.as_mut().and_then(|t| t.rows.last_mut()) {
                    row.push(Vec::new());
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(tb) = state.table.take() {
                    let tid = state.next_table_id;
                    state.next_table_id += 1;
                    state.out.extend(build_table_blocks(tb, tid, state.st.text_color()));
                    state.spacer();
                }
            }
            Event::Text(t) | Event::InlineMath(t) | Event::DisplayMath(t) => {
                if let Some((_, body)) = state.code.as_mut() {
                    body.push_str(&t);
                } else {
                    state.emit_text(&t, Face::Prose);
                }
            }
            Event::Html(t) | Event::InlineHtml(t) => {
                if let Some((_, body)) = state.code.as_mut() {
                    body.push_str(&t);
                } else {
                    state.handle_html(&t);
                }
            }
            Event::Code(t) => {
                state.emit_text(&t, Face::Code);
            }
            Event::SoftBreak => {
                if state.table.is_some() {
                    state.emit_text(" ", Face::Prose);
                } else if state.cur.is_some() {
                    state.emit_text(" ", Face::Prose);
                }
            }
            Event::HardBreak => {
                state.emit_hard_break();
            }
            Event::Rule => {
                state.item_open = false;
                state.finish();
                let mut b = state.new_block(state.current_indent());
                b.rule = true;
                state.out.push(b);
                state.spacer();
            }
            _ => {}
        }
    }
    state.finish();

    if !state.footnotes.is_empty() {
        while state.out.last().is_some_and(|b| b.runs.is_empty() && !b.rule && b.table_row.is_none()) {
            state.out.pop();
        }
        if !state.out.is_empty() {
            state.out.push(Block::default());
            state.out.push(Block { rule: true, ..Block::default() });
            state.out.push(Block::default());
        }
        let fg = palette.fg;
        for (label, mut blocks) in state.footnotes {
            while blocks.last().is_some_and(|b| b.runs.is_empty() && !b.rule && b.table_row.is_none()) {
                blocks.pop();
            }
            let prefix = format!("{} ", superscript(&label));
            if let Some(first) = blocks.first_mut() {
                first.runs.insert(0, Run::new(prefix, fg, Face::Prose));
                first.hang_runs = 1;
            } else {
                let mut b = Block::default();
                b.runs.push(Run::new(prefix, fg, Face::Prose));
                blocks.push(b);
            }
            state.out.extend(blocks);
        }
    }

    while state.out.last().is_some_and(|b| b.runs.is_empty() && !b.rule && b.table_row.is_none()) {
        state.out.pop();
    }
    Doc { blocks: state.out }
}

fn build_table_blocks(tb: TableBuilder, table_id: usize, fg: Rgb) -> Vec<Block> {
    let mut out = Vec::new();
    for (row_idx, mut row_cells) in tb.rows.into_iter().enumerate() {
        let is_header = row_idx < tb.head;
        if is_header {
            for cell in &mut row_cells {
                for r in cell.iter_mut() {
                    r.bold = true;
                }
            }
        }
        let mut flat_runs = Vec::new();
        for (c, cell) in row_cells.iter().enumerate() {
            if c > 0 {
                flat_runs.push(Run { bold: is_header, ..Run::new(" \u{2502} ", fg, Face::Code) });
            }
            flat_runs.extend(cell.iter().cloned());
        }
        out.push(Block {
            runs: flat_runs,
            scale: 1.0,
            indent: tb.indent,
            code_bg: false,
            rule: false,
            quote_depth: tb.quote_depth,
            quote_indent: tb.quote_indent,
            hang_runs: 0,
            table_row: Some(TableRow { cells: row_cells, header: is_header, table_id }),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::porthole::render::{layout, Theme};

    fn measure(s: &str, _: Face, scale: f32) -> f32 {
        s.chars().count() as f32 * 10.0 * scale
    }

    #[test]
    fn paragraphs_reflow_to_the_width() {
        let p = Palette::default();
        let theme = Theme::builtin(&p, true);
        let doc = render_markdown("Para one\nwraps here.\n\nPara two.", &p, &theme);
        let texts: Vec<String> = doc.blocks.iter().filter(|b| !b.runs.is_empty()).map(|b| b.runs.iter().map(|r| r.text.as_str()).collect()).collect();
        assert_eq!(texts, ["Para one wraps here.", "Para two."]);
        let l = layout(&doc, 100.0, 20.0, &measure, false);
        let lines: Vec<String> = (0..l.lines.len()).map(|i| l.line_text(i)).collect();
        assert_eq!(lines, ["Para one ", "wraps ", "here.", "", "Para two."]);
    }

    #[test]
    fn lists_hang_and_nest() {
        let p = Palette::default();
        let theme = Theme::builtin(&p, true);
        let md = "- outer item with enough words to wrap onto a second line\n  - nested item one\n    - deep item\n";
        let doc = render_markdown(md, &p, &theme);
        let non_empty: Vec<&Block> = doc.blocks.iter().filter(|b| !b.runs.is_empty()).collect();
        assert_eq!(non_empty[0].runs[0].text, "\u{2022} ");
        assert_eq!(non_empty[1].runs[0].text, "\u{25E6} ");
        assert_eq!(non_empty[2].runs[0].text, "\u{25AA} ");
        assert!(non_empty[1].indent > non_empty[0].indent && non_empty[2].indent > non_empty[1].indent);

        let l = layout(&doc, 220.0, 20.0, &measure, false);
        assert!(l.lines.len() >= 4, "outer item wrapped: {:?}", l.lines);
        assert!(l.lines[1].x > l.lines[0].x, "wrapped line hangs under parent item text: {} vs {}", l.lines[1].x, l.lines[0].x);
        // Nested bullet starts indented past the outer bullet.
        let nested_line = l.lines.iter().find(|vl| vl.runs.iter().any(|r| r.text.contains("nested"))).unwrap();
        assert!(nested_line.x > l.lines[0].x);
    }

    #[test]
    fn numbered_lists_resume_after_code() {
        let p = Palette::default();
        let theme = Theme::builtin(&p, true);
        let md = "1. first step\n\n    ```rust\n    let x = 1;\n    ```\n\n2. second step\n";
        let doc = render_markdown(md, &p, &theme);
        let texts: Vec<String> = doc.blocks.iter().filter(|b| !b.runs.is_empty()).map(|b| b.runs.iter().map(|r| r.text.as_str()).collect()).collect();
        assert_eq!(texts, ["1. first step", "let x = 1;", "2. second step"]);
        let code_block = doc.blocks.iter().find(|b| b.code_bg).unwrap();
        let first_item = doc.blocks.iter().find(|b| b.runs.first().is_some_and(|r| r.text == "1. ")).unwrap();
        assert!(code_block.indent > first_item.indent, "code inside item is indented past marker");
    }

    #[test]
    fn tables_fit_columns() {
        let p = Palette::default();
        let theme = Theme::builtin(&p, true);
        let md = "| Key | Description |\n|---|---|\n| `a` | This is a very long prose description that must wrap to fit the narrow viewport width |\n| **b** | Short |\n";
        let doc = render_markdown(md, &p, &theme);
        assert!(doc.blocks.iter().any(|b| b.table_row.is_some()));
        let narrow = layout(&doc, 240.0, 20.0, &measure, false);
        assert!(narrow.width <= 240.5, "table fit viewport width: {}", narrow.width);
        assert!(narrow.lines.len() > 3, "prose column wrapped across visual lines: {:?}", narrow.lines);
        assert!(narrow.lines[0].table_bg && narrow.lines[0].table_rule);
        // Column 1 ("Description" and "This is...") starts at the same x on header and body rows.
        let col1_header_x = narrow.lines[0].spans[1].0;
        let col1_body_x = narrow.lines[1].spans[1].0;
        assert!((col1_header_x - col1_body_x).abs() < 0.01, "{col1_header_x} vs {col1_body_x}");
    }

    #[test]
    fn front_matter_footnotes_and_inline_html_render_cleanly() {
        let p = Palette::default();
        let theme = Theme::builtin(&p, true);
        let md = "---\ntitle: Spec\n---\n\nText[^1] with <b>bold</b>, <i>it</i>, <code>a &lt; b</code>, <del>old</del>, <a href=\"https://x.org\">site</a>, <!-- hidden -->and<br>break.\n\n[^1]: Footnote body.\n";
        let doc = render_markdown(md, &p, &theme);
        let plain = doc.plain();
        assert!(!plain.contains("title: Spec"), "front matter stripped: {plain:?}");
        assert!(!plain.contains("<b>") && !plain.contains("<i>") && !plain.contains("<br>") && !plain.contains("hidden"), "html tags and comments stripped: {plain:?}");
        assert!(plain.contains("Text\u{00B9} with bold, it, a < b, old, site, and"), "{plain:?}");
        assert!(plain.contains("\u{00B9} Footnote body."), "footnotes collected: {plain:?}");
        assert!(doc.blocks.iter().flat_map(|b| &b.runs).any(|r| r.text == "bold" && r.bold));
        assert!(doc.blocks.iter().flat_map(|b| &b.runs).any(|r| r.text == "it" && r.italic));
        assert!(doc.blocks.iter().flat_map(|b| &b.runs).any(|r| r.text == "a < b" && r.face == Face::Code));
        assert!(doc.blocks.iter().flat_map(|b| &b.runs).any(|r| r.text == "old" && r.strike));
        assert!(doc.blocks.iter().flat_map(|b| &b.runs).any(|r| r.text == "site" && r.link.as_deref() == Some("https://x.org")));

        // Leading thematic break without closing front matter fence stays intact.
        let rule_doc = render_markdown("***\n\nVisible text", &p, &theme);
        assert!(rule_doc.blocks.iter().any(|b| b.rule));
        assert!(rule_doc.plain().contains("Visible text"));
    }

    #[test]
    fn image_placeholder_does_not_leak_alt_text_or_probe_disk() {
        let p = Palette::default();
        let theme = Theme::builtin(&p, true);
        let md = "Before ![secret alt](missing/local.png) middle ![web](https://x.org/a.png) after";
        let doc = render_markdown(md, &p, &theme);
        let runs: Vec<&Run> = doc.blocks.iter().flat_map(|b| &b.runs).collect();
        // Local image is a single placeholder run, no leaked plain prose alt text.
        assert!(!runs.iter().any(|r| r.image.is_none() && r.text.contains("secret alt")), "alt text leaked: {runs:#?}");
        let ph = runs.iter().find(|r| r.image.is_some()).expect("local image placeholder");
        assert_eq!(ph.image.as_ref().unwrap(), &ImageRef { source: "missing/local.png".into(), alt: "secret alt".into() });
        // Remote image becomes a clickable link, never fetched and not an image placeholder.
        let web = runs.iter().find(|r| r.text == "web").expect("remote image becomes link");
        assert_eq!(web.link.as_deref(), Some("https://x.org/a.png"));
        assert!(web.image.is_none());
        // Source audit: md_render never calls localfs or std::fs.
        let live = crate::localfs::tests::live_code(include_str!("md_render.rs"));
        assert!(!live.contains("localfs::") && !live.contains("std::fs"), "layout/render must never probe disk");
    }
}
