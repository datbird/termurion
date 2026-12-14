//! WebKit website data store selection (`WKWebsiteDataStore`) and proxy configuration.

use std::ffi::{CString, c_char, c_void};
use std::sync::Once;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{AnyThread, MainThreadMarker, msg_send, sel};
use objc2_foundation::{NSArray, NSProcessInfo, NSString, NSUUID};
use objc2_web_kit::WKWebsiteDataStore;
use sha2::{Digest, Sha256};

use crate::webhost::Store;

/// Persistent browser data store identifier matching iTerm2's `regularUserStoreID`
/// (`AC0E9812-7F88-478B-B361-5526082EDDB3`).
pub const BROWSER_STORE_ID: [u8; 16] = [
    0xac, 0x0e, 0x98, 0x12, 0x7f, 0x88, 0x47, 0x8b, 0xb3, 0x61, 0x55, 0x26, 0x08, 0x2e, 0xdd, 0xb3,
];

/// Data store choice before constructing the Objective-C `WKWebsiteDataStore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreChoice {
    Default,
    Identified([u8; 16]),
    NonPersistent,
}

static SUITE_FALLBACK_LOGGED: Once = Once::new();
static PROXY_BEFORE_14_LOGGED: Once = Once::new();

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_endpoint_create_host(hostname: *const c_char, port: *const c_char) -> *mut AnyObject;
}

/// Parses `--proxy-server=http://host:port` (from `adblock::proxy_args`) into `(host, port)`,
/// stripping `[` and `]` around IPv6 addresses for `nw_endpoint_create_host`.
pub fn parse_proxy_args(args: &str) -> Option<(String, u16)> {
    if args.is_empty() || !crate::adblock::proxy_args_ok(args) {
        return None;
    }
    let rest = args.strip_prefix("--proxy-server=http://")?;
    let (host, port_str) = rest.rsplit_once(':')?;
    let port: u16 = port_str.parse().ok()?;
    let clean_host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    Some((clean_host.to_string(), port))
}

/// Logs once when a browser proxy is configured on macOS older than 14.
pub fn log_proxy_before_14_once() {
    PROXY_BEFORE_14_LOGGED.call_once(|| {
        crate::rlog!("webhost: browser proxy requires macOS 14 or newer; proxy not applied");
    });
}

/// Applies (or clears) the HTTP CONNECT proxy configuration on `data_store` for macOS 14+,
/// matching iTerm2's `applyProxyConfiguration`. Tools/Default store never receive a proxy.
pub fn apply_proxy_configuration(
    data_store: &WKWebsiteDataStore,
    store: Store,
    proxy: Option<(&str, u16)>,
    macos: (u32, u32),
) {
    if store == Store::Default {
        return;
    }
    if macos.0 < 14 {
        if proxy.is_some() {
            log_proxy_before_14_once();
        }
        return;
    }
    if !data_store.respondsToSelector(sel!(setProxyConfigurations:)) {
        if proxy.is_some() {
            log_proxy_before_14_once();
        }
        return;
    }

    let Some((host, port)) = proxy else {
        let empty: Retained<NSArray<AnyObject>> = NSArray::array();
        let _: () = unsafe { msg_send![data_store, setProxyConfigurations: &*empty] };
        return;
    };

    let (Ok(c_host), Ok(c_port)) = (CString::new(host), CString::new(port.to_string())) else {
        return;
    };
    let ep_ptr = unsafe { nw_endpoint_create_host(c_host.as_ptr(), c_port.as_ptr()) };
    let Some(endpoint) = (unsafe { Retained::from_raw(ep_ptr) }) else {
        return;
    };

    type CreateHttpConnectFn =
        unsafe extern "C" fn(*mut AnyObject, *mut AnyObject) -> *mut AnyObject;
    let sym = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"nw_proxy_config_create_http_connect".as_ptr(),
        )
    };
    if sym.is_null() {
        log_proxy_before_14_once();
        return;
    }
    let create_http_connect: CreateHttpConnectFn = unsafe { std::mem::transmute::<*mut c_void, CreateHttpConnectFn>(sym) };
    let cfg_ptr = unsafe {
        create_http_connect(
            Retained::as_ptr(&endpoint) as *mut AnyObject,
            std::ptr::null_mut(),
        )
    };
    let Some(cfg) = (unsafe { Retained::from_raw(cfg_ptr) }) else {
        return;
    };
    let configs = NSArray::from_slice(&[&*cfg]);
    let _: () = unsafe { msg_send![data_store, setProxyConfigurations: &*configs] };
}

/// Deterministic RFC 4122 v4 UUID bytes derived from `"termurion-browser-store:" + name`.
pub fn suite_store_id(name: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(b"termurion-browser-store:");
    hasher.update(name.as_bytes());
    let digest = hasher.finalize();
    let mut id = [0u8; 16];
    id.copy_from_slice(&digest[..16]);
    id[6] = (id[6] & 0x0f) | 0x40;
    id[8] = (id[8] & 0x3f) | 0x80;
    id
}

/// Chooses the `WKWebsiteDataStore` configuration for `store`, optional active `suite`, and
/// `(major, minor)` macOS version.
pub fn data_store(store: Store, suite: Option<&str>, macos: (u32, u32)) -> StoreChoice {
    match store {
        Store::Browser => match suite {
            None => {
                if macos.0 >= 14 {
                    StoreChoice::Identified(BROWSER_STORE_ID)
                } else {
                    StoreChoice::Default
                }
            }
            Some(name) => {
                if macos.0 >= 14 {
                    StoreChoice::Identified(suite_store_id(name))
                } else {
                    SUITE_FALLBACK_LOGGED.call_once(|| {
                        crate::rlog!("webhost: named suite cannot get a persistent store before macOS 14; using non-persistent");
                    });
                    StoreChoice::NonPersistent
                }
            }
        },
        Store::BrowserDevNull | Store::Default => StoreChoice::NonPersistent,
    }
}

/// Current macOS `(major, minor)` version from `NSProcessInfo`.
pub fn macos_version() -> (u32, u32) {
    let v = NSProcessInfo::processInfo().operatingSystemVersion();
    (v.majorVersion.max(0) as u32, v.minorVersion.max(0) as u32)
}

/// Resolves the live `WKWebsiteDataStore` for `store` and the active suite on the main thread.
pub fn website_data_store(
    store: Store,
    in_private: bool,
    mtm: MainThreadMarker,
) -> Retained<WKWebsiteDataStore> {
    if in_private {
        return unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) };
    }
    let choice = data_store(store, crate::suite::active().as_deref(), macos_version());
    match choice {
        StoreChoice::Default => unsafe { WKWebsiteDataStore::defaultDataStore(mtm) },
        StoreChoice::NonPersistent => unsafe { WKWebsiteDataStore::nonPersistentDataStore(mtm) },
        StoreChoice::Identified(bytes) => {
            let uuid_str = uuid::Uuid::from_bytes(bytes).hyphenated().to_string();
            if let Some(ns_uuid) = NSUUID::initWithUUIDString(NSUUID::alloc(), &NSString::from_str(&uuid_str)) {
                unsafe { WKWebsiteDataStore::dataStoreForIdentifier(&ns_uuid, mtm) }
            } else {
                unsafe { WKWebsiteDataStore::defaultDataStore(mtm) }
            }
        }
    }
}
