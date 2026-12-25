//! The kitty drag-and-drop protocol (OSC 72), the local tier.
//! Drops: a program registers (`t=a`); the window reports a drag over the pane (`t=m`) and the drop
//! (`t=M`); the program asks for the data (`t=r`), walks a dropped folder by handle (`t=r:Y=`) and
//! ends the drop with a request that names nothing.
//! Drags out: a program opts in (`t=o:x=1`); the window reports the person's drag gesture (`t=o`);
//! the program declares the offer (`t=o:o=`), sends data (`t=p`) and starts it (`t=P:x=-1`); the
//! outcome goes back as `t=e`.
//! Pure but for `local_entry` and `payload_files`, which read the disk through `localfs`: the app
//! hands in cells, pixels and the dropped files and runs the OS drag.
//!
//! Security (B7, P12): the program controls every byte it sends, and the replies reach its
//! input exactly like a DA answer. So no reply echoes program text: keys are one ASCII letter,
//! values and payloads keep only a short whitelist, error payloads are fixed words, data is
//! base64. Chunks, the MIME list, the files of a drop, the bytes read and served, the offered
//! data and the life of a drop are all bounded.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::localfs::{self, Beneath, FileId, LocalPath};
pub use crate::platform::drag::{DragImage, Event, Payload, StartError};

pub const MIME_URI_LIST: &str = "text/uri-list";

/// iTerm2's bounds on a registration list (`KC:171-172`): 64 KiB of text and 4,096 types.
const MAX_MIME_LIST_BYTES: usize = 64 * 1024;
const MAX_MIME_TYPES: usize = 4096;
/// One reassembled message and its chunks (B7); iTerm2 allows 512 MiB.
const MAX_MESSAGE_BYTES: usize = 1 << 20;
const MAX_CHUNKS: usize = 256;
/// What one drop carries and what is read from and served for it (B7).
const MAX_DROP_FILES: usize = 256;
pub const MAX_FILE_BYTES: usize = 16 << 20;
const MAX_DROP_BYTES: usize = 64 << 20;
const DROP_LIFETIME: Duration = Duration::from_secs(60);
/// A value, a payload word or an echoed id is cut to this many characters.
const MAX_ECHO: usize = 64;
/// Metadata keys kept from one message.
const MAX_KEYS: usize = 32;
/// Raw bytes per data chunk: their base64 is exactly 4,096 characters (`KittyDnDChunker`).
const CHUNK_RAW: usize = 3072;
/// Open folder handles of one drop, and the entries listed in one folder (iTerm2's 512 handles).
const MAX_HANDLES: usize = 512;
const MAX_DIR_ENTRIES: usize = 4096;
/// What one offer may hold, decoded, and the drag images in it.
const MAX_OFFER_BYTES: usize = 16 << 20;
const MAX_OFFER_IMAGES: i64 = 16;
/// An image's decoded pixels (iTerm2's cap).
const MAX_IMAGE_PIXELS: u64 = 16 << 20;
/// An offer's data message as base64 text, and its chunks.
const MAX_OFFER_MESSAGE_BYTES: usize = MAX_OFFER_BYTES / 3 * 4 + 4;
const MAX_OFFER_CHUNKS: usize = MAX_OFFER_MESSAGE_BYTES / 1024;
/// The key of the protocol's machine id hash.
const MACHINE_KEY: &[u8] = b"tty-dnd-protocol-machine-id";
/// The operation the window offers a program: copy (a dropped file is copied, never moved).
const OP_COPY: i64 = 1;

/// One OSC 72 message: `metadata [; payload]`. Metadata is `key=value` pairs joined by `:`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub metadata: BTreeMap<String, String>,
    pub payload: Option<String>,
}

/// Splits a message body into its metadata pairs and its payload text.
fn split(body: &str) -> (BTreeMap<String, String>, Option<String>) {
    let (meta, payload) = match body.split_once(';') {
        Some((m, p)) => (m, Some(p.to_string())),
        None => (body, None),
    };
    let mut metadata = BTreeMap::new();
    for token in meta.split(':').take(MAX_KEYS * 2) {
        let Some((key, value)) = token.split_once('=') else { continue };
        // A key is one ASCII letter: anything else is neither read nor echoed.
        if key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic() && metadata.len() < MAX_KEYS {
            metadata.insert(key.to_string(), value.to_string());
        }
    }
    (metadata, payload)
}

/// A metadata value as the program may see it again: `[A-Za-z0-9_.-]`, 64 characters.
fn value_echo(value: &str) -> String {
    value.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')).take(MAX_ECHO).collect()
}

/// A plain-text payload as the program may see it: MIME lists and base64 only.
fn payload_echo(payload: &str) -> String {
    payload.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '+' | '=' | '.' | '_' | '-' | ' ' | ':')).collect()
}

impl Message {
    /// Reads the text between `OSC 72 ;` and the terminator.
    pub fn parse(body: &str) -> Option<Message> {
        let (metadata, payload) = split(body);
        Some(Message { metadata, payload })
    }

    /// `ESC ] 72 ; t=..:k=v ; payload ESC \`: `t` first, then the sorted keys. Every byte is
    /// built here, never echoed: CR, LF and everything off the whitelist are dropped (B7).
    pub fn serialize(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = self.metadata.get("t") {
            parts.push(format!("t={}", value_echo(t)));
        }
        for (k, v) in &self.metadata {
            if k != "t" && k.len() == 1 && k.as_bytes()[0].is_ascii_alphabetic() {
                parts.push(format!("{k}={}", value_echo(v)));
            }
        }
        let mut out = format!("\x1b]72;{}", parts.join(":"));
        if let Some(p) = &self.payload {
            out.push(';');
            out.push_str(&payload_echo(p));
        }
        out.push_str("\x1b\\");
        out
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.metadata.get(key)?.parse().ok()
    }

    pub fn uint32(&self, key: &str) -> Option<u32> {
        self.metadata.get(key)?.parse().ok()
    }

    /// Re-serializes `key` as a 32-bit decimal integer (signed or unsigned, as the spec allows),
    /// or `None` if absent or non-numeric, so replies never echo request text.
    pub fn echoable_int(&self, key: &str) -> Option<String> {
        let value: i64 = self.metadata.get(key)?.parse().ok()?;
        (i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&value).then(|| value.to_string())
    }

    fn kind(&self) -> &str {
        self.metadata.get("t").map_or("", String::as_str)
    }
}

/// Joins the chunks of one message (`m=1` more, `m=0` or no `m` last). Bounded: past 1 MiB or
/// 256 chunks the message is dropped, the rest of its chunks are discarded, and `overflowed`
/// reports it once.
#[derive(Default)]
pub struct Reassembler {
    pending: Option<(BTreeMap<String, String>, String, bool, usize)>,
    draining: bool,
    overflow: bool,
    /// The program opted in to drags out: its data messages (`t=p`, `t=e`) may be large.
    large_data: bool,
}

impl Reassembler {
    pub fn accept(&mut self, body: &str) -> Option<Message> {
        let (metadata, payload) = split(body);
        let more = metadata.get("m").map(String::as_str) == Some("1");
        // A different `t` mid-transfer is its own message (a query during a chunked transfer).
        if let (Some((first, ..)), Some(t)) = (&self.pending, metadata.get("t"))
            && first.get("t") != Some(t) {
                return Some(Message { metadata, payload });
            }
        if self.draining {
            if !more {
                self.reset();
            }
            return None;
        }
        let (first, text, saw, chunks) = self.pending.get_or_insert_with(|| (metadata.clone(), String::new(), false, 0));
        if let Some(p) = &payload {
            text.push_str(p);
            *saw = true;
        }
        *chunks += 1;
        let large = self.large_data && matches!(first.get("t").map(String::as_str), Some("p" | "e"));
        let (max_bytes, max_chunks) = if large { (MAX_OFFER_MESSAGE_BYTES, MAX_OFFER_CHUNKS) } else { (MAX_MESSAGE_BYTES, MAX_CHUNKS) };
        if text.len() > max_bytes || *chunks > max_chunks {
            self.overflow = true;
            if more {
                self.draining = true;
                if let Some(p) = self.pending.as_mut() {
                    p.1 = String::new();
                }
            } else {
                self.reset();
            }
            return None;
        }
        if more {
            return None;
        }
        let mut metadata = std::mem::take(first);
        let text = std::mem::take(text);
        let saw = *saw;
        self.reset();
        metadata.remove("m");
        Some(Message { metadata, payload: saw.then_some(text) })
    }

    /// True once after a message was dropped for its size.
    pub fn overflowed(&mut self) -> bool {
        std::mem::take(&mut self.overflow)
    }

    fn reset(&mut self) {
        self.pending = None;
        self.draining = false;
    }
}

/// The files of the current drop, as the program may ask for them.
struct Drop {
    uris: Vec<u8>,
    files: Vec<File>,
    read: fn(&Path) -> Option<Vec<u8>>,
    arrived: Instant,
    /// The program asked for the URI list (a file entry may be asked for only after it).
    uri_listed: bool,
    entry: EntryFn,
    /// Dropped on a pane a remote host writes: its paths mean nothing to the program.
    remote: bool,
    /// Bytes served so far, against `MAX_DROP_BYTES`.
    served: usize,
    handles: BTreeMap<u32, Handle>,
    next_handle: u32,
    /// The program dragged this onto itself: nothing of it is read.
    refused: bool,
}

/// A listed folder: the dropped folder it is in, itself, and the names listed.
struct Handle {
    root: PathBuf,
    id: Option<FileId>,
    dir: PathBuf,
    names: Vec<String>,
}

enum File {
    /// A plain local file of this size (from metadata); read when a request asks.
    Local(PathBuf, usize),
    /// A dropped folder and which folder it was at the drop; listed when a request asks.
    Dir(PathBuf, Option<FileId>),
    TooBig,
    Missing,
}

/// How the window reaches a dropped file: its size (None when it is not a plain local file), its
/// bytes, and an entry of a dropped folder. Plain function pointers: nothing captured, so a drop can
/// keep them.
#[derive(Clone, Copy)]
pub struct Backing {
    pub size: fn(&Path) -> Option<u64>,
    pub read: fn(&Path) -> Option<Vec<u8>>,
    pub entry: EntryFn,
}

/// Reads an entry of a dropped folder: the folder, which folder it was at the drop, the path to read
/// (the folder or something under it) and the bytes the drop may still serve.
pub type EntryFn = fn(&Path, Option<FileId>, &Path, usize) -> Result<Entry, &'static str>;

/// One entry inside a dropped folder, as the protocol answers it.
#[derive(Debug)]
pub enum Entry {
    File(Vec<u8>),
    /// A link's target text; it is never followed.
    Link(String),
    /// The names of the entries, sorted.
    Dir(Vec<String>),
}

/// Reads `path`, `root` itself or something under it, without following a link anywhere: `root`
/// must still be the folder `id` named at the drop, every folder on the way is opened as itself, and
/// a link at the end answers its own target text. A file past `room` or the per-file bound is
/// refused from its size, unread. The error is the protocol's word.
pub fn local_entry(root: &Path, id: Option<FileId>, path: &Path, room: usize) -> Result<Entry, &'static str> {
    use std::io::Read;
    let id = id.ok_or("ENOENT")?;
    let root_dir = LocalPath::judge(root).ok_or("ENOENT")?;
    let parts = path
        .strip_prefix(root)
        .map_err(|_| "EPERM")?
        .components()
        .map(|c| match c {
            std::path::Component::Normal(name) if !crate::scripts::is_device_name(Path::new(name)) => Ok(name),
            _ => Err("ENOENT"),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let found = localfs::open_beneath(&root_dir, &parts, id, MAX_DIR_ENTRIES).map_err(|e| if e.kind() == std::io::ErrorKind::PermissionDenied { "EPERM" } else { "ENOENT" })?;
    match found {
        Beneath::Link(target) => Ok(Entry::Link(target.to_string_lossy().into_owned())),
        Beneath::Dir(names) => {
            if names.len() > MAX_DIR_ENTRIES {
                return Err("EFBIG");
            }
            // A name that is not Unicode could not be asked for.
            let mut names: Vec<String> = names.into_iter().filter_map(|n| n.into_string().ok()).collect();
            names.sort();
            Ok(Entry::Dir(names))
        }
        Beneath::File(file) => {
            let meta = localfs::file_stat(&file).map_err(|_| "EIO")?;
            if !meta.is_file {
                return Err("EINVAL");
            }
            let limit = MAX_FILE_BYTES.min(room);
            if meta.len > limit as u64 {
                return Err("EFBIG");
            }
            let mut bytes = Vec::new();
            file.take(limit as u64 + 1).read_to_end(&mut bytes).map_err(|_| "EIO")?;
            if bytes.len() > limit {
                return Err("EFBIG");
            }
            Ok(Entry::File(bytes))
        }
        Beneath::Other => Err("EINVAL"),
    }
}

/// What a program has registered for, and the drop it may read.
#[derive(Default)]
pub struct Controller {
    reassembler: Reassembler,
    accepting: bool,
    /// The program's routing id (`t=a:i=..`), stamped on what is sent after (`KC:290`).
    /// Kept as `u32` so replies never echo text the program chose.
    id: Option<u32>,
    hovering: bool,
    last_move: Option<((i64, i64), (i64, i64))>,
    drop: Option<Drop>,
    /// The MIME types the drag over the pane offers, repeated on every move as kitty does: Yazi
    /// reads them from each move and bounces the drop without them (iTerm2 8cdafc0e9). Set at
    /// entry even before the program registers; empty once the drag ends.
    hover_mimes: Vec<String>,
    /// The program opted in to drags out (`t=o:x=1`).
    offering: bool,
    /// The program's machine id, when it named one.
    peer: Option<String>,
    /// The person's drag gesture was reported and the button is still down.
    gesture_live: bool,
    offer: Option<Offer>,
}

/// An offer being assembled, then running.
#[derive(Default)]
struct Offer {
    mimes: Vec<String>,
    operations: u8,
    data: BTreeMap<usize, Vec<u8>>,
    images: BTreeMap<i64, DragImage>,
    /// The data asked for with `t=e:x=5`: its index and the base64 so far.
    pulling: Option<(usize, String)>,
    /// `t=P` came and everything is here.
    ready: bool,
    /// The OS drag is running.
    live: bool,
}

impl Offer {
    /// The types the OS drag may carry, by index: each MIME-shaped name once, the common ones and
    /// the first `MAX_TYPES` others. Nothing else is asked for.
    fn carried(&self) -> Vec<usize> {
        use crate::platform::drag::{MAX_TYPES, is_common_type, is_mime_type};
        let mut seen = std::collections::BTreeSet::new();
        let mut others = 0;
        (0..self.mimes.len())
            .filter(|i| {
                let name = self.mimes[*i].as_str();
                if !is_mime_type(name) || !seen.insert(name) {
                    return false;
                }
                if is_common_type(name) {
                    return true;
                }
                others += 1;
                others <= MAX_TYPES
            })
            .collect()
    }

    fn held(&self) -> usize {
        self.data.values().map(Vec::len).sum::<usize>() + self.images.values().map(|i| i.data.len()).sum::<usize>()
    }
}

/// The OS drag a program's offer runs on; the platform's, or a test's.
pub trait DragSource {
    fn start(&mut self, payload: Payload) -> Result<(), StartError>;
    fn poll(&mut self) -> Vec<Event>;
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    const PADDING_OPTIONAL: GeneralPurpose = GeneralPurpose::new(&base64::alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent));
    PADDING_OPTIONAL.decode(text).ok()
}

/// A machine id is `version:value` with a numeric version; a MIME type never has this shape.
fn is_machine_id(token: &str) -> bool {
    token.split_once(':').is_some_and(|(v, _)| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
}

/// The MIME list and machine id of a registration, None past iTerm2's bounds.
fn tokens(payload: Option<&str>) -> Option<(Vec<String>, Option<String>)> {
    let text = payload.unwrap_or("");
    if text.len() > MAX_MIME_LIST_BYTES || text.split_whitespace().count() > MAX_MIME_TYPES {
        return None;
    }
    let (ids, mimes): (Vec<&str>, Vec<&str>) = text.split_whitespace().partition(|t| is_machine_id(t));
    Some((mimes.iter().map(|m| m.to_string()).collect(), ids.first().map(|i| i.to_ascii_lowercase())))
}

/// This machine's protocol id, as kitty makes it; None when the system names no identity.
pub fn our_machine_id() -> Option<&'static str> {
    static OURS: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    OURS.get_or_init(|| crate::platform::sysinfo::hardware_identity().map(|id| format!("1:{}", crate::host_identity::hmac_sha256_hex(MACHINE_KEY, id.as_bytes())))).as_deref()
}

/// The path of a `file:` URL on this machine; None for another scheme or another host.
fn uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    if !(host.is_empty() || host.eq_ignore_ascii_case("localhost")) {
        return None;
    }
    let mut bytes = Vec::with_capacity(path.len());
    let mut raw = path.bytes();
    while let Some(b) = raw.next() {
        if b == b'%' {
            let hex = [raw.next()?, raw.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(b);
        }
    }
    let mut text = String::from_utf8(bytes).ok()?;
    if text.contains('\0') {
        return None;
    }
    // `/C:/x` is a drive path.
    let b = text.as_bytes();
    if b.len() > 2 && b[2] == b':' && b[1].is_ascii_alphabetic() {
        text.remove(0);
    }
    Some(PathBuf::from(text))
}

/// The files a uri-list offers: local, existing, plain files and folders (no links, devices or
/// network paths). None when it names no `file:` URL at all.
fn payload_files(list: &[u8]) -> Option<Vec<PathBuf>> {
    let text = String::from_utf8_lossy(list);
    let mut uris = text.split(['\r', '\n']).map(str::trim).filter(|l| l.starts_with("file:")).take(MAX_DROP_FILES).peekable();
    uris.peek()?;
    Some(
        uris.filter_map(uri_path)
            .filter(|p| p.is_absolute())
            .filter(|p| LocalPath::judge(p).and_then(|l| localfs::lstat(&l).ok()).is_some_and(|m| !m.is_reparse && (m.is_file || m.is_dir)))
            .collect(),
    )
}

/// What a program registered for (`t=a`, `t=o:x=1`): saved with the session so a program still
/// running when Termurion restarts keeps working, since it registers once at startup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registration {
    pub id: Option<u32>,
    pub accepting: bool,
    pub offering: bool,
    pub peer: Option<String>,
}

/// A URL for a dropped path: `file:///C:/a%20b.txt`, `file://host/share/n.txt`.
pub(crate) fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text);
    let (host, rest) = match text.strip_prefix("//") {
        Some(unc) => unc.split_once('/').map_or((unc, ""), |(h, r)| (h, r)),
        None => ("", text.trim_start_matches('/')),
    };
    let mut out = format!("file://{}/", encode(host));
    for (i, part) in rest.split('/').enumerate() {
        if i > 0 {
            out.push('/');
        }
        // The drive colon stays.
        if i == 0 && host.is_empty() && part.len() == 2 && part.as_bytes()[1] == b':' && part.as_bytes()[0].is_ascii_alphabetic() {
            out.push_str(part);
        } else {
            out.push_str(&encode(part));
        }
    }
    out
}

fn encode(part: &str) -> String {
    let mut out = String::new();
    for b in part.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn msg(pairs: &[(&str, String)], payload: Option<String>) -> Message {
    Message { metadata: pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(), payload }
}

impl Controller {
    pub fn inbound(&mut self, body: &str) -> Vec<String> {
        self.inbound_at(Instant::now(), body)
    }

    /// One OSC 72 body from the program; the replies to write to its input.
    pub fn inbound_at(&mut self, now: Instant, body: &str) -> Vec<String> {
        self.expire(now);
        let message = self.reassembler.accept(body);
        let mut out = Vec::new();
        if self.reassembler.overflowed() {
            out.push(self.send(msg(&[("t", "E".into())], Some("EFBIG".into()))));
        }
        let Some(m) = message else { return out };
        match m.kind() {
            // The capability query echoes its numeric id and nothing else (`KC:347`).
            "q" => {
                let mut reply = msg(&[("t", "q".into())], None);
                if let Some(i) = m.uint32("i") {
                    reply.metadata.insert("i".into(), i.to_string());
                }
                out.push(reply.serialize());
            }
            "a" => out.extend(self.register(&m)),
            "A" => self.unregister(),
            "r" => out.extend(self.request(&m, now)),
            "o" => out.extend(self.declare(&m)),
            "p" => out.extend(self.pre_send(&m)),
            "P" => out.extend(self.start_request(&m)),
            "e" => out.extend(self.data_from_program(&m)),
            "E" => out.extend(self.error_from_program(&m)),
            // The acceptance replies (`t=m:o=`) have nothing to steer (the window cannot set the
            // OS drop effect), and the SSH tier (`t=k`) is not built.
            _ => {}
        }
        out
    }

    fn register(&mut self, m: &Message) -> Vec<String> {
        if m.int("x") == Some(2) {
            self.unregister();
            return Vec::new();
        }
        let Some((_, peer)) = tokens(m.payload.as_deref()) else {
            return vec![self.send(msg(&[("t", "E".into())], Some("EFBIG".into())))];
        };
        if peer.is_some() {
            self.peer = peer;
        }
        if let Some(i) = m.uint32("i") {
            self.id = Some(i);
        }
        self.accepting = true;
        Vec::new()
    }

    fn unregister(&mut self) {
        self.accepting = false;
        self.hovering = false;
        self.last_move = None;
        self.drop = None;
    }

    pub fn accepting(&self) -> bool {
        self.accepting
    }

    /// The registration to save, or None when the program registered for nothing.
    pub fn registration(&self) -> Option<Registration> {
        (self.accepting || self.offering).then(|| Registration { id: self.id, accepting: self.accepting, offering: self.offering, peer: self.peer.clone() })
    }

    /// Takes back a saved registration. Per-drag state stays empty: no drag survives a restart.
    pub fn restore_registration(&mut self, r: Registration) {
        self.accepting = r.accepting;
        self.offering = r.offering;
        self.reassembler.large_data = r.offering;
        self.peer = r.peer;
        self.id = r.id;
    }

    /// A drag is over the pane (set by `drag_entered`, cleared by an exit or a drop).
    pub fn hovering(&self) -> bool {
        self.hovering
    }

    pub fn has_drop(&self) -> bool {
        self.drop.is_some()
    }

    /// Frees a drop that outlived its minute.
    pub fn expire(&mut self, now: Instant) {
        if self.drop.as_ref().is_some_and(|d| now.saturating_duration_since(d.arrived) >= DROP_LIFETIME) {
            self.drop = None;
        }
    }

    fn send(&self, mut m: Message) -> String {
        if let (Some(id), false) = (self.id, m.metadata.contains_key("i")) {
            m.metadata.insert("i".into(), id.to_string());
        }
        m.serialize()
    }

    /// `t=m` (a drag) or `t=M` (a drop) at a cell and pixel, with the MIME types when given.
    fn position(&self, kind: &str, cell: (i64, i64), px: (i64, i64), mimes: Option<&[String]>) -> String {
        let pairs = [("t", kind.to_string()), ("x", cell.0.to_string()), ("y", cell.1.to_string()), ("X", px.0.to_string()), ("Y", px.1.to_string()), ("o", OP_COPY.to_string())];
        let payload = mimes.map(|m| m.iter().take(MAX_ECHO).map(String::as_str).collect::<Vec<_>>().join(" "));
        self.send(msg(&pairs, payload))
    }

    /// A drag came over the pane: `t=m` with the cell, the pixel and the MIME types.
    pub fn drag_entered(&mut self, cell: (i64, i64), px: (i64, i64), mimes: &[String]) -> Vec<String> {
        // Kept even while the program has not registered: it may do so with this drag still over
        // the pane, and its moves then carry this drag's list, not an earlier one's.
        if !self.hovering {
            self.hover_mimes = mimes.iter().take(MAX_ECHO).cloned().collect();
        }
        if !self.accepting || self.hovering {
            return Vec::new();
        }
        self.hovering = true;
        // A new drag forgets the last drop (`KC:410`).
        self.drop = None;
        self.last_move = Some((cell, px));
        vec![self.position("m", cell, px, Some(mimes))]
    }

    /// The drag moved: a report only when the position changed. The window has no source for
    /// this tier (winit sends no move during a drag); it is kept for the protocol.
    pub fn drag_moved(&mut self, cell: (i64, i64), px: (i64, i64)) -> Vec<String> {
        if !self.accepting || self.last_move == Some((cell, px)) {
            return Vec::new();
        }
        self.last_move = Some((cell, px));
        // The list rides on every move; with none known a move carries no payload.
        let mimes = (!self.hover_mimes.is_empty()).then_some(self.hover_mimes.as_slice());
        vec![self.position("m", cell, px, mimes)]
    }

    /// The drag is over and the program is not told (its screen lost trust since it was).
    pub fn forget_hover(&mut self) {
        self.hovering = false;
        self.last_move = None;
        self.hover_mimes.clear();
    }

    pub fn drag_exited(&mut self) -> Vec<String> {
        self.hover_mimes.clear();
        if !self.accepting {
            return Vec::new();
        }
        self.hovering = false;
        self.last_move = None;
        // iTerm2's exit sends all five keys (`KC:1365-1381`): zero pixel and operation.
        vec![self.send(msg(&[("t", "m".into()), ("X", "0".into()), ("Y", "0".into()), ("o", "0".into()), ("x", "-1".into()), ("y", "-1".into())], None))]
    }

    pub fn drop(&mut self, cell: (i64, i64), px: (i64, i64), files: Vec<PathBuf>, backing: Backing) -> Vec<String> {
        self.drop_at(Instant::now(), cell, px, files, backing)
    }

    /// The person dropped `files` on the pane: `t=M`. The files are sized now and read per request,
    /// bounded (`MAX_FILE_BYTES` each, `MAX_DROP_BYTES` in all): a request can reach only them.
    pub fn drop_at(&mut self, now: Instant, cell: (i64, i64), px: (i64, i64), mut files: Vec<PathBuf>, backing: Backing) -> Vec<String> {
        self.hovering = false;
        self.hover_mimes.clear();
        if !self.accepting || files.is_empty() {
            return Vec::new();
        }
        files.truncate(MAX_DROP_FILES);
        let uris: Vec<String> = files.iter().map(|f| file_uri(f)).collect();
        // Sized from metadata, never read here: a file over the per-file bound, or one that
        // would take the drop past the budget, is TooBig before any byte is read.
        let mut held = 0usize;
        let data = files
            .iter()
            .map(|f| {
                // A folder's path ends with a separator: it is listed, not read.
                let text = f.to_string_lossy();
                if text.ends_with('\\') || text.ends_with('/') {
                    let folder: PathBuf = f.components().collect();
                    let id = LocalPath::judge(&folder).and_then(|p| localfs::file_id(&p, false));
                    return File::Dir(folder, id);
                }
                match (backing.size)(f).map(|n| usize::try_from(n).unwrap_or(usize::MAX)) {
                    None => File::Missing,
                    Some(n) if n > MAX_FILE_BYTES || held + n > MAX_DROP_BYTES => File::TooBig,
                    Some(n) => {
                        held += n;
                        File::Local(f.clone(), n)
                    }
                }
            })
            .collect();
        // Joined with CR LF and nothing after the last (`KC:734`).
        let list = uris.join("\r\n");
        self.drop = Some(Drop { uris: list.into_bytes(), files: data, read: backing.read, entry: backing.entry, arrived: now, uri_listed: false, served: 0, handles: BTreeMap::new(), next_handle: 2, refused: false, remote: false });
        self.last_move = None;
        vec![self.position("M", cell, px, Some(&[MIME_URI_LIST.to_string()]))]
    }

    fn error(&self, addressing: &[(&str, String)], code: &str) -> String {
        // A data request is answered in kind: `t=R` with its addressing (`KC:1469-1474`), so a
        // client waiting on its `t=r` sees the error. Registration errors stay `t=E` (`KC:368`).
        let mut pairs = vec![("t", "R".to_string())];
        pairs.extend(addressing.iter().cloned());
        self.send(msg(&pairs, Some(code.into())))
    }

    /// `t=r`: a request for the data of a drop, or (naming nothing) the end of it.
    fn request(&mut self, m: &Message, now: Instant) -> Vec<String> {
        let has = |k: &str| m.metadata.contains_key(k);
        if !has("x") && !has("y") && !has("Y") {
            self.drop = None;
            return Vec::new();
        }
        // Every numeric addressing key the request sent is re-serialized from its integer so a
        // client can match the answer without ever echoing non-numeric request text.
        let addressing: Vec<(&str, String)> = ["x", "y", "Y"].iter().filter_map(|k| m.echoable_int(k).map(|v| (*k, v))).collect();
        self.expire(now);
        // No drop to read from (`KC:515-519`).
        let Some(drop) = &self.drop else {
            return vec![self.error(&addressing, "EINVAL")];
        };
        if drop.refused {
            return vec![self.error(&addressing, "EPERM")];
        }
        if has("Y") {
            return self.handle_request(m, &addressing);
        }
        let drop = self.drop.as_mut().expect("checked above");
        let Some(x) = m.int("x") else {
            return vec![self.error(&addressing, "EINVAL")];
        };
        if x != 1 {
            return vec![self.error(&addressing, "ENOENT")];
        }
        let pick = if has("y") {
            let Some(y) = m.int("y") else {
                return vec![self.error(&addressing, "EINVAL")];
            };
            if !drop.uri_listed {
                return vec![self.error(&addressing, "EINVAL")];
            }
            let Some(index) = usize::try_from(y).ok().and_then(|y| y.checked_sub(1)).filter(|y| *y < drop.files.len()) else {
                return vec![self.error(&addressing, "ENOENT")];
            };
            match &drop.files[index] {
                File::Local(path, size) => Some((path.clone(), *size)),
                File::Dir(path, id) => {
                    let (path, id) = (path.clone(), *id);
                    return self.entry_reply(&addressing, &path, id, &path);
                }
                File::TooBig => return vec![self.error(&addressing, "EFBIG")],
                File::Missing => return vec![self.error(&addressing, "ENOENT")],
            }
        } else {
            drop.uri_listed = true;
            None
        };
        let len = pick.as_ref().map_or(drop.uris.len(), |(_, size)| *size);
        if drop.served + len > MAX_DROP_BYTES {
            return vec![self.error(&addressing, "EFBIG")];
        }
        // The file is read now, for this request only; one that grew past its bound since the
        // drop is refused, and one that is gone is missing.
        let bytes = match &pick {
            Some((path, _)) => match (drop.read)(path) {
                None => return vec![self.error(&addressing, "ENOENT")],
                Some(b) if b.len() > MAX_FILE_BYTES || drop.served + b.len() > MAX_DROP_BYTES => return vec![self.error(&addressing, "EFBIG")],
                Some(b) => Some(b),
            },
            None => None,
        };
        let drop = self.drop.as_mut().expect("checked above");
        drop.served += bytes.as_ref().map_or(len, Vec::len);
        let drop = self.drop.as_ref().expect("checked above");
        // A program on another machine cannot open these paths: it is told to ask for the bytes.
        let mut addressing = addressing;
        if pick.is_none() && (drop.remote || self.peer_is_remote()) {
            addressing.push(("X", "1".into()));
        }
        self.data_reply(&addressing, bytes.as_deref().unwrap_or(&drop.uris))
    }

    fn peer_is_remote(&self) -> bool {
        self.peer.as_deref().is_some_and(|p| our_machine_id() != Some(p))
    }

    /// `t=r:Y=handle`: entry `x` (from 1) of a listed folder; with no `x` the handle is freed.
    fn handle_request(&mut self, m: &Message, addressing: &[(&str, String)]) -> Vec<String> {
        let Some(drop) = &mut self.drop else { return Vec::new() };
        let Some(handle) = m.uint32("Y").filter(|h| drop.handles.contains_key(h)) else {
            return vec![self.error(addressing, "EINVAL")];
        };
        if !m.metadata.contains_key("x") {
            drop.handles.remove(&handle);
            return Vec::new();
        }
        let Some(x) = m.int("x") else {
            return vec![self.error(addressing, "EINVAL")];
        };
        let listed = &drop.handles[&handle];
        let Some(name) = usize::try_from(x).ok().and_then(|x| x.checked_sub(1)).and_then(|x| listed.names.get(x)) else {
            return vec![self.error(addressing, "ENOENT")];
        };
        let (root, id, path) = (listed.root.clone(), listed.id, listed.dir.join(name));
        self.entry_reply(addressing, &root, id, &path)
    }

    /// An entry of a dropped folder: a file's bytes, a link's target (`X=1`), or a folder's names
    /// (NUL between them) with a new handle (`X=handle`).
    fn entry_reply(&mut self, addressing: &[(&str, String)], root: &Path, id: Option<FileId>, path: &Path) -> Vec<String> {
        let Some(drop) = &mut self.drop else { return Vec::new() };
        let mut addressing = addressing.to_vec();
        // A spent budget refuses before anything is read.
        let room = MAX_DROP_BYTES.saturating_sub(drop.served);
        if room == 0 {
            return vec![self.error(&addressing, "EFBIG")];
        }
        let (data, names) = match (drop.entry)(root, id, path, room) {
            Err(code) => return vec![self.error(&addressing, code)],
            Ok(Entry::File(bytes)) => (bytes, None),
            Ok(Entry::Link(target)) => {
                addressing.push(("X", "1".into()));
                (target.into_bytes(), None)
            }
            Ok(Entry::Dir(names)) => (names.join("\0").into_bytes(), Some(names)),
        };
        // Refused before a handle is kept: the program would never learn of it.
        if data.len() > room {
            return vec![self.error(&addressing, "EFBIG")];
        }
        if let Some(names) = names {
            if drop.handles.len() >= MAX_HANDLES {
                return vec![self.error(&addressing, "ENOMEM")];
            }
            let handle = drop.next_handle;
            drop.next_handle = drop.next_handle.saturating_add(1);
            drop.handles.insert(handle, Handle { root: root.to_path_buf(), id, dir: path.to_path_buf(), names });
            addressing.push(("X", handle.to_string()));
        }
        drop.served += data.len();
        self.data_reply(&addressing, &data)
    }

    /// The drop came from this program's own drag: it may not read files through it.
    pub fn refuse_reads(&mut self) {
        if let Some(drop) = &mut self.drop {
            drop.refused = true;
        }
    }

    /// The drop landed on a pane a remote host writes: the URI list is flagged (`X=1`) so the
    /// program asks for the bytes (iTerm2 `isRemoteDrop`).
    pub fn drop_from_remote(&mut self) {
        if let Some(drop) = &mut self.drop {
            drop.remote = true;
        }
    }

    pub fn offering(&self) -> bool {
        self.offering
    }

    /// `t=P` came and the offer is complete.
    pub fn drag_ready(&self) -> bool {
        self.offer.as_ref().is_some_and(|o| o.ready)
    }

    fn client_error(&self, code: &str) -> String {
        self.send(msg(&[("t", "E".into())], Some(code.into())))
    }

    /// Ends the offer with an error.
    fn reject(&mut self, code: &str) -> Vec<String> {
        // A running drag cannot be taken back: its end is still to be reported.
        if !self.offer.as_ref().is_some_and(|o| o.live) {
            self.offer = None;
        }
        vec![self.client_error(code)]
    }

    /// The person began a drag on the pane: a program that opted in is told where.
    pub fn gesture(&mut self, cell: (i64, i64), px: (i64, i64)) -> Vec<String> {
        if !self.offering || self.offer.as_ref().is_some_and(|o| o.live) {
            return Vec::new();
        }
        self.gesture_live = true;
        self.offer = None;
        let pairs = [("t", "o".to_string()), ("x", cell.0.to_string()), ("y", cell.1.to_string()), ("X", px.0.to_string()), ("Y", px.1.to_string())];
        vec![self.send(msg(&pairs, None))]
    }

    /// The button came up with no OS drag: a later `t=P` starts nothing.
    pub fn gesture_ended(&mut self) {
        self.gesture_live = false;
    }

    /// `t=o`: opting in or out (`x=1`, `x=2`), else the declaration of an offer.
    fn declare(&mut self, m: &Message) -> Vec<String> {
        if let Some(i) = m.uint32("i") {
            self.id = Some(i);
        }
        match m.int("x") {
            Some(1) => {
                let Some((_, peer)) = tokens(m.payload.as_deref()) else { return vec![self.client_error("EFBIG")] };
                self.offering = true;
                self.reassembler.large_data = true;
                if peer.is_some() {
                    self.peer = peer;
                }
            }
            Some(2) => {
                self.offering = false;
                self.reassembler.large_data = false;
                self.gesture_live = false;
                if !self.offer.as_ref().is_some_and(|o| o.live) {
                    self.offer = None;
                }
            }
            _ => {
                if !m.metadata.contains_key("o") || !self.offering || self.offer.as_ref().is_some_and(|o| o.live) {
                    return Vec::new();
                }
                if !self.gesture_live {
                    return vec![self.client_error("EPERM:drag gesture ended")];
                }
                let Some((mimes, _)) = tokens(m.payload.as_deref()) else { return self.reject("EFBIG") };
                let operations = m.int("o").and_then(|o| u8::try_from(o).ok()).unwrap_or(1) & 3;
                self.offer = Some(Offer { mimes, operations, ..Offer::default() });
            }
        }
        Vec::new()
    }

    /// `t=p`: data for the offered type `x`, or (negative `x`) a drag image.
    fn pre_send(&mut self, m: &Message) -> Vec<String> {
        let Some(offer) = self.offer.as_mut().filter(|o| !o.live && !o.ready && !o.mimes.is_empty()) else { return Vec::new() };
        // kitty leaves a key of 0 out.
        let index = match m.int("x") {
            Some(x) => x,
            None if !m.metadata.contains_key("x") => 0,
            None => return Vec::new(),
        };
        // The end marker after the data has no payload.
        let Some(payload) = m.payload.as_deref() else { return Vec::new() };
        let Some(data) = base64_decode(payload) else { return self.reject("EINVAL") };
        if index < 0 {
            if index < -MAX_OFFER_IMAGES || offer.held() - offer.images.get(&index).map_or(0, |i| i.data.len()) + data.len() > MAX_OFFER_BYTES {
                return self.reject("EFBIG");
            }
            let size = |k: &str| m.int(k).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
            offer.images.insert(index, DragImage { format: size("y"), width: size("X"), height: size("Y"), data });
        } else if let Some(index) = usize::try_from(index).ok().filter(|i| *i < offer.mimes.len()) {
            if offer.held() - offer.data.get(&index).map_or(0, Vec::len) + data.len() > MAX_OFFER_BYTES {
                return self.reject("EFBIG");
            }
            offer.data.insert(index, data);
        }
        Vec::new()
    }

    /// The error an offered image earns (raw pixels must fill their size; a huge one is refused).
    fn image_error(image: &DragImage) -> Option<&'static str> {
        let pixels = u64::from(image.width) * u64::from(image.height);
        match image.format {
            24 | 32 => {
                if pixels == 0 {
                    Some("EINVAL")
                } else if pixels > MAX_IMAGE_PIXELS {
                    Some("EFBIG")
                } else {
                    (image.data.len() as u64 != pixels * u64::from(image.format / 8)).then_some("EINVAL")
                }
            }
            // A PNG's size is in its header: a small file may declare a huge picture.
            100 => image::ImageReader::with_format(std::io::Cursor::new(&image.data), image::ImageFormat::Png)
                .into_dimensions()
                .ok()
                .filter(|(w, h)| u64::from(*w) * u64::from(*h) > MAX_IMAGE_PIXELS)
                .map(|_| "EFBIG"),
            _ => None,
        }
    }

    /// `t=P:x=-1`: start the drag, asking first for what was not sent.
    fn start_request(&mut self, m: &Message) -> Vec<String> {
        // Other values of x change the drag image, which is not built.
        if !self.offering || m.int("x") != Some(-1) {
            return Vec::new();
        }
        if self.offer.as_ref().is_some_and(|o| o.live || o.ready || o.pulling.is_some()) {
            return Vec::new();
        }
        if !self.gesture_live {
            return self.reject("EPERM:drag gesture ended");
        }
        let Some(offer) = self.offer.as_ref() else { return Vec::new() };
        if let Some(code) = offer.images.values().find_map(Self::image_error) {
            return self.reject(code);
        }
        self.pull_next()
    }

    /// Asks for the first type with no data, or marks the offer ready.
    fn pull_next(&mut self) -> Vec<String> {
        // The data may come long after the button did: a later press must not start this drag
        // (`KittyDnDViewDragHost.beginDrag`).
        if !self.gesture_live && self.offer.is_some() {
            return self.reject("EPERM:drag gesture ended");
        }
        let Some(offer) = self.offer.as_mut() else { return Vec::new() };
        match offer.carried().into_iter().find(|i| !offer.data.contains_key(i)) {
            Some(index) => {
                offer.pulling = Some((index, String::new()));
                vec![self.send(msg(&[("t", "e".into()), ("x", "5".into()), ("y", index.to_string())], None))]
            }
            None => {
                offer.pulling = None;
                offer.ready = true;
                Vec::new()
            }
        }
    }

    /// `t=e`: the data asked for, ended by a message with none.
    fn data_from_program(&mut self, m: &Message) -> Vec<String> {
        let index = match m.int("y") {
            Some(y) => usize::try_from(y).ok(),
            None => (!m.metadata.contains_key("y")).then_some(0),
        };
        let Some(offer) = self.offer.as_mut().filter(|o| !o.live) else { return Vec::new() };
        let held = offer.held();
        let Some((_, text)) = offer.pulling.as_mut().filter(|(i, _)| Some(*i) == index) else {
            return self.reject("EINVAL:unexpected t=e");
        };
        if let Some(part) = m.payload.as_deref().filter(|p| !p.is_empty()) {
            text.push_str(part);
            if held + text.len() / 4 * 3 > MAX_OFFER_BYTES {
                return self.reject("EFBIG");
            }
            return Vec::new();
        }
        let Some(data) = base64_decode(text) else { return self.reject("EINVAL") };
        offer.data.insert(index.expect("matched above"), data);
        offer.pulling = None;
        self.pull_next()
    }

    /// `t=E` from the program: `y=-1` cancels; else it cannot give the data.
    fn error_from_program(&mut self, m: &Message) -> Vec<String> {
        let Some(offer) = self.offer.as_ref().filter(|o| !o.live) else { return Vec::new() };
        if m.int("y") == Some(-1) || offer.pulling.is_some() {
            self.offer = None;
            return Vec::new();
        }
        self.reject("EINVAL:unexpected t=E")
    }

    /// The drag to start, once: what it carries, or the reply that refuses it. `remote` is a pane
    /// whose text a remote host writes: its files are not this machine's to drag.
    pub fn take_drag(&mut self, remote: bool) -> Option<Result<Payload, String>> {
        let peer_remote = self.peer_is_remote();
        if !self.gesture_live && self.drag_ready() {
            return Some(Err(self.reject("EPERM:drag gesture ended").remove(0)));
        }
        let offer = self.offer.as_mut().filter(|o| o.ready)?;
        offer.ready = false;
        let mut out = Payload { files: Vec::new(), data: Vec::new(), operations: offer.operations, image: offer.images.last_key_value().map(|(_, i)| i.clone()) };
        let uris = offer.mimes.iter().position(|m| m == MIME_URI_LIST).and_then(|i| offer.data.get(&i));
        if uris.is_some() && (remote || peer_remote) {
            return Some(Err(self.reject("EPERM:remote files cannot be dragged out yet").remove(0)));
        }
        match uris.and_then(|list| payload_files(list)) {
            // A drag of files carries only files: strict targets refuse a mix.
            Some(files) if !files.is_empty() => out.files = files,
            Some(_) => return Some(Err(self.reject("EPERM:no usable files").remove(0))),
            None => {
                out.data = offer.carried().into_iter().filter(|i| offer.mimes[*i] != MIME_URI_LIST && crate::platform::drag::admit_type(&offer.mimes[*i])).filter_map(|i| Some((offer.mimes[i].clone(), offer.data.get(&i)?.clone()))).collect();
            }
        }
        if out.files.is_empty() && out.data.is_empty() {
            return Some(Err(self.reject("EIO:could not start drag").remove(0)));
        }
        offer.live = true;
        Some(Ok(out))
    }

    /// How the OS drag started.
    pub fn drag_started(&mut self, result: Result<(), StartError>) -> Vec<String> {
        if !self.offer.as_ref().is_some_and(|o| o.live) {
            return Vec::new();
        }
        match result {
            Ok(()) => vec![self.client_error("OK")],
            Err(e) => {
                self.offer = None;
                self.gesture_live = false;
                let code = if e == StartError::GestureGone { "EPERM:drag gesture ended" } else { "EIO:could not start drag" };
                vec![self.client_error(code)]
            }
        }
    }

    /// The running drag's outcome. Nothing is said once the program's state is gone (it ended, and
    /// the shell must not be typed to).
    pub fn drag_event(&mut self, event: Event) -> Vec<String> {
        if !self.offer.as_ref().is_some_and(|o| o.live) {
            return Vec::new();
        }
        let pairs = match event {
            Event::Dropped => vec![("t", "e".to_string()), ("x", "3".into())],
            Event::Finished { canceled } => {
                self.offer = None;
                self.gesture_live = false;
                vec![("t", "e".to_string()), ("x", "4".into()), ("y", u8::from(canceled).to_string())]
            }
        };
        vec![self.send(msg(&pairs, None))]
    }

    /// `t=r` messages for `data`: base64 in `m=1` chunks of 4,096 characters, then `m=0`.
    fn data_reply(&self, addressing: &[(&str, String)], data: &[u8]) -> Vec<String> {
        use base64::Engine;
        let mut out = Vec::with_capacity(data.len() / CHUNK_RAW + 2);
        let base: Vec<(&str, String)> = std::iter::once(("t", "r".to_string())).chain(addressing.iter().cloned()).collect();
        for chunk in data.chunks(CHUNK_RAW) {
            let mut pairs = base.clone();
            pairs.push(("m", "1".into()));
            out.push(self.send(msg(&pairs, Some(base64::engine::general_purpose::STANDARD.encode(chunk)))));
        }
        let mut pairs = base;
        pairs.push(("m", "0".into()));
        out.push(self.send(msg(&pairs, Some(String::new()))));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn b64(data: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    fn files(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    /// The base64 payloads of a run of t=r data messages, decoded and joined.
    fn data_of(replies: &[String]) -> Vec<u8> {
        let mut text = String::new();
        for r in replies {
            let body = r.strip_prefix("\x1b]72;").and_then(|b| b.strip_suffix("\x1b\\")).expect("framed");
            if let Some((_, payload)) = body.split_once(';') {
                text.push_str(payload);
            }
        }
        base64::engine::general_purpose::STANDARD.decode(text).expect("base64")
    }


    fn registered() -> Controller {
        let mut c = Controller::default();
        assert!(c.inbound("t=a;text/uri-list").is_empty());
        c
    }

    fn dropped(c: &mut Controller, list: &[&str]) -> Vec<String> {
        c.drop((3, 1), (30, 18), files(list), Backing { entry: local_entry, size: |_| Some(16), read: |p| Some(format!("data of {}", p.display()).into_bytes()) })
    }

    #[test]
    fn kitty_dnd_follows_iterm2() {
        let m = Message::parse("t=a;text/uri-list image/png").unwrap();
        assert_eq!(m.metadata.get("t").map(String::as_str), Some("a"));
        assert_eq!(m.payload.as_deref(), Some("text/uri-list image/png"));
        assert_eq!(Message::parse("t=q:i=7").unwrap().payload, None);
        assert_eq!(Message::parse("t=m:x=3:y=-1").unwrap().int("y"), Some(-1));
        assert_eq!(Message::parse("t=m:x=zz").unwrap().int("x"), None);

        let mut meta = BTreeMap::new();
        for (k, v) in [("x", "3"), ("t", "m"), ("y", "1")] {
            meta.insert(k.to_string(), v.to_string());
        }
        let m = Message { metadata: meta.clone(), payload: None };
        assert_eq!(m.serialize(), "\x1b]72;t=m:x=3:y=1\x1b\\");
        meta.insert("x".into(), "3\n4\r".into());
        assert_eq!(Message { metadata: meta, payload: None }.serialize(), "\x1b]72;t=m:x=34:y=1\x1b\\");
        let m = Message { metadata: BTreeMap::from([("t".to_string(), "r".to_string())]), payload: Some(String::new()) };
        assert_eq!(m.serialize(), "\x1b]72;t=r;\x1b\\", "an empty payload keeps its separator");

        let mut c = Controller::default();
        assert_eq!(c.inbound("t=q:i=7"), vec!["\x1b]72;t=q:i=7\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=q"), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        assert!(!c.accepting());
        assert!(c.inbound("t=a;text/uri-list").is_empty());
        assert!(c.accepting());
        assert!(c.inbound("t=A").is_empty());
        assert!(!c.accepting());
        c.inbound("t=a;text/uri-list");
        c.inbound("t=a:x=2");
        assert!(!c.accepting());
        // x=1 is the machine id form: it registers and keeps the old list (not a new one).
        c.inbound("t=a:x=1;1:00ff");
        assert!(c.accepting());

        // The MIME list bounds (KC:171-172): 4,096 types pass, 4,097 are EFBIG and change nothing.
        let list = |n: usize| (0..n).map(|_| "a").collect::<Vec<_>>().join(" ");
        let mut c = Controller::default();
        assert!(c.inbound(&format!("t=a;{}", list(4096))).is_empty());
        assert!(c.accepting());
        c.inbound("t=A");
        c.inbound(&format!("t=a;{}", list(4096)));
        c.inbound("t=a:x=2");
        assert!(!c.accepting());
        assert_eq!(c.inbound(&format!("t=a;{}", list(4097))), vec!["\x1b]72;t=E;EFBIG\x1b\\".to_string()]);
        assert!(!c.accepting(), "a refused list registers nothing");
        c.inbound("t=a;text/uri-list");
        assert_eq!(c.inbound(&format!("t=a;{}", list(4097))), vec!["\x1b]72;t=E;EFBIG\x1b\\".to_string()]);
        assert!(c.accepting(), "and a refused list keeps the old state");
        let long = format!("t=a;{}", "x".repeat(64 * 1024 + 1));
        assert_eq!(c.inbound(&long), vec!["\x1b]72;t=E;EFBIG\x1b\\".to_string()], "64 KiB of list text is the other bound");
        assert!(c.inbound(&format!("t=a;{}", "x".repeat(64 * 1024))).is_empty());
    }

    /// iTerm2 8cdafc0e9: every move repeats the drag's MIME list (a drop into Yazi bounced without it),
    /// a drag that entered before the program registered reports its own list, an empty list is
    /// omitted, and a program's registration survives a restart that takes it back.
    #[test]
    fn kitty_drops_into_yazi_and_survive_restore() {
        let uri = vec!["text/uri-list".to_string()];
        let text = vec!["text/plain".to_string()];
        let mut c = registered();
        c.drag_entered((1, 1), (5, 5), &uri);
        let moved = c.drag_moved((2, 2), (6, 6));
        assert_eq!(moved, vec!["\x1b]72;t=m:X=6:Y=6:o=1:x=2:y=2;text/uri-list\x1b\\".to_string()]);
        assert!(c.drag_moved((3, 3), (7, 7))[0].ends_with(";text/uri-list\x1b\\"), "and on the next one");
        // A drag over the pane before the program registered: its moves carry its own list, not
        // one left over from an earlier drag that ended in a drop.
        let mut c = registered();
        c.drag_entered((1, 1), (5, 5), &uri);
        dropped(&mut c, &["C:\\a.txt"]);
        c.inbound("t=A");
        c.drag_entered((2, 2), (6, 6), &text);
        c.inbound("t=a;text/uri-list text/plain");
        assert!(c.drag_moved((3, 3), (7, 7))[0].ends_with(";text/plain\x1b\\"));
        // Ended, the list is gone: a move with none known carries no payload.
        assert_eq!(c.drag_exited().len(), 1);
        assert_eq!(c.drag_moved((3, 3), (7, 7)), vec!["\x1b]72;t=m:X=7:Y=7:o=1:x=3:y=3\x1b\\".to_string()]);
        // The registration round trip, with the id the program registered under.
        let mut c = Controller::default();
        assert_eq!(c.registration(), None, "nothing registered, nothing saved");
        c.inbound("t=a:i=7;text/uri-list");
        c.inbound("t=o:x=1;1:00ff");
        let saved = c.registration().expect("registered");
        assert!(saved.offering && saved.peer.as_deref() == Some("1:00ff"));
        assert_eq!(saved.id, Some(7));
        let mut restored = Controller::default();
        restored.restore_registration(saved.clone());
        assert!(restored.offering());
        assert!(restored.accepting());
        let entered = restored.drag_entered((1, 1), (5, 5), &uri);
        assert_eq!(entered, vec!["\x1b]72;t=m:X=5:Y=5:i=7:o=1:x=1:y=1;text/uri-list\x1b\\".to_string()], "routed with its id");
        // Saved in the session's arrangement and read back; a missing key is no registration.
        let mut table = toml::Table::new();
        crate::restore_state::save_dnd(&mut table, Some(saved.clone()));
        let back = crate::restore_state::load_dnd(&toml::Value::Table(table.clone()));
        assert_eq!(back, Some(saved));
        crate::restore_state::save_dnd(&mut table, None);
        assert_eq!(crate::restore_state::load_dnd(&toml::Value::Table(table)), None);
        // Only a program taken back is given its registration again; a new shell never registered.
        let ar = include_str!("app/arrange_ui.rs");
        assert!(ar.contains("reattached && let Some(r) = crate::restore_state::load_dnd(&session)"));
        c.inbound("t=A");
        c.inbound("t=o:x=2");
        assert_eq!(c.registration(), None, "unregistered: nothing to save");
    }

    #[test]
    fn drops_follow_registration() {
        let mimes = vec!["text/uri-list".to_string()];
        let mut c = Controller::default();
        assert!(c.drag_entered((3, 1), (30, 18), &mimes).is_empty(), "no registration, no report");
        assert!(c.drag_moved((4, 1), (40, 18)).is_empty());
        assert!(c.drag_exited().is_empty());
        assert!(dropped(&mut c, &["C:\\a.txt"]).is_empty());

        let mut c = registered();
        let entered = c.drag_entered((3, 1), (30, 18), &mimes);
        assert_eq!(entered, vec!["\x1b]72;t=m:X=30:Y=18:o=1:x=3:y=1;text/uri-list\x1b\\".to_string()]);
        assert!(c.drag_moved((3, 1), (30, 18)).is_empty(), "the same position sends nothing");
        // Yazi re-reads the list from every move (iTerm2 8cdafc0e9): it rides on each one.
        assert_eq!(c.drag_moved((4, 1), (41, 18)), vec!["\x1b]72;t=m:X=41:Y=18:o=1:x=4:y=1;text/uri-list\x1b\\".to_string()]);
        assert_eq!(c.drag_exited(), vec!["\x1b]72;t=m:X=0:Y=0:o=0:x=-1:y=-1\x1b\\".to_string()], "the exit carries all five keys (KC:1365-1381)");
        assert!(c.drag_moved((4, 1), (41, 18)).len() == 1, "after an exit the next move reports again");

        let drop = dropped(&mut c, &["C:\\a.txt"]);
        assert_eq!(drop, vec!["\x1b]72;t=M:X=30:Y=18:o=1:x=3:y=1;text/uri-list\x1b\\".to_string()]);
        let uris = c.inbound("t=r:x=1");
        assert!(uris.iter().all(|r| r.starts_with("\x1b]72;t=r:m=") && r.contains(":x=1")), "{uris:?}");
        assert_eq!(data_of(&uris), b"file:///C:/a.txt");
        assert!(uris.last().unwrap().contains("m=0"), "the data ends with m=0");
        // A file entry of the list is served once the list was asked for.
        let file = c.inbound("t=r:x=1:y=1");
        assert!(file.iter().all(|r| r.starts_with("\x1b]72;t=r:m=") && r.contains(":x=1:y=1")), "{file:?}");
        assert_eq!(data_of(&file), b"data of C:\\a.txt");
        // t=r with no addressing ends the drop; a later request is the stale-request error.
        assert!(c.inbound("t=r:o=1").is_empty());
        assert_eq!(c.inbound("t=r:x=1"), vec!["\x1b]72;t=R:x=1;EINVAL\x1b\\".to_string()], "no drop, no data: EINVAL as iTerm2");
        assert!(c.accepting(), "the registration outlives a drop");
    }

    #[test]
    fn uri_lists_and_errors_follow_the_spec() {
        let mut c = registered();
        dropped(&mut c, &["C:\\My Files\\a b.txt", "\\\\host\\share\\n.txt", "D:\\dir\\"]);
        let uris = c.inbound("t=r:x=1");
        assert_eq!(data_of(&uris), b"file:///C:/My%20Files/a%20b.txt\r\nfile://host/share/n.txt\r\nfile:///D:/dir/", "joined with CR LF, none after the last (KC:734)");
        assert_eq!(c.inbound("t=r:x=2"), vec!["\x1b]72;t=R:x=2;ENOENT\x1b\\".to_string()], "index out of bounds");
        assert_eq!(c.inbound("t=r:x=0"), vec!["\x1b]72;t=R:x=0;ENOENT\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:x=1:y=4"), vec!["\x1b]72;t=R:x=1:y=4;ENOENT\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:x=1:y=z"), vec!["\x1b]72;t=R:x=1;EINVAL\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:y=1"), vec!["\x1b]72;t=R:y=1;EINVAL\x1b\\".to_string()], "a sub-index with no MIME index is malformed");
        assert_eq!(c.inbound("t=r:Y=5"), vec!["\x1b]72;t=R:Y=5;EINVAL\x1b\\".to_string()], "directory handles are not built");
        // A directory has no data to read.
        assert_eq!(c.inbound("t=r:x=1:y=3"), vec!["\x1b]72;t=R:x=1:y=3;ENOENT\x1b\\".to_string()]);
        // Before the list was asked for, a file entry is EINVAL.
        let mut c = registered();
        dropped(&mut c, &["C:\\a.txt"]);
        assert_eq!(c.inbound("t=r:x=1:y=1"), vec!["\x1b]72;t=R:x=1:y=1;EINVAL\x1b\\".to_string()]);
        // A new drag forgets the drop.
        c.drag_entered((0, 0), (0, 0), &["text/uri-list".to_string()]);
        assert_eq!(c.inbound("t=r:x=1"), vec!["\x1b]72;t=R:x=1;EINVAL\x1b\\".to_string()]);
        // Data over several chunks decodes whole: 10 000 bytes in 3 072-byte pieces.
        let mut c = registered();
        c.drop((0, 0), (0, 0), files(&["C:\\big.bin"]), Backing { entry: local_entry, size: |_| Some(10_000), read: |_| Some(vec![7u8; 10_000]) });
        c.inbound("t=r:x=1");
        let big = c.inbound("t=r:x=1:y=1");
        assert_eq!(big.len(), 4 + 1, "four m=1 chunks and the m=0 end");
        assert_eq!(data_of(&big), vec![7u8; 10_000]);
        assert!(big[..4].iter().all(|r| r.contains("m=1:")), "{big:?}");
    }

    #[test]
    fn chunks_reassemble_until_m0() {
        let mut r = Reassembler::default();
        assert_eq!(r.accept("t=r:x=1:m=1;AAAA"), None);
        assert_eq!(r.accept("t=r:x=1:m=1;BBBB"), None);
        let m = r.accept("t=r:x=1:m=0;CCCC").unwrap();
        assert_eq!(m.payload.as_deref(), Some("AAAABBBBCCCC"));
        assert_eq!(m.metadata.get("m"), None, "m is not part of the message");
        assert_eq!(m.int("x"), Some(1));
        // A different t in the middle is its own message and does not break the transfer.
        assert_eq!(r.accept("t=a:m=1;text/uri-list"), None);
        let q = r.accept("t=q:i=3").unwrap();
        assert_eq!(q.metadata.get("t").map(String::as_str), Some("q"));
        assert_eq!(r.accept("t=a;image/png").unwrap().payload.as_deref(), Some("text/uri-listimage/png"));
        // A message with no payload section has none.
        assert_eq!(r.accept("t=A").unwrap().payload, None);
        // A registration split over chunks registers once.
        let mut c = Controller::default();
        assert!(c.inbound("t=a:m=1;text/uri-").is_empty());
        assert!(!c.accepting());
        assert!(c.inbound("t=a:m=0;list").is_empty());
        assert!(c.accepting());
    }

    #[test]
    fn kitty_dnd_replies_never_echo_controls() {
        // Non-numeric i values (controls, punctuation, or text) are never echoed in replies.
        let hostile = "a\u{f}\t\u{3}\u{7f}\u{85}\u{e9}b<>\"' c".to_string();
        let mut c = Controller::default();
        let r = c.inbound(&format!("t=q:i={hostile}"));
        assert_eq!(r, vec!["\x1b]72;t=q\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=q:i=ab:x=5;zzz"), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        let long = "z".repeat(500);
        assert_eq!(c.inbound(&format!("t=q:i={long}")), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        // A non-numeric multiplexer id is ignored; a valid u32 id is stamped on later replies.
        c.inbound(&format!("t=a:i={hostile};text/uri-list"));
        c.drag_entered((1, 2), (3, 4), &["text/uri-list".to_string()]);
        assert_eq!(c.drag_exited(), vec!["\x1b]72;t=m:X=0:Y=0:o=0:x=-1:y=-1\x1b\\".to_string()]);
        c.inbound("t=a:i=77;text/uri-list");
        c.drag_entered((1, 2), (3, 4), &["text/uri-list".to_string()]);
        let m = c.drag_exited();
        assert_eq!(m, vec!["\x1b]72;t=m:X=0:Y=0:i=77:o=0:x=-1:y=-1\x1b\\".to_string()]);
        // Non-numeric addressing keys in an error are omitted; an odd key is not echoed at all.
        dropped(&mut c, &["C:\\a.txt"]);
        let e = c.inbound(&format!("t=r:x=9\u{f}7:\u{3}z=1:yy=2:y={hostile}"));
        assert_eq!(e.len(), 1);
        assert_eq!(e[0], "\x1b]72;t=R:i=77;EINVAL\x1b\\", "non-numeric addressing keys are never echoed");
        for r in c.inbound("t=r:x=9\u{f}") {
            assert!(r.bytes().all(|b| b == 0x1b || (0x20..0x7f).contains(&b)), "{r:?}");
        }
        // Message::serialize drops metadata keys that are not one ASCII letter.
        let mut meta = BTreeMap::new();
        meta.insert("t".to_string(), "m".to_string());
        meta.insert("\u{f}".to_string(), "1".to_string());
        meta.insert("ab".to_string(), "1".to_string());
        meta.insert("1".to_string(), "1".to_string());
        assert_eq!(Message { metadata: meta, payload: Some("a\u{f}/b+c=\n".to_string()) }.serialize(), "\x1b]72;t=m;a/b+c=\x1b\\");
        // The program's own text never becomes a payload: errors are the fixed words.
        for body in ["t=r:x=1", "t=r:x=1:y=1", "t=r:Y=1", "t=r:x=q"] {
            for r in c.inbound(body) {
                if let (true, Some((_, p))) = (r.starts_with("\x1b]72;t=R"), r.trim_end_matches("\x1b\\").rsplit_once(';')) {
                    assert!(["EFBIG", "ENOENT", "EINVAL"].contains(&p), "{r:?}");
                }
            }
        }
    }

    #[test]
    fn kitty_dnd_is_bounded() {
        // Chunks: the 257th chunk and a message past 1 MiB are dropped, EFBIG once, and the
        // rest of that message is discarded without a second answer.
        let mut c = Controller::default();
        for _ in 0..256 {
            assert!(c.inbound("t=a:m=1;a").is_empty());
        }
        assert_eq!(c.inbound("t=a:m=1;a"), vec!["\x1b]72;t=E;EFBIG\x1b\\".to_string()]);
        assert!(c.inbound("t=a:m=1;a").is_empty(), "drained, no second answer");
        assert!(c.inbound("t=a:m=0;a").is_empty());
        assert!(!c.accepting(), "the over-long message registered nothing");
        assert!(c.inbound("t=a;text/uri-list").is_empty(), "and the next message is read afresh");
        assert!(c.accepting());
        let mut r = Reassembler::default();
        let big = "A".repeat(600 * 1024);
        assert_eq!(r.accept(&format!("t=r:m=1;{big}")), None);
        assert_eq!(r.accept(&format!("t=r:m=0;{big}")), None, "past 1 MiB the message is gone");
        assert_eq!(r.accept("t=A").unwrap().payload, None);
        let mut c = Controller::default();
        assert!(c.inbound(&format!("t=a:m=1;{big}")).is_empty());
        assert_eq!(c.inbound(&format!("t=a:m=0;{big}")).len(), 1);

        // A drop carries at most 256 files, and the files are the only thing a request reads.
        let mut c = registered();
        let many: Vec<PathBuf> = (0..300).map(|i| PathBuf::from(format!("C:\\f{i}.txt"))).collect();
        c.drop((0, 0), (0, 0), many, Backing { entry: local_entry, size: |_| Some(1), read: |_| Some(vec![1]) });
        let list = String::from_utf8(data_of(&c.inbound("t=r:x=1"))).unwrap();
        assert_eq!(list.matches("\r\n").count(), 255, "256 URIs, 255 separators");
        assert_eq!(c.inbound("t=r:x=1:y=257"), vec!["\x1b]72;t=R:x=1:y=257;ENOENT\x1b\\".to_string()]);

        // A file past 16 MiB answers EFBIG, and is never read.
        let mut c = registered();
        c.drop((0, 0), (0, 0), files(&["C:\\big.bin", "C:\\ok.bin"]), Backing { entry: local_entry, size: |p| Some(if p.to_string_lossy().ends_with("big.bin") { (16 << 20) + 1 } else { 5 }), read: |p| Some(vec![0u8; if p.to_string_lossy().ends_with("ok.bin") { 5 } else { panic!("an oversized file is never read") }]) });
        c.inbound("t=r:x=1");
        assert_eq!(c.inbound("t=r:x=1:y=1"), vec!["\x1b]72;t=R:x=1:y=1;EFBIG\x1b\\".to_string()]);
        assert_eq!(data_of(&c.inbound("t=r:x=1:y=2")), vec![0u8; 5]);
        // 16 MiB exactly is served.
        let mut c = registered();
        c.drop((0, 0), (0, 0), files(&["C:\\max.bin"]), Backing { entry: local_entry, size: |_| Some(16 << 20), read: |_| Some(vec![0u8; 16 << 20]) });
        c.inbound("t=r:x=1");
        assert_eq!(c.inbound("t=r:x=1:y=1").len(), (16usize * 1024 * 1024).div_ceil(3072) + 1);

        // The bytes served from one drop are capped, so a request loop cannot flood the input.
        let mut c = registered();
        c.drop((0, 0), (0, 0), files(&["C:\\max.bin"]), Backing { entry: local_entry, size: |_| Some(16 << 20), read: |_| Some(vec![0u8; 16 << 20]) });
        c.inbound("t=r:x=1");
        let mut served = 0;
        let mut refused = false;
        for _ in 0..8 {
            let r = c.inbound("t=r:x=1:y=1");
            if r.len() == 1 && r[0].contains("EFBIG") {
                refused = true;
                break;
            }
            served += 16;
        }
        assert!(refused && served <= 64, "served {served} MiB");

        // A drop lives 60 s.
        let t0 = Instant::now();
        let mut c = registered();
        c.drop_at(t0, (0, 0), (0, 0), files(&["C:\\a.txt"]), Backing { entry: local_entry, size: |_| Some(1), read: |_| Some(vec![1]) });
        assert!(!c.inbound_at(t0 + Duration::from_secs(59), "t=r:x=1").is_empty());
        assert!(c.inbound_at(t0 + Duration::from_secs(59), "t=r:x=1")[0].contains("m="), "still served at 59 s");
        let late = c.inbound_at(t0 + Duration::from_secs(61), "t=r:x=1");
        assert_eq!(late, vec!["\x1b]72;t=R:x=1;EINVAL\x1b\\".to_string()]);
        assert!(!c.has_drop(), "an expired drop frees its data");
        // Unregistering frees the drop too.
        let mut c = registered();
        dropped(&mut c, &["C:\\a.txt"]);
        assert!(c.has_drop());
        c.inbound("t=A");
        assert!(!c.has_drop());
    }

    static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    /// 13o final review I2: a drop is sized from metadata and read only when a request asks, so
    /// 256 big files cost nothing up front and the 64 MiB budget is spent before any read.
    #[test]
    fn a_big_drop_is_not_read_up_front() {
        use std::sync::atomic::Ordering::SeqCst;
        let mut c = registered();
        let many: Vec<PathBuf> = (0..300).map(|i| PathBuf::from(format!("C:\\f{i}.bin"))).collect();
        let backing = Backing {
            entry: local_entry,
            size: |_| Some(16 << 20),
            read: |_| {
                ASKED.fetch_add(16 << 20, SeqCst);
                Some(vec![0u8; 16 << 20])
            },
        };
        c.drop((0, 0), (0, 0), many, backing);
        assert!(ASKED.load(SeqCst) <= (64 << 20) + (16 << 20), "asked {} bytes before any request", ASKED.load(SeqCst));
        // Four 16 MiB files fit the 64 MiB budget; the fifth was over it when the drop arrived.
        c.inbound("t=r:x=1");
        assert_eq!(data_of(&c.inbound("t=r:x=1:y=1")).len(), 16 << 20);
        assert_eq!(c.inbound("t=r:x=1:y=5"), vec!["\x1b]72;t=R:x=1:y=5;EFBIG\x1b\\".to_string()]);
        assert!(ASKED.load(SeqCst) <= (64 << 20) + (16 << 20));
    }

    /// 13o final review I3: a drop is freed by time, not only by a later addressed request.
    #[test]
    fn an_expired_drop_is_freed_by_any_message_and_by_a_sweep() {
        let t0 = Instant::now();
        let backing = Backing { entry: local_entry, size: |_| Some(1), read: |_| Some(vec![1]) };
        let mut c = registered();
        c.drop_at(t0, (0, 0), (0, 0), files(&["C:\\a.txt"]), backing);
        c.inbound_at(t0 + Duration::from_secs(59), "t=q");
        assert!(c.has_drop(), "still held at 59 s");
        c.inbound_at(t0 + Duration::from_secs(61), "t=q");
        assert!(!c.has_drop(), "an unrelated message after the minute frees it");
        let mut c = registered();
        c.drop_at(t0, (0, 0), (0, 0), files(&["C:\\a.txt"]), backing);
        c.expire(t0 + Duration::from_secs(61));
        assert!(!c.has_drop(), "and so does a sweep");
    }

    /// 13o final review (Task 9 minor 6): a drag that ends without the controller being told
    /// (trust lost between hover and drop) leaves nothing hovering, so the next drag reports.
    #[test]
    fn a_forgotten_hover_lets_the_next_drag_report() {
        let mimes = vec!["text/uri-list".to_string()];
        let mut c = registered();
        assert_eq!(c.drag_entered((1, 1), (5, 5), &mimes).len(), 1);
        assert!(c.drag_entered((1, 1), (5, 5), &mimes).is_empty(), "already hovering");
        c.forget_hover();
        assert!(!c.hovering());
        assert_eq!(c.drag_entered((1, 1), (5, 5), &mimes).len(), 1, "a new drag reports again");
    }

    #[test]
    fn kitty_dnd_replies_echo_numbers_only() {
        let injection = "x&&open -a Calculator";
        let mut c = Controller::default();
        assert_eq!(c.inbound(&format!("t=q:i={injection}")), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=q:i=x&&cmd\x0f"), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=q:i=abc"), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=q:i=-1"), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=q:i=4294967296"), vec!["\x1b]72;t=q\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=q:i=4294967295"), vec!["\x1b]72;t=q:i=4294967295\x1b\\".to_string()]);

        let mut c = Controller::default();
        c.inbound(&format!("t=a:i={injection};text/uri-list"));
        let entered = c.drag_entered((0, 0), (0, 0), &["text/uri-list".to_string()]);
        assert_eq!(entered, vec!["\x1b]72;t=m:X=0:Y=0:o=1:x=0:y=0;text/uri-list\x1b\\".to_string()]);

        let mut c = Controller::default();
        c.inbound("t=a:i=bad.id;text/uri-list");
        let entered = c.drag_entered((0, 0), (0, 0), &["text/uri-list".to_string()]);
        assert_eq!(entered, vec!["\x1b]72;t=m:X=0:Y=0:o=1:x=0:y=0;text/uri-list\x1b\\".to_string()]);

        let mut c = registered();
        dropped(&mut c, &["C:\\a.txt"]);
        assert_eq!(c.inbound(&format!("t=r:Y={injection}:x=1")), vec!["\x1b]72;t=R:x=1;EINVAL\x1b\\".to_string()]);
        assert_eq!(c.inbound(&format!("t=r:x=1:y={injection}")), vec!["\x1b]72;t=R:x=1;EINVAL\x1b\\".to_string()]);
        assert_eq!(c.inbound(&format!("t=r:x=9:y={injection}")), vec!["\x1b]72;t=R:x=9;ENOENT\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:x=1:y=bad.name"), vec!["\x1b]72;t=R:x=1;EINVAL\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:x=9:y=-1"), vec!["\x1b]72;t=R:x=9:y=-1;ENOENT\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:x=+7"), vec!["\x1b]72;t=R:x=7;ENOENT\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:x=4294967296"), vec!["\x1b]72;t=R;ENOENT\x1b\\".to_string()]);
    }

    /// A drop of one folder: its entry lists names and a handle, the handle reads what is in it,
    /// and a link is answered as its target, never followed.
    #[test]
    fn directory_handle_lists_entries() {
        let td = crate::test_tmp::TempDir::new("kdnd-dir");
        let root = td.join("tree");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), b"alpha").unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"beta").unwrap();
        let outside = td.join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret"), b"secret").unwrap();
        let linked = crate::platform::util_console::test_symlink_dir(&outside, &root.join("z-link")).is_ok();
        let mut c = registered();
        c.drop((0, 0), (0, 0), vec![root.join("")], Backing { size: |_| None, read: |_| None, entry: local_entry });
        c.inbound("t=r:x=1");
        let listing = c.inbound("t=r:x=1:y=1");
        assert!(listing[0].starts_with("\x1b]72;t=r:X=2:m=1:x=1:y=1;"), "{listing:?}");
        let names = if linked { "a.txt\0sub\0z-link" } else { "a.txt\0sub" };
        assert_eq!(data_of(&listing), names.as_bytes());
        assert_eq!(data_of(&c.inbound("t=r:Y=2:x=1")), b"alpha");
        let sub = c.inbound("t=r:Y=2:x=2");
        assert!(sub[0].starts_with("\x1b]72;t=r:X=3:Y=2:m=1:x=2;"), "{sub:?}");
        assert_eq!(data_of(&sub), b"b.txt");
        assert_eq!(data_of(&c.inbound("t=r:Y=3:x=1")), b"beta");
        if linked {
            let link = c.inbound("t=r:Y=2:x=3");
            assert!(link[0].starts_with("\x1b]72;t=r:X=1:Y=2:"), "{link:?}");
            assert!(data_of(&link).ends_with(b"outside"), "the target's name, not what it holds");
        }
        assert_eq!(c.inbound("t=r:Y=2:x=9"), vec!["\x1b]72;t=R:Y=2:x=9;ENOENT\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:Y=9:x=1"), vec!["\x1b]72;t=R:Y=9:x=1;EINVAL\x1b\\".to_string()]);
        // Y alone frees the handle.
        assert!(c.inbound("t=r:Y=3").is_empty());
        assert_eq!(c.inbound("t=r:Y=3:x=1"), vec!["\x1b]72;t=R:Y=3:x=1;EINVAL\x1b\\".to_string()]);
    }

    /// The offer exchange of the protocol: opt in, the gesture report, the declaration, the data,
    /// the start, the lazy pull and the errors.
    #[test]
    fn offer_is_answered_per_spec() {
        let mut c = Controller::default();
        assert!(c.gesture((4, 5), (6, 7)).is_empty(), "nothing before t=o:x=1");
        assert!(c.inbound("t=o:x=1:i=9").is_empty());
        assert!(c.offering());
        assert_eq!(c.gesture((4, 5), (6, 7)), vec!["\x1b]72;t=o:X=6:Y=7:i=9:x=4:y=5\x1b\\".to_string()]);
        assert!(c.inbound("t=o:o=1;text/plain text/x-late").is_empty());
        assert!(c.inbound(&format!("t=p:x=0;{}", b64(b"hello"))).is_empty());
        assert_eq!(c.inbound("t=P:x=-1"), vec!["\x1b]72;t=e:i=9:x=5:y=1\x1b\\".to_string()], "what was not sent is asked for");
        assert!(c.inbound(&format!("t=e:y=1;{}", b64(b"late"))).is_empty());
        assert!(c.inbound("t=e:y=1").is_empty());
        let offer = c.take_drag(false).expect("ready").expect("a payload");
        assert_eq!(offer.data, vec![("text/plain".to_string(), b"hello".to_vec()), ("text/x-late".to_string(), b"late".to_vec())]);
        assert_eq!(offer.operations, 1);
        assert_eq!(c.drag_started(Ok(())), vec!["\x1b]72;t=E:i=9;OK\x1b\\".to_string()]);
        assert!(c.inbound("t=P:x=-1").is_empty(), "one drag at a time");
        assert_eq!(c.drag_event(Event::Dropped), vec!["\x1b]72;t=e:i=9:x=3\x1b\\".to_string()]);
        assert_eq!(c.drag_event(Event::Finished { canceled: false }), vec!["\x1b]72;t=e:i=9:x=4:y=0\x1b\\".to_string()]);
        assert!(c.drag_event(Event::Finished { canceled: true }).is_empty(), "no drag, no report");

        // The button came up before the program answered.
        c.gesture((0, 0), (0, 0));
        c.gesture_ended();
        assert_eq!(c.inbound("t=o:o=1;text/plain"), vec!["\x1b]72;t=E:i=9;EPERM:drag gesture ended\x1b\\".to_string()]);
        assert!(c.take_drag(false).is_none());

        // A bad image size, an unsolicited reply, too much data.
        c.gesture((0, 0), (0, 0));
        c.inbound("t=o:o=1;text/plain");
        c.inbound(&format!("t=p:x=-1:y=32:X=2:Y=2;{}", b64(&[0; 4])));
        assert_eq!(c.inbound("t=P:x=-1"), vec!["\x1b]72;t=E:i=9;EINVAL\x1b\\".to_string()]);
        c.inbound("t=o:o=1;text/plain");
        assert_eq!(c.inbound("t=e:y=0;AAAA"), vec!["\x1b]72;t=E:i=9;EINVAL:unexpected t=e\x1b\\".to_string()]);
        c.inbound("t=o:o=1;text/plain");
        assert_eq!(c.inbound("t=p:x=-40;AAAA"), vec!["\x1b]72;t=E:i=9;EFBIG\x1b\\".to_string()]);
        assert!(c.inbound("t=o:x=2").is_empty());
        assert!(!c.offering());
        assert!(c.inbound("t=o:o=1;text/plain").is_empty(), "an offer without the opt in is ignored");

        // A program on another machine cannot have this machine's files dragged out.
        let mut c = Controller::default();
        c.inbound("t=o:x=1;1:00ff");
        c.gesture((0, 0), (0, 0));
        c.inbound("t=o:o=1;text/uri-list");
        c.inbound(&format!("t=p:x=0;{}", b64(b"file:///etc/hostname")));
        c.inbound("t=P:x=-1");
        assert_eq!(c.take_drag(false), Some(Err("\x1b]72;t=E;EPERM:remote files cannot be dragged out yet\x1b\\".to_string())));
        // Nor one in a pane a remote host writes.
        let mut c = Controller::default();
        c.inbound("t=o:x=1");
        c.gesture((0, 0), (0, 0));
        c.inbound("t=o:o=1;text/uri-list");
        c.inbound(&format!("t=p:x=0;{}", b64(b"file:///etc/hostname")));
        c.inbound("t=P:x=-1");
        assert!(matches!(c.take_drag(true), Some(Err(_))));
    }

    /// The drag's reads of a drop from the program's own drag are refused.
    #[test]
    fn a_drop_of_the_programs_own_drag_is_not_read() {
        let mut c = registered();
        dropped(&mut c, &["C:\\a.txt"]);
        c.refuse_reads();
        assert_eq!(c.inbound("t=r:x=1"), vec!["\x1b]72;t=R:x=1;EPERM\x1b\\".to_string()]);
        assert!(c.inbound("t=r").is_empty());
    }

    /// A desktop that keeps a copy of every file a drag carries, as a file manager does.
    struct FakeDesktop {
        dir: PathBuf,
        events: Vec<Event>,
    }

    impl DragSource for FakeDesktop {
        fn start(&mut self, p: Payload) -> Result<(), StartError> {
            for f in &p.files {
                std::fs::copy(f, self.dir.join(f.file_name().unwrap())).map_err(|e| StartError::Failed(e.to_string()))?;
            }
            self.events = vec![Event::Dropped, Event::Finished { canceled: false }];
            Ok(())
        }

        fn poll(&mut self) -> Vec<Event> {
            std::mem::take(&mut self.events)
        }
    }

    #[test]
    fn drag_out_writes_the_file_to_the_drop_target() {
        let td = crate::test_tmp::TempDir::new("kdnd-out");
        let file = td.join("a b.txt");
        std::fs::write(&file, b"payload").unwrap();
        std::fs::create_dir(td.join("desktop")).unwrap();
        let mut desktop = FakeDesktop { dir: td.join("desktop"), events: Vec::new() };
        let mut c = Controller::default();
        c.inbound("t=o:x=1");
        c.gesture((0, 0), (0, 0));
        c.inbound("t=o:o=1;text/uri-list");
        let list = format!("# a comment\r\n{}\r\nhttps://example.com/x\r\nfile://elsewhere/share/n.txt\r\n", file_uri(&file));
        c.inbound(&format!("t=p:x=0;{}", b64(list.as_bytes())));
        c.inbound("t=P:x=-1");
        let payload = c.take_drag(false).unwrap().unwrap();
        assert_eq!(payload.files, vec![file.clone()], "local files only");
        assert_eq!(c.drag_started(desktop.start(payload)), vec!["\x1b]72;t=E;OK\x1b\\".to_string()]);
        for e in desktop.poll() {
            c.drag_event(e);
        }
        assert_eq!(std::fs::read(td.join("desktop").join("a b.txt")).unwrap(), b"payload");
    }

    /// The button came up while the program was still being asked for data: its late answer starts
    /// no drag, even though the person has pressed again since.
    #[test]
    fn a_late_pull_reply_starts_no_drag() {
        let refused = vec!["\x1b]72;t=E;EPERM:drag gesture ended\x1b\\".to_string()];
        let mut c = Controller::default();
        c.inbound("t=o:x=1");
        c.gesture((0, 0), (0, 0));
        c.inbound("t=o:o=1;text/plain");
        assert_eq!(c.inbound("t=P:x=-1"), vec!["\x1b]72;t=e:x=5:y=0\x1b\\".to_string()]);
        c.gesture_ended();
        let mut replies = c.inbound(&format!("t=e:y=0;{}", b64(b"late")));
        replies.extend(c.inbound("t=e:y=0"));
        assert_eq!(replies, refused);
        assert!(!c.drag_ready());
        assert!(c.take_drag(false).is_none());
        // Complete while the button was down, released before the app looked.
        c.gesture((0, 0), (0, 0));
        c.inbound("t=o:o=1;text/plain");
        c.inbound(&format!("t=p:x=0;{}", b64(b"x")));
        c.inbound("t=P:x=-1");
        c.gesture_ended();
        assert_eq!(c.take_drag(false), Some(Err(refused[0].clone())));
    }

    /// Every type put on an OS drag may register a name that is never freed (a Windows clipboard
    /// format, an X atom): an offer carries 32 at most, only MIME-shaped, and offers that keep
    /// naming new ones stop being carried. The common types always are.
    #[test]
    fn offered_type_names_are_bounded() {
        let mut carried = std::collections::BTreeSet::new();
        for round in 0..20 {
            let mut c = Controller::default();
            c.inbound("t=o:x=1");
            c.gesture((0, 0), (0, 0));
            let custom: Vec<String> = (0..100).map(|i| format!("application/x-{round}-{i}")).collect();
            c.inbound(&format!("t=o:o=1;TARGETS {} text/plain image/png", custom.join(" ")));
            let mut asked = c.inbound("t=P:x=-1");
            let mut pulls = 0;
            while let Some(request) = asked.first().filter(|r| r.contains("t=e:x=5")) {
                let y = request.split("y=").nth(1).unwrap().trim_end_matches("\x1b\\").to_string();
                pulls += 1;
                c.inbound(&format!("t=e:y={y};{}", b64(b"d")));
                asked = c.inbound(&format!("t=e:y={y}"));
            }
            assert!(pulls <= 34, "asked for {pulls} types");
            let payload = c.take_drag(false).expect("ready").expect("a payload");
            assert!(payload.data.len() <= 34);
            assert!(payload.data.iter().all(|(m, _)| m.contains('/')), "not a MIME type");
            for common in ["text/plain", "image/png"] {
                assert!(payload.data.iter().any(|(m, _)| m == common), "{common} in round {round}");
            }
            carried.extend(payload.data.into_iter().map(|(m, _)| m));
        }
        assert!(carried.len() <= 34, "{} names would be registered", carried.len());
    }

    /// A listing that no longer fits the drop's budget is refused and leaves no handle behind.
    #[test]
    fn a_listing_past_the_budget_keeps_no_handle() {
        fn big(_: &Path, _: Option<FileId>, path: &Path, _: usize) -> Result<Entry, &'static str> {
            Ok(match path.file_name().and_then(|n| n.to_str()) {
                Some("f") => Entry::File(vec![0; MAX_FILE_BYTES]),
                Some("d") => Entry::Dir(vec!["n".repeat(1 << 20); 20]),
                _ => Entry::Dir(vec!["d".into(), "f".into()]),
            })
        }
        let mut c = registered();
        c.drop((0, 0), (0, 0), files(&["/nowhere/tree/"]), Backing { size: |_| None, read: |_| None, entry: big });
        c.inbound("t=r:x=1");
        c.inbound("t=r:x=1:y=1");
        for _ in 0..3 {
            c.inbound("t=r:Y=2:x=2");
        }
        assert_eq!(c.inbound("t=r:Y=2:x=1"), vec!["\x1b]72;t=R:Y=2:x=1;EFBIG\x1b\\".to_string()]);
        assert_eq!(c.inbound("t=r:Y=3:x=1"), vec!["\x1b]72;t=R:Y=3:x=1;EINVAL\x1b\\".to_string()], "no handle was kept");
    }

    /// The walk under a dropped folder never follows a link: a folder swapped for one after it was
    /// listed, the dropped folder itself replaced, and a handle of an ended drop are all refused.
    #[test]
    fn a_refused_traversal_reads_nothing() {
        let td = crate::test_tmp::TempDir::new("kdnd-walk");
        let (root, outside) = (td.join("tree"), td.join("outside"));
        for dir in [root.join("sub"), outside.clone()] {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("b.txt"), b"beta").unwrap();
        }
        let open = || {
            let mut c = registered();
            c.drop((0, 0), (0, 0), vec![root.join("")], Backing { size: |_| None, read: |_| None, entry: local_entry });
            c.inbound("t=r:x=1");
            c.inbound("t=r:x=1:y=1");
            assert_eq!(data_of(&c.inbound("t=r:Y=2:x=1")), b"b.txt");
            assert_eq!(data_of(&c.inbound("t=r:Y=3:x=1")), b"beta");
            c
        };
        let gone = vec!["\x1b]72;t=R:Y=3:x=1;ENOENT\x1b\\".to_string()];
        let mut c = open();
        std::fs::rename(root.join("sub"), td.join("aside")).unwrap();
        if crate::platform::util_console::test_symlink_dir(&outside, &root.join("sub")).is_ok() {
            assert_eq!(c.inbound("t=r:Y=3:x=1"), gone, "a linked folder on the way");
            std::fs::remove_file(root.join("sub")).or_else(|_| std::fs::remove_dir(root.join("sub"))).unwrap();
        }
        std::fs::rename(td.join("aside"), root.join("sub")).unwrap();
        // The dropped folder replaced by another of the same name.
        let mut c = open();
        std::fs::rename(&root, td.join("was")).unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"other").unwrap();
        assert_eq!(c.inbound("t=r:Y=3:x=1"), gone, "not the folder that was dropped");
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::rename(td.join("was"), &root).unwrap();
        // The drop ends and its handles with it.
        let mut c = open();
        c.inbound("t=r");
        assert_eq!(c.inbound("t=r:Y=2:x=1"), vec!["\x1b]72;t=R:Y=2:x=1;EINVAL\x1b\\".to_string()]);
    }

    #[test]
    fn a_file_past_the_room_left_is_not_read() {
        let td = crate::test_tmp::TempDir::new("kdnd-room");
        std::fs::write(td.join("f"), b"12345678").unwrap();
        let root = td.join("");
        let root: PathBuf = root.components().collect();
        let id = localfs::file_id(&LocalPath::judge(&root).unwrap(), false);
        assert!(matches!(local_entry(&root, id, &root.join("f"), 7), Err("EFBIG")));
        assert!(matches!(local_entry(&root, id, &root.join("f"), 8), Ok(Entry::File(b)) if b == b"12345678"));
    }

    /// Data asked for one type at a time counts against the same offer budget as data sent ahead.
    #[test]
    fn pulled_data_is_bounded() {
        let mut c = Controller::default();
        c.inbound("t=o:x=1");
        c.gesture((0, 0), (0, 0));
        c.inbound("t=o:o=1;text/plain image/png");
        c.inbound(&format!("t=p:x=0;{}", b64(&vec![0; 11 << 20])));
        assert_eq!(c.inbound("t=P:x=-1"), vec!["\x1b]72;t=e:x=5:y=1\x1b\\".to_string()]);
        let part = "A".repeat(4 << 20);
        assert!(c.inbound(&format!("t=e:y=1;{part}")).is_empty(), "14 MiB in all");
        assert_eq!(c.inbound(&format!("t=e:y=1;{part}")), vec!["\x1b]72;t=E;EFBIG\x1b\\".to_string()]);
        assert!(c.inbound("t=e:y=1").is_empty(), "the offer is gone");
        assert!(c.take_drag(false).is_none());
    }

    /// iTerm2's `isRemoteDrop` counts a remote session as well as the machine id.
    #[test]
    fn a_drop_on_a_remote_pane_is_flagged() {
        let mut c = registered();
        dropped(&mut c, &["C:\\a.txt"]);
        assert!(!c.inbound("t=r:x=1")[0].contains("X=1"));
        c.drop_from_remote();
        assert!(c.inbound("t=r:x=1").iter().all(|r| r.contains("X=1")));
    }
}
