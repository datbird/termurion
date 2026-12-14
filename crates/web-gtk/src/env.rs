use std::cell::RefCell;
use std::io::Read as _;
use std::net::Ipv6Addr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use glib::prelude::*;
use termurion_web_ipc::StoreWire;
use webkit2gtk::{
    CacheModel, NetworkProxyMode, NetworkProxySettings, WebContext, WebContextExt,
    WebsiteDataManager, WebsiteDataManagerExt,
};

use crate::adblock::AdblockState;
use crate::downloads::DownloadRegistry;
use crate::schemes::SchemeRegistry;

const EXT_SO_NAME: &str = "libtermurion-web-gtk-ext.so";

/// Validates and formats a proxy `(host, port)` into an `http://` URI, rejecting empty hosts,
/// zero ports, NUL/control/whitespace, scheme/authority/path characters, and non-IPv6 colons.
pub fn format_proxy_uri(host: &str, port: u16) -> Option<String> {
    if port == 0 || host.is_empty() {
        return None;
    }
    if host
        .bytes()
        .any(|b| b == 0 || b < 0x20 || b == 0x7f || b.is_ascii_whitespace())
    {
        return None;
    }
    if host.contains(['/', '?', '#', '@', '[', ']']) {
        return None;
    }
    if host.contains(':') {
        host.parse::<Ipv6Addr>().ok()?;
        return Some(format!("http://[{host}]:{port}"));
    }
    Some(format!("http://{host}:{port}"))
}

fn generate_ext_key() -> [u8; 32] {
    let mut key = [0u8; 32];
    let mut off = 0usize;
    while off < key.len() {
        let rc = unsafe {
            libc::getrandom(
                key[off..].as_mut_ptr().cast(),
                key.len() - off,
                0,
            )
        };
        if rc > 0 {
            off += rc as usize;
            continue;
        }
        let err = std::io::Error::last_os_error().raw_os_error();
        if err == Some(libc::EINTR) {
            continue;
        }
        break;
    }
    if off < key.len() {
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            let _ = f.read_exact(&mut key[off..]);
        }
    }
    key
}

fn safe_owner_not_world_writable(meta: &std::fs::Metadata, euid: u32) -> bool {
    (meta.uid() == euid || meta.uid() == 0) && (meta.mode() & 0o002) == 0
}

/// Checks via `lstat` that `dir` is a real directory owned by us or root, not world-writable,
/// contains `libtermurion-web-gtk-ext.so` as a regular non-symlink file with the same safety
/// guarantees, and holds no other `.so` or extra files that `dlopen` would touch.
pub fn judge_extension_dir(dir: &Path) -> bool {
    let Ok(dmeta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if dmeta.file_type().is_symlink() || !dmeta.is_dir() {
        return false;
    }
    let euid = unsafe { libc::geteuid() };
    if !safe_owner_not_world_writable(&dmeta, euid) {
        return false;
    }
    let so = dir.join(EXT_SO_NAME);
    let Ok(fmeta) = std::fs::symlink_metadata(&so) else {
        return false;
    };
    if fmeta.file_type().is_symlink() || !fmeta.is_file() {
        return false;
    }
    if !safe_owner_not_world_writable(&fmeta, euid) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut found = false;
    for ent in entries.flatten() {
        let name = ent.file_name();
        if name.to_str() == Some(EXT_SO_NAME) {
            found = true;
        } else {
            return false;
        }
    }
    found
}

pub fn find_extension_dir_for(exe_dir: &Path) -> Option<PathBuf> {
    let appimage_dir = exe_dir.parent().map(|p| p.join("lib").join("termurion"));
    let sibling_ext_dir = exe_dir.join("ext");
    for cand in [appimage_dir, Some(sibling_ext_dir)].into_iter().flatten() {
        if judge_extension_dir(&cand) {
            return Some(cand);
        }
    }
    None
}

fn find_extension_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    find_extension_dir_for(exe_dir)
}

pub struct Env {
    pub context: WebContext,
    pub data_manager: WebsiteDataManager,
    pub ext_key: [u8; 32],
    pub _store: StoreWire,
    pub _scale: u32,
    pub schemes: Rc<RefCell<SchemeRegistry>>,
    pub downloads: Rc<RefCell<DownloadRegistry>>,
    pub adblock: Rc<RefCell<AdblockState>>,
}

impl Env {
    pub fn new(
        env_id: u32,
        store: StoreWire,
        data_dir: Option<&str>,
        ephemeral: bool,
        proxy: Option<(&str, u16)>,
        scale: u32,
    ) -> Self {
        let valid_dir = data_dir.filter(|d| !d.is_empty() && !d.contains('\0'));
        let is_persistent_browser = !ephemeral && matches!(store, StoreWire::Browser) && valid_dir.is_some();
        let data_manager = if !is_persistent_browser {
            WebsiteDataManager::new_ephemeral()
        } else {
            let dir = valid_dir.unwrap();
            let cache_dir = Path::new(dir).join("cache");
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::create_dir_all(&cache_dir);
            WebsiteDataManager::builder()
                .base_data_directory(dir)
                .base_cache_directory(cache_dir.to_string_lossy().as_ref())
                .build()
        };

        if let Some((host, port)) = proxy
            && let Some(uri) = format_proxy_uri(host, port)
        {
            let mut settings = NetworkProxySettings::new(Some(&uri), &[]);
            data_manager.set_network_proxy_settings(NetworkProxyMode::Custom, Some(&mut settings));
        }

        let context = WebContext::with_website_data_manager(&data_manager);
        if matches!(store, StoreWire::Default) {
            context.set_cache_model(CacheModel::DocumentViewer);
        }

        let ext_key = generate_ext_key();
        let key_for_cb = ext_key;
        context.connect_initialize_web_extensions(move |ctx| {
            if let Some(dir) = find_extension_dir()
                && let Some(dir_str) = dir.to_str()
            {
                ctx.set_web_extensions_directory(dir_str);
                let v = key_for_cb.as_slice().to_variant();
                ctx.set_web_extensions_initialization_user_data(&v);
            }
        });

        let adblock_dir = is_persistent_browser.then(|| Path::new(valid_dir.unwrap()));

        Self {
            context,
            data_manager,
            ext_key,
            _store: store,
            _scale: scale,
            schemes: Rc::new(RefCell::new(SchemeRegistry::new())),
            downloads: Rc::new(RefCell::new(DownloadRegistry::new())),
            adblock: Rc::new(RefCell::new(AdblockState::new(adblock_dir, env_id))),
        }
    }
}
