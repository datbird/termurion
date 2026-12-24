//! macOS: the apps Launch Services lists for https links.

use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::TCFType;
use core_foundation::string::CFString;
use core_foundation::url::{CFURL, CFURLRef};
use core_foundation_sys::url::CFURLCreateWithString;
use objc2_foundation::{NSFileManager, NSString};

use crate::browser_list::{Browser, Launch};
use crate::platform::Unsupported;

/// `kLSRolesAll`.
const ROLES_ALL: u32 = u32::MAX;

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    // A Copy: the caller owns the result, NULL when no app handles the URL.
    fn LSCopyApplicationURLsForURL(url: CFURLRef, roles: u32) -> CFArrayRef;
}

pub fn installed() -> Result<Vec<Browser>, Unsupported> {
    // Called on a worker thread, which has no pool of its own.
    Ok(objc2::rc::autoreleasepool(|_| apps()))
}

fn apps() -> Vec<Browser> {
    let text = CFString::new("https://example.com/");
    // SAFETY: a valid CFString and no base URL; both Copy results are wrapped to be released.
    let apps: CFArray<CFURL> = unsafe {
        let url = CFURLCreateWithString(std::ptr::null(), text.as_concrete_TypeRef(), std::ptr::null());
        if url.is_null() {
            return Vec::new();
        }
        let url = CFURL::wrap_under_create_rule(url);
        let got = LSCopyApplicationURLsForURL(url.as_concrete_TypeRef(), ROLES_ALL);
        if got.is_null() {
            return Vec::new();
        }
        CFArray::wrap_under_create_rule(got)
    };
    let files = NSFileManager::defaultManager();
    apps
        .iter()
        .filter_map(|app| {
            let path = app.to_path()?.to_str()?.to_string();
            let name = files.displayNameAtPath(&NSString::from_str(&path)).to_string();
            Some(Browser { name, launch: Launch::App(path) })
        })
        .collect()
}

pub fn open_with(b: &Browser, url: &str) -> Result<(), String> {
    let Launch::App(app) = &b.launch else { return Err("not an app".to_string()) };
    let mut cmd = std::process::Command::new("/usr/bin/open");
    cmd.arg("-a").arg(app).arg(url);
    // `open` ends at once, and says why it could not.
    let out = cmd.stdin(std::process::Stdio::null()).output().map_err(|e| format!("open: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A bundle that has gone: `open` fails and says so.
    #[test]
    fn open_with_a_deleted_app_is_an_error() {
        let b = Browser { name: "Gone".into(), launch: Launch::App("/Applications/No Such Browser.app".into()) };
        assert!(!open_with(&b, "https://a.test/").unwrap_err().is_empty());
        assert!(!crate::browser_list::present(&b));
    }

    /// Every Mac has Safari.
    #[test]
    fn open_with_finds_the_apps_for_https() {
        let got = crate::browser_list::available(installed().unwrap());
        assert!(got.iter().any(|b| matches!(&b.launch, Launch::App(p) if p.ends_with("Safari.app"))), "{got:?}");
    }
}
