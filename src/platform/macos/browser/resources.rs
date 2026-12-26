//! Resource tree enumeration and resource byte reads for macOS `WKWebView`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use base64::Engine as _;
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSNumber, NSPropertyListMutabilityOptions,
    NSPropertyListSerialization, NSString,
};
use objc2_web_kit::{WKFrameInfo, WKWebView};

use super::world;
use super::{Inner, Poster};
use crate::devtools;
use crate::webhost::{Event, FrameId, FrameResources};

pub(crate) const MAX_RESOURCES_PER_FRAME: usize = 100_000;

const FETCH_RESOURCE_JS: &str = r#"
const target = new URL(url, location.href);
if (target.origin === 'null' || target.origin !== location.origin) {
    return { error: 'cross-origin fetch refused' };
}
const resp = await fetch(target.href, { cache: 'force-cache', credentials: 'same-origin' });
if (!resp.ok) {
    return { error: 'http ' + resp.status };
}
if (!resp.url) {
    return { error: 'missing response url' };
}
const finalUrl = new URL(resp.url, location.href);
if (finalUrl.origin === 'null' || finalUrl.origin !== location.origin) {
    return { error: 'cross-origin redirect refused' };
}
const chunks = [];
let total = 0;
const reader = resp.body ? resp.body.getReader() : null;
while (reader) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > cap) {
        await reader.cancel();
        return { tooLarge: true };
    }
    chunks.push(value);
}
const bytes = new Uint8Array(total);
let at = 0;
for (const c of chunks) {
    bytes.set(c, at);
    at += c.byteLength;
}
const parts = [];
const step = 0x8000;
for (let i = 0; i < bytes.length; i += step) {
    parts.push(String.fromCharCode.apply(null, bytes.subarray(i, i + step)));
}
return { b64: btoa(parts.join('')) };
"#;

fn build_tree_js() -> String {
    let raw = crate::browser_js::resource("extract-resources.js").unwrap_or_default();
    let expr = crate::browser_js::strip_leading_comments(&raw)
        .trim()
        .trim_end_matches(';');
    format!(
        "const docUrl = String(location.href || '').split('#')[0];\n\
         const docMime = String(document.contentType || 'text/html');\n\
         let extracted = [];\n\
         try {{\n\
             const r = (\n{expr}\n);\n\
             if (Array.isArray(r)) extracted = r;\n\
         }} catch (_e) {{}}\n\
         const perf = [];\n\
         try {{\n\
             const entries = performance.getEntriesByType('resource');\n\
             for (let i = 0; i < entries.length; i++) {{\n\
                 const e = entries[i];\n\
                 if (e && typeof e.name === 'string') {{\n\
                     perf.push({{ name: e.name, type: typeof e.initiatorType === 'string' ? e.initiatorType : '' }});\n\
                 }}\n\
             }}\n\
         }} catch (_e) {{}}\n\
         return {{ url: docUrl, mime: docMime, extracted: extracted, perf: perf }};"
    )
}

fn url_extension(url: &str) -> Option<&str> {
    let before_query = url.split(['?', '#']).next()?;
    let last_seg = before_query.rsplit('/').next()?;
    let (_, ext) = last_seg.rsplit_once('.')?;
    (!ext.is_empty()).then_some(ext)
}

/// Maps PerformanceResourceTiming `initiatorType` (and URL extension fallback) to a MIME type.
pub fn mime_from_initiator(initiator_type: &str, url: &str) -> String {
    let ext_mime = url_extension(url).and_then(crate::mime_ext::mime_for_extension);
    match initiator_type.to_ascii_lowercase().as_str() {
        "img" | "image" => ext_mime.unwrap_or("image/png"),
        "css" => "text/css",
        "link" => ext_mime.unwrap_or("text/css"),
        "script" => "text/javascript",
        "video" => ext_mime.unwrap_or("video/mp4"),
        "audio" => ext_mime.unwrap_or("audio/mpeg"),
        "iframe" | "frame" => "text/html",
        _ => ext_mime.unwrap_or("application/octet-stream"),
    }
    .to_string()
}

/// Parses an HTTP/HTTPS URL into its normalized origin (`scheme://host[:port]`), rejecting
/// opaque/non-web schemes, userinfo (`@`), backslashes, and control characters.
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

pub fn same_origin(frame_origin: &str, target_url: &str) -> bool {
    let Some(target) = url_origin(target_url) else {
        return false;
    };
    let Some(frame) = url_origin(frame_origin) else {
        return false;
    };
    frame == target
}

fn strip_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

fn ignored_resource_url(url: &str) -> bool {
    url.is_empty()
        || url.starts_with("data:")
        || url.starts_with("javascript:")
        || url.starts_with("mailto:")
        || url.starts_with("about:")
}

/// Whether a frame's list takes no more; said once when one fills.
fn frame_is_full(resources: &[(String, String)]) -> bool {
    let full = resources.len() >= MAX_RESOURCES_PER_FRAME;
    if full {
        static TOLD: std::sync::Once = std::sync::Once::new();
        TOLD.call_once(|| crate::dlog!("resource tree: a frame lists more resources than are kept"));
    }
    full
}

fn parse_frame_resources(frame: Option<FrameId>, obj: &AnyObject) -> Result<FrameResources, String> {
    let Some(dict) = obj.downcast_ref::<NSDictionary>() else {
        return Err("resource tree reply is not a dictionary".to_string());
    };
    let doc_url = dict
        .objectForKey(&NSString::from_str("url"))
        .and_then(|v| v.downcast_ref::<NSString>().map(|s| s.to_string()))
        .unwrap_or_default();
    if doc_url.is_empty() {
        return Err("frame has no URL".to_string());
    }
    let doc_mime = dict
        .objectForKey(&NSString::from_str("mime"))
        .and_then(|v| v.downcast_ref::<NSString>().map(|s| s.to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "text/html".to_string());

    let mut resources: Vec<(String, String)> = Vec::new();
    let mut index_by_url: HashMap<String, usize> = HashMap::new();
    resources.push((doc_url.clone(), doc_mime));
    index_by_url.insert(doc_url.clone(), 0);

    if let Some(perf_obj) = dict.objectForKey(&NSString::from_str("perf"))
        && let Some(perf_arr) = perf_obj.downcast_ref::<NSArray>()
    {
        for idx in 0..perf_arr.count() {
            if frame_is_full(&resources) {
                break;
            }
            let item = perf_arr.objectAtIndex(idx);
            let Some(entry) = item.downcast_ref::<NSDictionary>() else {
                continue;
            };
            let Some(name) = entry
                .objectForKey(&NSString::from_str("name"))
                .and_then(|v| v.downcast_ref::<NSString>().map(|s| s.to_string()))
            else {
                continue;
            };
            if ignored_resource_url(&name) || name == doc_url {
                continue;
            }
            let init_type = entry
                .objectForKey(&NSString::from_str("type"))
                .and_then(|v| v.downcast_ref::<NSString>().map(|s| s.to_string()))
                .unwrap_or_default();
            let mime = mime_from_initiator(&init_type, &name);
            if let Some(&pos) = index_by_url.get(&name) {
                if resources[pos].1.is_empty() && !mime.is_empty() {
                    resources[pos].1 = mime;
                }
            } else {
                index_by_url.insert(name.clone(), resources.len());
                resources.push((name, mime));
            }
        }
    }

    if let Some(ext_obj) = dict.objectForKey(&NSString::from_str("extracted"))
        && let Some(ext_arr) = ext_obj.downcast_ref::<NSArray>()
    {
        for idx in 0..ext_arr.count() {
            if frame_is_full(&resources) {
                break;
            }
            let item = ext_arr.objectAtIndex(idx);
            let Some(u) = item.downcast_ref::<NSString>().map(|s| s.to_string()) else {
                continue;
            };
            if ignored_resource_url(&u) || u == doc_url || index_by_url.contains_key(&u) {
                continue;
            }
            let mime = mime_from_initiator("", &u);
            index_by_url.insert(u.clone(), resources.len());
            resources.push((u, mime));
        }
    }

    Ok(FrameResources {
        frame,
        url: doc_url,
        resources,
    })
}

struct TreeGather {
    poster: Poster,
    view: u64,
    token: u64,
    remaining: usize,
    slots: Vec<Option<Result<FrameResources, String>>>,
}

impl TreeGather {
    fn complete(&mut self, slot: usize, res: Result<FrameResources, String>) {
        if slot < self.slots.len() && self.slots[slot].is_none() {
            self.slots[slot] = Some(res);
            self.remaining = self.remaining.saturating_sub(1);
        }
        if self.remaining > 0 {
            return;
        }
        let mut iter = self.slots.iter_mut().filter_map(Option::take);
        let result = match iter.next() {
            Some(Ok(main)) => {
                let mut out = Vec::with_capacity(devtools::MAX_FRAMES);
                out.push(main);
                for sub in iter {
                    if out.len() >= devtools::MAX_FRAMES {
                        break;
                    }
                    if let Ok(fr) = sub {
                        out.push(fr);
                    }
                }
                Ok(out)
            }
            Some(Err(e)) => Err(e),
            None => Err("resource tree failed".to_string()),
        };
        self.poster.post(Event::ResourceTree {
            view: self.view,
            token: self.token,
            result,
        });
    }
}

/// Enumerates loaded resources per known frame (main frame first, bounded by `devtools::MAX_FRAMES`).
pub(crate) fn resource_tree(inner: &Rc<RefCell<Inner>>, token: u64) {
    let (wv, poster, view_id, targets) = {
        let i = inner.borrow();
        let mut targets: Vec<(Option<FrameId>, Option<Retained<WKFrameInfo>>)> = Vec::new();
        targets.push((None, None));
        for fid in i.frames.list().into_iter().take(devtools::MAX_FRAMES.saturating_sub(1)) {
            if let Some(info) = i.frames.get(fid) {
                targets.push((Some(fid), Some(info.clone())));
            }
        }
        (i.web_view.clone(), i.poster.clone(), i.id, targets)
    };
    if let Some(why) = devtools::refusal("Page.getResourceTree", &serde_json::json!({})) {
        poster.post(Event::ResourceTree {
            view: view_id,
            token,
            result: Err(why.to_string()),
        });
        return;
    }
    let Some(wv) = wv else {
        poster.post(Event::ResourceTree {
            view: view_id,
            token,
            result: Err("no view".to_string()),
        });
        return;
    };
    let Some(mtm) = MainThreadMarker::new() else {
        poster.post(Event::ResourceTree {
            view: view_id,
            token,
            result: Err("not on main thread".to_string()),
        });
        return;
    };

    let count = targets.len();
    let gather = Rc::new(RefCell::new(TreeGather {
        poster,
        view: view_id,
        token,
        remaining: count,
        slots: vec![None; count],
    }));
    let body_ns = NSString::from_str(&build_tree_js());
    let client = world::client_world(mtm);

    for (slot, (fid, frame_info)) in targets.into_iter().enumerate() {
        let gather_cb = gather.clone();
        let block = RcBlock::new(move |val: *mut AnyObject, err: *mut NSError| {
            let res = if !err.is_null() {
                Err(unsafe { &*err }.localizedDescription().to_string())
            } else if val.is_null() {
                Err("empty resource tree reply".to_string())
            } else {
                parse_frame_resources(fid, unsafe { &*val })
            };
            gather_cb.borrow_mut().complete(slot, res);
        });
        unsafe {
            wv.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                &body_ns,
                None,
                frame_info.as_deref(),
                &client,
                Some(&block),
            );
        }
    }
}

fn match_archive_entry(
    entry: &NSDictionary,
    target_url: &str,
    cap: usize,
) -> Result<Option<Vec<u8>>, String> {
    let Some(url_obj) = entry.objectForKey(&NSString::from_str("WebResourceURL")) else {
        return Ok(None);
    };
    let Some(entry_url) = url_obj.downcast_ref::<NSString>().map(|s| s.to_string()) else {
        return Ok(None);
    };
    if entry_url != target_url && strip_fragment(&entry_url) != strip_fragment(target_url) {
        return Ok(None);
    }
    let Some(data_obj) = entry.objectForKey(&NSString::from_str("WebResourceData")) else {
        return Ok(None);
    };
    let Some(ns_data) = data_obj.downcast_ref::<NSData>() else {
        return Ok(None);
    };
    if ns_data.length() > cap {
        return Err(devtools::TOO_LARGE.to_string());
    }
    Ok(Some(ns_data.to_vec()))
}

/// Decodes a WebArchive plist dictionary (`WebMainResource`, `WebSubresources`) and returns the
/// matching resource bytes if present and within `cap`. Rejects non-dictionary plists.
pub fn decode_web_archive(
    data: &NSData,
    target_url: &str,
    cap: usize,
) -> Result<Option<Vec<u8>>, String> {
    let plist_obj = unsafe {
        NSPropertyListSerialization::propertyListWithData_options_format_error(
            data,
            NSPropertyListMutabilityOptions::Immutable,
            std::ptr::null_mut(),
        )
    }
    .map_err(|e| e.localizedDescription().to_string())?;

    let Some(dict) = plist_obj.downcast_ref::<NSDictionary>() else {
        return Err("web archive plist is not a dictionary".to_string());
    };

    if let Some(main_obj) = dict.objectForKey(&NSString::from_str("WebMainResource"))
        && let Some(main_dict) = main_obj.downcast_ref::<NSDictionary>()
        && let Some(bytes) = match_archive_entry(main_dict, target_url, cap)?
    {
        return Ok(Some(bytes));
    }

    if let Some(subs_obj) = dict.objectForKey(&NSString::from_str("WebSubresources"))
        && let Some(subs_arr) = subs_obj.downcast_ref::<NSArray>()
    {
        for idx in 0..subs_arr.count() {
            let item = subs_arr.objectAtIndex(idx);
            if let Some(sub_dict) = item.downcast_ref::<NSDictionary>()
                && let Some(bytes) = match_archive_entry(sub_dict, target_url, cap)?
            {
                return Ok(Some(bytes));
            }
        }
    }

    Ok(None)
}

fn decode_fetch_reply(obj: &AnyObject, cap: usize) -> Result<Vec<u8>, String> {
    let Some(dict) = obj.downcast_ref::<NSDictionary>() else {
        return Err("fetch reply is not a dictionary".to_string());
    };
    if let Some(tl) = dict.objectForKey(&NSString::from_str("tooLarge"))
        && tl.downcast_ref::<NSNumber>().is_some_and(|n| n.boolValue())
    {
        return Err(devtools::TOO_LARGE.to_string());
    }
    if let Some(err_obj) = dict.objectForKey(&NSString::from_str("error"))
        && let Some(err_str) = err_obj.downcast_ref::<NSString>()
    {
        return Err(err_str.to_string());
    }
    let Some(b64_obj) = dict.objectForKey(&NSString::from_str("b64")) else {
        return Err("missing fetch payload".to_string());
    };
    let Some(b64_ns) = b64_obj.downcast_ref::<NSString>() else {
        return Err("fetch payload is not a string".to_string());
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64_ns.to_string())
        .map_err(|_| "invalid base64 resource".to_string())?;
    if bytes.len() > cap {
        return Err(devtools::TOO_LARGE.to_string());
    }
    Ok(bytes)
}

fn fetch_in_frame(
    wv: &WKWebView,
    mtm: MainThreadMarker,
    poster: Poster,
    view_id: u64,
    frame_info: Option<&WKFrameInfo>,
    frame_origin: &str,
    url: &str,
    cap: usize,
    token: u64,
) {
    if !same_origin(frame_origin, url) {
        poster.post(Event::ResourceRead {
            view: view_id,
            token,
            result: Err("cross-origin fetch refused".to_string()),
        });
        return;
    }

    let k_url = NSString::from_str("url");
    let k_cap = NSString::from_str("cap");
    let v_url = NSString::from_str(url);
    let v_cap = NSNumber::numberWithUnsignedLongLong(cap as u64);
    let args = NSDictionary::from_slices(
        &[&*k_url, &*k_cap],
        &[v_url.as_ref() as &AnyObject, v_cap.as_ref() as &AnyObject],
    );
    let body_ns = NSString::from_str(FETCH_RESOURCE_JS);
    let client = world::client_world(mtm);

    let block = RcBlock::new(move |val: *mut AnyObject, err: *mut NSError| {
        let result = if !err.is_null() {
            Err(unsafe { &*err }.localizedDescription().to_string())
        } else if val.is_null() {
            Err("empty fetch reply".to_string())
        } else {
            decode_fetch_reply(unsafe { &*val }, cap)
        };
        poster.post(Event::ResourceRead {
            view: view_id,
            token,
            result,
        });
    });

    unsafe {
        wv.callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
            &body_ns,
            Some(&args),
            frame_info,
            &client,
            Some(&block),
        );
    }
}

/// Counts the main frame's committed documents.
fn commit_seq_of(inner: &std::rc::Weak<RefCell<Inner>>) -> Option<u64> {
    inner.upgrade().map(|i| i.borrow().perms.commit_seq)
}

/// Reads `url` from the loaded WebArchive (main frame) or falls back to a same-origin client-world
/// `fetch` in `frame`. Enforces `devtools::refusal`, `cap` (`devtools::TOO_LARGE`), and same-origin.
pub(crate) fn read_frame_resource(
    inner: &Rc<RefCell<Inner>>,
    frame: Option<FrameId>,
    url: &str,
    cap: usize,
    token: u64,
) {
    let (wv, poster, view_id, frame_target) = {
        let i = inner.borrow();
        let target = match frame {
            None => Some((None, None)),
            Some(fid) => i
                .frames
                .get(fid)
                .map(|info| (Some(info.clone()), i.frames.origin(fid).map(str::to_string))),
        };
        (i.web_view.clone(), i.poster.clone(), i.id, target)
    };

    let frame_label = match frame {
        None => "main".to_string(),
        Some(f) => f.0.to_string(),
    };
    let params = devtools::resource_content_params(&frame_label, url);
    if let Some(why) = devtools::refusal("Page.getResourceContent", &params) {
        poster.post(Event::ResourceRead {
            view: view_id,
            token,
            result: Err(why.to_string()),
        });
        return;
    }
    if cap == 0 {
        poster.post(Event::ResourceRead {
            view: view_id,
            token,
            result: Err(devtools::REFUSED.to_string()),
        });
        return;
    }
    let Some(wv) = wv else {
        poster.post(Event::ResourceRead {
            view: view_id,
            token,
            result: Err("no view".to_string()),
        });
        return;
    };
    let Some((frame_info, frame_origin_opt)) = frame_target else {
        poster.post(Event::ResourceRead {
            view: view_id,
            token,
            result: Err("unknown frame".to_string()),
        });
        return;
    };
    let Some(mtm) = MainThreadMarker::new() else {
        poster.post(Event::ResourceRead {
            view: view_id,
            token,
            result: Err("not on main thread".to_string()),
        });
        return;
    };

    if frame.is_some() {
        let origin = frame_origin_opt.unwrap_or_default();
        fetch_in_frame(
            &wv,
            mtm,
            poster,
            view_id,
            frame_info.as_deref(),
            &origin,
            url,
            cap,
            token,
        );
        return;
    }

    let main_origin = unsafe { wv.URL() }
        .and_then(|u| u.absoluteString())
        .map(|s| s.to_string())
        .unwrap_or_default();
    let url_owned = url.to_string();
    let wv_for_cb = wv.clone();
    let weak = Rc::downgrade(inner);
    let commit = commit_seq_of(&weak);
    let block = RcBlock::new(move |data: *mut NSData, err: *mut NSError| {
        if err.is_null() && !data.is_null() {
            match decode_web_archive(unsafe { &*data }, &url_owned, cap) {
                Ok(Some(bytes)) => {
                    poster.post(Event::ResourceRead {
                        view: view_id,
                        token,
                        result: Ok(bytes),
                    });
                    return;
                }
                Err(why) if why == devtools::TOO_LARGE => {
                    poster.post(Event::ResourceRead {
                        view: view_id,
                        token,
                        result: Err(why),
                    });
                    return;
                }
                Ok(None) | Err(_) => {}
            }
        }
        // The archive took a while: a new document is not read for the old request. A fragment
        // change or `pushState` commits none.
        if commit_seq_of(&weak) != commit {
            poster.post(Event::ResourceRead {
                view: view_id,
                token,
                result: Err("the page changed".into()),
            });
            return;
        }
        fetch_in_frame(
            &wv_for_cb,
            mtm,
            poster.clone(),
            view_id,
            None,
            &main_origin,
            &url_owned,
            cap,
            token,
        );
    });
    unsafe {
        wv.createWebArchiveDataWithCompletionHandler(&block);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_origin_checks_scheme_host_and_port() {
        assert!(same_origin("http://127.0.0.1:8080/a", "http://127.0.0.1:8080/b"));
        assert!(same_origin("http://example.com:80/", "http://EXAMPLE.COM/x"));
        assert!(same_origin("https://example.com:443/a", "https://example.com/b"));
        assert!(!same_origin("http://127.0.0.1:8080/a", "http://127.0.0.1:8081/b"));
        assert!(!same_origin("https://example.com/", "http://example.com/"));
        assert!(!same_origin("http://example.com/", "data:text/plain,hi"));
        assert!(!same_origin("http://example.com/", "http://user@example.com/"));
        assert!(!same_origin("", "http://example.com/"));
    }

    #[test]
    fn initiator_type_maps_to_expected_mimes() {
        assert_eq!(mime_from_initiator("script", "https://a/x"), "text/javascript");
        assert_eq!(mime_from_initiator("img", "https://a/x"), "image/png");
        assert_eq!(mime_from_initiator("img", "https://a/x.svg"), "image/svg+xml");
        assert_eq!(mime_from_initiator("link", "https://a/app.css"), "text/css");
        assert_eq!(mime_from_initiator("iframe", "https://a/sub"), "text/html");
    }
}
