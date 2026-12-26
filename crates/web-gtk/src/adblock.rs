use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::CString;
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::ptr;
use std::rc::Rc;

use glib::translate::{ToGlibPtr, from_glib_full};
use sha2::{Digest, Sha256};
use webkit2gtk::{UserContentManagerExt, WebView, WebViewExt, ffi, gio};

pub const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
const MAX_CACHED_LISTS: usize = 4;

/// Stable identifier `termurion-adblock-<sha256 prefix>` for a content-blocker JSON list.
pub fn identifier_for_list(json: &str) -> String {
    let digest = Sha256::digest(json.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("termurion-adblock-{hex}")
}

/// Cheap O(1)/bounded pre-check for a candidate content-blocker JSON list.
pub fn looks_like_rule_list(raw: &str) -> bool {
    raw.len() <= MAX_LIST_BYTES && raw.trim_start().starts_with('[')
}

struct FilterStore(*mut ffi::WebKitUserContentFilterStore);

impl FilterStore {
    fn new(path: &Path) -> Option<Self> {
        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let ptr = unsafe { ffi::webkit_user_content_filter_store_new(c_path.as_ptr()) };
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }

    fn as_ptr(&self) -> *mut ffi::WebKitUserContentFilterStore {
        self.0
    }
}

impl Clone for FilterStore {
    fn clone(&self) -> Self {
        unsafe {
            glib::gobject_ffi::g_object_ref(self.0.cast());
        }
        Self(self.0)
    }
}

impl Drop for FilterStore {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                glib::gobject_ffi::g_object_unref(self.0.cast());
            }
        }
    }
}

struct ContentFilter(*mut ffi::WebKitUserContentFilter);

impl ContentFilter {
    unsafe fn from_full(ptr: *mut ffi::WebKitUserContentFilter) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    fn as_ptr(&self) -> *mut ffi::WebKitUserContentFilter {
        self.0
    }
}

impl Clone for ContentFilter {
    fn clone(&self) -> Self {
        unsafe {
            ffi::webkit_user_content_filter_ref(self.0);
        }
        Self(self.0)
    }
}

impl Drop for ContentFilter {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::webkit_user_content_filter_unref(self.0);
            }
        }
    }
}

pub fn ensure_private_dir(path: &Path) -> bool {
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .is_err()
    {
        return false;
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    let euid = unsafe { libc::geteuid() };
    if meta.uid() != euid {
        return false;
    }
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700));
    true
}

pub fn runtime_temp_base() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && let Some(s) = dir.to_str()
        && !s.is_empty()
        && !s.contains('\0')
        && Path::new(s).is_absolute()
    {
        return PathBuf::from(s);
    }
    PathBuf::from("/tmp")
}

pub struct AdblockState {
    filter_dir: PathBuf,
    temp_dir_to_clean: Option<PathBuf>,
    store: Option<FilterStore>,
    active_id: Option<String>,
    compiling_id: Option<String>,
    cache: HashMap<String, ContentFilter>,
    views: HashMap<u64, (WebView, bool)>,
}

impl AdblockState {
    pub fn new(persistent_data_dir: Option<&Path>, env_id: u32) -> Self {
        match persistent_data_dir {
            Some(dir) => Self {
                filter_dir: dir.join("adblock-filters"),
                temp_dir_to_clean: None,
                store: None,
                active_id: None,
                compiling_id: None,
                cache: HashMap::new(),
                views: HashMap::new(),
            },
            None => {
                let dir = runtime_temp_base()
                    .join(format!("termurion-adblock-{}-{env_id}", std::process::id()));
                Self {
                    filter_dir: dir.clone(),
                    temp_dir_to_clean: Some(dir),
                    store: None,
                    active_id: None,
                    compiling_id: None,
                    cache: HashMap::new(),
                    views: HashMap::new(),
                }
            }
        }
    }
}

impl Drop for AdblockState {
    fn drop(&mut self) {
        self.views.clear();
        self.cache.clear();
        self.store = None;
        if let Some(dir) = self.temp_dir_to_clean.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub fn register_view(
    state: &Rc<RefCell<AdblockState>>,
    view_id: u64,
    webview: &WebView,
    enabled: bool,
) {
    let cached = {
        let mut st = state.borrow_mut();
        st.views.insert(view_id, (webview.clone(), enabled));
        if enabled {
            st.active_id
                .as_ref()
                .and_then(|id| st.cache.get(id).cloned())
        } else {
            None
        }
    };
    if let Some(filter) = cached {
        apply_to_view(webview, Some(&filter));
    }
}

pub fn close_view(state: &Rc<RefCell<AdblockState>>, view_id: u64) {
    state.borrow_mut().views.remove(&view_id);
}

fn apply_to_view(webview: &WebView, filter: Option<&ContentFilter>) {
    let Some(ucm) = webview.user_content_manager() else {
        return;
    };
    ucm.remove_all_filters();
    if let Some(f) = filter {
        unsafe {
            ffi::webkit_user_content_manager_add_filter(ucm.to_glib_none().0, f.as_ptr());
        }
    }
}

fn apply_to_views(views: Vec<WebView>, filter: Option<&ContentFilter>) {
    for wv in views {
        apply_to_view(&wv, filter);
    }
}

pub fn set_rules(state: &Rc<RefCell<AdblockState>>, json: Option<&str>) {
    let Some(raw) = json else {
        let views: Vec<WebView> = {
            let mut st = state.borrow_mut();
            st.active_id = None;
            st.compiling_id = None;
            st.views
                .values()
                .filter_map(|(wv, on)| on.then(|| wv.clone()))
                .collect()
        };
        apply_to_views(views, None);
        return;
    };

    if !looks_like_rule_list(raw) {
        return;
    }

    let id = identifier_for_list(raw);
    let action = {
        let mut st = state.borrow_mut();
        st.active_id = Some(id.clone());
        if let Some(filter) = st.cache.get(&id).cloned() {
            let views: Vec<WebView> = st
                .views
                .values()
                .filter_map(|(wv, on)| on.then(|| wv.clone()))
                .collect();
            Ok(Some((filter, views)))
        } else if st.compiling_id.as_deref() == Some(id.as_str()) {
            Err(())
        } else {
            if st.store.is_none() && ensure_private_dir(&st.filter_dir) {
                st.store = FilterStore::new(&st.filter_dir);
            }
            if st.store.is_none() {
                return;
            }
            st.compiling_id = Some(id.clone());
            Ok(None)
        }
    };

    match action {
        Ok(Some((filter, views))) => {
            apply_to_views(views, Some(&filter));
            return;
        }
        Ok(None) => {}
        Err(()) => return,
    }

    let store = {
        let st = state.borrow();
        let Some(store) = st.store.clone() else {
            return;
        };
        store
    };

    let Ok(c_id) = CString::new(id.as_str()) else {
        let mut st = state.borrow_mut();
        if st.compiling_id.as_deref() == Some(id.as_str()) {
            st.compiling_id = None;
        }
        return;
    };

    let gbytes = glib::Bytes::from(raw.as_bytes());

    struct SaveCtx {
        state: Rc<RefCell<AdblockState>>,
        id: String,
    }

    unsafe extern "C" fn save_trampoline(
        source: *mut glib::gobject_ffi::GObject,
        res: *mut gio::ffi::GAsyncResult,
        user_data: glib::ffi::gpointer,
    ) {
        guard((), || {
            let ctx = unsafe { Box::from_raw(user_data as *mut SaveCtx) };
            let mut err: *mut glib::ffi::GError = ptr::null_mut();
            let raw_filter = unsafe {
                ffi::webkit_user_content_filter_store_save_finish(
                    source.cast(),
                    res,
                    &mut err,
                )
            };
            if !err.is_null() {
                let _parsed: glib::Error = unsafe { from_glib_full(err) };
            }
            let compiled = unsafe { ContentFilter::from_full(raw_filter) };
            let to_apply: Option<(ContentFilter, Vec<WebView>)> = {
                let mut st = ctx.state.borrow_mut();
                if st.compiling_id.as_deref() == Some(ctx.id.as_str()) {
                    st.compiling_id = None;
                }
                if let Some(ref f) = compiled {
                    if st.cache.len() >= MAX_CACHED_LISTS {
                        st.cache.clear();
                    }
                    st.cache.insert(ctx.id.clone(), f.clone());
                }
                if st.active_id.as_deref() == Some(ctx.id.as_str()) {
                    compiled.map(|f| {
                        let views = st
                            .views
                            .values()
                            .filter_map(|(wv, on)| on.then(|| wv.clone()))
                            .collect();
                        (f, views)
                    })
                } else {
                    None
                }
            };
            if let Some((f, views)) = to_apply {
                apply_to_views(views, Some(&f));
            }
        })
    }

    let ctx = Box::new(SaveCtx {
        state: state.clone(),
        id,
    });
    unsafe {
        ffi::webkit_user_content_filter_store_save(
            store.as_ptr(),
            c_id.as_ptr(),
            gbytes.to_glib_none().0,
            ptr::null_mut(),
            Some(save_trampoline),
            Box::into_raw(ctx).cast(),
        );
    }
}

/// A panic must not unwind out of a C callback.
fn guard(fallback: (), body: impl FnOnce()) {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)).unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifier_uses_sha256_prefix_and_precheck_bounds() {
        let id = identifier_for_list("[]");
        assert!(id.starts_with("termurion-adblock-"));
        assert_eq!(id.len(), "termurion-adblock-".len() + 32);
        assert_eq!(id, identifier_for_list("[]"));
        assert_ne!(id, identifier_for_list("[{}]"));

        assert!(looks_like_rule_list("[]"));
        assert!(looks_like_rule_list(" \n\t[{\"trigger\":{}}]"));
        assert!(!looks_like_rule_list(""));
        assert!(!looks_like_rule_list("{}"));
        let big = format!("[{}]", " ".repeat(MAX_LIST_BYTES));
        assert!(!looks_like_rule_list(&big));
    }
}
