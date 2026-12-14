//! Linux printing for Shell > Print and Page Setup: pure-Rust PDF 1.4 generation submitted
//! through XDG Desktop Portal `org.freedesktop.portal.Print`, with `/usr/bin/lp` fallback.

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;
use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};
use zbus::MatchRule;

use crate::localfs::{self, LocalPath, Unfollowed};
use crate::styled_copy::Row;

const DEFAULT_MARGIN_PT: f32 = 36.0;
const LETTER_WIDTH_PT: f32 = 612.0;
const LETTER_HEIGHT_PT: f32 = 792.0;
const PT_PER_MM: f64 = 72.0 / 25.4;

const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_PRINT_IFACE: &str = "org.freedesktop.portal.Print";
const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const LP_PATHS: [&str; 2] = ["/usr/bin/lp", "/bin/lp"];
const LP_TIMEOUT: Duration = Duration::from_secs(30);
const BUS_CALL_TIMEOUT: Duration = Duration::from_secs(5);
const PORTAL_WAIT_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_TITLE_LEN: usize = 128;

static HANDLE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Paper dimensions (portrait points), orientation, and margins (points), kept while Termurion runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Setup {
    pub width_pt: f32,
    pub height_pt: f32,
    pub landscape: bool,
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            width_pt: LETTER_WIDTH_PT,
            height_pt: LETTER_HEIGHT_PT,
            landscape: false,
            left: DEFAULT_MARGIN_PT,
            right: DEFAULT_MARGIN_PT,
            top: DEFAULT_MARGIN_PT,
            bottom: DEFAULT_MARGIN_PT,
        }
    }
}

fn finite_pos(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { fallback }
}

fn finite_nonneg(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v >= 0.0 { v } else { fallback }
}

impl Setup {
    /// Page `(width, height)` in points after applying `landscape`.
    pub fn effective_size(&self) -> (f32, f32) {
        let w = finite_pos(self.width_pt, LETTER_WIDTH_PT).max(1.0);
        let h = finite_pos(self.height_pt, LETTER_HEIGHT_PT).max(1.0);
        if self.landscape { (h, w) } else { (w, h) }
    }

    /// Printable `(width, height)` in points after subtracting margins.
    pub fn printable_size(&self) -> (f32, f32) {
        let (w, h) = self.effective_size();
        let left = finite_nonneg(self.left, DEFAULT_MARGIN_PT);
        let right = finite_nonneg(self.right, DEFAULT_MARGIN_PT);
        let top = finite_nonneg(self.top, DEFAULT_MARGIN_PT);
        let bottom = finite_nonneg(self.bottom, DEFAULT_MARGIN_PT);
        ((w - left - right).max(1.0), (h - top - bottom).max(1.0))
    }

    fn to_portal_page_setup(&self) -> HashMap<&'static str, Value<'static>> {
        let mut m = HashMap::new();
        let w = finite_pos(self.width_pt, LETTER_WIDTH_PT);
        let h = finite_pos(self.height_pt, LETTER_HEIGHT_PT);
        m.insert("Width", Value::from(f64::from(w) / PT_PER_MM));
        m.insert("Height", Value::from(f64::from(h) / PT_PER_MM));
        m.insert("MarginLeft", Value::from(f64::from(finite_nonneg(self.left, DEFAULT_MARGIN_PT)) / PT_PER_MM));
        m.insert("MarginRight", Value::from(f64::from(finite_nonneg(self.right, DEFAULT_MARGIN_PT)) / PT_PER_MM));
        m.insert("MarginTop", Value::from(f64::from(finite_nonneg(self.top, DEFAULT_MARGIN_PT)) / PT_PER_MM));
        m.insert("MarginBottom", Value::from(f64::from(finite_nonneg(self.bottom, DEFAULT_MARGIN_PT)) / PT_PER_MM));
        m.insert("Orientation", Value::from(if self.landscape { "landscape" } else { "portrait" }));
        m
    }

    fn update_from_portal(&mut self, map: &HashMap<String, OwnedValue>) {
        let read_mm = |key: &str| -> Option<f32> {
            let v = map.get(key)?;
            f64::try_from(v).ok().map(|mm| (mm * PT_PER_MM) as f32).filter(|pt| pt.is_finite() && *pt > 0.0)
        };
        let read_margin_mm = |key: &str| -> Option<f32> {
            let v = map.get(key)?;
            f64::try_from(v).ok().map(|mm| (mm * PT_PER_MM) as f32).filter(|pt| pt.is_finite() && *pt >= 0.0)
        };
        if let Some(orient) = map.get("Orientation").and_then(|v| <&str>::try_from(v).ok()) {
            self.landscape = orient.contains("landscape");
        }
        if let (Some(w), Some(h)) = (read_mm("Width"), read_mm("Height")) {
            if self.landscape {
                self.width_pt = w.min(h);
                self.height_pt = w.max(h);
            } else {
                self.width_pt = w;
                self.height_pt = h;
            }
        }
        if let Some(m) = read_margin_mm("MarginLeft") {
            self.left = m;
        }
        if let Some(m) = read_margin_mm("MarginRight") {
            self.right = m;
        }
        if let Some(m) = read_margin_mm("MarginTop") {
            self.top = m;
        }
        if let Some(m) = read_margin_mm("MarginBottom") {
            self.bottom = m;
        }
    }
}

/// Maps a Unicode scalar value to a WinAnsi (Windows-1252) byte, or `b'?'` if unrepresentable.
fn to_winansi(c: char) -> u8 {
    match c {
        '\u{20AC}' => 0x80,
        '\u{201A}' => 0x82,
        '\u{0192}' => 0x83,
        '\u{201E}' => 0x84,
        '\u{2026}' => 0x85,
        '\u{2020}' => 0x86,
        '\u{2021}' => 0x87,
        '\u{02C6}' => 0x88,
        '\u{2030}' => 0x89,
        '\u{0160}' => 0x8A,
        '\u{2039}' => 0x8B,
        '\u{0152}' => 0x8C,
        '\u{017D}' => 0x8E,
        '\u{2018}' => 0x91,
        '\u{2019}' => 0x92,
        '\u{201C}' => 0x93,
        '\u{201D}' => 0x94,
        '\u{2022}' => 0x95,
        '\u{2013}' => 0x96,
        '\u{2014}' => 0x97,
        '\u{02DC}' => 0x98,
        '\u{2122}' => 0x99,
        '\u{0161}' => 0x9A,
        '\u{203A}' => 0x9B,
        '\u{0153}' => 0x9C,
        '\u{017E}' => 0x9E,
        '\u{0178}' => 0x9F,
        c if (0x20..=0x7E).contains(&(c as u32)) => c as u8,
        c if (0xA0..=0xFF).contains(&(c as u32)) => c as u8,
        _ => b'?',
    }
}

/// Encodes `s` as an escaped PDF literal string body (without surrounding parentheses).
fn pdf_escape_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_control() {
            if c == '\t' {
                out.push(' ');
            }
            continue;
        }
        let b = to_winansi(c);
        match b {
            b'\\' => out.push_str("\\\\"),
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            0x20..=0x7E => out.push(b as char),
            other => {
                let _ = write!(out, "\\{other:03o}");
            }
        }
    }
    out
}

fn pdf_font_name(bold: bool, italic: bool) -> &'static str {
    match (bold, italic) {
        (false, false) => "/F1",
        (true, false) => "/F2",
        (false, true) => "/F3",
        (true, true) => "/F4",
    }
}

fn rgb_components(c: alacritty_terminal::vte::ansi::Rgb) -> (f32, f32, f32) {
    (c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0)
}

/// Generates a valid PDF 1.4 document laying out `rows` with Courier Type 1 fonts.
pub fn render_pdf(title: &str, rows: &[Row], cols: usize, size_pt: f32, setup: &Setup) -> Vec<u8> {
    let (page_w, page_h) = setup.effective_size();
    let avail = setup.printable_size();
    let base_pt = finite_pos(size_pt, 12.0).max(1.0);
    let base_cell = (0.6 * base_pt, 1.2 * base_pt);
    let layout = crate::print::layout(rows.len(), cols.max(1), base_cell, avail);
    let font_size = (base_pt * layout.scale).max(0.5);
    let cell_w = 0.6 * font_size;
    let row_h = 1.2 * font_size;
    let left_margin = finite_nonneg(setup.left, DEFAULT_MARGIN_PT);
    let top_margin = finite_nonneg(setup.top, DEFAULT_MARGIN_PT);

    let pages: Vec<std::ops::Range<usize>> = if layout.pages.is_empty() { vec![0..0] } else { layout.pages };
    let num_pages = pages.len();
    let total_objs = 7 + num_pages * 2;

    let mut pdf = Vec::with_capacity(4096);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");
    let mut offsets: Vec<usize> = vec![0; total_objs + 1];

    let push_obj = |pdf: &mut Vec<u8>, offsets: &mut [usize], id: usize, body: &[u8]| {
        offsets[id] = pdf.len();
        let _ = write!(pdf, "{id} 0 obj\n");
        pdf.extend_from_slice(body);
        if !body.ends_with(b"\n") {
            pdf.push(b'\n');
        }
        pdf.extend_from_slice(b"endobj\n");
    };

    push_obj(&mut pdf, &mut offsets, 1, b"<< /Type /Catalog /Pages 2 0 R >>");

    let mut kids = String::new();
    for p in 0..num_pages {
        let page_id = 8 + p * 2 + 1;
        if p > 0 {
            kids.push(' ');
        }
        let _ = write!(kids, "{page_id} 0 R");
    }
    let pages_dict = format!("<< /Type /Pages /Kids [{kids}] /Count {num_pages} >>");
    push_obj(&mut pdf, &mut offsets, 2, pages_dict.as_bytes());

    let fonts = [
        (3, "Courier"),
        (4, "Courier-Bold"),
        (5, "Courier-Oblique"),
        (6, "Courier-BoldOblique"),
    ];
    for (id, base) in fonts {
        let obj = format!("<< /Type /Font /Subtype /Type1 /BaseFont /{base} /Encoding /WinAnsiEncoding >>");
        push_obj(&mut pdf, &mut offsets, id, obj.as_bytes());
    }

    let safe_title = pdf_escape_string(title);
    let info_dict = format!("<< /Title ({safe_title}) /Creator (Termurion) >>");
    push_obj(&mut pdf, &mut offsets, 7, info_dict.as_bytes());

    for (p_idx, range) in pages.iter().enumerate() {
        let content_id = 8 + p_idx * 2;
        let page_id = content_id + 1;

        let mut stream = String::new();
        let _ = writeln!(stream, "1 1 1 rg 0 0 {page_w:.3} {page_h:.3} re f");

        for (row_idx, row) in rows[range.clone()].iter().enumerate() {
            let row_bottom = page_h - top_margin - (row_idx as f32 + 1.0) * row_h;
            let baseline_y = row_bottom + 0.2 * font_size;
            let mut col = 0usize;

            for run in &row.runs {
                let cells: usize = run.text.chars().map(|c| unicode_width::UnicodeWidthChar::width(c).unwrap_or(0)).sum();
                let x = left_margin + col as f32 * cell_w;
                let run_w = cells as f32 * cell_w;

                if (run.bg.r, run.bg.g, run.bg.b) != (255, 255, 255) && run_w > 0.0 {
                    let (br, bg, bb) = rgb_components(run.bg);
                    let _ = writeln!(stream, "{br:.4} {bg:.4} {bb:.4} rg {x:.3} {row_bottom:.3} {run_w:.3} {row_h:.3} re f");
                }

                let (fr, fg, fb) = rgb_components(run.fg);
                if !run.text.is_empty() {
                    let font = pdf_font_name(run.bold, run.italic);
                    let escaped = pdf_escape_string(&run.text);
                    let _ = writeln!(stream, "{fr:.4} {fg:.4} {fb:.4} rg BT {font} {font_size:.3} Tf {x:.3} {baseline_y:.3} Td ({escaped}) Tj ET");
                }

                if (run.underline || run.link.is_some()) && run_w > 0.0 {
                    let uy = row_bottom + 0.1 * font_size;
                    let lw = (font_size * 0.07).max(0.4);
                    let x_end = x + run_w;
                    let _ = writeln!(stream, "{lw:.3} w {fr:.4} {fg:.4} {fb:.4} RG {x:.3} {uy:.3} m {x_end:.3} {uy:.3} l S");
                }

                col += cells;
            }
        }

        let stream_bytes = stream.as_bytes();
        let content_obj = format!("<< /Length {} >>\nstream\n{}endstream", stream_bytes.len(), stream);
        push_obj(&mut pdf, &mut offsets, content_id, content_obj.as_bytes());

        let page_obj = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w:.3} {page_h:.3}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> >> /Contents {content_id} 0 R >>"
        );
        push_obj(&mut pdf, &mut offsets, page_id, page_obj.as_bytes());
    }

    let xref_offset = pdf.len();
    let _ = writeln!(pdf, "xref");
    let _ = writeln!(pdf, "0 {}", total_objs + 1);
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets[1..] {
        let _ = writeln!(pdf, "{off:010} 00000 n ");
    }
    let _ = writeln!(pdf, "trailer");
    let _ = writeln!(pdf, "<< /Size {} /Root 1 0 R /Info 7 0 R >>", total_objs + 1);
    let _ = writeln!(pdf, "startxref");
    let _ = writeln!(pdf, "{xref_offset}");
    pdf.extend_from_slice(b"%%EOF\n");
    pdf
}

/// Strips control characters, leading `-` characters, and caps length for safe `-t` argument use.
pub fn sanitize_title(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim_start_matches(|c: char| c == '-' || c.is_whitespace())
        .trim_end()
        .chars()
        .take(MAX_TITLE_LEN)
        .collect();
    let cleaned = cleaned.trim_end();
    if cleaned.is_empty() { "Termurion".to_string() } else { cleaned.to_string() }
}

/// Builds the argument vector for `/usr/bin/lp`.
pub fn lp_args(title: &str, landscape: bool, file_path: &Path) -> Vec<OsString> {
    let mut args = Vec::with_capacity(7);
    args.push(OsString::from("-t"));
    args.push(OsString::from(sanitize_title(title)));
    if landscape {
        args.push(OsString::from("-o"));
        args.push(OsString::from("orientation-requested=4"));
    }
    args.push(OsString::from("--"));
    args.push(file_path.as_os_str().to_os_string());
    args
}

fn system_lp() -> Result<LocalPath, String> {
    LP_PATHS
        .iter()
        .filter_map(LocalPath::judge)
        .find(|p| localfs::is_file(p))
        .ok_or_else(|| format!("lp was not found in {}", LP_PATHS.join(" or ")))
}

struct TempPdf {
    path: Unfollowed,
}

impl TempPdf {
    fn create(bytes: &[u8]) -> Result<Self, String> {
        let tmp_dir = localfs::judge(std::env::temp_dir()).ok_or_else(|| "No local temporary directory available for printing".to_string())?;
        let name = format!("termurion-print-{}.pdf", uuid::Uuid::new_v4());
        let unfollowed = tmp_dir.unfollowed(&name).ok_or_else(|| "Invalid temporary print filename".to_string())?;
        let mut file = localfs::open_unfollowed(&unfollowed, |o| {
            use std::os::unix::fs::OpenOptionsExt;
            o.write(true).create_new(true).mode(0o600);
        })
        .map_err(|e| format!("Could not create temporary print file: {e}"))?;
        let guard = Self { path: unfollowed };
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            return Err(format!("Could not set permissions on temporary print file: {}", std::io::Error::last_os_error()));
        }
        file.write_all(bytes).map_err(|e| format!("Could not write temporary print file: {e}"))?;
        file.flush().map_err(|e| format!("Could not flush temporary print file: {e}"))?;
        Ok(guard)
    }

    fn open_read_only(&self) -> Result<std::fs::File, String> {
        localfs::open_unfollowed(&self.path, |o| {
            o.read(true);
        })
        .map_err(|e| format!("Could not reopen temporary print file: {e}"))
    }
}

impl Drop for TempPdf {
    fn drop(&mut self) {
        let _ = localfs::remove_unfollowed(&self.path);
    }
}

enum PortalOutcome {
    Unavailable,
    Cancelled,
    Printed,
    Failed(String),
}

fn is_portal_missing_error(err: &zbus::Error) -> bool {
    match err {
        zbus::Error::MethodError(name, _, _) => matches!(
            name.as_str(),
            "org.freedesktop.DBus.Error.ServiceUnknown"
                | "org.freedesktop.DBus.Error.NameHasNoOwner"
                | "org.freedesktop.DBus.Error.UnknownMethod"
                | "org.freedesktop.DBus.Error.UnknownInterface"
                | "org.freedesktop.DBus.Error.UnknownObject"
                | "org.freedesktop.DBus.Error.NotSupported"
        ),
        _ => false,
    }
}

fn next_handle_token() -> String {
    let seq = HANDLE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("termurion_print_{}_{}", std::process::id(), seq)
}

fn portal_session() -> Option<(Connection, String)> {
    let conn = zbus::blocking::connection::Builder::session().and_then(|b| b.method_timeout(BUS_CALL_TIMEOUT).build()).ok()?;
    let dbus = zbus::blocking::fdo::DBusProxy::new(&conn).ok()?;
    let bus_name = zbus::names::BusName::try_from(PORTAL_BUS).ok()?;
    let owner = dbus.get_name_owner(bus_name).ok()?.to_string();
    Some((conn, owner))
}

fn predicted_request_path(unique_name: &str, handle_token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("/org/freedesktop/portal/desktop/request/{sender}/{handle_token}")
}

fn is_portal_lost(msg: &zbus::Message, expected_owner: &str) -> bool {
    let hdr = msg.header();
    if hdr.message_type() != Type::Signal
        || hdr.sender().map(|s| s.as_str()) != Some("org.freedesktop.DBus")
        || hdr.interface().map(|i| i.as_str()) != Some("org.freedesktop.DBus")
        || hdr.member().map(|m| m.as_str()) != Some("NameOwnerChanged")
    {
        return false;
    }
    let Ok((name, _, new_owner)) = msg.body().deserialize::<(String, String, String)>() else {
        return false;
    };
    name == PORTAL_BUS && (new_owner.is_empty() || new_owner != expected_owner)
}

struct PortalWatcher {
    iter: MessageIterator,
    resp_rule: MatchRule<'static>,
    lost_rule: MatchRule<'static>,
}

fn subscribe_portal_signals(conn: &Connection, owner: &str, handle_token: &str) -> zbus::Result<PortalWatcher> {
    let dbus = zbus::blocking::fdo::DBusProxy::new(conn)?;
    let mut resp_builder = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(owner.to_string())?
        .interface(PORTAL_REQUEST_IFACE)?
        .member("Response")?;
    if let Some(unique) = conn.unique_name() {
        let predicted = predicted_request_path(unique.as_str(), handle_token);
        resp_builder = resp_builder.path(predicted)?;
    }
    let resp_rule = resp_builder.build();
    let lost_rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender("org.freedesktop.DBus")?
        .interface("org.freedesktop.DBus")?
        .member("NameOwnerChanged")?
        .add_arg(PORTAL_BUS)?
        .build();
    dbus.add_match_rule(resp_rule.clone())?;
    dbus.add_match_rule(lost_rule.clone())?;
    let iter = MessageIterator::from(conn.clone());
    Ok(PortalWatcher { iter, resp_rule, lost_rule })
}

fn cleanup_portal_rules(conn: &Connection, resp_rule: MatchRule<'static>, lost_rule: MatchRule<'static>) {
    if let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(conn) {
        let _ = dbus.remove_match_rule(resp_rule);
        let _ = dbus.remove_match_rule(lost_rule);
    }
}

fn wait_portal_response(
    conn: &Connection,
    owner: &str,
    watcher: PortalWatcher,
    request_path: &OwnedObjectPath,
    timeout: Duration,
) -> Result<(u32, HashMap<String, OwnedValue>), String> {
    if let Ok(dbus) = zbus::blocking::fdo::DBusProxy::new(conn) {
        if let Ok(bus_name) = zbus::names::BusName::try_from(PORTAL_BUS) {
            let current = dbus.get_name_owner(bus_name).ok().map(|o| o.to_string());
            if current.as_deref() != Some(owner) {
                drop(watcher.iter);
                cleanup_portal_rules(conn, watcher.resp_rule, watcher.lost_rule);
                return Err("XDG Print Portal disconnected before responding".to_string());
            }
        }
    }

    let PortalWatcher { iter, resp_rule, lost_rule } = watcher;
    let owner_owned = owner.to_string();
    let req_str = request_path.as_str().to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::Builder::new()
        .name("portal-print-wait".into())
        .spawn(move || {
            for msg in iter {
                let msg = match msg {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = tx.send(Err(format!("D-Bus portal signal error: {e}")));
                        return;
                    }
                };
                if is_portal_lost(&msg, &owner_owned) {
                    let _ = tx.send(Err("XDG Print Portal exited before responding".to_string()));
                    return;
                }
                let hdr = msg.header();
                if hdr.message_type() == Type::Signal
                    && hdr.sender().is_some_and(|s| s.as_str() == owner_owned)
                    && hdr.interface().is_some_and(|i| i.as_str() == PORTAL_REQUEST_IFACE)
                    && hdr.member().is_some_and(|m| m.as_str() == "Response")
                    && hdr.path().is_some_and(|p| p.as_str() == req_str)
                {
                    let parsed = msg
                        .body()
                        .deserialize::<(u32, HashMap<String, OwnedValue>)>()
                        .map_err(|e| format!("Invalid portal response payload: {e}"));
                    let _ = tx.send(parsed);
                    return;
                }
            }
            let _ = tx.send(Err("XDG Print Portal connection closed before responding".to_string()));
        })
        .map_err(|e| format!("Failed to start portal wait thread: {e}"))?;

    match rx.recv_timeout(timeout) {
        Ok(res) => {
            cleanup_portal_rules(conn, resp_rule, lost_rule);
            let _ = handle.join();
            res
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            let _ = conn.call_method(Some(PORTAL_BUS), request_path.as_str(), Some(PORTAL_REQUEST_IFACE), "Close", &());
            let _ = conn.clone().graceful_shutdown();
            let _ = handle.join();
            Err("XDG Print Portal timed out waiting for response".to_string())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let _ = conn.clone().graceful_shutdown();
            let _ = handle.join();
            Err("XDG Print Portal listener stopped before responding".to_string())
        }
    }
}

fn portal_prepare_print(conn: &Connection, owner: &str, title: &str, setup: &mut Setup) -> Result<Option<u32>, PortalOutcome> {
    let token = next_handle_token();
    let watcher = subscribe_portal_signals(conn, owner, &token).map_err(|_| PortalOutcome::Unavailable)?;
    let settings: HashMap<&str, Value<'_>> = HashMap::new();
    let page_setup = setup.to_portal_page_setup();
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(token.as_str()));
    options.insert("modal", Value::from(true));

    let reply = match conn.call_method(Some(PORTAL_BUS), PORTAL_PATH, Some(PORTAL_PRINT_IFACE), "PreparePrint", &("", title, settings, page_setup, options)) {
        Ok(r) => r,
        Err(e) if is_portal_missing_error(&e) => {
            let PortalWatcher { iter, resp_rule, lost_rule } = watcher;
            drop(iter);
            cleanup_portal_rules(conn, resp_rule, lost_rule);
            return Err(PortalOutcome::Unavailable);
        }
        Err(e) => {
            let PortalWatcher { iter, resp_rule, lost_rule } = watcher;
            drop(iter);
            cleanup_portal_rules(conn, resp_rule, lost_rule);
            return Err(PortalOutcome::Failed(format!("XDG Print Portal PreparePrint failed: {e}")));
        }
    };
    let req_path: OwnedObjectPath = match reply.body().deserialize() {
        Ok(p) => p,
        Err(e) => {
            let PortalWatcher { iter, resp_rule, lost_rule } = watcher;
            drop(iter);
            cleanup_portal_rules(conn, resp_rule, lost_rule);
            return Err(PortalOutcome::Failed(format!("Invalid PreparePrint response path: {e}")));
        }
    };

    let (code, results) = wait_portal_response(conn, owner, watcher, &req_path, PORTAL_WAIT_TIMEOUT).map_err(PortalOutcome::Failed)?;
    match code {
        0 => {
            if let Some(ps_val) = results.get("page-setup") {
                if let Ok(ps_map) = HashMap::<String, OwnedValue>::try_from(ps_val.try_clone().map_err(|e| PortalOutcome::Failed(e.to_string()))?) {
                    setup.update_from_portal(&ps_map);
                }
            }
            let print_token = results.get("token").and_then(|v| u32::try_from(v).ok());
            Ok(print_token)
        }
        1 => Err(PortalOutcome::Cancelled),
        other => Err(PortalOutcome::Failed(format!("XDG Print Portal PreparePrint returned error code {other}"))),
    }
}

fn try_portal_print(title: &str, setup: &mut Setup, pdf_file: std::fs::File) -> PortalOutcome {
    let Some((conn, owner)) = portal_session() else {
        return PortalOutcome::Unavailable;
    };
    let print_token = match portal_prepare_print(&conn, &owner, title, setup) {
        Ok(t) => t,
        Err(outcome) => return outcome,
    };

    let handle_token = next_handle_token();
    let watcher = match subscribe_portal_signals(&conn, &owner, &handle_token) {
        Ok(w) => w,
        Err(e) => return PortalOutcome::Failed(format!("XDG Print Portal subscribe failed: {e}")),
    };
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(handle_token.as_str()));
    options.insert("modal", Value::from(true));
    if let Some(t) = print_token {
        options.insert("token", Value::from(t));
    }
    let fd = OwnedFd::from(std::os::fd::OwnedFd::from(pdf_file));
    let reply = match conn.call_method(Some(PORTAL_BUS), PORTAL_PATH, Some(PORTAL_PRINT_IFACE), "Print", &("", title, fd, options)) {
        Ok(r) => r,
        Err(e) if is_portal_missing_error(&e) => {
            let PortalWatcher { iter, resp_rule, lost_rule } = watcher;
            drop(iter);
            cleanup_portal_rules(&conn, resp_rule, lost_rule);
            return PortalOutcome::Unavailable;
        }
        Err(e) => {
            let PortalWatcher { iter, resp_rule, lost_rule } = watcher;
            drop(iter);
            cleanup_portal_rules(&conn, resp_rule, lost_rule);
            return PortalOutcome::Failed(format!("XDG Print Portal Print failed: {e}"));
        }
    };
    let req_path: OwnedObjectPath = match reply.body().deserialize() {
        Ok(p) => p,
        Err(e) => {
            let PortalWatcher { iter, resp_rule, lost_rule } = watcher;
            drop(iter);
            cleanup_portal_rules(&conn, resp_rule, lost_rule);
            return PortalOutcome::Failed(format!("Invalid Print response path: {e}"));
        }
    };
    match wait_portal_response(&conn, &owner, watcher, &req_path, PORTAL_WAIT_TIMEOUT) {
        Ok((0, _)) => PortalOutcome::Printed,
        Ok((1, _)) => PortalOutcome::Cancelled,
        Ok((other, _)) => PortalOutcome::Failed(format!("XDG Print Portal Print returned error code {other}")),
        Err(e) => PortalOutcome::Failed(e),
    }
}

fn run_lp(title: &str, landscape: bool, file_path: &Path) -> Result<bool, String> {
    let lp = system_lp()?;
    let args = lp_args(title, landscape, file_path);
    let mut cmd = Command::new(lp.path());
    cmd.args(&args).env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    if let Some(root) = LocalPath::judge("/") {
        localfs::set_cwd(&mut cmd, &root);
    }
    let mut child = super::super::unix::pty::spawn_gated(|| cmd.spawn()).map_err(|e| format!("Failed to start lp: {e}"))?;
    let deadline = Instant::now() + LP_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("lp timed out after 30 seconds".to_string());
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(format!("lp wait failed: {e}")),
        }
    };
    if status.success() {
        return Ok(true);
    }
    let mut err_buf = Vec::new();
    if let Some(stderr) = child.stderr.take() {
        let _ = stderr.take(512).read_to_end(&mut err_buf);
    }
    let msg = String::from_utf8_lossy(&err_buf).trim().to_string();
    if msg.is_empty() {
        Err(format!("lp exited with {status}"))
    } else {
        Err(format!("lp failed ({status}): {msg}"))
    }
}

/// Shell > Page Setup... queries XDG Print Portal `PreparePrint` when available.
pub fn page_setup(_owner: isize, setup: &mut Setup) {
    let Some((conn, owner)) = portal_session() else { return };
    let _ = portal_prepare_print(&conn, &owner, "Page Setup", setup);
}

/// Submits pre-rendered PDF bytes to XDG Print Portal, falling back to `/usr/bin/lp`.
pub fn print_pdf(title: &str, setup: &mut Setup, pdf_bytes: &[u8]) -> Result<bool, String> {
    if !pdf_bytes.starts_with(b"%PDF-") {
        return Err("Invalid PDF document".to_string());
    }
    let temp = TempPdf::create(pdf_bytes)?;
    let ro_file = temp.open_read_only()?;
    match try_portal_print(title, setup, ro_file) {
        PortalOutcome::Printed => Ok(true),
        PortalOutcome::Cancelled => Ok(false),
        PortalOutcome::Failed(e) => Err(e),
        PortalOutcome::Unavailable => run_lp(title, setup.landscape, temp.path.path()),
    }
}

/// Renders rows to PDF 1.4 and submits to XDG Print Portal, falling back to `/usr/bin/lp`.
#[allow(clippy::too_many_arguments)]
pub fn print(_owner: isize, setup: &mut Setup, title: &str, rows: &mut [Row], black_and_white: &mut bool, cols: usize, _family: &str, size_pt: f32) -> Result<bool, String> {
    if *black_and_white {
        crate::print::black_and_white(rows);
    }
    let pdf_bytes = render_pdf(title, rows, cols, size_pt, setup);
    print_pdf(title, setup, &pdf_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::vte::ansi::Rgb;
    use crate::styled_copy::Run;

    fn make_row(text: &str, fg: Rgb, bg: Rgb, bold: bool, italic: bool, underline: bool) -> Row {
        Row {
            runs: vec![Run { text: text.to_string(), fg, bg, bold, italic, underline, link: None, default_bg: false }],
            hard_end: true,
        }
    }

    #[test]
    fn print_pdf_rejects_non_pdf_bytes() {
        let mut setup = Setup::default();
        let err = print_pdf("Web Page", &mut setup, b"not a pdf").unwrap_err();
        assert_eq!(err, "Invalid PDF document");
    }

    #[test]
    fn setup_defaults_and_landscape_swap() {
        let mut s = Setup::default();
        assert_eq!(s.width_pt, 612.0);
        assert_eq!(s.height_pt, 792.0);
        assert_eq!(s.left, 36.0);
        assert_eq!(s.right, 36.0);
        assert_eq!(s.top, 36.0);
        assert_eq!(s.bottom, 36.0);
        assert!(!s.landscape);
        assert_eq!(s.printable_size(), (540.0, 720.0));

        s.landscape = true;
        assert_eq!(s.effective_size(), (792.0, 612.0));
        assert_eq!(s.printable_size(), (720.0, 540.0));
    }

    #[test]
    fn pdf_structure_and_exact_xref_offsets() {
        let rows = vec![make_row("hello", Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 255, g: 255, b: 255 }, false, false, false)];
        let bytes = render_pdf("My (Title)\\", &rows, 80, 12.0, &Setup::default());
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("%PDF-1.4\n"), "header");
        assert!(text.ends_with("%%EOF\n"), "EOF");
        assert!(text.contains("/BaseFont /Courier "), "F1 Courier");
        assert!(text.contains("/BaseFont /Courier-Bold "), "F2 Bold");
        assert!(text.contains("/BaseFont /Courier-Oblique "), "F3 Oblique");
        assert!(text.contains("/BaseFont /Courier-BoldOblique "), "F4 BoldOblique");
        assert!(text.contains("/Title (My \\(Title\\)\\\\)"), "escaped title in /Info");

        let startxref_pos = bytes
            .windows(b"startxref\n".len())
            .rposition(|w| w == b"startxref\n")
            .expect("startxref");
        let after = std::str::from_utf8(&bytes[startxref_pos + b"startxref\n".len()..]).unwrap();
        let xref_offset: usize = after.lines().next().unwrap().trim().parse().unwrap();
        assert!(bytes[xref_offset..].starts_with(b"xref\n"));

        let xref_section = std::str::from_utf8(&bytes[xref_offset..startxref_pos]).unwrap();
        let mut lines = xref_section.lines();
        assert_eq!(lines.next().unwrap(), "xref");
        let count_line = lines.next().unwrap();
        let count: usize = count_line.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert_eq!(count, 10); // obj 0 + 7 fixed + 1 content + 1 page
        let free_line = lines.next().unwrap();
        assert_eq!(free_line, "0000000000 65535 f ");
        for id in 1..count {
            let entry = lines.next().unwrap();
            assert_eq!(entry.len(), 19, "20-byte entry including newline: {entry:?}");
            let off: usize = entry[..10].parse().unwrap();
            let expected_prefix = format!("{id} 0 obj\n");
            assert!(bytes[off..].starts_with(expected_prefix.as_bytes()), "obj {id} at offset {off}");
        }
    }

    #[test]
    fn pdf_empty_rows_produces_single_blank_page() {
        let bytes = render_pdf("Empty", &[], 80, 12.0, &Setup::default());
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/Count 1 >>"), "1 blank page for empty rows");
        assert!(text.contains("1 1 1 rg 0 0 612.000 792.000 re f"), "white background");
    }

    #[test]
    fn pdf_multipage_count_matches_layout() {
        let setup = Setup::default();
        let rows: Vec<Row> = (0..150).map(|i| make_row(&format!("row {i}"), Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 255, g: 255, b: 255 }, false, false, false)).collect();
        let avail = setup.printable_size();
        let expected_pages = crate::print::layout(rows.len(), 80, (0.6 * 12.0, 1.2 * 12.0), avail).pages.len();
        assert!(expected_pages > 1);
        let bytes = render_pdf("Multi", &rows, 80, 12.0, &setup);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(&format!("/Count {expected_pages} >>")), "page count {expected_pages}");
    }

    #[test]
    fn pdf_wide_rows_scale_down_to_fit() {
        let setup = Setup::default();
        let rows = vec![make_row(&"x".repeat(200), Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 255, g: 255, b: 255 }, false, false, false)];
        let bytes = render_pdf("Wide", &rows, 200, 12.0, &setup);
        let text = String::from_utf8_lossy(&bytes);
        // 200 * (0.6 * 12) = 1440pt on 540pt printable width -> scale = 0.375 -> font_size = 4.500
        assert!(text.contains("/F1 4.500 Tf"), "scaled font size in {text}");
    }

    #[test]
    fn pdf_color_vs_black_and_white_operators() {
        let mut rows = vec![make_row("hi", Rgb { r: 255, g: 0, b: 0 }, Rgb { r: 0, g: 0, b: 255 }, true, true, true)];
        let color_pdf = String::from_utf8_lossy(&render_pdf("Color", &rows, 80, 12.0, &Setup::default())).into_owned();
        assert!(color_pdf.contains("0.0000 0.0000 1.0000 rg "), "blue run background");
        assert!(color_pdf.contains("1.0000 0.0000 0.0000 rg BT /F4 "), "red bold-italic text");
        assert!(color_pdf.contains("1.0000 0.0000 0.0000 RG "), "underline stroke");

        crate::print::black_and_white(&mut rows);
        let bw_pdf = String::from_utf8_lossy(&render_pdf("BW", &rows, 80, 12.0, &Setup::default())).into_owned();
        assert!(!bw_pdf.contains("0.0000 0.0000 1.0000 rg"), "no colored bg rect in B&W");
        assert!(bw_pdf.contains("0.0000 0.0000 0.0000 rg BT /F4 "), "black text in B&W");
    }

    #[test]
    fn pdf_escapes_specials_and_maps_non_winansi() {
        let escaped = pdf_escape_string("a(b)\\c\n\r\u{0007}\u{20AC}\u{4E2D}");
        assert_eq!(escaped, "a\\(b\\)\\\\c\\200?");
    }

    #[test]
    fn lp_title_sanitization_and_args() {
        assert_eq!(sanitize_title("\x1b[31m--bad\n\rtitle\x00"), "[31m--badtitle");
        assert_eq!(sanitize_title("---evil"), "evil");
        assert_eq!(sanitize_title("- --evil"), "evil");
        assert_eq!(sanitize_title("  - --  foo  "), "foo");
        assert_eq!(sanitize_title("\n\r---"), "Termurion");
        let long = "a".repeat(200);
        assert_eq!(sanitize_title(&long).len(), MAX_TITLE_LEN);

        let args = lp_args("-oEvil\n", true, Path::new("/tmp/-file.pdf"));
        let strs: Vec<String> = args.iter().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(strs, vec!["-t", "oEvil", "-o", "orientation-requested=4", "--", "/tmp/-file.pdf"]);
    }

    #[test]
    fn portal_predicted_request_path_and_non_finite_bounds() {
        assert_eq!(
            predicted_request_path(":1.42", "termurion_print_9_1"),
            "/org/freedesktop/portal/desktop/request/1_42/termurion_print_9_1"
        );
        assert_eq!(
            predicted_request_path(":1.2.3", "tok"),
            "/org/freedesktop/portal/desktop/request/1_2_3/tok"
        );

        let mut s = Setup {
            width_pt: f32::NAN,
            height_pt: f32::INFINITY,
            landscape: false,
            left: f32::NEG_INFINITY,
            right: f32::NAN,
            top: f32::INFINITY,
            bottom: -10.0,
        };
        assert_eq!(s.effective_size(), (LETTER_WIDTH_PT, LETTER_HEIGHT_PT));
        assert_eq!(s.printable_size(), (540.0, 720.0));

        let mut map = HashMap::new();
        map.insert("Width".to_string(), OwnedValue::try_from(Value::from(1e300_f64)).unwrap());
        map.insert("Height".to_string(), OwnedValue::try_from(Value::from(f64::NAN)).unwrap());
        map.insert("MarginLeft".to_string(), OwnedValue::try_from(Value::from(1e300_f64)).unwrap());
        s.update_from_portal(&map);
        assert!(s.effective_size().0.is_finite() && s.effective_size().1.is_finite());

        let rows = vec![make_row("hi", Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 255, g: 255, b: 255 }, false, false, false)];
        let bytes = render_pdf("NonFinite", &rows, 80, f32::NAN, &s);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("%PDF-1.4\n"));
        assert!(!text.contains("NaN") && !text.contains("inf"));
    }

    #[test]
    fn zero_gtk_dependency_in_linux_print() {
        let src = include_str!("print.rs");
        let code_only: String = src.split("#[cfg(test)]").next().unwrap_or(src).to_lowercase();
        assert!(!code_only.contains("gtk"), "linux print must not reference gtk");
        assert!(!code_only.contains("gdk"), "linux print must not reference gdk");
    }
}
