use std::cell::RefCell;
use std::io::Read as _;
use std::net::Ipv6Addr;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use glib::prelude::*;
use termurion_web_ipc::StoreWire;
use webkit2gtk::{
    CacheModel, NetworkProxyMode, NetworkProxySettings, TLSErrorsPolicy, WebContext,
    WebContextExt, WebsiteDataManager, WebsiteDataManagerExt,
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
        || host.chars().any(|c| c == '\\' || c.is_control() || c.is_whitespace())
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

fn generate_ext_key() -> Option<[u8; 32]> {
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
        let mut f = std::fs::File::open("/dev/urandom").ok()?;
        f.read_exact(&mut key[off..]).ok()?;
    }
    Some(key)
}

fn safe_owner_and_perms(meta: &std::fs::Metadata, euid: u32) -> bool {
    let owner_ok = meta.uid() == euid || meta.uid() == 0;
    let not_world_writable = (meta.mode() & 0o002) == 0;
    let not_group_writable_root = !(meta.uid() == 0 && euid != 0 && (meta.mode() & 0o020) != 0);
    owner_ok && not_world_writable && not_group_writable_root
}

/// Checks via `lstat` that `dir` and its parent are real directories owned by us or root,
/// not world-writable (or group-writable if root-owned and non-root), contains
/// `libtermurion-web-gtk-ext.so` as a regular non-symlink file with the same safety
/// guarantees, and holds no other `.so` or extra files that `dlopen` would touch.
pub fn judge_extension_dir(dir: &Path) -> bool {
    let euid = unsafe { libc::geteuid() };
    if let Some(parent) = dir.parent() {
        let Ok(pmeta) = std::fs::symlink_metadata(parent) else {
            return false;
        };
        if pmeta.file_type().is_symlink() || !pmeta.is_dir() || !safe_owner_and_perms(&pmeta, euid) {
            return false;
        }
    }
    let Ok(dmeta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if dmeta.file_type().is_symlink() || !dmeta.is_dir() || !safe_owner_and_perms(&dmeta, euid) {
        return false;
    }
    let so = dir.join(EXT_SO_NAME);
    let Ok(fmeta) = std::fs::symlink_metadata(&so) else {
        return false;
    };
    if fmeta.file_type().is_symlink() || !fmeta.is_file() || !safe_owner_and_perms(&fmeta, euid) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    let mut found = false;
    for ent_res in entries {
        let Ok(ent) = ent_res else {
            return false;
        };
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

#[derive(Clone)]
pub struct Env {
    pub context: WebContext,
    pub data_manager: WebsiteDataManager,
    pub ephemeral: bool,
    pub ext_key: Option<[u8; 32]>,
    pub _store: StoreWire,
    pub _scale: u32,
    pub schemes: Rc<RefCell<SchemeRegistry>>,
    pub downloads: Rc<RefCell<DownloadRegistry>>,
    pub adblock: Rc<RefCell<AdblockState>>,
}

/// Cookies and storage are for this user alone; a folder that already exists is narrowed too.
fn make_private_dir(dir: &Path) {
    let _ = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir);
    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
}

pub fn is_persistent_browser(ephemeral: bool, store: StoreWire, data_dir: Option<&str>) -> bool {
    !ephemeral
        && matches!(store, StoreWire::Browser)
        && data_dir.is_some_and(|d| !d.is_empty() && !d.contains('\0'))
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
        let is_persistent_browser = is_persistent_browser(ephemeral, store, data_dir);
        let data_manager = if !is_persistent_browser {
            WebsiteDataManager::new_ephemeral()
        } else {
            let dir = valid_dir.unwrap();
            let cache_dir = Path::new(dir).join("cache");
            make_private_dir(Path::new(dir));
            make_private_dir(&cache_dir);
            WebsiteDataManager::builder()
                .base_data_directory(dir)
                .base_cache_directory(cache_dir.to_string_lossy().as_ref())
                .build()
        };
        data_manager.set_tls_errors_policy(TLSErrorsPolicy::Fail);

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

        // Each new web process reads the saved notification answers (SetPermissionState).
        context.connect_initialize_notification_permissions(|ctx| crate::perms::answer_initialize(ctx));

        let ext_key = generate_ext_key();
        let key_for_cb = ext_key;
        context.connect_initialize_web_extensions(move |ctx| {
            if let Some(key) = key_for_cb
                && let Some(dir) = find_extension_dir()
                && let Some(dir_str) = dir.to_str()
            {
                ctx.set_web_extensions_directory(dir_str);
                let v = key.as_slice().to_variant();
                ctx.set_web_extensions_initialization_user_data(&v);
            }
        });

        let adblock_dir = is_persistent_browser.then(|| Path::new(valid_dir.unwrap()));

        Self {
            context,
            data_manager,
            ephemeral: !is_persistent_browser,
            ext_key,
            _store: store,
            _scale: scale,
            schemes: Rc::new(RefCell::new(SchemeRegistry::new())),
            downloads: Rc::new(RefCell::new(DownloadRegistry::new())),
            adblock: Rc::new(RefCell::new(AdblockState::new(adblock_dir, env_id))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn judge_extension_dir_checks_parent_extra_files_and_perms() {
        let root = std::env::temp_dir().join(format!("termurion-extdir-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let parent = root.join("parent");
        let dir = parent.join("ext");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let so = dir.join(EXT_SO_NAME);
        std::fs::write(&so, b"elf").unwrap();
        std::fs::set_permissions(&so, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(judge_extension_dir(&dir));

        let extra = dir.join("evil.so");
        std::fs::write(&extra, b"evil").unwrap();
        assert!(!judge_extension_dir(&dir));
        let _ = std::fs::remove_file(&extra);
        assert!(judge_extension_dir(&dir));

        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!judge_extension_dir(&dir));
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn persistent_browser_requires_non_ephemeral_browser_store_and_dir() {
        assert!(!is_persistent_browser(true, StoreWire::Browser, Some("/tmp/b")));
        assert!(!is_persistent_browser(false, StoreWire::Default, Some("/tmp/b")));
        assert!(!is_persistent_browser(false, StoreWire::Browser, None));
        assert!(!is_persistent_browser(false, StoreWire::Browser, Some("")));
        assert!(is_persistent_browser(false, StoreWire::Browser, Some("/tmp/b")));
    }

    #[test]
    fn proxy_hosts_and_data_folders_are_strict() {
        assert_eq!(format_proxy_uri("a\\b", 1), None);
        assert_eq!(format_proxy_uri("a\u{a0}b", 1), None);
        assert_eq!(format_proxy_uri("a\u{85}", 1), None);
        let dir = std::env::temp_dir().join(format!("termurion-private-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        make_private_dir(&dir);
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
