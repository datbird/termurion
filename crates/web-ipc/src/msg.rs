use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{MAX_BLOB, MAX_PACKET, PROTO};

pub const MAX_URL: usize = 8192;
pub const MAX_TITLE: usize = 1024;
pub const MAX_MESSAGE: usize = 64 * 1024;
pub const MAX_DIMENSION: u32 = 16384;
pub const MAX_FRAME_BUFFERS: u8 = 2;
pub const MAX_WHY: usize = 1024;
pub const MAX_INLINE_BYTES: usize = 12 * 1024;
pub const MAX_NAME: usize = 1024;
pub const MAX_NOTE_TITLE: usize = 256;
pub const MAX_NOTE_BODY: usize = 1024;
pub const MAX_CHALLENGE: usize = 1024;
pub const MAX_MENU_ENTRIES: usize = 64;
pub const MAX_MENU_LABEL: usize = 256;
pub const MAX_MENU_LINK_TEXT: usize = 1024;
pub const MAX_RESOURCE_FRAMES: usize = 256;
pub const MAX_RESOURCES_PER_FRAME: usize = 100_000;
/// The most entries, and bytes of url and mime, a whole tree holds. Together they keep what a reader
/// builds from a hostile tree under about 64 MB.
pub const MAX_TREE_RESOURCES: usize = 150_000;
pub const MAX_TREE_STRING_BYTES: usize = 24 * 1024 * 1024;
/// The most JSON a tree may be: it also bounds the parser's buffer for one escaped string.
pub const MAX_TREE_BLOB: usize = 32 * 1024 * 1024;
pub const MAX_SCRIPTS: usize = 32;
pub const MAX_FILTERS: usize = 32;
pub const MAX_HEADERS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProtoError {
    WrongVersion { got: u32, expected: u32 },
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProtoError::WrongVersion { got, expected } => {
                write!(f, "wrong ipc protocol version: got {got}, expected {expected}")
            }
        }
    }
}

impl std::error::Error for ProtoError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooBig,
    Json,
    Bound(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::TooBig => write!(f, "packet exceeds MAX_PACKET"),
            DecodeError::Json => write!(f, "invalid or unexpected json packet"),
            DecodeError::Bound(field) => write!(f, "packet field out of bounds: {field}"),
        }
    }
}

impl std::error::Error for DecodeError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EncodeError {
    TooBig,
    Json,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EncodeError::TooBig => write!(f, "encoded packet exceeds MAX_PACKET"),
            EncodeError::Json => write!(f, "failed to serialize packet"),
        }
    }
}

impl std::error::Error for EncodeError {}

/// Verifies the protocol version from a `Hello` message.
pub fn check_hello(proto: u32) -> Result<(), ProtoError> {
    if proto == PROTO {
        Ok(())
    } else {
        Err(ProtoError::WrongVersion { got: proto, expected: PROTO })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum StoreWire {
    Default,
    Browser,
    BrowserDevNull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum WorldWire {
    Page,
    Client,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum KeyKindWire {
    Down,
    RawDown,
    Up,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum MouseKindWire {
    Pressed,
    Released,
    Moved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum MouseButtonWire {
    None,
    Left,
    Middle,
    Right,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyEventWire {
    pub kind: KeyKindWire,
    pub key: String,
    pub code: String,
    pub vk: u32,
    pub text: Option<String>,
    pub mods: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MouseEventWire {
    pub kind: MouseKindWire,
    pub x: f64,
    pub y: f64,
    pub button: MouseButtonWire,
    pub clicks: u32,
    pub mods: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum NoteReportWire {
    Shown,
    Closed,
    Release,
    Clicked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PolicyActWire {
    Use,
    Ignore,
    Park,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum PayloadWire {
    Inline { text: String },
    Blob { len: usize },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum BytesWire {
    Inline { data: Vec<u8> },
    Blob { len: usize },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewSetupWire {
    pub user_agent: Option<String>,
    pub scripts: Vec<String>,
    pub devtools: bool,
    pub new_windows: bool,
    pub resource_filters: Vec<String>,
    pub transparent: bool,
    pub scale: Option<f64>,
    pub in_private: bool,
    pub web_message: bool,
    pub favicon: bool,
    pub context_menu: bool,
    pub permissions: bool,
    pub fail_cert_errors: bool,
    pub basic_auth: bool,
    pub downloads: bool,
    pub adblock: bool,
    pub suppress_interruptions: bool,
    pub register_schemes: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum Op {
    Navigate { url: String },
    NavigateModel { url: String },
    NavigateTermurion { url: String },
    Resize { w: u32, h: u32 },
    SetVisible { on: bool },
    Focus,
    PostJson { json: String },
    GoBack,
    GoForward,
    Reload,
    Stop,
    SetZoom { factor: f64 },
    DeleteAllCookies,
    ClearBrowsingData,
    AddExtension { folder: String },
    ListExtensions,
    SetExtensionEnabled { id: String, on: bool },
    RemoveExtension { id: String },
    Capture { jpeg: bool },
    PrintPdf,
    AllowScriptDialogs,
    NotificationReport { report_token: u64, report: NoteReportWire },
    SetMuted { on: bool },
    SetPermissionState { seq: u64, kind: i32, origin: String, state: i32 },
    ReadPermissionStates,
    CancelDownload { id: u64 },
    WatchFrames,
    OpenWorld,
    InstallWorldScript { world: WorldWire, source: PayloadWire, all_frames: bool },
    RemoveWorldScript { id: String },
    SetWorldOpen { open: bool },
    EvalInWorld { frame: Option<u64>, script: PayloadWire },
    EvalInPage { frame: Option<u64>, script: PayloadWire, await_promise: bool, allow_unsafe_eval: bool },
    ResourceTree,
    ReadFrameResource { frame: Option<u64>, url: String, cap: usize },
    InsertText { text: String },
    DispatchKey { event: KeyEventWire },
    DispatchMouse { event: MouseEventWire },
    ResetNavigationHistory,
    SetAdblockRules { json: Option<PayloadWire> },
    SetSuppressInterruptions { suppress: bool },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum InputWire {
    Key {
        kind: KeyKindWire,
        keyval: u32,
        keycode: u32,
        key: String,
        code: String,
        vk: u32,
        text: Option<String>,
        mods: u8,
    },
    Mouse {
        kind: MouseKindWire,
        x: f64,
        y: f64,
        button: MouseButtonWire,
        clicks: u32,
        mods: u8,
    },
    Wheel {
        dx: f64,
        dy: f64,
        x: f64,
        y: f64,
        mods: u8,
    },
    Text {
        text: String,
    },
    Focus {
        gained: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum MenuEntryWire {
    Custom { id: u32, label: String, enabled: bool, icon_png: Option<Vec<u8>> },
    Separator,
    Native,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum AnswerWire {
    Policy { act: PolicyActWire },
    RequestContinue,
    RequestBlock,
    RequestRespond {
        status: u16,
        mime: String,
        body: BytesWire,
        headers: Vec<(String, String)>,
    },
    ContextMenu { entries: Vec<MenuEntryWire> },
    Permission { allow: bool },
    BasicAuth { credentials: Option<(String, String)> },
    Download { id: u64, path: Option<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum ToHelper {
    Hello {
        proto: u32,
    },
    CreateEnv {
        env: u32,
        store: StoreWire,
        data_dir: Option<String>,
        ephemeral: bool,
        proxy: Option<(String, u16)>,
        scale: u32,
    },
    CreateView {
        env: u32,
        view: u64,
        setup: ViewSetupWire,
        w: u32,
        h: u32,
    },
    Call {
        view: u64,
        token: u64,
        op: Op,
    },
    Input {
        view: u64,
        ev: InputWire,
    },
    Answer {
        view: u64,
        token: u64,
        answer: AnswerWire,
    },
    FrameAck {
        view: u64,
        buf: u8,
    },
    CloseView {
        view: u64,
    },
    Quit,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuTargetWire {
    pub kind: i32,
    pub editable: bool,
    pub main_frame: bool,
    pub page_uri: String,
    pub frame_uri: String,
    pub link: Option<String>,
    pub link_text: Option<String>,
    pub source: Option<String>,
    pub selection: Option<String>,
    pub x: i32,
    pub y: i32,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NavInfoWire {
    pub target: String,
    pub source: Option<String>,
    pub user: bool,
    pub redirect: bool,
    pub nav: u64,
    pub new_window: bool,
    #[serde(default)]
    pub is_history: bool,
    #[serde(default = "default_true")]
    pub is_main_frame: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameResourcesWire {
    pub frame: Option<u64>,
    pub url: String,
    pub resources: Vec<(String, String)>,
}

pub use crate::tree::{decode_ext_resource_tree, decode_resource_tree};

/// The bounds of a resource tree that came in a packet.
fn check_resource_frames(frames: &[FrameResourcesWire]) -> Result<(), DecodeError> {
    if frames.len() > MAX_RESOURCE_FRAMES {
        return Err(DecodeError::Bound("resource_frames"));
    }
    for f in frames {
        check_len(&f.url, MAX_URL, "frame_url")?;
        if f.resources.len() > MAX_RESOURCES_PER_FRAME {
            return Err(DecodeError::Bound("frame_resources"));
        }
        for (u, mime) in &f.resources {
            check_len(u, MAX_URL, "resource_url")?;
            check_len(mime, 256, "resource_mime")?;
        }
    }
    Ok(())
}

/// Events a helper process may post for a view.
///
/// Security invariant: no variant carries a filesystem path, command, or file request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum EventWire {
    Created,
    Failed { why: String },
    ProcessFailed { kind: i32 },
    Navigated { ok: bool, status: i32, http: i32, url: String, nav: u64 },
    Source { url: String },
    Title { title: String },
    Favicon { bytes: Vec<u8> },
    Message { json: String, source: String },
    ScriptDone { token: u64, ok: bool, text: String },
    NewWindow { url: String },
    Key { vk: u32, mods: u8, taken: bool },
    Focus { gained: bool },
    History { back: bool, forward: bool },
    Loading { loading: bool },
    Request { token: u64, url: String, context: i32, top_url: String },
    ExternalUri { url: String, user: bool },
    Refused { url: String, user: bool },
    DataCleared { ok: bool },
    FrameCreated { frame: u64, name: String },
    FrameGone { frame: u64 },
    FrameMessage { frame: u64, json: String, source: String },
    Starting { url: String, kind: i32, user: bool, redirect: bool, nav: u64 },
    Policy { token: u64, info: NavInfoWire },
    DocumentMethod { nav: u64, method: String },
    ContextMenu { token: u64, target: MenuTargetWire },
    ContextMenuPicked { token: u64, id: u32 },
    Permission { token: u64, kind: i32, uri: String },
    NotificationShown { token: u64, origin: String, title: String, body: String },
    NotificationClosed { token: u64 },
    AudioPlaying { playing: bool },
    Committed { nav: u64 },
    Response { nav: u64, status: i32 },
    BasicAuth { token: u64, uri: String, challenge: String },
    DownloadStarting { token: u64, url: String, total: Option<u64> },
    DownloadProgress { id: u64, received: u64, total: Option<u64> },
    DownloadDone { id: u64, ok: bool, why: Option<String> },
    DownloadRefused,
    Extensions { list: Vec<(String, String, bool)> },
    ExtensionAdded { token: u64, ok: bool, id: String, name: String, why: String },
    WorldMessage { frame: Option<u64>, origin: String, payload: String },
    WorldFrame { frame: Option<u64>, alive: bool },
    WorldReset,
    ResourceTree { token: u64, ok: bool, frames: Vec<FrameResourcesWire>, err: Option<String> },
    ResourceReadFailed { token: u64, why: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", deny_unknown_fields)]
pub enum FromHelper {
    Hello {
        proto: u32,
        webkit: (u32, u32, u32),
    },
    Event {
        view: u64,
        ev: EventWire,
    },
    Frame {
        view: u64,
        buf: u8,
        w: u32,
        h: u32,
        stride: u32,
        damage: [u32; 4],
    },
    Blob {
        view: u64,
        token: u64,
        len: usize,
    },
    Fatal {
        why: String,
    },
}

pub fn encode_to_helper(msg: &ToHelper) -> Result<Vec<u8>, EncodeError> {
    let bytes = serde_json::to_vec(msg).map_err(|_| EncodeError::Json)?;
    if bytes.len() > MAX_PACKET {
        return Err(EncodeError::TooBig);
    }
    Ok(bytes)
}

pub fn encode_from_helper(msg: &FromHelper) -> Result<Vec<u8>, EncodeError> {
    let bytes = serde_json::to_vec(msg).map_err(|_| EncodeError::Json)?;
    if bytes.len() > MAX_PACKET {
        return Err(EncodeError::TooBig);
    }
    Ok(bytes)
}

pub fn decode_to_helper(bytes: &[u8]) -> Result<ToHelper, DecodeError> {
    if bytes.len() > MAX_PACKET {
        return Err(DecodeError::TooBig);
    }
    let msg: ToHelper = serde_json::from_slice(bytes).map_err(|_| DecodeError::Json)?;
    validate_to_helper(&msg)?;
    Ok(msg)
}

pub fn decode_from_helper(bytes: &[u8]) -> Result<FromHelper, DecodeError> {
    if bytes.len() > MAX_PACKET {
        return Err(DecodeError::TooBig);
    }
    let msg: FromHelper = serde_json::from_slice(bytes).map_err(|_| DecodeError::Json)?;
    validate_from_helper(&msg)?;
    Ok(msg)
}

fn check_view(view: u64) -> Result<(), DecodeError> {
    if view < (1u64 << 32) {
        Ok(())
    } else {
        Err(DecodeError::Bound("view"))
    }
}

fn check_dims(w: u32, h: u32) -> Result<(), DecodeError> {
    if w == 0 || w > MAX_DIMENSION {
        return Err(DecodeError::Bound("w"));
    }
    if h == 0 || h > MAX_DIMENSION {
        return Err(DecodeError::Bound("h"));
    }
    Ok(())
}

fn check_len(s: &str, max: usize, field: &'static str) -> Result<(), DecodeError> {
    if s.len() <= max {
        Ok(())
    } else {
        Err(DecodeError::Bound(field))
    }
}

fn check_chars(s: &str, max: usize, field: &'static str) -> Result<(), DecodeError> {
    if s.chars().count() <= max {
        Ok(())
    } else {
        Err(DecodeError::Bound(field))
    }
}

fn check_payload(p: &PayloadWire) -> Result<(), DecodeError> {
    match p {
        PayloadWire::Inline { text } => check_len(text, MAX_MESSAGE, "payload"),
        PayloadWire::Blob { len } => {
            if *len <= MAX_BLOB {
                Ok(())
            } else {
                Err(DecodeError::Bound("blob_len"))
            }
        }
    }
}

fn check_bytes(b: &BytesWire) -> Result<(), DecodeError> {
    match b {
        BytesWire::Inline { data } => {
            if data.len() <= MAX_INLINE_BYTES {
                Ok(())
            } else {
                Err(DecodeError::Bound("inline_bytes"))
            }
        }
        BytesWire::Blob { len } => {
            if *len <= MAX_BLOB {
                Ok(())
            } else {
                Err(DecodeError::Bound("blob_len"))
            }
        }
    }
}

fn check_key_fields(key: &str, code: &str, text: &Option<String>) -> Result<(), DecodeError> {
    check_len(key, 64, "key")?;
    check_len(code, 64, "code")?;
    if let Some(t) = text {
        check_len(t, 1024, "key_text")?;
    }
    Ok(())
}

fn validate_to_helper(msg: &ToHelper) -> Result<(), DecodeError> {
    match msg {
        ToHelper::Hello { .. } | ToHelper::Quit => Ok(()),
        ToHelper::CreateEnv { data_dir, proxy, scale, .. } => {
            if let Some(dir) = data_dir {
                check_len(dir, MAX_URL, "data_dir")?;
            }
            if let Some((host, _)) = proxy {
                check_len(host, 512, "proxy_host")?;
            }
            if *scale == 0 || *scale > 16 {
                return Err(DecodeError::Bound("scale"));
            }
            Ok(())
        }
        ToHelper::CreateView { view, setup, w, h, .. } => {
            check_view(*view)?;
            check_dims(*w, *h)?;
            if let Some(ua) = &setup.user_agent {
                check_chars(ua, 512, "user_agent")?;
            }
            if setup.scripts.len() > MAX_SCRIPTS {
                return Err(DecodeError::Bound("scripts"));
            }
            for s in &setup.scripts {
                check_len(s, MAX_PACKET, "script")?;
            }
            if setup.resource_filters.len() > MAX_FILTERS {
                return Err(DecodeError::Bound("resource_filters"));
            }
            for f in &setup.resource_filters {
                check_len(f, MAX_URL, "resource_filter")?;
            }
            if let Some(s) = setup.scale
                && (!s.is_finite() || s <= 0.0 || s > 16.0)
            {
                return Err(DecodeError::Bound("scale"));
            }
            Ok(())
        }
        ToHelper::Call { view, op, .. } => {
            check_view(*view)?;
            match op {
                Op::Navigate { url } | Op::NavigateModel { url } | Op::NavigateTermurion { url } => {
                    check_len(url, MAX_URL, "url")
                }
                Op::Resize { w, h } => check_dims(*w, *h),
                Op::SetZoom { factor } => {
                    if factor.is_finite() && *factor > 0.0 && *factor <= 16.0 {
                        Ok(())
                    } else {
                        Err(DecodeError::Bound("zoom"))
                    }
                }
                Op::PostJson { json } => check_len(json, MAX_MESSAGE, "json"),
                Op::AddExtension { folder } => check_len(folder, MAX_URL, "folder"),
                Op::SetExtensionEnabled { id, .. } | Op::RemoveExtension { id } => check_len(id, 128, "ext_id"),
                Op::SetPermissionState { origin, .. } => check_len(origin, MAX_URL, "origin"),
                Op::InstallWorldScript { source, .. } => check_payload(source),
                Op::RemoveWorldScript { id } => check_len(id, 128, "script_id"),
                Op::EvalInWorld { script, .. } | Op::EvalInPage { script, .. } => check_payload(script),
                Op::ReadFrameResource { url, cap, .. } => {
                    check_len(url, MAX_URL, "url")?;
                    if *cap > MAX_BLOB {
                        return Err(DecodeError::Bound("cap"));
                    }
                    Ok(())
                }
                Op::InsertText { text } => check_len(text, MAX_MESSAGE, "text"),
                Op::DispatchKey { event } => check_key_fields(&event.key, &event.code, &event.text),
                Op::DispatchMouse { event } => {
                    if event.x.is_finite() && event.y.is_finite() {
                        Ok(())
                    } else {
                        Err(DecodeError::Bound("mouse_coords"))
                    }
                }
                Op::SetAdblockRules { json } => {
                    if let Some(p) = json {
                        check_payload(p)?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            }
        }
        ToHelper::Input { view, ev } => {
            check_view(*view)?;
            match ev {
                InputWire::Key { key, code, text, .. } => check_key_fields(key, code, text),
                InputWire::Mouse { x, y, .. } => {
                    if x.is_finite() && y.is_finite() {
                        Ok(())
                    } else {
                        Err(DecodeError::Bound("mouse_coords"))
                    }
                }
                InputWire::Wheel { dx, dy, x, y, .. } => {
                    if dx.is_finite() && dy.is_finite() && x.is_finite() && y.is_finite() {
                        Ok(())
                    } else {
                        Err(DecodeError::Bound("wheel_coords"))
                    }
                }
                InputWire::Text { text } => check_len(text, MAX_MESSAGE, "text"),
                InputWire::Focus { .. } => Ok(()),
            }
        }
        ToHelper::Answer { view, answer, .. } => {
            check_view(*view)?;
            match answer {
                AnswerWire::RequestRespond { mime, body, headers, .. } => {
                    check_len(mime, 256, "mime")?;
                    check_bytes(body)?;
                    if headers.len() > MAX_HEADERS {
                        return Err(DecodeError::Bound("headers"));
                    }
                    for (k, v) in headers {
                        check_len(k, MAX_URL, "header_name")?;
                        check_len(v, MAX_URL, "header_value")?;
                    }
                    Ok(())
                }
                AnswerWire::ContextMenu { entries } => {
                    if entries.len() > MAX_MENU_ENTRIES {
                        return Err(DecodeError::Bound("menu_entries"));
                    }
                    for entry in entries {
                        if let MenuEntryWire::Custom { label, icon_png, .. } = entry {
                            check_len(label, MAX_MENU_LABEL, "menu_label")?;
                            if let Some(png) = icon_png
                                && png.len() > MAX_INLINE_BYTES
                            {
                                return Err(DecodeError::Bound("menu_icon"));
                            }
                        }
                    }
                    Ok(())
                }
                AnswerWire::BasicAuth { credentials } => {
                    if let Some((user, pass)) = credentials {
                        check_len(user, 4096, "auth_user")?;
                        check_len(pass, 4096, "auth_pass")?;
                    }
                    Ok(())
                }
                AnswerWire::Download { path, .. } => {
                    if let Some(p) = path {
                        check_len(p, 4096, "download_path")?;
                    }
                    Ok(())
                }
                _ => Ok(()),
            }
        }
        ToHelper::FrameAck { view, buf } => {
            check_view(*view)?;
            if *buf >= MAX_FRAME_BUFFERS {
                return Err(DecodeError::Bound("buf"));
            }
            Ok(())
        }
        ToHelper::CloseView { view } => check_view(*view),
    }
}

fn validate_from_helper(msg: &FromHelper) -> Result<(), DecodeError> {
    match msg {
        FromHelper::Hello { .. } => Ok(()),
        FromHelper::Fatal { why } => check_len(why, MAX_WHY, "why"),
        FromHelper::Blob { view, len, .. } => {
            check_view(*view)?;
            if *len > MAX_BLOB {
                return Err(DecodeError::Bound("blob_len"));
            }
            Ok(())
        }
        FromHelper::Frame { view, buf, w, h, stride, damage } => {
            check_view(*view)?;
            if *buf >= MAX_FRAME_BUFFERS {
                return Err(DecodeError::Bound("buf"));
            }
            check_dims(*w, *h)?;
            if w.checked_mul(4) != Some(*stride) {
                return Err(DecodeError::Bound("stride"));
            }
            if !(*stride as usize).checked_mul(*h as usize).is_some_and(|n| n <= MAX_BLOB) {
                return Err(DecodeError::Bound("frame_bytes"));
            }
            if !damage[0].checked_add(damage[2]).is_some_and(|r| r <= *w)
                || !damage[1].checked_add(damage[3]).is_some_and(|b| b <= *h)
            {
                return Err(DecodeError::Bound("damage"));
            }
            Ok(())
        }
        FromHelper::Event { view, ev } => {
            check_view(*view)?;
            validate_event(ev)
        }
    }
}

fn validate_event(ev: &EventWire) -> Result<(), DecodeError> {
    match ev {
        EventWire::Created | EventWire::DownloadRefused | EventWire::WorldReset => Ok(()),
        EventWire::ProcessFailed { .. }
        | EventWire::Key { .. }
        | EventWire::Focus { .. }
        | EventWire::History { .. }
        | EventWire::Loading { .. }
        | EventWire::DataCleared { .. }
        | EventWire::FrameGone { .. }
        | EventWire::ContextMenuPicked { .. }
        | EventWire::NotificationClosed { .. }
        | EventWire::AudioPlaying { .. }
        | EventWire::Committed { .. }
        | EventWire::Response { .. }
        | EventWire::DownloadProgress { .. }
        | EventWire::WorldFrame { .. } => Ok(()),
        EventWire::Failed { why } | EventWire::ResourceReadFailed { why, .. } => check_len(why, MAX_WHY, "why"),
        EventWire::Navigated { url, .. }
        | EventWire::Source { url }
        | EventWire::NewWindow { url }
        | EventWire::ExternalUri { url, .. }
        | EventWire::Refused { url, .. }
        | EventWire::Starting { url, .. }
        | EventWire::DownloadStarting { url, .. } => check_len(url, MAX_URL, "url"),
        EventWire::Title { title } => check_chars(title, MAX_TITLE, "title"),
        EventWire::Favicon { bytes } => {
            if bytes.len() <= MAX_INLINE_BYTES {
                Ok(())
            } else {
                Err(DecodeError::Bound("favicon"))
            }
        }
        EventWire::Message { json, source } | EventWire::FrameMessage { json, source, .. } => {
            check_len(json, MAX_MESSAGE, "json")?;
            check_len(source, MAX_URL, "source")
        }
        EventWire::ScriptDone { text, .. } => check_len(text, MAX_MESSAGE, "script_done"),
        EventWire::Request { url, top_url, .. } => {
            check_len(url, MAX_URL, "url")?;
            check_len(top_url, MAX_URL, "top_url")
        }
        EventWire::FrameCreated { name, .. } => check_len(name, MAX_NAME, "frame_name"),
        EventWire::Policy { info, .. } => {
            check_len(&info.target, MAX_URL, "target")?;
            if let Some(src) = &info.source {
                check_len(src, MAX_URL, "source")?;
            }
            Ok(())
        }
        EventWire::DocumentMethod { method, .. } => check_len(method, 16, "method"),
        EventWire::ContextMenu { target, .. } => {
            check_len(&target.page_uri, MAX_URL, "page_uri")?;
            check_len(&target.frame_uri, MAX_URL, "frame_uri")?;
            if let Some(l) = &target.link {
                check_len(l, MAX_URL, "link")?;
            }
            if let Some(s) = &target.source {
                check_len(s, MAX_URL, "source")?;
            }
            if let Some(lt) = &target.link_text {
                check_chars(lt, MAX_MENU_LINK_TEXT, "link_text")?;
            }
            if let Some(sel) = &target.selection {
                check_len(sel, MAX_MESSAGE, "selection")?;
            }
            Ok(())
        }
        EventWire::Permission { uri, .. } => check_len(uri, MAX_URL, "uri"),
        EventWire::NotificationShown { origin, title, body, .. } => {
            check_len(origin, MAX_URL, "origin")?;
            check_chars(title, MAX_NOTE_TITLE, "note_title")?;
            check_chars(body, MAX_NOTE_BODY, "note_body")
        }
        EventWire::BasicAuth { uri, challenge, .. } => {
            check_len(uri, MAX_URL, "uri")?;
            check_chars(challenge, MAX_CHALLENGE, "challenge")
        }
        EventWire::DownloadDone { why, .. } => {
            if let Some(w) = why {
                check_len(w, MAX_WHY, "why")?;
            }
            Ok(())
        }
        EventWire::Extensions { list } => {
            if list.len() > 64 {
                return Err(DecodeError::Bound("extensions"));
            }
            for (id, name, _) in list {
                check_len(id, 128, "ext_id")?;
                check_len(name, MAX_NAME, "ext_name")?;
            }
            Ok(())
        }
        EventWire::ExtensionAdded { id, name, why, .. } => {
            check_len(id, 128, "ext_id")?;
            check_len(name, MAX_NAME, "ext_name")?;
            check_len(why, MAX_WHY, "why")
        }
        EventWire::WorldMessage { origin, payload, .. } => {
            check_len(origin, MAX_URL, "origin")?;
            check_len(payload, MAX_MESSAGE, "payload")
        }
        EventWire::ResourceTree { frames, err, .. } => {
            check_resource_frames(frames)?;
            if let Some(e) = err {
                check_len(e, MAX_WHY, "err")?;
            }
            Ok(())
        }
    }
}
