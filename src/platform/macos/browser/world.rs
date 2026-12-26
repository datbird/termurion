//! Isolated JavaScript world (`termurion-client`), script message handlers, evaluation, and
//! frame table for macOS `WKWebView`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_foundation::{
    NSArray, NSDictionary, NSError, NSJSONSerialization, NSJSONWritingOptions, NSNull, NSNumber,
    NSString, NSUTF8StringEncoding,
};
use objc2_web_kit::{
    WKContentWorld, WKErrorCode, WKFrameInfo, WKScriptMessage, WKScriptMessageHandlerWithReply,
    WKUserContentController, WKUserScript, WKUserScriptInjectionTime, WKWebView,
};

use super::delegate::DelegateIvars;
use super::{Inner, Poster};
use crate::browser_js::World;
use crate::browser_world;
use crate::pwm::Secret;
use crate::webhost::{self, Event, FrameId, PageFrameId};

pub const WORLD_HELLO_JS: &str = include_str!("../../../../resources/browser/world-hello.js");
pub const CLIENT_HANDLER_NAME: &str = "termurionClient";
pub const PAGE_HANDLER_NAME: &str = "termurionPage";

pub const CLIENT_SHIM: &str = "(function(){if(typeof globalThis.__termurionClient!=='function'){var _b=new Uint8Array(16);if(globalThis.crypto&&globalThis.crypto.getRandomValues){globalThis.crypto.getRandomValues(_b);}else{for(var _i=0;_i<16;_i++)_b[_i]=(Math.random()*256)|0;}var _ft='';for(var _i=0;_i<16;_i++)_ft+=(_b[_i]<16?'0':'')+_b[_i].toString(16);var _post=window.webkit.messageHandlers.termurionClient.postMessage.bind(window.webkit.messageHandlers.termurionClient);globalThis.__termurionClient=function(p){return _post(typeof p==='string'?JSON.stringify({_f:_ft,_p:p}):p);};}})();\n";
pub const PAGE_WEB_MESSAGE_SHIM: &str = "(function(){if(!window.chrome)window.chrome={};if(!window.chrome.webview){var h=window.webkit&&window.webkit.messageHandlers&&window.webkit.messageHandlers.termurionPage;var send=h&&h.postMessage&&h.postMessage.bind(h);window.chrome.webview={postMessage:function(m){if(send)return send(m===undefined?null:m);}};}})();\n";

const MAX_EVAL_WORLD_RESULT: usize = 4 * 1024 * 1024;
const MAX_EVAL_PAGE_RESULT: usize = crate::page_saver::MAX_PAGE_RESULT;
pub const MAX_JSON_NODES: usize = 65_536;
const MAX_JSON_DEPTH: usize = 128;
const MAX_CLIENT_ENVELOPE: usize = webhost::MAX_MESSAGE * 2 + 128;

#[derive(Clone, Debug)]
pub struct InstalledScript {
    pub id: String,
    pub world: World,
    pub source: String,
    pub all_frames: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameChange {
    Alive(Option<FrameId>),
    Dead(Option<FrameId>),
}

pub trait FrameMatch {
    fn is_same(&self, other: &Self) -> bool;
}

impl FrameMatch for Retained<WKFrameInfo> {
    fn is_same(&self, other: &Self) -> bool {
        self.isEqual(Some(&**other))
    }
}

impl FrameMatch for u32 {
    fn is_same(&self, other: &Self) -> bool {
        self == other
    }
}

struct FrameEntry<T> {
    token: Option<String>,
    origin: String,
    info: T,
}

/// Maps `FrameId` to a retained `WKFrameInfo` (generic for pure unit testing), bounded by
/// `browser_world::MAX_FRAME_KEYS`. Correlates frames via per-frame client-world token plus
/// `WKFrameInfo.securityOrigin`, with public `WKFrameInfo::isEqual:` fallback.
pub struct FrameTable<T = Retained<WKFrameInfo>> {
    main_alive: bool,
    next_id: u64,
    frames: HashMap<FrameId, FrameEntry<T>>,
    by_token: HashMap<(String, String), FrameId>,
}

impl<T> Default for FrameTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> FrameTable<T> {
    pub fn new() -> Self {
        Self {
            main_alive: false,
            next_id: 1,
            frames: HashMap::new(),
            by_token: HashMap::new(),
        }
    }

    pub fn get(&self, frame: FrameId) -> Option<&T> {
        self.frames.get(&frame).map(|e| &e.info)
    }

    pub fn origin(&self, frame: FrameId) -> Option<&str> {
        self.frames.get(&frame).map(|e| e.origin.as_str())
    }

    pub fn remove(&mut self, frame: FrameId) -> bool {
        if let Some(entry) = self.frames.remove(&frame) {
            if let Some(tok) = entry.token {
                self.by_token.remove(&(entry.origin, tok));
            }
            true
        } else {
            false
        }
    }

    pub fn list(&self) -> Vec<FrameId> {
        let mut out: Vec<FrameId> = self.frames.keys().copied().collect();
        out.sort_unstable();
        out
    }

    pub fn reset(&mut self) {
        self.main_alive = false;
        self.frames.clear();
        self.by_token.clear();
    }
}

impl<T: Clone> FrameTable<T> {
    pub fn all_infos(&self) -> Vec<T> {
        self.frames.values().map(|e| e.info.clone()).collect()
    }
}

impl<T: FrameMatch> FrameTable<T> {
    pub fn hello(
        &mut self,
        is_main: bool,
        token: Option<String>,
        origin: String,
        info: T,
    ) -> Vec<FrameChange> {
        let mut changes = Vec::new();
        if is_main {
            if self.main_alive {
                changes.push(FrameChange::Dead(None));
            }
            self.main_alive = true;
            changes.push(FrameChange::Alive(None));
            return changes;
        }
        if let Some(ref tok) = token {
            if let Some(old_id) = self.by_token.remove(&(origin.clone(), tok.clone())) {
                self.frames.remove(&old_id);
                changes.push(FrameChange::Dead(Some(old_id)));
            }
        } else if let Some(old_id) = self
            .frames
            .iter()
            .find(|(_, e)| e.origin == origin && e.info.is_same(&info))
            .map(|(id, _)| *id)
        {
            self.remove(old_id);
            changes.push(FrameChange::Dead(Some(old_id)));
        }
        if self.frames.len() >= browser_world::MAX_FRAME_KEYS {
            return changes;
        }
        let id = FrameId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        if let Some(ref tok) = token {
            self.by_token.insert((origin.clone(), tok.clone()), id);
        }
        self.frames.insert(id, FrameEntry { token, origin, info });
        changes.push(FrameChange::Alive(Some(id)));
        changes
    }

    pub fn lookup(
        &self,
        is_main: bool,
        token: Option<&str>,
        origin: &str,
        info: &T,
    ) -> Option<Option<FrameId>> {
        if is_main {
            return Some(None);
        }
        if let Some(tok) = token {
            return self
                .by_token
                .get(&(origin.to_string(), tok.to_string()))
                .copied()
                .map(Some);
        }
        self.frames
            .iter()
            .find(|(_, e)| e.origin == origin && e.info.is_same(info))
            .map(|(id, _)| Some(*id))
    }
}

/// Maps `PageFrameId` to a retained `WKFrameInfo` for page-world subframes, bounded by
/// `browser_world::MAX_FRAME_KEYS`.
pub struct PageFrameTable<T = Retained<WKFrameInfo>> {
    next_id: u64,
    frames: HashMap<PageFrameId, (String, T)>,
}

impl<T> Default for PageFrameTable<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> PageFrameTable<T> {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            frames: HashMap::new(),
        }
    }

    pub fn get(&self, frame: PageFrameId) -> Option<&T> {
        self.frames.get(&frame).map(|(_, info)| info)
    }

    pub fn reset(&mut self) {
        self.frames.clear();
    }
}

impl<T: Clone> PageFrameTable<T> {
    pub fn all_infos(&self) -> Vec<T> {
        self.frames.values().map(|(_, info)| info.clone()).collect()
    }
}

impl<T: FrameMatch> PageFrameTable<T> {
    pub fn ensure(&mut self, origin: String, info: T) -> Option<PageFrameId> {
        if let Some((&id, _)) = self
            .frames
            .iter()
            .find(|(_, (o, existing))| *o == origin && existing.is_same(&info))
        {
            return Some(id);
        }
        if self.frames.len() >= browser_world::MAX_FRAME_KEYS {
            return None;
        }
        let id = PageFrameId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.frames.insert(id, (origin, info));
        Some(id)
    }
}

pub fn format_origin(scheme: &str, host: &str, port: isize) -> String {
    if scheme.is_empty() {
        return String::new();
    }
    let host_part = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    if port > 0 && !((scheme == "http" && port == 80) || (scheme == "https" && port == 443)) {
        format!("{scheme}://{host_part}:{port}")
    } else {
        format!("{scheme}://{host_part}")
    }
}

pub fn origin_of_frame_info(info: &WKFrameInfo) -> String {
    let sec = unsafe { info.securityOrigin() };
    let scheme = unsafe { sec.protocol() }.to_string();
    let host = unsafe { sec.host() }.to_string();
    let port = unsafe { sec.port() };
    format_origin(&scheme, &host, port)
}

fn unwrap_client_envelope(raw: &str) -> (Option<String>, String) {
    if let Ok(serde_json::Value::Object(mut obj)) = serde_json::from_str::<serde_json::Value>(raw)
        && obj.len() == 2
        && let (Some(serde_json::Value::String(f)), Some(serde_json::Value::String(_))) =
            (obj.get("_f"), obj.get("_p"))
        && !f.is_empty()
        && f.len() <= 64
    {
        let token = f.clone();
        let Some(serde_json::Value::String(payload)) = obj.remove("_p") else {
            return (None, raw.to_string());
        };
        return (Some(token), payload);
    }
    (None, raw.to_string())
}

fn is_hello_payload(json: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    v.as_object().is_some_and(|o| {
        o.len() == 1 && o.get("t").and_then(serde_json::Value::as_str) == Some("hello")
    })
}

pub struct JsonBudget {
    pub nodes: usize,
    pub bytes: usize,
}

impl JsonBudget {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            nodes: MAX_JSON_NODES,
            bytes: max_bytes,
        }
    }

    pub fn take_node(&mut self, bytes: usize) -> bool {
        if self.nodes == 0 || bytes > self.bytes {
            return false;
        }
        self.nodes -= 1;
        self.bytes -= bytes;
        true
    }
}

pub fn is_json_safe(obj: &AnyObject, depth: usize, budget: &mut JsonBudget) -> bool {
    if depth > MAX_JSON_DEPTH {
        return false;
    }
    if obj.downcast_ref::<NSNull>().is_some() {
        return budget.take_node(4);
    }
    if let Some(s) = obj.downcast_ref::<NSString>() {
        if s.len_utf16() > budget.bytes {
            return false;
        }
        return budget.take_node(s.len().saturating_add(2));
    }
    if let Some(num) = obj.downcast_ref::<NSNumber>() {
        return num.doubleValue().is_finite() && budget.take_node(1);
    }
    if let Some(arr) = obj.downcast_ref::<NSArray>() {
        if !budget.take_node(2) {
            return false;
        }
        let count = arr.count();
        if count > budget.nodes {
            return false;
        }
        for idx in 0..count {
            let item = arr.objectAtIndex(idx);
            if !is_json_safe(&item, depth + 1, budget) {
                return false;
            }
        }
        return true;
    }
    if let Some(dict) = obj.downcast_ref::<NSDictionary>() {
        if !budget.take_node(2) {
            return false;
        }
        // Checked before `allKeys` copies them.
        if dict.count() > budget.nodes {
            return false;
        }
        let keys = dict.allKeys();
        let count = keys.count();
        for idx in 0..count {
            let key = keys.objectAtIndex(idx);
            let Some(ks) = key.downcast_ref::<NSString>() else {
                return false;
            };
            if ks.len_utf16() > budget.bytes || !budget.take_node(ks.len().saturating_add(3)) {
                return false;
            }
            if let Some(val) = dict.objectForKey(&*key)
                && !is_json_safe(&val, depth + 1, budget)
            {
                return false;
            }
        }
        return true;
    }
    false
}

pub fn object_to_json(obj: &AnyObject, max_bytes: usize) -> Result<String, String> {
    if obj.downcast_ref::<NSNull>().is_some() {
        return Ok("null".to_string());
    }
    let mut budget = JsonBudget::new(max_bytes);
    if !is_json_safe(obj, 0, &mut budget) {
        return Err("result is too large or not JSON-serializable".to_string());
    }
    let data = unsafe {
        NSJSONSerialization::dataWithJSONObject_options_error(
            obj,
            NSJSONWritingOptions::FragmentsAllowed | NSJSONWritingOptions::WithoutEscapingSlashes,
        )
    }
    .map_err(|e| e.localizedDescription().to_string())?;
    if data.length() > max_bytes {
        return Err("the result is too large".to_string());
    }
    String::from_utf8(data.to_vec()).map_err(|_| "result is not valid UTF-8".to_string())
}

pub fn client_world(mtm: MainThreadMarker) -> Retained<WKContentWorld> {
    let name = NSString::from_str(browser_world::WORLD_NAME);
    unsafe { WKContentWorld::worldWithName(&name, mtm) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsKind {
    Empty,
    SingleExpr,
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

/// Classifies a JavaScript snippet after leading comments are stripped so single expressions can be
/// returned from `callAsyncJavaScript`, statement bodies with `return`/`await` can run as an async
/// function body, and plain statement programs can run via
/// `evaluateJavaScript_inFrame_inContentWorld_completionHandler`.
pub fn classify_js(script: &str) -> JsKind {
    let trimmed = crate::browser_js::strip_leading_comments(script).trim();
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
    let mut has_internal_semi = false;
    let mut has_return = false;
    let mut has_await = false;
    let mut quote: Option<u8> = None;
    let mut template_stack: Vec<usize> = Vec::new();
    while i < b.len() {
        if let Some(q) = quote {
            if b[i] == b'\\' {
                i += 2;
                continue;
            }
            if q == b'`' && b[i] == b'$' && i + 1 < b.len() && b[i + 1] == b'{' {
                quote = None;
                template_stack.push(depth);
                depth += 1;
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
            c if (c.is_ascii_alphabetic() || c == b'_' || c == b'$') => {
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
        JsKind::SingleExpr
    } else if has_return || has_await {
        JsKind::AsyncBody
    } else {
        JsKind::SyncProgram
    }
}

pub fn wrap_async_body(script: &str) -> String {
    let stripped = crate::browser_js::strip_leading_comments(script).trim();
    match classify_js(script) {
        JsKind::Empty => "return null;".to_string(),
        JsKind::SingleExpr => format!("return {stripped}"),
        JsKind::AsyncBody | JsKind::SyncProgram => stripped.to_string(),
    }
}

/// Builds an `(async_call, body)` pair directly from the `Secret` buffer without
/// creating an unzeroed Rust `String` copy of the secret. `async_call` is `false` for
/// synchronous programs (`JsKind::SyncProgram`) so `eval_in_world_secret` routes them to
/// `evaluateJavaScript_inFrame_inContentWorld_completionHandler` and returns their completion
/// value instead of `undefined`.
pub fn wrap_eval_secret_nsstring(script: &Secret) -> Option<(bool, Retained<NSString>)> {
    let stripped = crate::browser_js::strip_leading_comments(script.expose()).trim();
    let kind = classify_js(script.expose());
    let async_call = !matches!(kind, JsKind::SyncProgram);
    let mut buf = Secret::new(String::with_capacity(7 + stripped.len()));
    match kind {
        JsKind::Empty => buf.push_str("return null;"),
        JsKind::SingleExpr => {
            buf.push_str("return ");
            buf.push_str(stripped);
        }
        JsKind::AsyncBody | JsKind::SyncProgram => {
            buf.push_str(stripped);
        }
    }
    let bytes = buf.expose().as_bytes();
    let ns = if bytes.is_empty() {
        Some(NSString::new())
    } else {
        NonNull::new(bytes.as_ptr() as *mut c_void).and_then(|ptr| unsafe {
            NSString::initWithBytes_length_encoding(
                NSString::alloc(),
                ptr,
                bytes.len(),
                NSUTF8StringEncoding,
            )
        })
    };
    drop(buf);
    ns.map(|s| (async_call, s))
}

pub fn add_user_script(
    mtm: MainThreadMarker,
    ucc: &WKUserContentController,
    source: &str,
    all_frames: bool,
    world: &WKContentWorld,
) {
    let ns_src = NSString::from_str(source);
    let us = unsafe {
        WKUserScript::initWithSource_injectionTime_forMainFrameOnly_inContentWorld(
            WKUserScript::alloc(mtm),
            &ns_src,
            WKUserScriptInjectionTime::AtDocumentStart,
            !all_frames,
            world,
        )
    };
    unsafe {
        ucc.addUserScript(&us);
    }
}

pub fn rebuild_user_scripts(
    wv: &WKWebView,
    mtm: MainThreadMarker,
    setup_web_message: bool,
    setup_scripts: &[String],
    world_opened: bool,
    world_scripts: &[InstalledScript],
    perms: &super::perms::PermsScriptConfig,
) {
    let config = unsafe { wv.configuration() };
    let ucc = unsafe { config.userContentController() };
    let page = unsafe { WKContentWorld::pageWorld(mtm) };
    let client = client_world(mtm);
    unsafe {
        ucc.removeAllUserScripts();
    }
    if setup_web_message {
        add_user_script(mtm, &ucc, PAGE_WEB_MESSAGE_SHIM, true, &page);
    }
    for s in setup_scripts {
        add_user_script(mtm, &ucc, s, true, &page);
    }
    super::perms::install_user_scripts(&ucc, perms, mtm);
    if world_opened {
        let hello = format!("{CLIENT_SHIM}{WORLD_HELLO_JS}");
        add_user_script(mtm, &ucc, &hello, true, &client);
    }
    for s in world_scripts {
        let w = match s.world {
            World::Client => &client,
            World::Page => &page,
        };
        add_user_script(mtm, &ucc, &s.source, s.all_frames, w);
    }
}

pub fn eval_js(
    inner: &Rc<RefCell<Inner>>,
    wv: &WKWebView,
    frame_info: Option<&WKFrameInfo>,
    frame_id_for_invalidation: Option<FrameId>,
    world: &WKContentWorld,
    body_ns: &NSString,
    async_call: bool,
    max_result: usize,
    token: u64,
) {
    let (poster, view_id) = {
        let i = inner.borrow();
        (i.poster.clone(), i.id)
    };
    let weak = Rc::downgrade(inner);
    let block = RcBlock::new(move |val: *mut AnyObject, err: *mut NSError| {
        if !err.is_null() {
            let e = unsafe { &*err };
            let msg = e.localizedDescription().to_string();
            if let Some(fid) = frame_id_for_invalidation
                && e.code() == WKErrorCode::JavaScriptInvalidFrameTarget.0
                && e.domain().to_string() == "WKErrorDomain"
                && let Some(inner_rc) = weak.upgrade()
            {
                let removed = {
                    let mut i = inner_rc.borrow_mut();
                    i.frames.remove(fid)
                };
                if removed {
                    poster.post(Event::WorldFrame {
                        view: view_id,
                        frame: Some(fid),
                        alive: false,
                    });
                }
            }
            poster.post(Event::ScriptDone {
                view: view_id,
                token,
                json: Err(msg),
            });
            return;
        }
        let json = if val.is_null() {
            Ok("null".to_string())
        } else {
            object_to_json(unsafe { &*val }, max_result)
        };
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json,
        });
    });
    unsafe {
        if async_call {
            wv.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                body_ns,
                None,
                frame_info,
                world,
                Some(&block),
            );
        } else {
            wv.evaluateJavaScript_inFrame_inContentWorld_completionHandler(
                body_ns,
                frame_info,
                world,
                Some(&block),
            );
        }
    }
}

/// Extension pages get no isolated world.
fn on_extension_page(wv: &WKWebView) -> bool {
    unsafe { wv.URL() }
        .and_then(|u| u.absoluteString())
        .is_some_and(|u| super::extensions::is_extension_scheme(&u.to_string()))
}

pub fn install_script_now(
    inner: &Rc<RefCell<Inner>>,
    wv: &WKWebView,
    world: &WKContentWorld,
    source: &str,
    id: String,
    token: u64,
) {
    let (poster, view_id) = {
        let i = inner.borrow();
        (i.poster.clone(), i.id)
    };
    let weak = Rc::downgrade(inner);
    let ns_body = NSString::from_str(source);
    let block = RcBlock::new(move |_val: *mut AnyObject, err: *mut NSError| {
        if !err.is_null() {
            let msg = unsafe { &*err }.localizedDescription().to_string();
            if let Some(inner_rc) = weak.upgrade() {
                let (wv_opt, setup_wm, setup_scripts, world_opened, world_scripts, perms_cfg) = {
                    let mut i = inner_rc.borrow_mut();
                    i.world_scripts.retain(|s| s.id != id);
                    if i.world_scripts.is_empty() && !i.world_open {
                        i.world_opened = false;
                    }
                    (
                        i.web_view.clone(),
                        i.setup.web_message,
                        i.setup.scripts.clone(),
                        i.world_opened,
                        i.world_scripts.clone(),
                        i.perms.script_config(),
                    )
                };
                if let (Some(wv), Some(mtm)) = (wv_opt, MainThreadMarker::new()) {
                    rebuild_user_scripts(
                        &wv,
                        mtm,
                        setup_wm,
                        &setup_scripts,
                        world_opened,
                        &world_scripts,
                        &perms_cfg,
                    );
                }
            }
            poster.post(Event::ScriptDone {
                view: view_id,
                token,
                json: Err(msg),
            });
            return;
        }
        let json = serde_json::json!({ "id": id }).to_string();
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Ok(json),
        });
    });
    unsafe {
        wv.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &ns_body,
            None,
            None,
            world,
            Some(&block),
        );
    }
}

pub fn run_hello_now(wv: &WKWebView, client: &WKContentWorld) {
    let hello = format!("{CLIENT_SHIM}{WORLD_HELLO_JS}");
    let ns_body = NSString::from_str(&hello);
    let block = RcBlock::new(move |_val: *mut AnyObject, _err: *mut NSError| {});
    unsafe {
        wv.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &ns_body,
            None,
            None,
            client,
            Some(&block),
        );
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "TermurionWebScriptMessageHandler"]
    #[ivars = DelegateIvars]
    pub struct ScriptMessageHandler;

    unsafe impl NSObjectProtocol for ScriptMessageHandler {}

    unsafe impl WKScriptMessageHandlerWithReply for ScriptMessageHandler {
        #[unsafe(method(userContentController:didReceiveScriptMessage:replyHandler:))]
        unsafe fn user_content_controller_did_receive_script_message(
            &self,
            _user_content_controller: &WKUserContentController,
            message: &WKScriptMessage,
            reply_handler: &block2::DynBlock<dyn Fn(*mut AnyObject, *mut NSString)>,
        ) {
            let handler_name = unsafe { message.name() }.to_string();
            let msg_world_name = unsafe { message.world().name() }.map(|s| s.to_string());
            let frame_info = unsafe { message.frameInfo() };
            let is_main = unsafe { frame_info.isMainFrame() };
            let origin = origin_of_frame_info(&frame_info);
            let source_url = unsafe { frame_info.request() }
                .URL()
                .and_then(|u| u.absoluteString())
                .map(|s| webhost::cap_url(&s.to_string()).0)
                .unwrap_or_default();
            let body_obj = unsafe { message.body() };

            enum Kind {
                Client(Option<String>, String),
                Page(String),
                Perms(String),
                Drop,
            }

            let kind = if super::extensions::is_extension_scheme(&source_url)
                || super::extensions::is_extension_scheme(&origin)
            {
                Kind::Drop
            } else {
                match handler_name.as_str() {
                CLIENT_HANDLER_NAME => {
                    if msg_world_name.as_deref() != Some(browser_world::WORLD_NAME) {
                        Kind::Drop
                    } else if let Some(s) = body_obj.downcast_ref::<NSString>() {
                        if s.len_utf16() > MAX_CLIENT_ENVELOPE || s.len() > MAX_CLIENT_ENVELOPE {
                            Kind::Drop
                        } else {
                            let raw = s.to_string();
                            let (frame_token, payload) = unwrap_client_envelope(&raw);
                            if payload.len() > webhost::MAX_MESSAGE {
                                Kind::Drop
                            } else {
                                Kind::Client(frame_token, payload)
                            }
                        }
                    } else if let Ok(json) = object_to_json(&body_obj, webhost::MAX_MESSAGE) {
                        Kind::Client(None, json)
                    } else {
                        Kind::Drop
                    }
                }
                PAGE_HANDLER_NAME => {
                    if msg_world_name.is_some() {
                        Kind::Drop
                    } else if let Ok(json) = object_to_json(&body_obj, webhost::MAX_MESSAGE) {
                        Kind::Page(json)
                    } else {
                        Kind::Drop
                    }
                }
                name if super::perms::is_perms_handler(name) => {
                    if !super::perms::message_world_allowed(name, msg_world_name.as_deref()) {
                        Kind::Drop
                    } else if let Ok(json) = object_to_json(&body_obj, webhost::MAX_MESSAGE) {
                        Kind::Perms(json)
                    } else {
                        Kind::Drop
                    }
                }
                _ => Kind::Drop,
            }
            };

            reply_handler.call((std::ptr::null_mut(), std::ptr::null_mut()));

            let Some(inner_rc) = self.ivars().inner.upgrade() else {
                return;
            };

            match kind {
                Kind::Drop => {
                    let poster = inner_rc.borrow().poster.clone();
                    poster.gate.note_dropped();
                }
                Kind::Perms(json) => {
                    super::perms::handle_script_message(
                        &inner_rc,
                        &handler_name,
                        &json,
                        frame_info,
                        origin,
                    );
                }
                Kind::Client(frame_token, payload) => {
                    if is_hello_payload(&payload) {
                        let (poster, view_id, changes) = {
                            let mut i = inner_rc.borrow_mut();
                            let changes = i.frames.hello(
                                is_main,
                                frame_token,
                                origin,
                                frame_info,
                            );
                            (i.poster.clone(), i.id, changes)
                        };
                        for ch in changes {
                            match ch {
                                FrameChange::Alive(frame) => {
                                    poster.post(Event::WorldFrame {
                                        view: view_id,
                                        frame,
                                        alive: true,
                                    });
                                }
                                FrameChange::Dead(frame) => {
                                    poster.post(Event::WorldFrame {
                                        view: view_id,
                                        frame,
                                        alive: false,
                                    });
                                }
                            }
                        }
                    } else {
                        enum ClientOut {
                            Post(Poster, Event),
                            Drop(Poster),
                        }
                        let out = {
                            let i = inner_rc.borrow();
                            if !i.world_open {
                                ClientOut::Drop(i.poster.clone())
                            } else {
                                match i.frames.lookup(
                                    is_main,
                                    frame_token.as_deref(),
                                    &origin,
                                    &frame_info,
                                ) {
                                    Some(frame) => ClientOut::Post(
                                        i.poster.clone(),
                                        Event::WorldMessage {
                                            view: i.id,
                                            frame,
                                            origin,
                                            payload,
                                        },
                                    ),
                                    None => ClientOut::Drop(i.poster.clone()),
                                }
                            }
                        };
                        match out {
                            ClientOut::Post(poster, ev) => poster.post(ev),
                            ClientOut::Drop(poster) => poster.gate.note_dropped(),
                        }
                    }
                }
                Kind::Page(json) => {
                    if json.len() > webhost::MAX_MESSAGE {
                        let poster = inner_rc.borrow().poster.clone();
                        poster.gate.note_dropped();
                        return;
                    }
                    enum PageOut {
                        Post(Poster, Event),
                        Drop(Poster),
                    }
                    let out = {
                        let mut i = inner_rc.borrow_mut();
                        if !i.setup.web_message {
                            PageOut::Drop(i.poster.clone())
                        } else if is_main {
                            PageOut::Post(
                                i.poster.clone(),
                                Event::Message {
                                    view: i.id,
                                    json,
                                    source: source_url,
                                },
                            )
                        } else if let Some(frame) = i.page_frames.ensure(origin, frame_info) {
                            PageOut::Post(
                                i.poster.clone(),
                                Event::FrameMessage {
                                    view: i.id,
                                    frame,
                                    json,
                                    source: source_url,
                                },
                            )
                        } else {
                            PageOut::Drop(i.poster.clone())
                        }
                    };
                    match out {
                        PageOut::Post(poster, ev) => poster.post(ev),
                        PageOut::Drop(poster) => poster.gate.note_dropped(),
                    }
                }
            }
        }
    }
);

impl ScriptMessageHandler {
    pub fn new(mtm: MainThreadMarker, inner: Weak<RefCell<Inner>>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(DelegateIvars { inner });
        unsafe { msg_send![super(this), init] }
    }
}

pub fn install_handlers(
    ucc: &WKUserContentController,
    handler: &ScriptMessageHandler,
    web_message: bool,
    permissions: bool,
    mtm: MainThreadMarker,
) {
    let proto: &ProtocolObject<dyn WKScriptMessageHandlerWithReply> =
        ProtocolObject::from_ref(handler);
    let client = client_world(mtm);
    unsafe {
        ucc.addScriptMessageHandlerWithReply_contentWorld_name(
            proto,
            &client,
            &NSString::from_str(CLIENT_HANDLER_NAME),
        );
    }
    if web_message {
        let page = unsafe { WKContentWorld::pageWorld(mtm) };
        unsafe {
            ucc.addScriptMessageHandlerWithReply_contentWorld_name(
                proto,
                &page,
                &NSString::from_str(PAGE_HANDLER_NAME),
            );
        }
    }
    super::perms::install_handlers(ucc, handler, permissions, mtm);
}

pub fn eval_in_world(
    inner: &Rc<RefCell<Inner>>,
    frame: Option<FrameId>,
    script: &str,
    token: u64,
) {
    let (wv, target_frame, poster, view_id) = {
        let i = inner.borrow();
        let target_frame = match frame {
            None => Some(None),
            Some(fid) => i.frames.get(fid).cloned().map(Some),
        };
        (i.web_view.clone(), target_frame, i.poster.clone(), i.id)
    };
    let Some(wv) = wv else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("no view".to_string()),
        });
        return;
    };
    let Some(frame_info) = target_frame else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("no context".to_string()),
        });
        return;
    };
    if frame.is_none() && on_extension_page(&wv) {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("isolated world unavailable".to_string()),
        });
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("not on main thread".to_string()),
        });
        return;
    };
    let world = client_world(mtm);
    let kind = classify_js(script);
    let (async_call, body) = match kind {
        JsKind::SyncProgram => (
            false,
            crate::browser_js::strip_leading_comments(script).trim().to_string(),
        ),
        _ => (true, wrap_async_body(script)),
    };
    let body_ns = NSString::from_str(&body);
    eval_js(
        inner,
        &wv,
        frame_info.as_deref(),
        frame,
        &world,
        &body_ns,
        async_call,
        MAX_EVAL_WORLD_RESULT,
        token,
    );
}

pub fn eval_in_world_secret(
    inner: &Rc<RefCell<Inner>>,
    frame: Option<FrameId>,
    script: &Secret,
    token: u64,
) {
    let (wv, target_frame, poster, view_id) = {
        let i = inner.borrow();
        let target_frame = match frame {
            None => Some(None),
            Some(fid) => i.frames.get(fid).cloned().map(Some),
        };
        (i.web_view.clone(), target_frame, i.poster.clone(), i.id)
    };
    let Some(wv) = wv else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("no view".to_string()),
        });
        return;
    };
    let Some(frame_info) = target_frame else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("no context".to_string()),
        });
        return;
    };
    if frame.is_none() && on_extension_page(&wv) {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("isolated world unavailable".to_string()),
        });
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("not on main thread".to_string()),
        });
        return;
    };
    let Some((async_call, body_ns)) = wrap_eval_secret_nsstring(script) else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("failed to build secret script".to_string()),
        });
        return;
    };
    let world = client_world(mtm);
    eval_js(
        inner,
        &wv,
        frame_info.as_deref(),
        frame,
        &world,
        &body_ns,
        async_call,
        MAX_EVAL_WORLD_RESULT,
        token,
    );
    drop(body_ns);
}

pub fn eval_in_page(
    inner: &Rc<RefCell<Inner>>,
    frame: Option<PageFrameId>,
    script: &str,
    how: webhost::PageEval,
    token: u64,
) {
    let (wv, target_frame, poster, view_id) = {
        let i = inner.borrow();
        let target_frame = match frame {
            None => Some(None),
            Some(pfid) => i.page_frames.get(pfid).cloned().map(Some),
        };
        (i.web_view.clone(), target_frame, i.poster.clone(), i.id)
    };
    let Some(wv) = wv else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("no view".to_string()),
        });
        return;
    };
    let Some(frame_info) = target_frame else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("no context".to_string()),
        });
        return;
    };
    if frame.is_none() && on_extension_page(&wv) {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("isolated world unavailable".to_string()),
        });
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else {
        poster.post(Event::ScriptDone {
            view: view_id,
            token,
            json: Err("not on main thread".to_string()),
        });
        return;
    };
    let world = unsafe { WKContentWorld::pageWorld(mtm) };
    let (async_call, body_ns) = if how.await_promise {
        match classify_js(script) {
            JsKind::SyncProgram => (
                false,
                NSString::from_str(crate::browser_js::strip_leading_comments(script).trim()),
            ),
            _ => (true, NSString::from_str(&wrap_async_body(script))),
        }
    } else {
        (false, NSString::from_str(script))
    };
    eval_js(
        inner,
        &wv,
        frame_info.as_deref(),
        None,
        &world,
        &body_ns,
        async_call,
        MAX_EVAL_PAGE_RESULT,
        token,
    );
}
