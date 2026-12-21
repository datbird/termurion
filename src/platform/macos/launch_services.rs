//! macOS: Termurion as the default handler of ssh, telnet and ftp links, through Launch Services.
//! The bundle declares the schemes in `CFBundleURLTypes`; this sets and reads the default.

use core_foundation::base::TCFType;
use core_foundation::string::{CFString, CFStringRef};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSFileManager, NSString};

use crate::url_schemes::{LaunchServices, MacRegistry, SchemeRegistry};

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn LSSetDefaultHandlerForURLScheme(scheme: CFStringRef, bundle_id: CFStringRef) -> i32;
    // A Copy: the caller owns the result, NULL when there is no handler.
    fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
}

pub struct System;

impl LaunchServices for System {
    fn default_bundle(&self, scheme: &str) -> Option<String> {
        let scheme = CFString::new(scheme);
        // SAFETY: a valid CFString; the Copy result is wrapped to be released.
        let got = unsafe { LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef()) };
        if got.is_null() {
            return None;
        }
        Some(unsafe { CFString::wrap_under_create_rule(got) }.to_string())
    }

    fn set_default(&mut self, scheme: &str, bundle: &str) -> Result<(), i32> {
        let (scheme, bundle) = (CFString::new(scheme), CFString::new(bundle));
        // SAFETY: two valid CFStrings that outlive the call.
        let status = unsafe { LSSetDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef(), bundle.as_concrete_TypeRef()) };
        if status == 0 { Ok(()) } else { Err(status) }
    }

    fn display_name(&self, bundle: &str) -> Option<String> {
        let url = NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle))?;
        let path = url.path()?;
        Some(NSFileManager::defaultManager().displayNameAtPath(&path).to_string())
    }
}

pub fn registry() -> Box<dyn SchemeRegistry> {
    let exe = std::env::current_exe().unwrap_or_default();
    Box::new(MacRegistry::new(System, exe))
}
