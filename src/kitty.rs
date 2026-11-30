//! The kitty graphics protocol: `ESC _ G <keys> ; <base64 payload> ESC \`. iTerm2 carries
//! transmit, display, delete, and query (animation is answered but not run); so does Termurion.

use std::collections::HashMap;

use crate::screen::Screen;

/// A parsed command: its keys (one letter each) and its payload (still base64).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    pub keys: HashMap<char, String>,
    pub payload: Vec<u8>,
}

impl Command {
    pub fn char(&self, k: char, default: char) -> char {
        self.keys.get(&k).and_then(|v| v.chars().next()).unwrap_or(default)
    }

    pub fn num(&self, k: char) -> Option<u32> {
        self.keys.get(&k).and_then(|v| v.parse().ok())
    }
}

/// Kitty image data kept at most (iTerm2's cache budget); the oldest goes first.
pub const BUDGET: usize = 320 << 20;

/// Stored kitty images and a transfer in progress.
#[derive(Clone, Debug, Default)]
pub struct Kitty {
    /// By kitty image id: the decoded picture (width, height, RGBA) and when it came.
    pub images: HashMap<u32, (u32, u32, std::sync::Arc<Vec<u8>>, u64)>,
    /// Image number (I) to the id Termurion gave it.
    pub numbers: HashMap<u32, u32>,
    /// Placements: kitty image id, placement id, and the image store id showing it.
    pub placements: Vec<(u32, u32, u32)>,
    /// The first chunk's command and the payload so far, while `m=1` chunks arrive.
    pub pending: Option<Command>,
    next_id: u32,
    arrivals: u64,
}

pub fn parse(body: &[u8]) -> Result<Command, String> {
    let text = String::from_utf8_lossy(body);
    let (keys, payload) = text.split_once(';').unwrap_or((&text, ""));
    let mut cmd = Command { keys: HashMap::new(), payload: payload.as_bytes().to_vec() };
    for part in keys.split(',').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').ok_or_else(|| format!("Bad key {part:?}"))?;
        let mut chars = k.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => {
                cmd.keys.insert(c, v.to_string());
            }
            _ => return Err(format!("Bad key {k:?}")),
        }
    }
    Ok(cmd)
}

/// Pixels a kitty image may have on a side.
const MAX_SIDE: u32 = crate::images::MAX_SIDE;
/// A file or inflated payload may be at most this large.
const MAX_BYTES: u64 = 400 << 20;

fn base64_lenient(data: &[u8]) -> Option<Vec<u8>> {
    use base64::Engine;
    let compact: Vec<u8> = data.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .ok()
        .or_else(|| base64::engine::general_purpose::STANDARD_NO_PAD.decode(compact.strip_suffix(b"=").unwrap_or(&compact)).ok())
}

/// Every refusal of a file gets this one answer, so answers never tell whether a file
/// exists.
fn bad_file() -> String {
    "EBADF:Failed to read image file".into()
}

/// Folders t=f never reads from, with everything inside them, as lowercase components from the
/// root (iTerm2's list, `KittyImageController.swift`). The Linux system trees (/proc, /sys, /dev)
/// (and /root, /run) are Termurion's own addition for the same reason; /System and the keychains are the Mac's.
#[cfg(unix)]
const DENIED_TREES: &[&[&str]] = &[
    &["dev"],
    &["etc"],
    &["var", "db"],
    &["var", "root"],
    #[cfg(target_os = "linux")]
    &["proc"],
    #[cfg(target_os = "linux")]
    &["sys"],
    // Linux's counterparts of /var/root and /var/db: root's home and the runtime secrets (not /run/media, below).
    #[cfg(target_os = "linux")]
    &["root"],
    #[cfg(target_os = "linux")]
    &["run"],
    #[cfg(target_os = "macos")]
    &["system"],
    #[cfg(target_os = "macos")]
    &["library", "keychains"],
];

/// Whether a t=f path, already resolved, lies in a system folder that is never read. Compares
/// whole components, ignoring case and "." (a Mac's disk is case-blind), and reads /private/etc,
/// /private/var and /private/tmp as /etc, /var and /tmp, which are links to them. Any .ssh folder
/// is refused too. Windows has its own rules, below.
#[cfg(unix)]
fn denied_path(path: &std::path::Path) -> bool {
    use std::path::Component;
    // Only for a path that is already resolved: this drops ".." instead of following it, so a caller
    // that skipped the canonical path would be told "/tmp/../etc" is "/tmp/etc".
    debug_assert!(!path.components().any(|c| c == Component::ParentDir), "denied_path wants a resolved path");
    let mut parts: Vec<String> = path.components().filter_map(|c| if let Component::Normal(n) = c { Some(n.to_string_lossy().to_lowercase()) } else { None }).collect();
    if parts.len() > 1 && parts[0] == "private" && matches!(parts[1].as_str(), "etc" | "var" | "tmp") {
        parts.remove(0);
    }
    // /run holds secrets, but removable drives mount under /run/media/<user>/ and may show pictures.
    let removable_drive = parts.len() > 2 && parts[0] == "run" && parts[1] == "media";
    (DENIED_TREES.iter().any(|t| parts.len() >= t.len() && parts.iter().zip(t.iter()).all(|(a, b)| a == b)) && !removable_drive) || parts.iter().any(|p| p == ".ssh")
}

/// Whether `path` is the Windows config folder (`<SystemRoot>\System32\config`, where the SAM and
/// SECURITY hives live) or inside it. Plain text compare, so it runs the same on every OS: slashes
/// either way, a `\\?\` prefix, case and a trailing slash do not matter.
#[cfg(any(windows, test))]
fn in_windows_config(path: &str, system_root: &str) -> bool {
    let plain = |t: &str| t.replace('/', "\\").trim_start_matches("\\\\?\\").trim_end_matches('\\').to_lowercase();
    let folder = format!("{}\\system32\\config", plain(system_root));
    let p = plain(path);
    p == folder || p.strip_prefix(&folder).is_some_and(|rest| rest.starts_with('\\'))
}

/// Whether any component of a Windows-style path is `.ssh` (iTerm2 refuses it on every OS).
#[cfg(any(windows, test))]
fn has_ssh_component(path: &str) -> bool {
    path.split(['/', '\\']).any(|c| c.eq_ignore_ascii_case(".ssh"))
}

#[cfg(windows)]
fn denied_path(path: &std::path::Path) -> bool {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let text = path.to_string_lossy();
    in_windows_config(&text, &root) || has_ssh_component(&text)
}

/// The bytes of an open file, at most `cap`: one more byte than that means it is too long, and
/// nothing is returned.
fn read_capped(f: impl std::io::Read, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    f.take(cap.saturating_add(1)).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

/// The path an open file really is, where the system can say (a swapped folder cannot fool it).
#[cfg(target_os = "linux")]
fn opened_path(f: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    crate::localfs::read_link(&crate::localfs::LocalPath::judge(format!("/proc/self/fd/{}", f.as_raw_fd()))?)
}

#[cfg(target_os = "macos")]
fn opened_path(f: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::{fd::AsRawFd, unix::ffi::OsStrExt};
    let mut buf = [0u8; libc::PATH_MAX as usize];
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } != 0 {
        return None;
    }
    let len = buf.iter().position(|b| *b == 0)?;
    Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

#[cfg(windows)]
fn opened_path(f: &std::fs::File) -> Option<std::path::PathBuf> {
    crate::localfs::final_path(f)
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn opened_path(_: &std::fs::File) -> Option<std::path::PathBuf> {
    None
}

/// What an opened handle's own path must satisfy.
enum Rule<'a> {
    /// Not in a system folder.
    System,
    /// Inside this (canonical) temp folder, named with kitty's marker.
    Temporary(&'a std::path::Path),
}

/// Whether the path an open file reports passes `rule`. None (the system cannot say) fails.
fn handle_allowed(opened: Option<&std::path::Path>, rule: &Rule) -> bool {
    let Some(path) = opened else { return false };
    match rule {
        Rule::System => !denied_path(path),
        Rule::Temporary(tmp) => path.starts_with(tmp) && path.file_name().is_some_and(|n| n.to_string_lossy().contains("tty-graphics-protocol")),
    }
}

/// Opens a judged file once and reads that handle: it must be a regular file no larger than
/// `MAX_BYTES` (asked of the handle, not the name), the read stops at `MAX_BYTES`, and for a file
/// the handle's own path is checked again (a temporary file must still be in the temp folder, named with the marker; a handle that cannot name its path is refused), so a folder swapped for a link
/// after the name was checked still cannot reach a system folder. Never waits on a pipe.
fn read_open(path: &crate::localfs::LocalPath, rule: &Rule) -> Option<Vec<u8>> {
    let file = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            crate::localfs::open_custom(path, |o| {
                o.read(true).custom_flags(libc::O_NONBLOCK);
            })
        }
        #[cfg(not(unix))]
        {
            crate::localfs::open(path)
        }
    }
    .ok()?;
    let meta = crate::localfs::file_stat(&file).ok()?;
    if !meta.is_file || meta.len > MAX_BYTES {
        return None;
    }
    if !handle_allowed(opened_path(&file).as_deref(), rule) {
        return None;
    }
    read_capped(file, MAX_BYTES)
}

/// A file a program asked Termurion to read: only a regular local file (no share, device, or
/// folder); a temporary file (`t=t`) only in the temp folder with kitty's marker in its
/// name, deleted after reading.
fn read_file(raw: &[u8], temporary: bool) -> Option<Vec<u8>> {
    let path = std::str::from_utf8(raw).ok()?;
    // The one judge (network and device paths, mapped and SUBST drives, links to shares).
    let path = crate::localfs::LocalPath::judge(path)?;
    let meta = crate::localfs::stat(&path).ok()?;
    if !meta.is_file || meta.len > MAX_BYTES {
        return None;
    }
    if temporary {
        let tmp = crate::localfs::canonicalize(&crate::localfs::LocalPath::judge(std::env::temp_dir())?)?;
        let real = crate::localfs::canonicalize(&path)?;
        let named = real.path().file_name()?.to_string_lossy().contains("tty-graphics-protocol");
        if !real.path().starts_with(tmp.path()) || !named {
            return None;
        }
        let bytes = read_open(&real, &Rule::Temporary(tmp.path()));
        let _ = crate::localfs::remove_file(&real);
        return bytes;
    }
    // Resolved first, so a link into a system folder is refused as the folder is.
    let real = crate::localfs::canonicalize(&path)?;
    if denied_path(real.path()) {
        return None;
    }
    read_open(&real, &Rule::System)
}

/// The picture a transmit or query carries: width, height, RGBA.
fn decode_data(cmd: &Command) -> Result<(u32, u32, Vec<u8>), String> {
    // A file that is read but is not a picture gets the same answer as one that cannot be read.
    let from_file = matches!(cmd.char('t', 'd'), 'f' | 't');
    decode_payload(cmd).map_err(|e| if from_file { bad_file() } else { e })
}

fn decode_payload(cmd: &Command) -> Result<(u32, u32, Vec<u8>), String> {
    let raw = base64_lenient(&cmd.payload).ok_or("EINVAL:The payload is not base64")?;
    let bytes = match cmd.char('t', 'd') {
        'd' => raw,
        m @ ('f' | 't') => read_file(&raw, m == 't').ok_or_else(bad_file)?,
        's' => return Err("EINVAL:Shared memory is not supported".into()),
        _ => return Err("EINVAL:Unknown transmission medium".into()),
    };
    let bytes = if cmd.char('o', ' ') == 'z' {
        use std::io::Read;
        let mut out = Vec::new();
        flate2::read::ZlibDecoder::new(bytes.as_slice()).take(MAX_BYTES).read_to_end(&mut out).map_err(|_| "EINVAL:The zlib data is bad")?;
        out
    } else {
        bytes
    };
    match cmd.num('f').unwrap_or(32) {
        100 => {
            // Fixed string so decoder errors from untrusted bytes never echo to PTY input.
            let d = crate::images::decode(&bytes).map_err(|_| "EBADPNG:Failed to decode image")?;
            let f = d.frames.into_iter().next().ok_or("EBADPNG:No frames")?;
            Ok((d.width, d.height, std::sync::Arc::try_unwrap(f.rgba).unwrap_or_else(|a| (*a).clone())))
        }
        bpp @ (24 | 32) => {
            let (w, h) = (cmd.num('s').unwrap_or(0), cmd.num('v').unwrap_or(0));
            if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
                return Err("EINVAL:Bad image size".into());
            }
            let px = (bpp / 8) as usize;
            if bytes.len() != w as usize * h as usize * px {
                return Err("EINVAL:The data does not match the image size".into());
            }
            let rgba = if px == 4 { bytes } else { bytes.as_chunks::<3>().0.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect() };
            Ok((w, h, rgba))
        }
        _ => Err("EINVAL:Unknown format".into()),
    }
}

impl Screen {
    /// Runs one kitty graphics command (the APC body after `G`); any reply goes to the
    /// program through `feed`'s reply.
    pub fn kitty(&mut self, body: &[u8]) {
        let Ok(cmd) = parse(body) else { return };
        // Chunks: the first carries the keys; later ones add payload until m=0.
        let more = cmd.num('m') == Some(1);
        let cmd = match self.kitty.pending.take() {
            Some(mut first) => {
                first.payload.extend_from_slice(&cmd.payload);
                if first.payload.len() > self.limits.transfer {
                    return;
                }
                if more {
                    self.kitty.pending = Some(first);
                    return;
                }
                first
            }
            None if more => {
                if cmd.payload.len() <= self.limits.transfer {
                    self.kitty.pending = Some(cmd);
                }
                return;
            }
            None => cmd,
        };
        let result = match cmd.char('a', 't') {
            'q' => decode_data(&cmd).map(|_| ()),
            a @ ('t' | 'T') => match decode_data(&cmd) {
                Err(e) => Err(e),
                Ok(pic) => {
                    let id = self.kitty_store(&cmd, pic);
                    if a == 'T' { self.kitty_display(id, &cmd) } else { Ok(()) }
                }
            },
            'p' => match self.kitty_id(&cmd) {
                Some(id) if self.kitty.images.contains_key(&id) => self.kitty_display(id, &cmd),
                _ => Err("ENOENT:No such image".into()),
            },
            'd' => {
                self.kitty_delete(&cmd);
                return;
            }
            'a' | 'f' | 'c' => Ok(()),
            _ => Err("EINVAL:Unknown action".into()),
        };
        self.kitty_reply(&cmd, result);
    }

    fn kitty_id(&self, cmd: &Command) -> Option<u32> {
        cmd.num('i').or_else(|| cmd.num('I').and_then(|n| self.kitty.numbers.get(&n).copied()))
    }

    /// Keeps a transmitted picture under its id (a new one for an image number), dropping
    /// the oldest pictures past the budget.
    fn kitty_store(&mut self, cmd: &Command, (w, h, px): (u32, u32, Vec<u8>)) -> u32 {
        let k = &mut self.kitty;
        let id = match (cmd.num('i'), cmd.num('I')) {
            (Some(i), _) => i,
            (None, Some(n)) => {
                k.next_id = k.next_id.wrapping_add(1).max(1 << 31);
                k.numbers.insert(n, k.next_id);
                k.next_id
            }
            (None, None) => {
                k.next_id = k.next_id.wrapping_add(1).max(1 << 31);
                k.next_id
            }
        };
        k.arrivals += 1;
        k.images.insert(id, (w, h, std::sync::Arc::new(px), k.arrivals));
        while k.images.values().map(|i| i.2.len()).sum::<usize>() > BUDGET {
            let Some(oldest) = k.images.iter().min_by_key(|(_, i)| i.3).map(|(id, _)| *id) else { break };
            k.images.remove(&oldest);
        }
        id
    }

    /// Shows a stored picture at the cursor: its source rectangle (x, y, w, h), in `c`
    /// columns and `r` rows when given; `C=1` leaves the cursor where it is.
    fn kitty_display(&mut self, id: u32, cmd: &Command) -> Result<(), String> {
        use alacritty_terminal::grid::Dimensions;
        use crate::images::{Dim, Frame, Image};
        let (w, h, px, _) = self.kitty.images.get(&id).cloned().ok_or("ENOENT:No such image")?;
        let x = cmd.num('x').unwrap_or(0).min(w.saturating_sub(1));
        let y = cmd.num('y').unwrap_or(0).min(h.saturating_sub(1));
        let sw = cmd.num('w').filter(|v| *v > 0).unwrap_or(w - x).min(w - x);
        let sh = cmd.num('h').filter(|v| *v > 0).unwrap_or(h - y).min(h - y);
        let (pixels, pw, ph) = if (x, y, sw, sh) == (0, 0, w, h) {
            (px, w, h)
        } else {
            let mut out = Vec::with_capacity((sw * sh * 4) as usize);
            for row in y..y + sh {
                let start = ((row * w + x) * 4) as usize;
                out.extend_from_slice(&px[start..start + (sw * 4) as usize]);
            }
            (std::sync::Arc::new(out), sw, sh)
        };
        let (cols, rows) = (cmd.num('c'), cmd.num('r'));
        let (cw, ch) = self.cell_px();
        let grid = (self.term().columns(), self.term().screen_lines());
        let col = self.term().grid().cursor.point.column.0;
        let dim = |v: Option<u32>| v.filter(|n| *n > 0).map_or(Dim::Auto, Dim::Cells);
        let keep = cols.is_none() || rows.is_none();
        let (c, r) = crate::images::size_in_cells((pw, ph), dim(cols), dim(rows), keep, (cw as f32, ch as f32), grid, col);
        let image = Image { width_px: pw, height_px: ph, cols: c, rows: r, frames: vec![Frame { rgba: pixels, delay_ms: 0 }], broken: false, keep_aspect: keep, uid: 0, filename: None, paused: None };
        let store_id = self.place_image(image, cmd.num('C') != Some(1));
        self.kitty.placements.push((id, cmd.num('p').unwrap_or(0), store_id));
        Ok(())
    }

    /// Removes placements from the screen, chosen by `d` (upper and lower case alike, as in
    /// iTerm2).
    fn kitty_delete(&mut self, cmd: &Command) {
        use alacritty_terminal::grid::Dimensions;
        use alacritty_terminal::index::{Column, Line};
        let which = cmd.char('d', 'a').to_ascii_lowercase();
        let id = self.kitty_id(cmd);
        let placements = self.kitty.placements.clone();
        let by = |f: &dyn Fn(&(u32, u32, u32)) -> bool| placements.iter().filter(|p| f(p)).map(|p| p.2).collect::<Vec<u32>>();
        // The store ids showing at a cell (1-based column and row on screen).
        let at = |s: &Screen, x: u32, y: u32| -> Vec<u32> {
            let g = s.term().grid();
                if x == 0 || y == 0 || y as usize > g.screen_lines() || x as usize > g.columns() {
                return Vec::new();
            }
            let (l, c) = (y as i32 - 1, x as usize);
            g[Line(l)][Column(c - 1)].image().map(|t| t.image).into_iter().collect()
        };
        let cursor = self.term().grid().cursor.point;
        let gone: Vec<u32> = match which {
            'a' => by(&|_| true),
            'i' | 'n' => {
                let p = cmd.num('p');
                by(&|pl| Some(pl.0) == id && p.is_none_or(|p| p == pl.1))
            }
            'r' => {
                let (lo, hi) = (cmd.num('x').unwrap_or(0), cmd.num('y').unwrap_or(0));
                by(&|pl| (lo..=hi).contains(&pl.0))
            }
            'c' => at(self, cursor.column.0 as u32 + 1, cursor.line.0.max(0) as u32 + 1),
            'p' | 'q' => at(self, cmd.num('x').unwrap_or(0), cmd.num('y').unwrap_or(0)),
            'x' | 'y' => {
                let n = if which == 'x' { cmd.num('x') } else { cmd.num('y') }.unwrap_or(0);
                let g = self.term().grid();
                let mut ids = Vec::new();
                let bound = if which == 'x' { g.columns() } else { g.screen_lines() };
                if n > 0 && n as usize <= bound {
                    let cells: Vec<(i32, usize)> = if which == 'x' {
                        (0..g.screen_lines() as i32).map(|l| (l, n as usize - 1)).collect()
                    } else {
                        (0..g.columns()).map(|c| (n as i32 - 1, c)).collect()
                    };
                    for (l, c) in cells {
                        if l < g.screen_lines() as i32 && c < g.columns() {
                            ids.extend(g[Line(l)][Column(c)].image().map(|t| t.image));
                        }
                    }
                }
                ids
            }
            _ => Vec::new(),
        };
        if gone.is_empty() {
            return;
        }
        let grid = self.term_mut().grid_mut();
        let top = -(grid.history_size() as i32);
        for l in top..grid.screen_lines() as i32 {
            for c in 0..grid.columns() {
                let cell = &mut grid[Line(l)][Column(c)];
                if cell.image().is_some_and(|t| gone.contains(&t.image)) {
                    cell.set_image(None);
                }
            }
        }
        self.kitty.placements.retain(|p| !gone.contains(&p.2));
    }

    fn kitty_reply(&mut self, cmd: &Command, result: Result<(), String>) {
        let quiet = cmd.num('q').unwrap_or(0);
        let (i, n) = (cmd.num('i'), cmd.num('I'));
        if i.is_none() && n.is_none() {
            return;
        }
        let text = match result {
            Ok(()) if quiet >= 1 => return,
            Err(_) if quiet >= 2 => return,
            Ok(()) => "OK".to_string(),
            Err(e) => e,
        };
        let mut head = Vec::new();
        if let Some(i) = i.or_else(|| n.and_then(|n| self.kitty.numbers.get(&n).copied())) {
            head.push(format!("i={i}"));
        }
        if let Some(n) = n {
            head.push(format!("I={n}"));
        }
        if let Some(p) = cmd.num('p') {
            head.push(format!("p={p}"));
        }
        self.replies.extend_from_slice(format!("\x1b_G{};{text}\x1b\\", head.join(",")).as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;
    use alacritty_terminal::index::{Column, Line};
    use base64::Engine;

    fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    fn send(s: &mut Screen, keys: &str, data: &[u8]) -> String {
        String::from_utf8(s.feed(format!("\x1b_G{keys};{}\x1b\\", b64(data)).as_bytes())).unwrap()
    }

    #[test]
    fn kitty_keys_parse() {
        let c = parse(b"a=T,f=100,i=5,q=2;AAAA").unwrap();
        assert_eq!((c.char('a', 't'), c.num('f'), c.num('i'), c.num('q')), ('T', Some(100), Some(5), Some(2)));
        assert_eq!(c.payload, b"AAAA");
        assert_eq!(parse(b"i=1").unwrap().payload, b"");
        assert!(parse(b"a").is_err());
    }

    #[test]
    fn transmit_and_display_places_tiles() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(1, 1);
        let reply = send(&mut s, "a=T,f=24,s=2,v=1,i=3", &[255, 0, 0, 0, 0, 255]);
        assert_eq!(reply, "\x1b_Gi=3;OK\x1b\\");
        assert!(s.term().grid()[Line(0)][Column(0)].image().is_some());
        assert!(s.term().grid()[Line(0)][Column(1)].image().is_some());
        // Transmit only, then show it with a=p.
        let mut t = Screen::new(20, 6);
        t.set_cell_px(1, 1);
        assert_eq!(send(&mut t, "a=t,f=32,s=1,v=1,i=9", &[1, 2, 3, 4]), "\x1b_Gi=9;OK\x1b\\");
        assert!(t.term().grid()[Line(0)][Column(0)].image().is_none());
        assert_eq!(send(&mut t, "a=p,i=9,c=3,r=2", b""), "\x1b_Gi=9;OK\x1b\\");
        assert!(t.term().grid()[Line(1)][Column(2)].image().is_some());
    }

    #[test]
    fn chunks_and_zlib_assemble() {
        use std::io::Write;
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(&[9, 9, 9, 255]).unwrap();
        let text = b64(&z.finish().unwrap());
        let (a, b) = text.split_at(text.len() / 2);
        let mut s = Screen::new(20, 6);
        let r1 = s.feed(format!("\x1b_Ga=t,f=32,s=1,v=1,o=z,i=4,m=1;{a}\x1b\\").as_bytes());
        assert!(r1.is_empty(), "no answer while chunks come");
        let r2 = String::from_utf8(s.feed(format!("\x1b_Gm=0;{b}\x1b\\").as_bytes())).unwrap();
        assert_eq!(r2, "\x1b_Gi=4;OK\x1b\\");
        assert_eq!(s.kitty.images.get(&4).map(|i| i.2[0]), Some(9));
    }

    #[test]
    fn deletes_by_id() {
        let mut s = Screen::new(20, 6);
        s.set_cell_px(1, 1);
        send(&mut s, "a=T,f=32,s=1,v=1,i=3,q=2", &[1, 2, 3, 4]);
        assert!(s.term().grid()[Line(0)][Column(0)].image().is_some());
        send(&mut s, "a=d,d=i,i=3,q=2", b"");
        assert!(s.term().grid()[Line(0)][Column(0)].image().is_none());
        send(&mut s, "a=T,f=32,s=1,v=1,i=5,q=2", &[1, 2, 3, 4]);
        send(&mut s, "a=d,q=2", b"");
        assert!((0..6).all(|l| (0..20).all(|c| s.term().grid()[Line(l)][Column(c)].image().is_none())));
    }

    #[test]
    fn bad_kitty_commands_reply_errors() {
        let mut s = Screen::new(20, 6);
        assert!(send(&mut s, "a=t,f=24,s=2,v=2,i=4", &[1, 2, 3]).contains("EINVAL"));
        assert!(send(&mut s, "a=t,t=s,i=4", b"/shm").contains("EINVAL"));
        assert!(send(&mut s, "a=t,f=32,s=100000,v=100000,i=4", &[0; 16]).contains("EINVAL"));
        assert!(send(&mut s, "a=p,i=77", b"").contains("ENOENT"));
        assert!(s.feed(b"\x1b_Ga=t,f=32,i=4;!!!\x1b\\").starts_with(b"\x1b_Gi=4;E"));
        assert_eq!(send(&mut s, "a=t,f=24,s=2,v=2", &[1]), "", "no id, no answer");
        let _ = s.feed(b"\x1b_G\x1b\\\x1b_Gzz,,==;\x1b\\");
    }

    #[test]
    fn quiet_levels() {
        let mut s = Screen::new(20, 6);
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=1,q=1", &[1, 2, 3, 4]), "");
        assert!(send(&mut s, "a=t,f=24,s=9,v=9,i=1,q=1", &[1]).contains("EINVAL"));
        assert_eq!(send(&mut s, "a=t,f=24,s=9,v=9,i=1,q=2", &[1]), "");
        assert_eq!(send(&mut s, "a=q,f=32,s=1,v=1,i=31", &[1, 2, 3, 4]), "\x1b_Gi=31;OK\x1b\\");
        assert!(!s.kitty.images.contains_key(&31), "a query stores nothing");
    }

    #[test]
    fn huge_delete_coordinates_are_harmless() {
        let mut s = Screen::new(20, 6);
        for keys in ["a=d,d=y,y=3000000000", "a=d,d=p,x=1,y=2147483649", "a=d,d=x,x=4294967295", "a=d,d=q,x=99,y=99", "a=d,d=c"] {
            send(&mut s, keys, b"");
        }
    }

    #[test]
    fn file_media_refuse_what_they_should() {
        let _td = TempDir::new("t");
        let tmp = _td.to_path_buf();
        let d = tmp.join(format!("termurion-kitty-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let mut s = Screen::new(20, 6);
        let path = |p: &std::path::Path| p.to_string_lossy().into_owned();
        // A folder, a share, and a missing file all get the same answer.
        let folder = send(&mut s, "a=q,t=f,i=1", path(&d).as_bytes());
        let share = send(&mut s, "a=q,t=f,i=1", b"\\\\server\\share\\x.png");
        let missing = send(&mut s, "a=q,t=f,i=1", path(&d.join("none.png")).as_bytes());
        let text = d.join("words.txt");
        std::fs::write(&text, "not an image").unwrap();
        let not_image = send(&mut s, "a=q,t=f,i=1", path(&text).as_bytes());
        assert!(folder.contains("EBADF"), "{folder}");
        assert_eq!(folder, share);
        assert_eq!(folder, missing);
        assert_eq!(folder, not_image, "no answer tells whether a file exists");
        // t=t deletes only temporary files in the temp folder.
        let outside = std::env::current_dir().unwrap().join("tty-graphics-protocol-keep.bin");
        std::fs::write(&outside, [1, 2, 3, 4]).unwrap();
        assert!(send(&mut s, "a=t,t=t,f=32,s=1,v=1,i=2", path(&outside).as_bytes()).contains("EBADF"));
        assert!(outside.exists(), "a file outside the temp folder is never deleted");
        std::fs::remove_file(&outside).unwrap();
        let inside = tmp.join(format!("tty-graphics-protocol-{}.bin", std::process::id()));
        std::fs::write(&inside, [1, 2, 3, 4]).unwrap();
        assert_eq!(send(&mut s, "a=t,t=t,f=32,s=1,v=1,i=2", path(&inside).as_bytes()), "\x1b_Gi=2;OK\x1b\\");
        assert!(!inside.exists());
    }

    #[test]
    fn windows_config_folder_is_refused() {
        let root = "C:\\Windows";
        for p in ["C:\\Windows\\System32\\config", "C:\\Windows\\System32\\config\\SAM", "c:/windows/system32/CONFIG/sam", "\\\\?\\C:\\Windows\\System32\\config\\SYSTEM", "C:\\Windows\\System32\\config\\"] {
            assert!(in_windows_config(p, root), "{p}");
        }
        for p in ["C:\\Windows\\System32\\configs\\x", "C:\\Windows\\System32\\drivers\\x.png", "C:\\Windows\\Web\\x.png", "C:\\Users\\u\\config\\x.png", "D:\\Windows\\System32\\config\\SAM"] {
            assert!(!in_windows_config(p, root), "{p}");
        }
        // A system folder on another drive is that drive's.
        assert!(in_windows_config("D:\\WINNT\\System32\\config\\SAM", "D:\\WINNT"));
    }

    #[test]
    fn ssh_folder_is_refused_on_windows_too() {
        for p in ["C:\\Users\\u\\.ssh\\id_ed25519", "C:\\Users\\u\\.SSH", "\\\\?\\C:\\Users\\u\\.ssh\\x.png", "c:/users/u/.ssh/x.png"] {
            assert!(has_ssh_component(p), "{p}");
        }
        for p in ["C:\\Users\\u\\ssh\\x.png", "C:\\Users\\u\\x.ssh\\y.png", "C:\\Users\\u\\.sshx\\y.png", "C:\\Users\\u\\pic.png"] {
            assert!(!has_ssh_component(p), "{p}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_refuses_a_file_under_ssh() {
        let td = TempDir::new("kitty-ssh");
        let dir = td.to_path_buf().join(".ssh");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("pic.bin");
        std::fs::write(&f, [1, 2, 3, 4]).unwrap();
        assert!(read_file(f.to_string_lossy().as_bytes(), false).is_none());
    }

    #[test]
    fn an_open_file_must_name_itself_and_pass() {
        use std::path::PathBuf;
        let p = |t: &str| Some(PathBuf::from(t));
        let tmp = PathBuf::from("/tmp");
        // A handle that cannot say where it is gets no benefit of the doubt.
        assert!(!handle_allowed(None, &Rule::System));
        assert!(!handle_allowed(None, &Rule::Temporary(&tmp)));
        assert!(handle_allowed(p("/home/u/pic.png").as_deref(), &Rule::System));
        #[cfg(unix)]
        assert!(!handle_allowed(p("/etc/hosts").as_deref(), &Rule::System));
        // A temporary file stays in the temp folder and keeps kitty's marker.
        assert!(handle_allowed(p("/tmp/tty-graphics-protocol-1.png").as_deref(), &Rule::Temporary(&tmp)));
        assert!(!handle_allowed(p("/tmp/pic.png").as_deref(), &Rule::Temporary(&tmp)));
        assert!(!handle_allowed(p("/home/u/tty-graphics-protocol-1.png").as_deref(), &Rule::Temporary(&tmp)));
    }

    #[test]
    fn read_is_capped_at_its_limit() {
        assert_eq!(read_capped(&b"abcd"[..], 4), Some(b"abcd".to_vec()));
        assert_eq!(read_capped(&b"abc"[..], 4), Some(b"abc".to_vec()));
        assert_eq!(read_capped(&b"abcde"[..], 4), None, "one byte past the cap is refused");
        // A source that never ends (a growing file, /dev/zero) stops at the cap instead of filling memory.
        assert_eq!(read_capped(std::io::repeat(0), 1000), None);
    }

    #[cfg(unix)]
    #[test]
    fn open_file_names_its_real_path() {
        let td = TempDir::new("kitty-open");
        let real = std::fs::canonicalize(td.to_path_buf()).unwrap().join("pic.bin");
        std::fs::write(&real, [1]).unwrap();
        let link = real.with_file_name("link.bin");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(opened_path(&std::fs::File::open(&link).unwrap()), Some(real), "a link opens as its target");
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_is_refused_without_waiting() {
        let td = TempDir::new("kitty-fifo");
        let fifo = td.to_path_buf().join("pipe");
        let name = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(read_file(fifo.to_string_lossy().as_bytes(), false).is_none());
    }

    #[test]
    fn file_media_answer_is_one_text() {
        let mut s = Screen::new(20, 6);
        for p in ["/nonexistent/x.png", "/etc/hostname"] {
            assert_eq!(send(&mut s, "a=q,t=f,i=1", p.as_bytes()), "\x1b_Gi=1;EBADF:Failed to read image file\x1b\\");
        }
    }

    #[cfg(unix)]
    #[test]
    fn file_media_refuse_system_folders() {
        use std::path::Path;
        let mut trees = vec!["/etc", "/var/db", "/var/root", "/dev"];
        if cfg!(target_os = "linux") {
            trees.extend(["/proc", "/sys", "/root", "/run"]);
        }
        if cfg!(target_os = "macos") {
            trees.extend(["/System", "/Library/Keychains"]);
        }
        for t in &trees {
            for p in [t.to_string(), format!("{t}/x"), format!("{t}/a/b.png"), format!("{}/x", t.to_uppercase()), format!("{t}//x"), format!("{t}/./x")] {
                assert!(denied_path(Path::new(&p)), "{p}");
            }
        }
        // macOS spells them under /private.
        for p in ["/private/etc/hosts", "/private/var/db/x", "/private/var/root/.zshrc"] {
            assert!(denied_path(Path::new(p)), "{p}");
        }
        // Whole components only, and everything else reads.
        for p in ["/etcetera/x", "/var/dbx/x", "/var/log/x.png", "/var/tmp/x.png", "/devices/x", "/home/u/pic.png", "/tmp/x.png", "/private/tmp/x.png", "/sysroot/x", "/processes/x", "/rootfs/x", "/running/x"] {
            assert!(!denied_path(Path::new(p)), "{p}");
        }
        // .ssh anywhere under a home folder.
        assert!(denied_path(Path::new("/home/u/.ssh/id_ed25519")));
        assert!(denied_path(Path::new("/Users/u/.ssh")));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn run_is_refused_but_removable_drives_are_not() {
        use std::path::Path;
        for p in ["/run", "/run/secrets/key", "/run/user/1000/keyring/x", "/run/x.png", "/run/mediax/x.png", "/run/media"] {
            assert!(denied_path(Path::new(p)), "{p}");
        }
        for p in ["/run/media/u/USB/pic.png", "/run/media/u/USB/.hidden/pic.png"] {
            assert!(!denied_path(Path::new(p)), "{p}");
        }
    }

    #[cfg(all(unix, debug_assertions))]
    #[test]
    #[should_panic(expected = "resolved")]
    fn denied_path_wants_a_resolved_path() {
        denied_path(std::path::Path::new("/tmp/../etc/hosts"));
    }

    #[cfg(unix)]
    #[test]
    fn file_media_read_refuses_real_system_files_and_links_into_them() {
        let td = TempDir::new("kitty-deny");
        let dir = td.to_path_buf();
        let read = |p: &std::path::Path| read_file(p.to_string_lossy().as_bytes(), false);
        let normal = dir.join("pic.bin");
        std::fs::write(&normal, [1, 2, 3, 4]).unwrap();
        assert_eq!(read(&normal), Some(vec![1, 2, 3, 4]), "a normal file still reads");
        for target in ["/etc/hostname", "/etc/passwd", "/proc/self/status", "/proc/version", "/sys/kernel/mm/transparent_hugepage/enabled"] {
            let target = std::path::Path::new(target);
            if !target.is_file() {
                continue;
            }
            assert!(read(target).is_none(), "{target:?}");
            let link = dir.join("link");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).unwrap();
            assert!(read(&link).is_none(), "a link to {target:?}");
        }
        // A link to a folder in /etc, and a path that climbs into it.
        std::os::unix::fs::symlink("/etc", dir.join("etc-link")).unwrap();
        assert!(read(&dir.join("etc-link").join("hostname")).is_none());
        assert!(read(&dir.join("..").join("..").join("..").join("..").join("etc").join("hostname")).is_none());
    }

    #[test]
    fn transfers_stop_at_their_cap() {
        let mut s = Screen::new(20, 6);
        s.limits.transfer = 64;
        let chunk = "A".repeat(40);
        s.feed(format!("\x1b_Ga=t,f=32,s=1,v=1,i=4,m=1;{chunk}\x1b\\").as_bytes());
        s.feed(format!("\x1b_Gm=1;{chunk}\x1b\\").as_bytes());
        assert!(s.kitty.pending.is_none(), "dropped past the cap");
        s.feed(b"\x1b]1337;MultipartFile=inline=1\x07");
        s.inline_answered(true);
        for _ in 0..3 {
            s.feed(format!("\x1b]1337;FilePart={chunk}\x07").as_bytes());
        }
        assert!(s.multipart.is_none());
    }

    #[test]
    fn program_chosen_share_paths_are_never_read() {
        // Every spelling of a share, none probed (a dead address takes about 21 s to answer).
        let t = std::time::Instant::now();
        for p in [r"\\10.255.255.1\x\y", "//10.255.255.1/x", r"\/10.255.255.1/x", r"/\10.255.255.1\x", r"\\?\UNC\10.255.255.1\x"] {
            assert_eq!(read_file(p.as_bytes(), false), None, "{p}");
        }
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "{:?}", t.elapsed());
    }

    #[test]
    fn kitty_replies_never_echo_request_or_error_text() {
        let mut s = Screen::new(20, 6);
        let injected = ";SL=$'\\x2f';cat ${SL}etc${SL}passwd;#";
        let file_err = send(&mut s, "a=t,f=100,t=f,i=1", format!("/tmp/x {injected} z").as_bytes());
        assert_eq!(file_err, "\x1b_Gi=1;EBADF:Failed to read image file\x1b\\");
        let shm_err = send(&mut s, "a=t,f=100,t=s,i=1", format!("x{injected}").as_bytes());
        assert_eq!(shm_err, "\x1b_Gi=1;EINVAL:Shared memory is not supported\x1b\\");
        let missing_err = send(&mut s, "a=p,i=42", b"");
        assert_eq!(missing_err, "\x1b_Gi=42;ENOENT:No such image\x1b\\");
        // Malformed PNG with embedded command-like bytes gets a fixed decode error.
        let bad_png = send(&mut s, "a=t,f=100,i=1", b"\x89PNG\r\n\x1a\n;cmd;#");
        assert_eq!(bad_png, "\x1b_Gi=1;EBADPNG:Failed to decode image\x1b\\");
        // Non-numeric i, I, or p never echo into the reply.
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=x&&cmd,p=bad", &[1, 2, 3, 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,I=x&&cmd,p=bad", &[1, 2, 3, 4]), "");
        assert_eq!(send(&mut s, "a=t,f=32,s=1,v=1,i=7,p=bad", &[1, 2, 3, 4]), "\x1b_Gi=7;OK\x1b\\");
    }
}
