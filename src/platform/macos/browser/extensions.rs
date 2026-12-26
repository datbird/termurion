//! Browser extensions on macOS 15.4+ via `WKWebExtension` / `WKWebExtensionController`,
//! resolved dynamically via `AnyClass::get` and `msg_send!` so older SDKs build and macOS
//! versions before 15.4 return `UNSUPPORTED_TEXT` without touching unavailable classes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_foundation::{NSError, NSObjectProtocol, NSSet, NSString, NSURL, NSUUID};
use objc2_web_kit::{WKWebViewConfiguration, WKWebsiteDataStore};
use sha2::{Digest, Sha256};

use super::Inner;
use super::store::{self, StoreChoice};
use crate::webhost::{self, Event, ExtensionSupport, Store};

pub const UNSUPPORTED_TEXT: &str = "Extensions not supported on this macOS version";
const GRANTED_EXPLICITLY: isize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControllerKey {
    Default,
    Identified([u8; 16]),
}

struct ManagedExtension {
    id: String,
    folder_key: String,
    name: String,
    enabled: bool,
    context: Retained<AnyObject>,
}

struct StoreController {
    ctrl: Retained<AnyObject>,
    extensions: Vec<ManagedExtension>,
}

thread_local! {
    static CONTROLLERS: RefCell<HashMap<ControllerKey, StoreController>> =
        RefCell::new(HashMap::new());
}

/// Extension capability for a given `(major, minor)` macOS version.
pub fn support_for_version(macos: (u32, u32)) -> ExtensionSupport {
    if macos >= (15, 4) {
        ExtensionSupport::Supported
    } else {
        ExtensionSupport::Unsupported(UNSUPPORTED_TEXT)
    }
}

/// True when running on macOS 15.4+ and the `WKWebExtension*` classes are present in WebKit.
pub fn is_supported() -> bool {
    support_for_version(store::macos_version()) == ExtensionSupport::Supported
        && AnyClass::get(c"WKWebExtension").is_some()
        && AnyClass::get(c"WKWebExtensionContext").is_some()
        && AnyClass::get(c"WKWebExtensionController").is_some()
        && AnyClass::get(c"WKWebExtensionControllerConfiguration").is_some()
}

/// True for extension-owned URLs (`webkit-extension:` and `chrome-extension:`).
pub fn is_extension_scheme(url_or_origin: &str) -> bool {
    matches!(
        webhost::scheme_of(url_or_origin).as_str(),
        "webkit-extension" | "chrome-extension"
    )
}

/// Deterministic 32-letter (`a`..=`p`) identifier derived from the extension folder path so
/// `WKWebExtensionContext` IDs match `browser_extensions::valid_id` across launches.
pub fn extension_id_for_folder(folder: &Path) -> String {
    let key = crate::browser_extensions::folder_key(folder);
    let digest = Sha256::digest(key.as_bytes());
    let mut id = String::with_capacity(32);
    for &b in &digest[..16] {
        id.push((b'a' + (b >> 4)) as char);
        id.push((b'a' + (b & 0x0f)) as char);
    }
    id
}

/// Resolves the persistent controller key for `store` and `in_private` (`None` for non-persistent
/// stores, matching WebView2's single shared profile and excluding Dev Null / private views).
pub fn controller_key(store: Store, in_private: bool) -> Option<ControllerKey> {
    if in_private || store != Store::Browser {
        return None;
    }
    match store::data_store(store, crate::suite::active().as_deref(), store::macos_version()) {
        StoreChoice::Default => Some(ControllerKey::Default),
        StoreChoice::Identified(id) => Some(ControllerKey::Identified(id)),
        StoreChoice::NonPersistent => None,
    }
}

fn create_controller(
    key: ControllerKey,
    data_store: &WKWebsiteDataStore,
) -> Option<Retained<AnyObject>> {
    let cfg_cls = AnyClass::get(c"WKWebExtensionControllerConfiguration")?;
    let cfg: Option<Retained<AnyObject>> = match key {
        ControllerKey::Default => unsafe { msg_send![cfg_cls, defaultConfiguration] },
        ControllerKey::Identified(bytes) => {
            let uuid_str = uuid::Uuid::from_bytes(bytes).hyphenated().to_string();
            let ns_uuid = NSUUID::initWithUUIDString(
                <NSUUID as objc2::AnyThread>::alloc(),
                &NSString::from_str(&uuid_str),
            )?;
            unsafe { msg_send![cfg_cls, configurationWithIdentifier: &*ns_uuid] }
        }
    };
    let cfg = cfg?;
    let can_set_store: bool =
        unsafe { msg_send![&*cfg, respondsToSelector: sel!(setDefaultWebsiteDataStore:)] };
    if can_set_store {
        let ds_obj: &AnyObject = data_store.as_ref();
        let _: () = unsafe { msg_send![&*cfg, setDefaultWebsiteDataStore: ds_obj] };
    }
    let ctrl_cls = AnyClass::get(c"WKWebExtensionController")?;
    let alloc: Allocated<AnyObject> = unsafe { msg_send![ctrl_cls, alloc] };
    let ctrl: Option<Retained<AnyObject>> =
        unsafe { msg_send![alloc, initWithConfiguration: &*cfg] };
    ctrl
}

/// Returns the shared `WKWebExtensionController` for a persistent browser store on macOS 15.4+.
pub fn controller_for_view(
    store: Store,
    in_private: bool,
    data_store: &WKWebsiteDataStore,
    _mtm: MainThreadMarker,
) -> Option<(ControllerKey, Retained<AnyObject>)> {
    if !is_supported() {
        return None;
    }
    let key = controller_key(store, in_private)?;
    let existing = CONTROLLERS.with(|c| {
        let map = c.borrow();
        map.get(&key).map(|sc| sc.ctrl.clone())
    });
    if let Some(ctrl) = existing {
        return Some((key, ctrl));
    }
    let ctrl = create_controller(key, data_store)?;
    let out = CONTROLLERS.with(|c| {
        let mut map = c.borrow_mut();
        let entry = map.entry(key).or_insert_with(|| StoreController {
            ctrl: ctrl.clone(),
            extensions: Vec::new(),
        });
        entry.ctrl.clone()
    });
    Some((key, out))
}

/// Attaches a `WKWebExtensionController` to `WKWebViewConfiguration` when supported.
pub fn attach_to_config(config: &WKWebViewConfiguration, ctrl: &AnyObject) {
    if config.respondsToSelector(sel!(setWebExtensionController:)) {
        let _: () = unsafe { msg_send![config, setWebExtensionController: ctrl] };
    }
}

fn extension_list_for(key: ControllerKey) -> Vec<(String, String, bool)> {
    CONTROLLERS.with(|c| {
        let map = c.borrow();
        let Some(sc) = map.get(&key) else {
            return Vec::new();
        };
        sc.extensions
            .iter()
            .take(webhost::MAX_EXTENSIONS)
            .map(|e| {
                (
                    e.id.chars().take(webhost::MAX_EXTENSION_TEXT).collect(),
                    crate::inert_files::display_text(&e.name, webhost::MAX_EXTENSION_TEXT, false),
                    e.enabled,
                )
            })
            .collect()
    })
}

fn load_context(ctrl: &AnyObject, ctx: &AnyObject) -> Result<(), String> {
    let res: Result<(), Retained<NSError>> =
        unsafe { msg_send![ctrl, loadExtensionContext: ctx, error: _] };
    res.map_err(|e| {
        crate::inert_files::display_text(&e.localizedDescription().to_string(), 200, false)
    })
}

fn unload_context(ctrl: &AnyObject, ctx: &AnyObject) -> Result<(), String> {
    let res: Result<(), Retained<NSError>> =
        unsafe { msg_send![ctrl, unloadExtensionContext: ctx, error: _] };
    res.map_err(|e| {
        crate::inert_files::display_text(&e.localizedDescription().to_string(), 200, false)
    })
}

fn extension_name(ext: &AnyObject) -> String {
    let display: Option<Retained<NSString>> = unsafe { msg_send![ext, displayName] };
    let short: Option<Retained<NSString>> = if display.is_none() {
        unsafe { msg_send![ext, displayShortName] }
    } else {
        None
    };
    let raw = display
        .or(short)
        .map(|s| s.to_string())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "Extension".to_string());
    crate::inert_files::display_text(&raw, webhost::MAX_EXTENSION_TEXT, false)
}

fn build_context(ext: &AnyObject, ext_id: &str) -> Option<Retained<AnyObject>> {
    let ctx_cls = AnyClass::get(c"WKWebExtensionContext")?;
    let ctx: Option<Retained<AnyObject>> = unsafe { msg_send![ctx_cls, contextForExtension: ext] };
    let ctx = ctx?;

    let ns_id = NSString::from_str(ext_id);
    let _: () = unsafe { msg_send![&*ctx, setUniqueIdentifier: &*ns_id] };
    if let Some(base_url) =
        NSURL::URLWithString(&NSString::from_str(&format!("webkit-extension://{ext_id}/")))
    {
        let _: () = unsafe { msg_send![&*ctx, setBaseURL: &*base_url] };
    }

    let perms: Option<Retained<NSSet<AnyObject>>> = unsafe { msg_send![ext, requestedPermissions] };
    if let Some(perms) = perms {
        for perm in perms.iter() {
            let _: () = unsafe {
                msg_send![&*ctx, setPermissionStatus: GRANTED_EXPLICITLY, forPermission: &*perm]
            };
        }
    }
    let patterns: Option<Retained<NSSet<AnyObject>>> =
        unsafe { msg_send![ext, allRequestedMatchPatterns] };
    if let Some(patterns) = patterns {
        for pat in patterns.iter() {
            let _: () = unsafe {
                msg_send![&*ctx, setPermissionStatus: GRANTED_EXPLICITLY, forMatchPattern: &*pat]
            };
        }
    }

    Some(ctx)
}

trait ExtSlot {
    fn id(&self) -> &str;
    fn folder_key(&self) -> &str;
}

impl ExtSlot for ManagedExtension {
    fn id(&self) -> &str {
        &self.id
    }

    fn folder_key(&self) -> &str {
        &self.folder_key
    }
}

impl<T> ExtSlot for (String, String, bool, T) {
    fn id(&self) -> &str {
        &self.0
    }

    fn folder_key(&self) -> &str {
        &self.1
    }
}

fn plan_add<E: ExtSlot>(
    extensions: &[E],
    ext_id: &str,
    folder_key: &str,
    cap: usize,
) -> Result<(), String> {
    let replacing = extensions
        .iter()
        .any(|e| e.id() == ext_id || e.folder_key() == folder_key);
    if !replacing && extensions.len() >= cap {
        return Err("too many browser extensions loaded".to_string());
    }
    Ok(())
}

fn commit_add<E: ExtSlot>(
    extensions: &mut Vec<E>,
    ext_id: &str,
    folder_key: &str,
    entry: E,
    cap: usize,
) -> Result<Option<E>, String> {
    let prev_idx = extensions
        .iter()
        .position(|e| e.id() == ext_id || e.folder_key() == folder_key);
    if prev_idx.is_none() && extensions.len() >= cap {
        return Err("too many browser extensions loaded".to_string());
    }
    let prev = prev_idx.map(|idx| extensions.remove(idx));
    extensions.push(entry);
    Ok(prev)
}

pub fn add_extension(inner: &Rc<RefCell<Inner>>, folder: &Path) {
    let (poster, view_id, ext_store) = {
        let i = inner.borrow();
        (i.poster.clone(), i.id, i.ext_store)
    };
    let folder_buf = folder.to_path_buf();
    let fail = |why: &str| {
        poster.post(Event::ExtensionAdded {
            view: view_id,
            folder: folder_buf.clone(),
            result: Err(why.to_string()),
        });
    };

    if !is_supported() {
        fail(UNSUPPORTED_TEXT);
        return;
    }
    let Some(key) = ext_store else {
        fail("extensions are not available in this store");
        return;
    };
    if MainThreadMarker::new().is_none() {
        fail("extensions can only be added on the main thread");
        return;
    }
    if !crate::browser_extensions::root_ok(folder) {
        fail("extension folder path is not allowed");
        return;
    }
    let Some(judged) = crate::localfs::judge(folder) else {
        fail("extension folder is on a share or behind a link");
        return;
    };
    if !crate::localfs::is_dir(&judged) {
        fail("extension folder does not exist");
        return;
    }
    let Some(manifest_path) = judged.child("manifest.json") else {
        fail("extension manifest path is not allowed");
        return;
    };
    match crate::localfs::lstat(&manifest_path) {
        Ok(st)
            if st.is_file
                && !st.is_reparse
                && st.len <= crate::browser_extensions::MAX_MANIFEST_BYTES as u64 => {}
        _ => {
            fail("extension manifest.json is missing or invalid");
            return;
        }
    }

    let resolved = crate::localfs::canonicalize(&judged).unwrap_or(judged);
    let ext_id = extension_id_for_folder(folder);
    let folder_key = crate::browser_extensions::folder_key(folder);
    let ns_path = NSString::from_str(&resolved.path().to_string_lossy());
    let base_url = NSURL::fileURLWithPath_isDirectory(&ns_path, true);
    let Some(ext_cls) = AnyClass::get(c"WKWebExtension") else {
        fail(UNSUPPORTED_TEXT);
        return;
    };

    let poster_cb = poster.clone();
    let folder_cb = PathBuf::from(folder);
    let block = RcBlock::new(move |ext_ptr: *mut AnyObject, err_ptr: *mut NSError| {
        if !err_ptr.is_null() {
            let err = unsafe { &*err_ptr };
            let msg =
                crate::inert_files::display_text(&err.localizedDescription().to_string(), 200, false);
            poster_cb.post(Event::ExtensionAdded {
                view: view_id,
                folder: folder_cb.clone(),
                result: Err(msg),
            });
            return;
        }
        let Some(ext) = (!ext_ptr.is_null())
            .then(|| unsafe { Retained::retain(ext_ptr) })
            .flatten()
        else {
            poster_cb.post(Event::ExtensionAdded {
                view: view_id,
                folder: folder_cb.clone(),
                result: Err("WebKit did not load the extension".to_string()),
            });
            return;
        };

        let Some(ctx) = build_context(&ext, &ext_id) else {
            poster_cb.post(Event::ExtensionAdded {
                view: view_id,
                folder: folder_cb.clone(),
                result: Err("WebKit could not create the extension context".to_string()),
            });
            return;
        };

        let prep = CONTROLLERS.with(|c| {
            let map = c.borrow();
            let Some(sc) = map.get(&key) else {
                return Err("extension controller is not available".to_string());
            };
            plan_add(&sc.extensions, &ext_id, &folder_key, webhost::MAX_EXTENSIONS)?;
            let prev_ctx = sc
                .extensions
                .iter()
                .find(|e| e.id == ext_id || e.folder_key == folder_key)
                .filter(|e| e.enabled)
                .map(|e| e.context.clone());
            Ok((sc.ctrl.clone(), prev_ctx))
        });

        let (ctrl, prev_ctx) = match prep {
            Ok(v) => v,
            Err(why) => {
                poster_cb.post(Event::ExtensionAdded {
                    view: view_id,
                    folder: folder_cb.clone(),
                    result: Err(why),
                });
                return;
            }
        };

        let mut unloaded_prev = false;
        if let Err(why) = load_context(&ctrl, &ctx) {
            if let Some(ref old_ctx) = prev_ctx {
                if unload_context(&ctrl, old_ctx).is_ok() {
                    if let Err(retry_why) = load_context(&ctrl, &ctx) {
                        let _ = load_context(&ctrl, old_ctx);
                        poster_cb.post(Event::ExtensionAdded {
                            view: view_id,
                            folder: folder_cb.clone(),
                            result: Err(retry_why),
                        });
                        return;
                    }
                    unloaded_prev = true;
                } else {
                    poster_cb.post(Event::ExtensionAdded {
                        view: view_id,
                        folder: folder_cb.clone(),
                        result: Err(why),
                    });
                    return;
                }
            } else {
                poster_cb.post(Event::ExtensionAdded {
                    view: view_id,
                    folder: folder_cb.clone(),
                    result: Err(why),
                });
                return;
            }
        }

        let name = extension_name(&ext);
        let entry = ManagedExtension {
            id: ext_id.clone(),
            folder_key: folder_key.clone(),
            name: name.clone(),
            enabled: true,
            context: ctx.clone(),
        };
        let commit = CONTROLLERS.with(|c| {
            let mut map = c.borrow_mut();
            let Some(sc) = map.get_mut(&key) else {
                return Err("extension controller is not available".to_string());
            };
            commit_add(
                &mut sc.extensions,
                &ext_id,
                &folder_key,
                entry,
                webhost::MAX_EXTENSIONS,
            )
        });
        match commit {
            Ok(prev) => {
                if !unloaded_prev
                    && let Some(old) = prev
                    && old.enabled
                {
                    let _ = unload_context(&ctrl, &old.context);
                }
            }
            Err(why) => {
                let _ = unload_context(&ctrl, &ctx);
                if unloaded_prev
                    && let Some(ref old_ctx) = prev_ctx
                {
                    let _ = load_context(&ctrl, old_ctx);
                }
                poster_cb.post(Event::ExtensionAdded {
                    view: view_id,
                    folder: folder_cb.clone(),
                    result: Err(why),
                });
                return;
            }
        }

        poster_cb.post(Event::ExtensionAdded {
            view: view_id,
            folder: folder_cb.clone(),
            result: Ok((ext_id.clone(), name)),
        });
    });

    let _: () = unsafe {
        msg_send![ext_cls, extensionWithResourceBaseURL: &*base_url, completionHandler: &*block]
    };
}

pub fn list_extensions(inner: &Rc<RefCell<Inner>>) {
    let (poster, view_id, ext_store) = {
        let i = inner.borrow();
        (i.poster.clone(), i.id, i.ext_store)
    };
    let list = match ext_store {
        Some(key) if is_supported() => extension_list_for(key),
        _ => Vec::new(),
    };
    poster.post(Event::Extensions {
        view: view_id,
        list,
    });
}

pub fn set_extension_enabled(inner: &Rc<RefCell<Inner>>, ext_id: &str, on: bool) {
    let (poster, view_id, ext_store) = {
        let i = inner.borrow();
        (i.poster.clone(), i.id, i.ext_store)
    };
    if !is_supported() {
        poster.post(Event::Extensions {
            view: view_id,
            list: Vec::new(),
        });
        return;
    }
    let Some(key) = ext_store else {
        poster.post(Event::Extensions {
            view: view_id,
            list: Vec::new(),
        });
        return;
    };
    if !crate::browser_extensions::valid_id(ext_id) {
        poster.post(Event::Extensions { view: view_id, list: extension_list_for(key) });
        return;
    }

    let found = CONTROLLERS.with(|c| {
        let map = c.borrow();
        let sc = map.get(&key)?;
        let entry = sc.extensions.iter().find(|e| e.id == ext_id)?;
        Some((sc.ctrl.clone(), entry.context.clone(), entry.enabled))
    });

    if let Some((ctrl, ctx, was_on)) = found {
        let changed = if on && !was_on {
            load_context(&ctrl, &ctx).is_ok()
        } else if !on && was_on {
            unload_context(&ctrl, &ctx).is_ok()
        } else {
            false
        };
        if changed {
            CONTROLLERS.with(|c| {
                let mut map = c.borrow_mut();
                if let Some(sc) = map.get_mut(&key)
                    && let Some(entry) = sc.extensions.iter_mut().find(|e| e.id == ext_id)
                {
                    entry.enabled = on;
                }
            });
        }
    }

    poster.post(Event::Extensions {
        view: view_id,
        list: extension_list_for(key),
    });
}

pub fn remove_extension(inner: &Rc<RefCell<Inner>>, ext_id: &str) {
    let (poster, view_id, ext_store) = {
        let i = inner.borrow();
        (i.poster.clone(), i.id, i.ext_store)
    };
    if !is_supported() {
        poster.post(Event::Extensions {
            view: view_id,
            list: Vec::new(),
        });
        return;
    }
    let Some(key) = ext_store else {
        poster.post(Event::Extensions {
            view: view_id,
            list: Vec::new(),
        });
        return;
    };
    if !crate::browser_extensions::valid_id(ext_id) {
        poster.post(Event::Extensions { view: view_id, list: extension_list_for(key) });
        return;
    }

    let removed = CONTROLLERS.with(|c| {
        let mut map = c.borrow_mut();
        let sc = map.get_mut(&key)?;
        let idx = sc.extensions.iter().position(|e| e.id == ext_id)?;
        let entry = sc.extensions.remove(idx);
        Some((sc.ctrl.clone(), entry.context, entry.enabled))
    });

    if let Some((ctrl, ctx, was_on)) = removed
        && was_on
    {
        let _ = unload_context(&ctrl, &ctx);
    }

    poster.post(Event::Extensions {
        view: view_id,
        list: extension_list_for(key),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_extension_capacity_and_prev_preservation() {
        let mut exts = vec![
            ("id1".to_string(), "fk1".to_string(), true, 1u32),
            ("id2".to_string(), "fk2".to_string(), true, 2u32),
        ];
        // At cap=2, adding a new extension is refused before load_context.
        assert!(plan_add(&exts, "id3", "fk3", 2).is_err());
        // Replacing an existing extension at cap=2 is allowed and does NOT remove prev yet.
        assert!(plan_add(&exts, "id1", "fk1", 2).is_ok());
        assert_eq!(exts.len(), 2);

        // Concurrent overflow after load_context: commit refuses without pushing so caller unloads new ctx.
        assert!(
            commit_add(
                &mut exts,
                "id3",
                "fk3",
                ("id3".to_string(), "fk3".to_string(), true, 3u32),
                2
            )
            .is_err()
        );
        assert_eq!(exts.len(), 2);

        // Replacement commit swaps out prev and returns it for post-load unload.
        let prev = commit_add(
            &mut exts,
            "id1",
            "fk1",
            ("id1".to_string(), "fk1".to_string(), true, 10u32),
            2,
        )
        .expect("replacement succeeds");
        assert_eq!(prev.map(|p| p.3), Some(1u32));
        assert_eq!(exts.len(), 2);
        assert!(exts.iter().any(|e| e.0 == "id1" && e.3 == 10u32));
    }
}
