use std::path::Path;

use termurion_web_ipc::StoreWire;
use webkit2gtk::{
    CacheModel, NetworkProxyMode, NetworkProxySettings, WebContext, WebContextExt,
    WebsiteDataManager, WebsiteDataManagerExt,
};

pub struct Env {
    pub context: WebContext,
    pub _data_manager: WebsiteDataManager,
    pub _store: StoreWire,
    pub _scale: u32,
}

impl Env {
    pub fn new(
        store: StoreWire,
        data_dir: Option<&str>,
        ephemeral: bool,
        proxy: Option<(&str, u16)>,
        scale: u32,
    ) -> Self {
        let data_manager = if ephemeral || !matches!(store, StoreWire::Browser) || data_dir.is_none() {
            WebsiteDataManager::new_ephemeral()
        } else {
            let dir = data_dir.unwrap();
            let cache_dir = Path::new(dir).join("cache");
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::create_dir_all(&cache_dir);
            WebsiteDataManager::builder()
                .base_data_directory(dir)
                .base_cache_directory(cache_dir.to_string_lossy().as_ref())
                .build()
        };

        if let Some((host, port)) = proxy {
            let uri = if host.contains(':') && !host.starts_with('[') {
                format!("http://[{host}]:{port}")
            } else {
                format!("http://{host}:{port}")
            };
            let mut settings = NetworkProxySettings::new(Some(&uri), &[]);
            data_manager.set_network_proxy_settings(NetworkProxyMode::Custom, Some(&mut settings));
        }

        let context = WebContext::with_website_data_manager(&data_manager);
        if matches!(store, StoreWire::Default) {
            context.set_cache_model(CacheModel::DocumentViewer);
        }

        Self {
            context,
            _data_manager: data_manager,
            _store: store,
            _scale: scale,
        }
    }
}
