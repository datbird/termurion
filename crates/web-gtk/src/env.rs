use std::cell::RefCell;
use std::net::Ipv6Addr;
use std::path::Path;
use std::rc::Rc;

use termurion_web_ipc::StoreWire;
use webkit2gtk::{
    CacheModel, NetworkProxyMode, NetworkProxySettings, WebContext, WebContextExt,
    WebsiteDataManager, WebsiteDataManagerExt,
};

use crate::adblock::AdblockState;
use crate::downloads::DownloadRegistry;
use crate::schemes::SchemeRegistry;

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

pub struct Env {
    pub context: WebContext,
    pub data_manager: WebsiteDataManager,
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

        let adblock_dir = is_persistent_browser.then(|| Path::new(valid_dir.unwrap()));

        Self {
            context,
            data_manager,
            _store: store,
            _scale: scale,
            schemes: Rc::new(RefCell::new(SchemeRegistry::new())),
            downloads: Rc::new(RefCell::new(DownloadRegistry::new())),
            adblock: Rc::new(RefCell::new(AdblockState::new(adblock_dir, env_id))),
        }
    }
}
