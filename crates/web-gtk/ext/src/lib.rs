#[cfg(target_os = "linux")]
mod ffi;
#[cfg(target_os = "linux")]
pub mod proto;

#[cfg(target_os = "linux")]
pub use proto::{
    BoundedFrameTable, ExtEvent, ExtReply, ExtResourceFrame, ExtWorld, HelperToExt,
    MAX_FRAME_KEYS, MAX_MESSAGE, MAX_URL, decode_ext_event, decode_ext_reply,
};

#[cfg(target_os = "linux")]
mod linux {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::{CStr, CString, c_char, c_uint, c_void};
    use std::ptr;
    use std::rc::Rc;

    use crate::ffi;
    use crate::proto::{
        BoundedFrameTable, ExtEvent, ExtReply, ExtResourceFrame, ExtWorld, HelperToExt,
        MAX_EVAL_SCRIPT, MAX_JSON_DEPTH, MAX_JSON_NODES, MAX_MESSAGE, MAX_RESOURCE_FRAMES,
        MAX_RESOURCES_PER_FRAME, MAX_URL, MAX_WHY, USER_MSG_NAME, WORLD_NAME, same_origin,
        truncate_bytes,
    };

    const PROMISE_TIMEOUT_SECS: u32 = 8;

    #[derive(Clone, Copy)]
    enum FrameKind {
        Main,
        ClientSub(u64),
        PageSub(u64),
    }

    struct WeakFrame {
        ptr: *mut ffi::WebKitFrame,
        token: *mut (u64, FrameKind),
    }

    impl WeakFrame {
        unsafe fn new(page_id: u64, kind: FrameKind, frame: *mut ffi::WebKitFrame) -> Self {
            let token = Box::into_raw(Box::new((page_id, kind)));
            unsafe {
                ffi::g_object_weak_ref(frame.cast(), Some(on_frame_weak_notify), token.cast());
            }
            Self { ptr: frame, token }
        }

        unsafe fn disarm_and_free(self) {
            unsafe {
                ffi::g_object_weak_unref(
                    self.ptr.cast(),
                    Some(on_frame_weak_notify),
                    self.token.cast(),
                );
                drop(Box::from_raw(self.token));
            }
        }
    }

    struct PageEntry {
        page: *mut ffi::WebKitWebPage,
        web_message: bool,
        main_seen: bool,
        main_frame: Option<WeakFrame>,
        client_frames: BoundedFrameTable<WeakFrame>,
        page_frames: BoundedFrameTable<WeakFrame>,
    }

    struct ExtState {
        key: [u8; 32],
        client_world: *mut ffi::WebKitScriptWorld,
        pages: HashMap<u64, PageEntry>,
    }

    thread_local! {
        static STATE: RefCell<Option<ExtState>> = const { RefCell::new(None) };
    }

    unsafe extern "C" fn on_page_weak_notify(
        data: ffi::gpointer,
        _where_the_object_was: *mut ffi::GObject,
    ) {
        let page_id = unsafe { *Box::from_raw(data as *mut u64) };
        let to_disarm = STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let Some(st) = opt.as_mut() else {
                return Vec::new();
            };
            let Some(mut entry) = st.pages.remove(&page_id) else {
                return Vec::new();
            };
            let mut list = Vec::new();
            if let Some(m) = entry.main_frame.take() {
                list.push(m);
            }
            list.extend(entry.client_frames.clear());
            list.extend(entry.page_frames.clear());
            list
        });
        for wf in to_disarm {
            unsafe { wf.disarm_and_free() };
        }
    }

    unsafe extern "C" fn on_frame_weak_notify(
        data: ffi::gpointer,
        _where_the_object_was: *mut ffi::GObject,
    ) {
        let (page_id, kind) = unsafe { *Box::from_raw(data as *mut (u64, FrameKind)) };
        let notify_gone = STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let Some(st) = opt.as_mut() else {
                return None;
            };
            let Some(entry) = st.pages.get_mut(&page_id) else {
                return None;
            };
            match kind {
                FrameKind::Main => {
                    if let Some(wf) = entry.main_frame.take() {
                        unsafe { drop(Box::from_raw(wf.token)) };
                    }
                    None
                }
                FrameKind::ClientSub(fid) => {
                    if let Some(wf) = entry.client_frames.remove(fid) {
                        unsafe { drop(Box::from_raw(wf.token)) };
                        Some((entry.page, st.key, fid))
                    } else {
                        None
                    }
                }
                FrameKind::PageSub(pfid) => {
                    if let Some(wf) = entry.page_frames.remove(pfid) {
                        unsafe { drop(Box::from_raw(wf.token)) };
                    }
                    None
                }
            }
        });
        if let Some((page, key, fid)) = notify_gone {
            unsafe { send_event_to_view(page, &key, &ExtEvent::FrameGone { frame: fid }) };
        }
    }

    unsafe fn cstr_opt(ptr: *const c_char) -> String {
        if ptr.is_null() {
            return String::new();
        }
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }

    unsafe fn make_tuple_key_str(key: &[u8; 32], text: &str) -> Option<*mut ffi::GVariant> {
        let c_text = CString::new(text).ok()?;
        unsafe {
            let k_var = ffi::g_variant_new_fixed_array(
                b"y\0".as_ptr().cast(),
                key.as_ptr().cast(),
                32,
                1,
            );
            let s_var = ffi::g_variant_new_string(c_text.as_ptr());
            let children = [k_var, s_var];
            Some(ffi::g_variant_new_tuple(children.as_ptr(), 2))
        }
    }

    unsafe fn make_tuple_key_str_bytes(
        key: &[u8; 32],
        text: &str,
        bytes: &[u8],
    ) -> Option<*mut ffi::GVariant> {
        let c_text = CString::new(text).ok()?;
        unsafe {
            let k_var = ffi::g_variant_new_fixed_array(
                b"y\0".as_ptr().cast(),
                key.as_ptr().cast(),
                32,
                1,
            );
            let s_var = ffi::g_variant_new_string(c_text.as_ptr());
            let b_var = ffi::g_variant_new_fixed_array(
                b"y\0".as_ptr().cast(),
                if bytes.is_empty() {
                    ptr::null()
                } else {
                    bytes.as_ptr().cast()
                },
                bytes.len(),
                1,
            );
            let children = [k_var, s_var, b_var];
            Some(ffi::g_variant_new_tuple(children.as_ptr(), 3))
        }
    }

    unsafe fn send_event_to_view(page: *mut ffi::WebKitWebPage, key: &[u8; 32], ev: &ExtEvent) {
        let Ok(json) = serde_json::to_string(ev) else {
            return;
        };
        let Some(params) = (unsafe { make_tuple_key_str(key, &json) }) else {
            return;
        };
        unsafe {
            let msg = ffi::webkit_user_message_new(c"termurion".as_ptr(), params);
            ffi::webkit_web_page_send_message_to_view(
                page,
                msg,
                ptr::null_mut(),
                None,
                ptr::null_mut(),
            );
        }
    }

    unsafe fn reply_json(orig: *mut ffi::WebKitUserMessage, key: &[u8; 32], reply: &ExtReply) {
        let text = serde_json::to_string(reply)
            .unwrap_or_else(|_| r#"{"op":"err","why":"reply serialize failed"}"#.to_string());
        let Some(params) = (unsafe { make_tuple_key_str(key, &text) }) else {
            return;
        };
        unsafe {
            let msg = ffi::webkit_user_message_new(c"termurion".as_ptr(), params);
            ffi::webkit_user_message_send_reply(orig, msg);
        }
    }

    unsafe fn reply_fetch_bytes(orig: *mut ffi::WebKitUserMessage, key: &[u8; 32], bytes: &[u8]) {
        let meta = r#"{"op":"fetch_ok"}"#;
        let Some(params) = (unsafe { make_tuple_key_str_bytes(key, meta, bytes) }) else {
            unsafe {
                reply_json(
                    orig,
                    key,
                    &ExtReply::Err {
                        why: "reply encode failed".to_string(),
                    },
                );
            }
            return;
        };
        unsafe {
            let msg = ffi::webkit_user_message_new(c"termurion".as_ptr(), params);
            ffi::webkit_user_message_send_reply(orig, msg);
        }
    }

    struct JsBudget {
        nodes: usize,
        bytes: usize,
    }

    impl JsBudget {
        fn new(max_bytes: usize) -> Self {
            Self {
                nodes: MAX_JSON_NODES,
                bytes: max_bytes,
            }
        }

        fn take(&mut self, bytes: usize) -> bool {
            if self.nodes == 0 || bytes > self.bytes {
                return false;
            }
            self.nodes -= 1;
            self.bytes -= bytes;
            true
        }
    }

    unsafe fn take_exception_text(ctx: *mut ffi::JSCContext) -> Option<String> {
        let exc = unsafe { ffi::jsc_context_get_exception(ctx) };
        if exc.is_null() {
            return None;
        }
        let c_msg = unsafe { ffi::jsc_exception_to_string(exc) };
        let text = if c_msg.is_null() {
            "exception".to_string()
        } else {
            let s = unsafe { CStr::from_ptr(c_msg) }.to_string_lossy().into_owned();
            unsafe { ffi::g_free(c_msg.cast()) };
            s
        };
        unsafe { ffi::jsc_context_clear_exception(ctx) };
        Some(truncate_bytes(&text, MAX_WHY))
    }

    unsafe fn jsc_string_bounded(val: *mut ffi::JSCValue, max_bytes: usize) -> Result<String, String> {
        let gbytes = unsafe { ffi::jsc_value_to_string_as_bytes(val) };
        if gbytes.is_null() {
            return Err("string conversion failed".to_string());
        }
        let mut len: usize = 0;
        let ptr = unsafe { ffi::g_bytes_get_data(gbytes, &mut len) };
        if len > max_bytes {
            unsafe { ffi::g_bytes_unref(gbytes) };
            return Err("the result is too large".to_string());
        }
        let slice = if len == 0 || ptr.is_null() {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(ptr as *const u8, len) }
        };
        let out = String::from_utf8_lossy(slice).into_owned();
        unsafe { ffi::g_bytes_unref(gbytes) };
        Ok(out)
    }

    unsafe fn jsc_to_json_value(
        ctx: *mut ffi::JSCContext,
        val: *mut ffi::JSCValue,
        depth: usize,
        budget: &mut JsBudget,
    ) -> Result<serde_json::Value, String> {
        if depth > MAX_JSON_DEPTH {
            return Err("result is too large or not JSON-serializable".to_string());
        }
        if val.is_null()
            || unsafe { ffi::jsc_value_is_undefined(val) != 0 }
            || unsafe { ffi::jsc_value_is_null(val) != 0 }
        {
            if !budget.take(4) {
                return Err("the result is too large".to_string());
            }
            return Ok(serde_json::Value::Null);
        }
        if unsafe { ffi::jsc_value_is_boolean(val) != 0 } {
            let b = unsafe { ffi::jsc_value_to_boolean(val) != 0 };
            if !budget.take(if b { 4 } else { 5 }) {
                return Err("the result is too large".to_string());
            }
            return Ok(serde_json::Value::Bool(b));
        }
        if unsafe { ffi::jsc_value_is_number(val) != 0 } {
            let d = unsafe { ffi::jsc_value_to_double(val) };
            if !budget.take(8) {
                return Err("the result is too large".to_string());
            }
            if !d.is_finite() {
                return Ok(serde_json::Value::Null);
            }
            if d == 0.0 {
                return Ok(serde_json::Value::Number(0.into()));
            }
            if d.fract() == 0.0 && d >= -9_007_199_254_740_991.0 && d <= 9_007_199_254_740_991.0 {
                return Ok(serde_json::Value::Number((d as i64).into()));
            }
            return Ok(serde_json::Number::from_f64(d)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null));
        }
        if unsafe { ffi::jsc_value_is_string(val) != 0 } {
            let s = unsafe { jsc_string_bounded(val, budget.bytes) }?;
            if !budget.take(s.len().saturating_add(2)) {
                return Err("the result is too large".to_string());
            }
            return Ok(serde_json::Value::String(s));
        }
        if unsafe { ffi::jsc_value_is_array(val) != 0 } {
            if !budget.take(2) {
                return Err("the result is too large".to_string());
            }
            let len_val = unsafe { ffi::jsc_value_object_get_property(val, c"length".as_ptr()) };
            let len_d = if !len_val.is_null() {
                let d = unsafe { ffi::jsc_value_to_double(len_val) };
                unsafe { ffi::g_object_unref(len_val.cast()) };
                d
            } else {
                0.0
            };
            if let Some(e) = unsafe { take_exception_text(ctx) } {
                return Err(e);
            }
            if !len_d.is_finite() || len_d < 0.0 || len_d > (budget.nodes as f64) {
                return Err("the result is too large".to_string());
            }
            let len = len_d as u32;
            let mut arr = Vec::with_capacity((len as usize).min(1024));
            for i in 0..len {
                let item = unsafe { ffi::jsc_value_object_get_property_at_index(val, i) };
                if let Some(e) = unsafe { take_exception_text(ctx) } {
                    if !item.is_null() {
                        unsafe { ffi::g_object_unref(item.cast()) };
                    }
                    return Err(e);
                }
                let elem = unsafe { jsc_to_json_value(ctx, item, depth + 1, budget) };
                if !item.is_null() {
                    unsafe { ffi::g_object_unref(item.cast()) };
                }
                arr.push(elem?);
            }
            return Ok(serde_json::Value::Array(arr));
        }
        if unsafe { ffi::jsc_value_is_object(val) != 0 } {
            if unsafe { ffi::jsc_value_is_function(val) != 0 } {
                return Err("result is not JSON-serializable".to_string());
            }
            if !budget.take(2) {
                return Err("the result is too large".to_string());
            }
            let keys_ptr = unsafe { ffi::jsc_value_object_enumerate_properties(val) };
            if let Some(e) = unsafe { take_exception_text(ctx) } {
                if !keys_ptr.is_null() {
                    unsafe { ffi::g_strfreev(keys_ptr) };
                }
                return Err(e);
            }
            let mut map = serde_json::Map::new();
            if !keys_ptr.is_null() {
                let mut idx = 0usize;
                loop {
                    let k_ptr = unsafe { *keys_ptr.add(idx) };
                    if k_ptr.is_null() {
                        break;
                    }
                    idx += 1;
                    let key_str = unsafe { CStr::from_ptr(k_ptr) }.to_string_lossy().into_owned();
                    if !budget.take(key_str.len().saturating_add(3)) {
                        unsafe { ffi::g_strfreev(keys_ptr) };
                        return Err("the result is too large".to_string());
                    }
                    let prop = unsafe { ffi::jsc_value_object_get_property(val, k_ptr) };
                    if let Some(e) = unsafe { take_exception_text(ctx) } {
                        if !prop.is_null() {
                            unsafe { ffi::g_object_unref(prop.cast()) };
                        }
                        unsafe { ffi::g_strfreev(keys_ptr) };
                        return Err(e);
                    }
                    if !prop.is_null() && unsafe { ffi::jsc_value_is_undefined(prop) == 0 } {
                        let v_res = unsafe { jsc_to_json_value(ctx, prop, depth + 1, budget) };
                        unsafe { ffi::g_object_unref(prop.cast()) };
                        map.insert(key_str, v_res?);
                    } else if !prop.is_null() {
                        unsafe { ffi::g_object_unref(prop.cast()) };
                    }
                }
                unsafe { ffi::g_strfreev(keys_ptr) };
            }
            return Ok(serde_json::Value::Object(map));
        }
        Err("result is not JSON-serializable".to_string())
    }

    unsafe fn serialize_jsc_bounded(
        ctx: *mut ffi::JSCContext,
        val: *mut ffi::JSCValue,
        max_bytes: usize,
    ) -> Result<String, String> {
        let mut budget = JsBudget::new(max_bytes);
        let jv = unsafe { jsc_to_json_value(ctx, val, 0, &mut budget) }?;
        let text = serde_json::to_string(&jv).map_err(|_| "json serialize failed".to_string())?;
        if text.len() > max_bytes {
            return Err("the result is too large".to_string());
        }
        Ok(text)
    }

    fn strip_leading_comments(script: &str) -> &str {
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
    enum JsKind {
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

    fn classify_js(script: &str) -> JsKind {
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
            JsKind::SingleExpr
        } else if has_return || has_await {
            JsKind::AsyncBody
        } else {
            JsKind::SyncProgram
        }
    }

    enum ReplyMode {
        Json { max_bytes: usize },
        FetchBytes { cap: usize },
    }

    struct PendingReply {
        msg: *mut ffi::WebKitUserMessage,
        ctx: *mut ffi::JSCContext,
        key: [u8; 32],
        mode: ReplyMode,
        timeout_id: c_uint,
    }

    impl PendingReply {
        fn finish_with_err(mut self, why: &str) {
            if self.timeout_id != 0 {
                unsafe { ffi::g_source_remove(self.timeout_id) };
                self.timeout_id = 0;
            }
            unsafe {
                reply_json(
                    self.msg,
                    &self.key,
                    &ExtReply::Err {
                        why: truncate_bytes(why, MAX_WHY),
                    },
                );
                ffi::g_object_unref(self.msg.cast());
                ffi::g_object_unref(self.ctx.cast());
            }
        }

        unsafe fn finish_with_val(mut self, val: *mut ffi::JSCValue) {
            if self.timeout_id != 0 {
                unsafe { ffi::g_source_remove(self.timeout_id) };
                self.timeout_id = 0;
            }
            match self.mode {
                ReplyMode::Json { max_bytes } => {
                    let res = unsafe { serialize_jsc_bounded(self.ctx, val, max_bytes) };
                    match res {
                        Ok(json) => unsafe {
                            reply_json(self.msg, &self.key, &ExtReply::EvalOk { json });
                        },
                        Err(why) => unsafe {
                            reply_json(
                                self.msg,
                                &self.key,
                                &ExtReply::Err {
                                    why: truncate_bytes(&why, MAX_WHY),
                                },
                            );
                        },
                    }
                }
                ReplyMode::FetchBytes { cap } => {
                    unsafe { finish_fetch_value(self.ctx, self.msg, &self.key, val, cap) };
                }
            }
            unsafe {
                ffi::g_object_unref(self.msg.cast());
                ffi::g_object_unref(self.ctx.cast());
            }
        }
    }

    unsafe fn finish_fetch_value(
        ctx: *mut ffi::JSCContext,
        msg: *mut ffi::WebKitUserMessage,
        key: &[u8; 32],
        val: *mut ffi::JSCValue,
        cap: usize,
    ) {
        if !val.is_null()
            && unsafe { ffi::jsc_value_is_typed_array(val) != 0 }
            && unsafe { ffi::jsc_value_typed_array_get_type(val) == ffi::JSC_TYPED_ARRAY_UINT8 }
        {
            let mut len: usize = 0;
            let ptr = unsafe { ffi::jsc_value_typed_array_get_data(val, &mut len) };
            if len > cap {
                unsafe {
                    reply_json(
                        msg,
                        key,
                        &ExtReply::Err {
                            why: "the resource is too large".to_string(),
                        },
                    );
                }
                return;
            }
            let slice = if len == 0 || ptr.is_null() {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(ptr as *const u8, len) }
            };
            unsafe { reply_fetch_bytes(msg, key, slice) };
            return;
        }
        if !val.is_null()
            && unsafe { ffi::jsc_value_is_object(val) != 0 }
            && unsafe { ffi::jsc_value_object_has_property(val, c"error".as_ptr()) != 0 }
        {
            let err_prop = unsafe { ffi::jsc_value_object_get_property(val, c"error".as_ptr()) };
            let why = if !err_prop.is_null() && unsafe { ffi::jsc_value_is_string(err_prop) != 0 } {
                unsafe { jsc_string_bounded(err_prop, MAX_WHY) }
                    .unwrap_or_else(|_| "fetch failed".to_string())
            } else {
                "fetch failed".to_string()
            };
            if !err_prop.is_null() {
                unsafe { ffi::g_object_unref(err_prop.cast()) };
            }
            let _ = unsafe { take_exception_text(ctx) };
            unsafe {
                reply_json(
                    msg,
                    key,
                    &ExtReply::Err {
                        why: truncate_bytes(&why, MAX_WHY),
                    },
                );
            }
            return;
        }
        unsafe {
            reply_json(
                msg,
                key,
                &ExtReply::Err {
                    why: "unexpected fetch reply".to_string(),
                },
            );
        }
    }

    unsafe extern "C" fn drop_pending_rc(data: ffi::gpointer) {
        unsafe { drop(Rc::from_raw(data as *const RefCell<Option<PendingReply>>)) };
    }

    unsafe extern "C" fn on_promise_resolve(
        args: *mut ffi::GPtrArray,
        user_data: ffi::gpointer,
    ) -> *mut ffi::JSCValue {
        let cell = unsafe { &*(user_data as *const RefCell<Option<PendingReply>>) };
        let val = if !args.is_null() && unsafe { (*args).len } >= 1 {
            unsafe { *(*args).pdata as *mut ffi::JSCValue }
        } else {
            ptr::null_mut()
        };
        if let Some(pending) = cell.borrow_mut().take() {
            let ctx = pending.ctx;
            unsafe {
                pending.finish_with_val(val);
                return ffi::jsc_value_new_undefined(ctx);
            }
        }
        ptr::null_mut()
    }

    unsafe extern "C" fn on_promise_reject(
        args: *mut ffi::GPtrArray,
        user_data: ffi::gpointer,
    ) -> *mut ffi::JSCValue {
        let cell = unsafe { &*(user_data as *const RefCell<Option<PendingReply>>) };
        let val = if !args.is_null() && unsafe { (*args).len } >= 1 {
            unsafe { *(*args).pdata as *mut ffi::JSCValue }
        } else {
            ptr::null_mut()
        };
        if let Some(pending) = cell.borrow_mut().take() {
            let ctx = pending.ctx;
            let why = if !val.is_null() {
                unsafe { jsc_string_bounded(val, MAX_WHY) }
                    .unwrap_or_else(|_| "promise rejected".to_string())
            } else {
                "promise rejected".to_string()
            };
            pending.finish_with_err(&why);
            let _ = ctx;
        }
        ptr::null_mut()
    }

    unsafe extern "C" fn on_promise_timeout(user_data: ffi::gpointer) -> ffi::gboolean {
        let cell = unsafe { Rc::from_raw(user_data as *const RefCell<Option<PendingReply>>) };
        if let Some(mut pending) = cell.borrow_mut().take() {
            pending.timeout_id = 0;
            pending.finish_with_err("script timed out");
        }
        ffi::FALSE
    }

    unsafe fn is_thenable(ctx: *mut ffi::JSCContext, val: *mut ffi::JSCValue) -> bool {
        if val.is_null() || unsafe { ffi::jsc_value_is_object(val) == 0 } {
            return false;
        }
        if unsafe { ffi::jsc_value_object_is_instance_of(val, c"Promise".as_ptr()) != 0 } {
            return true;
        }
        if unsafe { ffi::jsc_value_object_has_property(val, c"then".as_ptr()) == 0 } {
            let _ = unsafe { take_exception_text(ctx) };
            return false;
        }
        let then_prop = unsafe { ffi::jsc_value_object_get_property(val, c"then".as_ptr()) };
        if unsafe { take_exception_text(ctx) }.is_some() {
            if !then_prop.is_null() {
                unsafe { ffi::g_object_unref(then_prop.cast()) };
            }
            return false;
        }
        let is_fn = !then_prop.is_null() && unsafe { ffi::jsc_value_is_function(then_prop) != 0 };
        if !then_prop.is_null() {
            unsafe { ffi::g_object_unref(then_prop.cast()) };
        }
        is_fn
    }

    unsafe fn evaluate_in_ctx(
        ctx: *mut ffi::JSCContext,
        msg: *mut ffi::WebKitUserMessage,
        key: &[u8; 32],
        script: &str,
        await_promise: bool,
        mode: ReplyMode,
    ) -> bool {
        if script.len() > MAX_EVAL_SCRIPT {
            unsafe {
                reply_json(
                    msg,
                    key,
                    &ExtReply::Err {
                        why: "script exceeds maximum size".to_string(),
                    },
                );
            }
            return false;
        }
        let code: String = if await_promise {
            match classify_js(script) {
                JsKind::Empty => "null".to_string(),
                JsKind::AsyncBody => {
                    let stripped = strip_leading_comments(script).trim();
                    format!("(async () => {{\n{stripped}\n}})()")
                }
                JsKind::SingleExpr => {
                    let stripped = strip_leading_comments(script).trim();
                    format!("(\n{stripped}\n)")
                }
                JsKind::SyncProgram => strip_leading_comments(script).trim().to_string(),
            }
        } else {
            script.to_string()
        };

        let val = unsafe {
            ffi::jsc_context_evaluate(ctx, code.as_ptr().cast(), code.len() as isize)
        };
        if let Some(err_text) = unsafe { take_exception_text(ctx) } {
            if !val.is_null() {
                unsafe { ffi::g_object_unref(val.cast()) };
            }
            unsafe { reply_json(msg, key, &ExtReply::Err { why: err_text }) };
            return false;
        }

        if await_promise && unsafe { is_thenable(ctx, val) } {
            unsafe {
                ffi::g_object_ref(msg.cast());
                ffi::g_object_ref(ctx.cast());
            }
            let pending = Rc::new(RefCell::new(Some(PendingReply {
                msg,
                ctx,
                key: *key,
                mode,
                timeout_id: 0,
            })));
            let to_ptr = Rc::into_raw(Rc::clone(&pending));
            let timeout_id = unsafe {
                ffi::g_timeout_add_seconds(
                    PROMISE_TIMEOUT_SECS,
                    Some(on_promise_timeout),
                    to_ptr as ffi::gpointer,
                )
            };
            if let Some(p) = pending.borrow_mut().as_mut() {
                p.timeout_id = timeout_id;
            }
            let jsc_type = unsafe { ffi::jsc_value_get_type() };
            let res_fn = unsafe {
                ffi::jsc_value_new_function_variadic(
                    ctx,
                    ptr::null(),
                    Some(std::mem::transmute::<
                        unsafe extern "C" fn(*mut ffi::GPtrArray, ffi::gpointer) -> *mut ffi::JSCValue,
                        unsafe extern "C" fn(),
                    >(on_promise_resolve)),
                    Rc::into_raw(Rc::clone(&pending)) as ffi::gpointer,
                    Some(drop_pending_rc),
                    jsc_type,
                )
            };
            let rej_fn = unsafe {
                ffi::jsc_value_new_function_variadic(
                    ctx,
                    ptr::null(),
                    Some(std::mem::transmute::<
                        unsafe extern "C" fn(*mut ffi::GPtrArray, ffi::gpointer) -> *mut ffi::JSCValue,
                        unsafe extern "C" fn(),
                    >(on_promise_reject)),
                    Rc::into_raw(Rc::clone(&pending)) as ffi::gpointer,
                    Some(drop_pending_rc),
                    jsc_type,
                )
            };
            let mut params = [res_fn, rej_fn];
            let ret = unsafe {
                ffi::jsc_value_object_invoke_methodv(val, c"then".as_ptr(), 2, params.as_mut_ptr())
            };
            unsafe {
                if !ret.is_null() {
                    ffi::g_object_unref(ret.cast());
                }
                ffi::g_object_unref(res_fn.cast());
                ffi::g_object_unref(rej_fn.cast());
                ffi::g_object_unref(val.cast());
            }
            if let Some(err_text) = unsafe { take_exception_text(ctx) } {
                if let Some(p) = pending.borrow_mut().take() {
                    p.finish_with_err(&err_text);
                }
            }
            return true;
        }

        match mode {
            ReplyMode::Json { max_bytes } => {
                let res = unsafe { serialize_jsc_bounded(ctx, val, max_bytes) };
                if !val.is_null() {
                    unsafe { ffi::g_object_unref(val.cast()) };
                }
                match res {
                    Ok(json) => unsafe { reply_json(msg, key, &ExtReply::EvalOk { json }) },
                    Err(why) => unsafe { reply_json(msg, key, &ExtReply::Err { why }) },
                }
            }
            ReplyMode::FetchBytes { cap } => {
                unsafe { finish_fetch_value(ctx, msg, key, val, cap) };
                if !val.is_null() {
                    unsafe { ffi::g_object_unref(val.cast()) };
                }
            }
        }
        false
    }

    struct BridgeCallbackData {
        page_id: u64,
        world: ExtWorld,
        kind: FrameKind,
    }

    unsafe extern "C" fn drop_bridge_data(data: ffi::gpointer) {
        unsafe { drop(Box::from_raw(data as *mut BridgeCallbackData)) };
    }

    unsafe extern "C" fn on_bridge_call(
        args: *mut ffi::GPtrArray,
        user_data: ffi::gpointer,
    ) -> *mut ffi::JSCValue {
        let cb = unsafe { &*(user_data as *const BridgeCallbackData) };
        let first_arg = if !args.is_null() && unsafe { (*args).len } >= 1 {
            unsafe { *(*args).pdata as *mut ffi::JSCValue }
        } else {
            ptr::null_mut()
        };

        let ctx = if !first_arg.is_null() {
            unsafe { ffi::jsc_value_get_context(first_arg) }
        } else {
            ptr::null_mut()
        };

        let payload_opt: Option<String> = if first_arg.is_null() {
            Some("null".to_string())
        } else if unsafe { ffi::jsc_value_is_string(first_arg) != 0 } {
            unsafe { jsc_string_bounded(first_arg, MAX_MESSAGE) }.ok()
        } else if !ctx.is_null() {
            unsafe { serialize_jsc_bounded(ctx, first_arg, MAX_MESSAGE) }.ok()
        } else {
            None
        };

        if let Some(payload) = payload_opt
            && payload.len() <= MAX_MESSAGE
        {
            let info = STATE.with(|cell| {
                let opt = cell.borrow();
                let st = opt.as_ref()?;
                let entry = st.pages.get(&cb.page_id)?;
                if cb.world == ExtWorld::Page && !entry.web_message {
                    return None;
                }
                let (frame_id, is_main, frame_ptr) = match cb.kind {
                    FrameKind::Main => (0u64, true, entry.main_frame.as_ref().map(|w| w.ptr)?),
                    FrameKind::ClientSub(fid) => {
                        (fid, false, entry.client_frames.get(fid).map(|w| w.ptr)?)
                    }
                    FrameKind::PageSub(pfid) => {
                        (pfid, false, entry.page_frames.get(pfid).map(|w| w.ptr)?)
                    }
                };
                let uri = unsafe { cstr_opt(ffi::webkit_frame_get_uri(frame_ptr)) };
                Some((
                    entry.page,
                    st.key,
                    ExtEvent::Msg {
                        world: cb.world,
                        frame: frame_id,
                        main: is_main,
                        uri: truncate_bytes(&uri, MAX_URL),
                        payload,
                    },
                ))
            });
            if let Some((page, key, ev)) = info {
                unsafe { send_event_to_view(page, &key, &ev) };
            }
        }

        if !ctx.is_null() {
            unsafe { ffi::jsc_value_new_undefined(ctx) }
        } else {
            ptr::null_mut()
        }
    }

    unsafe fn install_client_fn(
        ctx: *mut ffi::JSCContext,
        page_id: u64,
        kind: FrameKind,
    ) {
        let jsc_type = unsafe { ffi::jsc_value_get_type() };
        let data = Box::into_raw(Box::new(BridgeCallbackData {
            page_id,
            world: ExtWorld::Client,
            kind,
        }));
        let fn_val = unsafe {
            ffi::jsc_value_new_function_variadic(
                ctx,
                c"__termurionClient".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(*mut ffi::GPtrArray, ffi::gpointer) -> *mut ffi::JSCValue,
                    unsafe extern "C" fn(),
                >(on_bridge_call)),
                data.cast(),
                Some(drop_bridge_data),
                jsc_type,
            )
        };
        unsafe {
            ffi::jsc_context_set_value(ctx, c"__termurionClient".as_ptr(), fn_val);
            ffi::g_object_unref(fn_val.cast());
        }
    }

    unsafe fn install_page_bridge(
        ctx: *mut ffi::JSCContext,
        page_id: u64,
        kind: FrameKind,
    ) {
        let global = unsafe { ffi::jsc_context_get_global_object(ctx) };
        if global.is_null() {
            return;
        }
        let webkit = unsafe {
            let existing = ffi::jsc_value_object_get_property(global, c"webkit".as_ptr());
            if !existing.is_null() && ffi::jsc_value_is_object(existing) != 0 {
                existing
            } else {
                if !existing.is_null() {
                    ffi::g_object_unref(existing.cast());
                }
                let obj = ffi::jsc_value_new_object(ctx, ptr::null_mut(), ptr::null_mut());
                ffi::jsc_value_object_set_property(global, c"webkit".as_ptr(), obj);
                obj
            }
        };
        let handlers = unsafe {
            let existing = ffi::jsc_value_object_get_property(webkit, c"messageHandlers".as_ptr());
            if !existing.is_null() && ffi::jsc_value_is_object(existing) != 0 {
                existing
            } else {
                if !existing.is_null() {
                    ffi::g_object_unref(existing.cast());
                }
                let obj = ffi::jsc_value_new_object(ctx, ptr::null_mut(), ptr::null_mut());
                ffi::jsc_value_object_set_property(webkit, c"messageHandlers".as_ptr(), obj);
                obj
            }
        };
        let handler = unsafe { ffi::jsc_value_new_object(ctx, ptr::null_mut(), ptr::null_mut()) };
        let jsc_type = unsafe { ffi::jsc_value_get_type() };
        let data = Box::into_raw(Box::new(BridgeCallbackData {
            page_id,
            world: ExtWorld::Page,
            kind,
        }));
        let fn_val = unsafe {
            ffi::jsc_value_new_function_variadic(
                ctx,
                c"postMessage".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(*mut ffi::GPtrArray, ffi::gpointer) -> *mut ffi::JSCValue,
                    unsafe extern "C" fn(),
                >(on_bridge_call)),
                data.cast(),
                Some(drop_bridge_data),
                jsc_type,
            )
        };
        unsafe {
            ffi::jsc_value_object_set_property(handler, c"postMessage".as_ptr(), fn_val);
            ffi::jsc_value_object_set_property(handlers, c"termurionPage".as_ptr(), handler);
            ffi::g_object_unref(fn_val.cast());
            ffi::g_object_unref(handler.cast());
            ffi::g_object_unref(handlers.cast());
            ffi::g_object_unref(webkit.cast());
            ffi::g_object_unref(global.cast());
        }
    }

    unsafe fn ensure_page_entry(st: &mut ExtState, page: *mut ffi::WebKitWebPage) -> u64 {
        let page_id = unsafe { ffi::webkit_web_page_get_id(page) };
        if !st.pages.contains_key(&page_id) {
            let page_token = Box::into_raw(Box::new(page_id));
            unsafe {
                ffi::g_object_weak_ref(page.cast(), Some(on_page_weak_notify), page_token.cast());
            }
            st.pages.insert(
                page_id,
                PageEntry {
                    page,
                    web_message: false,
                    main_seen: false,
                    main_frame: None,
                    client_frames: BoundedFrameTable::new(),
                    page_frames: BoundedFrameTable::new(),
                },
            );
        }
        page_id
    }

    unsafe fn setup_client_frame(page: *mut ffi::WebKitWebPage, frame: *mut ffi::WebKitFrame) {
        let is_main = unsafe { ffi::webkit_frame_is_main_frame(frame) != 0 };
        let uri = unsafe { cstr_opt(ffi::webkit_frame_get_uri(frame)) };

        let setup_res = STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let st = opt.as_mut()?;
            let client_world = st.client_world;
            let key = st.key;
            let page_id = unsafe { ensure_page_entry(st, page) };
            let entry = st.pages.get_mut(&page_id)?;

            if is_main {
                let had_prev = entry.main_seen || entry.client_frames.len() > 0;
                let mut to_disarm = Vec::new();
                if let Some(old_main) = entry.main_frame.take() {
                    to_disarm.push(old_main);
                }
                to_disarm.extend(entry.client_frames.clear());
                to_disarm.extend(entry.page_frames.clear());
                entry.main_seen = true;
                entry.main_frame = Some(unsafe { WeakFrame::new(page_id, FrameKind::Main, frame) });
                Some((
                    page_id,
                    client_world,
                    key,
                    had_prev,
                    to_disarm,
                    FrameKind::Main,
                    0u64,
                ))
            } else {
                let mut to_disarm = Vec::new();
                let mut existing_id = None;
                for (&id, wf) in entry.client_frames.iter() {
                    if wf.ptr == frame {
                        existing_id = Some(id);
                        break;
                    }
                }
                if let Some(old_id) = existing_id
                    && let Some(old_wf) = entry.client_frames.remove(old_id)
                {
                    to_disarm.push(old_wf);
                }
                let dummy_token = Box::into_raw(Box::new((page_id, FrameKind::ClientSub(0))));
                let Some(fid) = entry.client_frames.insert(WeakFrame {
                    ptr: frame,
                    token: dummy_token,
                }) else {
                    unsafe { drop(Box::from_raw(dummy_token)) };
                    return None;
                };
                unsafe {
                    (*dummy_token).1 = FrameKind::ClientSub(fid);
                    ffi::g_object_weak_ref(
                        frame.cast(),
                        Some(on_frame_weak_notify),
                        dummy_token.cast(),
                    );
                }
                Some((
                    page_id,
                    client_world,
                    key,
                    false,
                    to_disarm,
                    FrameKind::ClientSub(fid),
                    fid,
                ))
            }
        });

        let Some((page_id, client_world, key, had_prev, to_disarm, kind, fid)) = setup_res else {
            return;
        };

        for wf in to_disarm {
            unsafe { wf.disarm_and_free() };
        }

        let ctx = unsafe { ffi::webkit_frame_get_js_context_for_script_world(frame, client_world) };
        if !ctx.is_null() {
            unsafe {
                install_client_fn(ctx, page_id, kind);
                ffi::g_object_unref(ctx.cast());
            }
        }

        if had_prev {
            unsafe { send_event_to_view(page, &key, &ExtEvent::WorldReset {}) };
        }
        unsafe {
            send_event_to_view(
                page,
                &key,
                &ExtEvent::FrameAlive {
                    frame: fid,
                    main: is_main,
                    uri: truncate_bytes(&uri, MAX_URL),
                },
            );
        }
    }

    unsafe extern "C" fn on_client_window_cleared(
        _world: *mut ffi::WebKitScriptWorld,
        page: *mut ffi::WebKitWebPage,
        frame: *mut ffi::WebKitFrame,
        _user_data: ffi::gpointer,
    ) {
        if page.is_null() || frame.is_null() {
            return;
        }
        unsafe { setup_client_frame(page, frame) };
    }

    unsafe extern "C" fn on_page_window_cleared(
        _world: *mut ffi::WebKitScriptWorld,
        page: *mut ffi::WebKitWebPage,
        frame: *mut ffi::WebKitFrame,
        _user_data: ffi::gpointer,
    ) {
        if page.is_null() || frame.is_null() {
            return;
        }
        let is_main = unsafe { ffi::webkit_frame_is_main_frame(frame) != 0 };
        let res = STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let st = opt.as_mut()?;
            let page_id = unsafe { ensure_page_entry(st, page) };
            let entry = st.pages.get_mut(&page_id)?;
            if !entry.web_message {
                return None;
            }
            if is_main {
                if entry.main_frame.is_none() {
                    entry.main_frame = Some(unsafe { WeakFrame::new(page_id, FrameKind::Main, frame) });
                }
                Some((page_id, FrameKind::Main))
            } else {
                let mut existing_id = None;
                for (&id, wf) in entry.page_frames.iter() {
                    if wf.ptr == frame {
                        existing_id = Some(id);
                        break;
                    }
                }
                if let Some(pfid) = existing_id {
                    Some((page_id, FrameKind::PageSub(pfid)))
                } else {
                    let dummy_token = Box::into_raw(Box::new((page_id, FrameKind::PageSub(0))));
                    let Some(pfid) = entry.page_frames.insert(WeakFrame {
                        ptr: frame,
                        token: dummy_token,
                    }) else {
                        unsafe { drop(Box::from_raw(dummy_token)) };
                        return None;
                    };
                    unsafe {
                        (*dummy_token).1 = FrameKind::PageSub(pfid);
                        ffi::g_object_weak_ref(
                            frame.cast(),
                            Some(on_frame_weak_notify),
                            dummy_token.cast(),
                        );
                    }
                    Some((page_id, FrameKind::PageSub(pfid)))
                }
            }
        });
        let Some((page_id, kind)) = res else {
            return;
        };
        let ctx = unsafe { ffi::webkit_frame_get_js_context(frame) };
        if !ctx.is_null() {
            unsafe {
                install_page_bridge(ctx, page_id, kind);
                ffi::g_object_unref(ctx.cast());
            }
        }
    }

    fn collect_frame_resources(
        ctx: *mut ffi::JSCContext,
        frame_id: Option<u64>,
        fallback_uri: &str,
    ) -> Result<ExtResourceFrame, String> {
        let script = r#"(() => {
            const docUrl = String(location.href || '').split('#')[0];
            const docMime = String(document.contentType || 'text/html');
            const perf = [];
            try {
                const entries = performance.getEntriesByType('resource');
                for (let i = 0; i < entries.length && i < 1024; i++) {
                    const e = entries[i];
                    if (e && typeof e.name === 'string') {
                        perf.push([e.name, typeof e.initiatorType === 'string' ? e.initiatorType : '']);
                    }
                }
            } catch (_e) {}
            return { url: docUrl, mime: docMime, perf: perf };
        })()"#;
        let val = unsafe { ffi::jsc_context_evaluate(ctx, script.as_ptr().cast(), script.len() as isize) };
        if let Some(err_text) = unsafe { take_exception_text(ctx) } {
            if !val.is_null() {
                unsafe { ffi::g_object_unref(val.cast()) };
            }
            return Err(err_text);
        }
        let json_res = unsafe { serialize_jsc_bounded(ctx, val, 512 * 1024) };
        if !val.is_null() {
            unsafe { ffi::g_object_unref(val.cast()) };
        }
        let json_str = json_res?;
        let parsed: serde_json::Value =
            serde_json::from_str(&json_str).map_err(|_| "invalid resource JSON".to_string())?;
        let mut doc_url = parsed
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or(fallback_uri)
            .split('#')
            .next()
            .unwrap_or("")
            .to_string();
        if doc_url.is_empty() {
            doc_url = fallback_uri.split('#').next().unwrap_or("").to_string();
        }
        doc_url = truncate_bytes(&doc_url, MAX_URL);
        if doc_url.is_empty() {
            return Err("frame has no URL".to_string());
        }
        let doc_mime = truncate_bytes(
            parsed
                .get("mime")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("text/html"),
            256,
        );
        let mut resources = Vec::new();
        let mut seen = std::collections::HashSet::new();
        resources.push((doc_url.clone(), doc_mime));
        seen.insert(doc_url.clone());
        if let Some(arr) = parsed.get("perf").and_then(|v| v.as_array()) {
            for item in arr {
                if resources.len() >= MAX_RESOURCES_PER_FRAME {
                    break;
                }
                let Some(pair) = item.as_array() else {
                    continue;
                };
                let Some(name_raw) = pair.first().and_then(|v| v.as_str()) else {
                    continue;
                };
                if name_raw.is_empty()
                    || name_raw.starts_with("data:")
                    || name_raw.starts_with("javascript:")
                    || name_raw.starts_with("mailto:")
                    || name_raw.starts_with("about:")
                {
                    continue;
                }
                let name = truncate_bytes(name_raw, MAX_URL);
                if !seen.insert(name.clone()) {
                    continue;
                }
                let init = pair.get(1).and_then(|v| v.as_str()).unwrap_or("");
                let mime = match init.to_ascii_lowercase().as_str() {
                    "img" | "image" => "image/png",
                    "css" | "link" => "text/css",
                    "script" => "text/javascript",
                    "video" => "video/mp4",
                    "audio" => "audio/mpeg",
                    "iframe" | "frame" => "text/html",
                    _ => "application/octet-stream",
                };
                resources.push((name, mime.to_string()));
            }
        }
        Ok(ExtResourceFrame {
            frame: frame_id,
            url: doc_url,
            resources,
        })
    }

    unsafe extern "C" fn on_page_user_message_received(
        page: *mut ffi::WebKitWebPage,
        msg: *mut ffi::WebKitUserMessage,
        _user_data: ffi::gpointer,
    ) -> ffi::gboolean {
        if page.is_null() || msg.is_null() {
            return ffi::FALSE;
        }
        let name = unsafe { cstr_opt(ffi::webkit_user_message_get_name(msg)) };
        if name != USER_MSG_NAME {
            return ffi::FALSE;
        }
        let params = unsafe { ffi::webkit_user_message_get_parameters(msg) };
        if params.is_null() {
            return ffi::FALSE;
        }
        let type_str = unsafe { cstr_opt(ffi::g_variant_get_type_string(params)) };
        if type_str != "s" {
            return ffi::FALSE;
        }
        let mut len: usize = 0;
        let s_ptr = unsafe { ffi::g_variant_get_string(params, &mut len) };
        let bytes = if s_ptr.is_null() || len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(s_ptr as *const u8, len) }
        };
        let Ok(req) = serde_json::from_slice::<HelperToExt>(bytes) else {
            return ffi::FALSE;
        };

        let page_id = unsafe { ffi::webkit_web_page_get_id(page) };
        let key_opt = STATE.with(|cell| cell.borrow().as_ref().map(|st| st.key));
        let Some(key) = key_opt else {
            return ffi::FALSE;
        };

        match req {
            HelperToExt::Config { web_message } => {
                let main_frame_ptr = STATE.with(|cell| {
                    let mut opt = cell.borrow_mut();
                    let st = opt.as_mut()?;
                    let pid = unsafe { ensure_page_entry(st, page) };
                    let entry = st.pages.get_mut(&pid)?;
                    entry.web_message = web_message;
                    if web_message {
                        let mf = entry
                            .main_frame
                            .as_ref()
                            .map(|w| w.ptr)
                            .unwrap_or_else(|| unsafe { ffi::webkit_web_page_get_main_frame(page) });
                        (!mf.is_null()).then_some(mf)
                    } else {
                        None
                    }
                });
                if let Some(mf) = main_frame_ptr {
                    let ctx = unsafe { ffi::webkit_frame_get_js_context(mf) };
                    if !ctx.is_null() {
                        unsafe {
                            install_page_bridge(ctx, page_id, FrameKind::Main);
                            ffi::g_object_unref(ctx.cast());
                        }
                    }
                }
                unsafe { reply_json(msg, &key, &ExtReply::Ok) };
                ffi::TRUE
            }
            HelperToExt::OpenWorld => {
                let main_frame = unsafe { ffi::webkit_web_page_get_main_frame(page) };
                if !main_frame.is_null() {
                    unsafe { setup_client_frame(page, main_frame) };
                }
                unsafe { reply_json(msg, &key, &ExtReply::Ok) };
                ffi::TRUE
            }
            HelperToExt::Eval {
                world,
                frame,
                script,
                await_promise,
                max_bytes,
            } => {
                let target = STATE.with(|cell| {
                    let opt = cell.borrow();
                    let st = opt.as_ref()?;
                    let entry = st.pages.get(&page_id)?;
                    let frame_ptr = match (world, frame) {
                        (_, None) => entry
                            .main_frame
                            .as_ref()
                            .map(|w| w.ptr)
                            .or_else(|| {
                                let mf = unsafe { ffi::webkit_web_page_get_main_frame(page) };
                                (!mf.is_null()).then_some(mf)
                            })?,
                        (ExtWorld::Client, Some(fid)) => entry.client_frames.get(fid)?.ptr,
                        (ExtWorld::Page, Some(pfid)) => entry
                            .client_frames
                            .get(pfid)
                            .or_else(|| entry.page_frames.get(pfid))?
                            .ptr,
                    };
                    Some((frame_ptr, st.client_world))
                });
                let Some((frame_ptr, client_world)) = target else {
                    unsafe {
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "no context".to_string(),
                            },
                        );
                    }
                    return ffi::TRUE;
                };
                let ctx = match world {
                    ExtWorld::Client => unsafe {
                        ffi::webkit_frame_get_js_context_for_script_world(frame_ptr, client_world)
                    },
                    ExtWorld::Page => unsafe { ffi::webkit_frame_get_js_context(frame_ptr) },
                };
                if ctx.is_null() {
                    unsafe {
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "no context".to_string(),
                            },
                        );
                    }
                    return ffi::TRUE;
                }
                let capped = max_bytes.min(MAX_MESSAGE);
                unsafe {
                    evaluate_in_ctx(
                        ctx,
                        msg,
                        &key,
                        &script,
                        await_promise,
                        ReplyMode::Json { max_bytes: capped },
                    );
                    ffi::g_object_unref(ctx.cast());
                }
                ffi::TRUE
            }
            HelperToExt::Resources => {
                let targets: Option<(Vec<(Option<u64>, *mut ffi::WebKitFrame)>, *mut ffi::WebKitScriptWorld)> =
                    STATE.with(|cell| {
                        let opt = cell.borrow();
                        let st = opt.as_ref()?;
                        let entry = st.pages.get(&page_id)?;
                        let mut out = Vec::new();
                        let main_ptr = entry
                            .main_frame
                            .as_ref()
                            .map(|w| w.ptr)
                            .or_else(|| {
                                let mf = unsafe { ffi::webkit_web_page_get_main_frame(page) };
                                (!mf.is_null()).then_some(mf)
                            });
                        if let Some(mp) = main_ptr {
                            out.push((None, mp));
                        }
                        for (&fid, wf) in entry.client_frames.iter() {
                            if out.len() >= MAX_RESOURCE_FRAMES {
                                break;
                            }
                            out.push((Some(fid), wf.ptr));
                        }
                        Some((out, st.client_world))
                    });
                let Some((targets, client_world)) = targets else {
                    unsafe {
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "no view".to_string(),
                            },
                        );
                    }
                    return ffi::TRUE;
                };
                let mut frames = Vec::new();
                for (fid, fptr) in targets {
                    let fallback = unsafe { cstr_opt(ffi::webkit_frame_get_uri(fptr)) };
                    let ctx = unsafe {
                        ffi::webkit_frame_get_js_context_for_script_world(fptr, client_world)
                    };
                    if ctx.is_null() {
                        continue;
                    }
                    let res = collect_frame_resources(ctx, fid, &fallback);
                    unsafe { ffi::g_object_unref(ctx.cast()) };
                    match res {
                        Ok(fr) => frames.push(fr),
                        Err(e) if fid.is_none() => {
                            unsafe { reply_json(msg, &key, &ExtReply::Err { why: e }) };
                            return ffi::TRUE;
                        }
                        Err(_) => {}
                    }
                }
                if frames.is_empty() {
                    unsafe {
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "resource tree empty".to_string(),
                            },
                        );
                    }
                } else {
                    unsafe { reply_json(msg, &key, &ExtReply::ResourcesOk { frames }) };
                }
                ffi::TRUE
            }
            HelperToExt::Fetch { frame, url, cap } => {
                let target = STATE.with(|cell| {
                    let opt = cell.borrow();
                    let st = opt.as_ref()?;
                    let entry = st.pages.get(&page_id)?;
                    let frame_ptr = match frame {
                        None => entry
                            .main_frame
                            .as_ref()
                            .map(|w| w.ptr)
                            .or_else(|| {
                                let mf = unsafe { ffi::webkit_web_page_get_main_frame(page) };
                                (!mf.is_null()).then_some(mf)
                            })?,
                        Some(fid) => entry.client_frames.get(fid)?.ptr,
                    };
                    Some((frame_ptr, st.client_world))
                });
                let Some((frame_ptr, client_world)) = target else {
                    unsafe {
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "unknown frame".to_string(),
                            },
                        );
                    }
                    return ffi::TRUE;
                };
                let frame_uri = unsafe { cstr_opt(ffi::webkit_frame_get_uri(frame_ptr)) };
                if !same_origin(&frame_uri, &url) {
                    unsafe {
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "cross-origin fetch refused".to_string(),
                            },
                        );
                    }
                    return ffi::TRUE;
                }
                let ctx = unsafe {
                    ffi::webkit_frame_get_js_context_for_script_world(frame_ptr, client_world)
                };
                if ctx.is_null() {
                    unsafe {
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "no context".to_string(),
                            },
                        );
                    }
                    return ffi::TRUE;
                }
                let Ok(url_lit) = serde_json::to_string(&url) else {
                    unsafe {
                        ffi::g_object_unref(ctx.cast());
                        reply_json(
                            msg,
                            &key,
                            &ExtReply::Err {
                                why: "invalid url".to_string(),
                            },
                        );
                    }
                    return ffi::TRUE;
                };
                let fetch_script = format!(
                    "const target = new URL({url_lit}, location.href);\n\
                     if (target.origin === 'null' || target.origin !== location.origin) {{\n\
                         return {{ error: 'cross-origin fetch refused' }};\n\
                     }}\n\
                     const resp = await fetch(target.href, {{ cache: 'force-cache', credentials: 'same-origin' }});\n\
                     if (!resp.ok) {{\n\
                         return {{ error: 'http ' + resp.status }};\n\
                     }}\n\
                     if (!resp.url) {{\n\
                         return {{ error: 'missing response url' }};\n\
                     }}\n\
                     const finalUrl = new URL(resp.url, location.href);\n\
                     if (finalUrl.origin === 'null' || finalUrl.origin !== location.origin) {{\n\
                         return {{ error: 'cross-origin redirect refused' }};\n\
                     }}\n\
                     const buf = await resp.arrayBuffer();\n\
                     if (buf.byteLength > {cap}) {{\n\
                         return {{ error: 'the resource is too large' }};\n\
                     }}\n\
                     return new Uint8Array(buf);"
                );
                unsafe {
                    evaluate_in_ctx(
                        ctx,
                        msg,
                        &key,
                        &fetch_script,
                        true,
                        ReplyMode::FetchBytes { cap },
                    );
                    ffi::g_object_unref(ctx.cast());
                }
                ffi::TRUE
            }
        }
    }

    unsafe extern "C" fn on_page_created(
        _extension: *mut ffi::WebKitWebExtension,
        page: *mut ffi::WebKitWebPage,
        _user_data: ffi::gpointer,
    ) {
        if page.is_null() {
            return;
        }
        STATE.with(|cell| {
            let mut opt = cell.borrow_mut();
            if let Some(st) = opt.as_mut() {
                unsafe {
                    ensure_page_entry(st, page);
                }
            }
        });
        unsafe {
            ffi::g_signal_connect_data(
                page.cast(),
                c"user-message-received".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(
                        *mut ffi::WebKitWebPage,
                        *mut ffi::WebKitUserMessage,
                        ffi::gpointer,
                    ) -> ffi::gboolean,
                    unsafe extern "C" fn(),
                >(on_page_user_message_received)),
                ptr::null_mut(),
                None,
                0,
            );
        }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn webkit_web_extension_initialize_with_user_data(
        extension: *mut ffi::WebKitWebExtension,
        user_data: *const ffi::GVariant,
    ) {
        if extension.is_null() || user_data.is_null() {
            return;
        }
        let ty = unsafe { cstr_opt(ffi::g_variant_get_type_string(user_data)) };
        if ty != "ay" {
            return;
        }
        let mut n: usize = 0;
        let ptr = unsafe { ffi::g_variant_get_fixed_array(user_data, &mut n, 1) };
        if n != 32 || ptr.is_null() {
            return;
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(unsafe { std::slice::from_raw_parts(ptr as *const u8, 32) });

        let c_world_name = CString::new(WORLD_NAME).expect("world name");
        let client_world = unsafe { ffi::webkit_script_world_new_with_name(c_world_name.as_ptr()) };
        if client_world.is_null() {
            return;
        }
        let default_world = unsafe { ffi::webkit_script_world_get_default() };

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(ExtState {
                key,
                client_world,
                pages: HashMap::new(),
            });
        });

        unsafe {
            ffi::g_signal_connect_data(
                client_world.cast(),
                c"window-object-cleared".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(
                        *mut ffi::WebKitScriptWorld,
                        *mut ffi::WebKitWebPage,
                        *mut ffi::WebKitFrame,
                        ffi::gpointer,
                    ),
                    unsafe extern "C" fn(),
                >(on_client_window_cleared)),
                ptr::null_mut(),
                None,
                0,
            );
            if !default_world.is_null() {
                ffi::g_signal_connect_data(
                    default_world.cast(),
                    c"window-object-cleared".as_ptr(),
                    Some(std::mem::transmute::<
                        unsafe extern "C" fn(
                            *mut ffi::WebKitScriptWorld,
                            *mut ffi::WebKitWebPage,
                            *mut ffi::WebKitFrame,
                            ffi::gpointer,
                        ),
                        unsafe extern "C" fn(),
                    >(on_page_window_cleared)),
                    ptr::null_mut(),
                    None,
                    0,
                );
            }
            ffi::g_signal_connect_data(
                extension.cast(),
                c"page-created".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(
                        *mut ffi::WebKitWebExtension,
                        *mut ffi::WebKitWebPage,
                        ffi::gpointer,
                    ),
                    unsafe extern "C" fn(),
                >(on_page_created)),
                ptr::null_mut(),
                None,
                0,
            );
        }
    }

    // Silence unused-import warning when compiled as cdylib without test harness.
    const _: fn() = || {
        let _ = std::mem::size_of::<*const c_void>();
    };
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
