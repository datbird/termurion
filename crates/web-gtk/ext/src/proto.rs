use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub const WORLD_NAME: &str = "termurion-client";
pub const USER_MSG_NAME: &str = "termurion";
pub const MAX_MESSAGE: usize = 64 * 1024;
pub const MAX_URL: usize = 8192;
pub const MAX_WHY: usize = 1024;
pub const MAX_EXT_EVENT_BYTES: usize = MAX_MESSAGE + MAX_URL + 1024;
pub const MAX_FRAME_KEYS: usize = 256;
pub const MAX_RESOURCE_FRAMES: usize = 256;
pub const MAX_RESOURCES_PER_FRAME: usize = 100_000;
pub const MAX_MIME_LEN: usize = 256;
pub const MAX_EVAL_SCRIPT: usize = 16 * 1024 * 1024;
pub const MAX_JSON_NODES: usize = 65_536;
pub const MAX_JSON_DEPTH: usize = 128;
/// The app's caps on a whole resource tree (`termurion_web_ipc::msg::MAX_TREE_*`): past them the
/// extension says so instead of sending a tree the app would refuse.
pub const MAX_TREE_RESOURCES: usize = 150_000;
pub const MAX_TREE_STRING_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_TREE_BLOB: usize = 32 * 1024 * 1024;
pub const TREE_TOO_LARGE: &str = "the resource tree is too large";

pub fn ct_eq_32(a: &[u8], b: &[u8; 32]) -> bool {
    if a.len() != 32 {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtWorld {
    Client,
    Page,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExtEvent {
    FrameAlive {
        frame: u64,
        main: bool,
        uri: String,
    },
    FrameGone {
        frame: u64,
    },
    WorldReset {},
    Msg {
        world: ExtWorld,
        frame: u64,
        main: bool,
        uri: String,
        payload: String,
    },
}

pub fn decode_ext_event(bytes: &[u8]) -> Result<ExtEvent, &'static str> {
    if bytes.len() > MAX_EXT_EVENT_BYTES {
        return Err("extension message over cap");
    }
    let ev: ExtEvent = serde_json::from_slice(bytes).map_err(|_| "invalid extension message")?;
    match &ev {
        ExtEvent::FrameAlive { frame, main, uri } => {
            if uri.len() > MAX_URL {
                return Err("uri over cap");
            }
            if !main && *frame == 0 {
                return Err("invalid subframe id");
            }
        }
        ExtEvent::FrameGone { frame } => {
            if *frame == 0 {
                return Err("invalid subframe id");
            }
        }
        ExtEvent::WorldReset {} => {}
        ExtEvent::Msg { frame, main, uri, payload, .. } => {
            if uri.len() > MAX_URL {
                return Err("uri over cap");
            }
            if payload.len() > MAX_MESSAGE {
                return Err("payload over cap");
            }
            if !main && *frame == 0 {
                return Err("invalid subframe id");
            }
        }
    }
    Ok(ev)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum HelperToExt {
    Config {
        web_message: bool,
    },
    OpenWorld,
    Eval {
        world: ExtWorld,
        frame: Option<u64>,
        script: String,
        await_promise: bool,
        max_bytes: usize,
    },
    Resources,
    Fetch {
        frame: Option<u64>,
        url: String,
        cap: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtResourceFrame {
    pub frame: Option<u64>,
    pub url: String,
    pub resources: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExtReply {
    Ok,
    EvalOk { json: String },
    Err { why: String },
    ResourcesOk { frames: Vec<ExtResourceFrame> },
    FetchOk,
}

/// The reply text for a collected resource tree: the tree, or why not when it is over the app's
/// caps (entries, url and mime bytes, then the JSON itself).
pub fn resources_reply(frames: Vec<ExtResourceFrame>) -> String {
    let too_large = || {
        serde_json::to_string(&ExtReply::Err { why: TREE_TOO_LARGE.to_string() })
            .unwrap_or_default()
    };
    let entries: usize = frames.iter().map(|f| f.resources.len()).sum();
    let strings: usize = frames
        .iter()
        .map(|f| f.url.len() + f.resources.iter().map(|(u, m)| u.len() + m.len()).sum::<usize>())
        .sum();
    if entries > MAX_TREE_RESOURCES || strings > MAX_TREE_STRING_BYTES {
        return too_large();
    }
    match serde_json::to_string(&ExtReply::ResourcesOk { frames }) {
        Ok(text) if text.len() <= MAX_TREE_BLOB => text,
        _ => too_large(),
    }
}

pub fn decode_ext_reply(bytes: &[u8], max_bytes: usize) -> Result<ExtReply, &'static str> {
    if bytes.len() > max_bytes.saturating_add(64 * 1024) {
        return Err("extension reply over cap");
    }
    let reply: ExtReply = serde_json::from_slice(bytes).map_err(|_| "invalid extension reply")?;
    match &reply {
        ExtReply::Ok | ExtReply::FetchOk => {}
        ExtReply::EvalOk { json } => {
            if json.len() > max_bytes {
                return Err("eval reply over cap");
            }
        }
        ExtReply::Err { why } => {
            if why.len() > MAX_WHY {
                return Err("error reply over cap");
            }
        }
        ExtReply::ResourcesOk { frames } => {
            if frames.len() > MAX_RESOURCE_FRAMES {
                return Err("too many resource frames");
            }
            for f in frames {
                if f.url.len() > MAX_URL || f.resources.len() > MAX_RESOURCES_PER_FRAME {
                    return Err("resource frame over cap");
                }
                for (u, m) in &f.resources {
                    if u.len() > MAX_URL || m.len() > MAX_MIME_LEN {
                        return Err("resource entry over cap");
                    }
                }
            }
        }
    }
    Ok(reply)
}

pub fn truncate_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

pub fn url_origin(url: &str) -> Option<String> {
    if url.chars().any(|c| c.is_control() || c == '\\') {
        return None;
    }
    let (scheme_raw, rest) = url.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host_raw, port_opt) = if authority.starts_with('[') {
        let end = authority.find(']')?;
        let host = &authority[..=end];
        let tail = &authority[end + 1..];
        if tail.is_empty() {
            (host, None)
        } else {
            let p_str = tail.strip_prefix(':')?;
            if p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let port: u16 = p_str.parse().ok()?;
            if port == 0 {
                return None;
            }
            (host, Some(port))
        }
    } else if let Some((h, p_str)) = authority.rsplit_once(':') {
        if h.is_empty() || p_str.is_empty() || !p_str.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let port: u16 = p_str.parse().ok()?;
        if port == 0 {
            return None;
        }
        (h, Some(port))
    } else {
        (authority, None)
    };
    if host_raw.is_empty() {
        return None;
    }
    let host = host_raw.to_ascii_lowercase();
    match port_opt {
        Some(p) if !((scheme == "http" && p == 80) || (scheme == "https" && p == 443)) => {
            Some(format!("{scheme}://{host}:{p}"))
        }
        _ => Some(format!("{scheme}://{host}")),
    }
}

pub fn same_origin(frame_url: &str, target_url: &str) -> bool {
    let Some(target) = url_origin(target_url) else {
        return false;
    };
    let Some(frame) = url_origin(frame_url) else {
        return false;
    };
    frame == target
}

pub fn origin_for_world_msg(uri: &str) -> String {
    url_origin(uri).unwrap_or_else(|| {
        // A web address with no origin (userinfo, bad port) is not passed on whole.
        let web = uri.split_once(':').is_some_and(|(s, _)| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"));
        if web { String::new() } else { truncate_bytes(uri, MAX_URL) }
    })
}

pub fn is_hello_payload(json: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    v.as_object().is_some_and(|o| {
        o.len() == 1 && o.get("t").and_then(serde_json::Value::as_str) == Some("hello")
    })
}

pub struct BoundedFrameTable<T> {
    next_id: u64,
    frames: HashMap<u64, T>,
}

impl<T> Default for BoundedFrameTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> BoundedFrameTable<T> {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            frames: HashMap::new(),
        }
    }

    pub fn insert(&mut self, value: T) -> Option<u64> {
        if self.frames.len() >= MAX_FRAME_KEYS {
            return None;
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.frames.insert(id, value);
        Some(id)
    }

    pub fn get(&self, id: u64) -> Option<&T> {
        self.frames.get(&id)
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut T> {
        self.frames.get_mut(&id)
    }

    pub fn remove(&mut self, id: u64) -> Option<T> {
        self.frames.remove(&id)
    }

    pub fn clear(&mut self) -> Vec<T> {
        self.frames.drain().map(|(_, v)| v).collect()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u64, &T)> {
        self.frames.iter()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&u64, &mut T)> {
        self.frames.iter_mut()
    }
}

pub fn strip_leading_comments(script: &str) -> &str {
    let mut rest = script;
    loop {
        rest = rest.trim_start();
        if let Some(line) = rest.strip_prefix("//") {
            match line.find(['\n', '\r', '\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}']) {
                Some(end) => rest = &line[end..],
                None => return "",
            }
        } else if let Some(block) = rest.strip_prefix("/*") {
            match block.find("*/") {
                Some(end) => rest = &block[end + 2..],
                None => return "",
            }
        } else {
            return rest;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum JsKind {
    Empty,
    SingleExpr { has_await: bool },
    AsyncBody,
    SyncProgram,
}

fn starts_with_keyword(s: &str, kw: &str) -> bool {
    let Some(rest) = s.strip_prefix(kw) else {
        return false;
    };
    rest.is_empty()
        || !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

pub fn classify_js(script: &str) -> JsKind {
    let trimmed = strip_leading_comments(script).trim();
    if trimmed.is_empty() {
        return JsKind::Empty;
    }
    let starts_stmt = [
        "const", "let", "var", "if", "for", "while", "do", "switch", "try", "throw", "return",
        "function", "class",
    ]
    .iter()
    .any(|kw| starts_with_keyword(trimmed, kw))
        || trimmed.starts_with('{')
        || (starts_with_keyword(trimmed, "async")
            && trimmed["async".len()..]
                .trim_start()
                .starts_with("function"));

    let b = trimmed.as_bytes();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    let mut template_stack: Vec<usize> = Vec::new();
    let mut has_return = false;
    let mut has_await = false;
    let mut has_internal_semi = false;

    while i < b.len() {
        if let Some(q) = quote {
            if b[i] == b'\\' {
                i = (i + 2).min(b.len());
                continue;
            }
            if q == b'`' && b[i] == b'$' && i + 1 < b.len() && b[i + 1] == b'{' {
                template_stack.push(depth);
                depth += 1;
                quote = None;
                i += 2;
                continue;
            }
            if b[i] == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b[i] == b'/' && i + 1 < b.len() {
            if b[i + 1] == b'/' {
                i += 2;
                while i < b.len() && b[i] != b'\n' && b[i] != b'\r' {
                    i += 1;
                }
                continue;
            }
            if b[i + 1] == b'*' {
                i += 2;
                while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(b.len());
                continue;
            }
        }
        match b[i] {
            b'\'' | b'"' | b'`' => {
                quote = Some(b[i]);
                i += 1;
            }
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                if b[i] == b'}' && template_stack.last().is_some_and(|&d| d + 1 == depth) {
                    template_stack.pop();
                    depth -= 1;
                    quote = Some(b'`');
                } else {
                    depth = depth.saturating_sub(1);
                }
                i += 1;
            }
            b';' if depth == 0 => {
                let rest = trimmed[i + 1..].trim();
                if !rest.is_empty() {
                    has_internal_semi = true;
                }
                i += 1;
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c == b'$' => {
                let start = i;
                while i < b.len()
                    && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'$')
                {
                    i += 1;
                }
                if depth == 0 {
                    let word = &trimmed[start..i];
                    if word == "return" {
                        has_return = true;
                    } else if word == "await" {
                        has_await = true;
                    }
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    if !starts_stmt && !has_internal_semi {
        JsKind::SingleExpr { has_await }
    } else if has_return || has_await {
        JsKind::AsyncBody
    } else {
        JsKind::SyncProgram
    }
}

pub fn wrap_eval_script(script: &str, await_promise: bool) -> String {
    if !await_promise {
        return script.to_string();
    }
    match classify_js(script) {
        JsKind::Empty => "null".to_string(),
        JsKind::AsyncBody => {
            let stripped = strip_leading_comments(script).trim();
            format!("(async () => {{\n{stripped}\n}})()")
        }
        JsKind::SingleExpr { .. } => {
            let expr = strip_leading_comments(script)
                .trim()
                .trim_end_matches(|c: char| c == ';' || c.is_ascii_whitespace());
            if expr.is_empty() {
                "null".to_string()
            } else {
                format!("(async () => {{\nreturn (\n{expr}\n);\n}})()")
            }
        }
        JsKind::SyncProgram => strip_leading_comments(script).trim().to_string(),
    }
}
