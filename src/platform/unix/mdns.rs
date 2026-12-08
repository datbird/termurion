//! Unix Bonjour discovery dispatch and shared helpers: macOS uses `dns_sd.h`, Linux uses Avahi
//! over the system D-Bus.

#[cfg(target_os = "macos")]
use super::super::macos::mdns as imp;
#[cfg(not(target_os = "macos"))]
use super::super::linux::mdns as imp;

use std::time::Duration;

pub use imp::Browser;

/// Resolve timeout matching iTerm2 (`resolveWithTimeout:5`).
pub(crate) const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);
/// Instance names remembered at most (bounded against hostile LAN floods).
pub(crate) const MAX_KNOWN: usize = 4 * crate::bonjour::MAX_HOSTS;
/// Most TXT pairs parsed from a resolved service.
pub(crate) const MAX_TXT: usize = 32;
/// Bounded UI event queue capacity.
pub(crate) const UI_QUEUE: usize = 256;
/// Retry interval when `Outbox` has a waiting goodbye.
pub(crate) const RETRY: Duration = Duration::from_millis(250);

/// Splits a service string (e.g. `"_ssh._tcp.local"`, `"_ssh._tcp.local."`, or `"_ssh._tcp"`)
/// into `(service_type, domain)` without trailing dots, defaulting domain to `"local"`.
pub(crate) fn split_service(service: &str) -> (&str, &str) {
    let trimmed = service.trim_end_matches('.');
    for proto in ["._tcp", "._udp"] {
        if let Some(pos) = trimmed.find(proto) {
            let split_at = pos + proto.len();
            let regtype = &trimmed[..split_at];
            let domain = trimmed[split_at..].strip_prefix('.').filter(|d| !d.is_empty()).unwrap_or("local");
            return (regtype, domain);
        }
    }
    if let Some(regtype) = trimmed.strip_suffix(".local") {
        return (regtype, "local");
    }
    (trimmed, "local")
}

/// Parses one `key=value` TXT entry with lossy UTF-8, skipping entries without `=` or with an
/// empty key.
pub(crate) fn parse_txt_entry(entry: &[u8]) -> Option<(String, String)> {
    let eq = entry.iter().position(|&b| b == b'=')?;
    if eq == 0 {
        return None;
    }
    let key = String::from_utf8_lossy(&entry[..eq]).into_owned();
    let val = String::from_utf8_lossy(&entry[eq + 1..]).into_owned();
    Some((key, val))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bonjour::SERVICES;

    #[test]
    fn split_service_normalizes_services_and_trailing_dots() {
        assert_eq!(split_service("_ssh._tcp.local"), ("_ssh._tcp", "local"));
        assert_eq!(split_service("_ssh._tcp.local."), ("_ssh._tcp", "local"));
        assert_eq!(split_service("_ftp._tcp.local."), ("_ftp._tcp", "local"));
        assert_eq!(split_service("_telnet._tcp.local"), ("_telnet._tcp", "local"));
        assert_eq!(split_service("_ssh._tcp."), ("_ssh._tcp", "local"));
        assert_eq!(split_service("_ssh._tcp"), ("_ssh._tcp", "local"));
        assert_eq!(split_service("_sftp-ssh._udp.example.com."), ("_sftp-ssh._udp", "example.com"));
        for s in SERVICES {
            let (ty, dom) = split_service(s);
            assert!(ty.starts_with('_') && !ty.ends_with('.'));
            assert_eq!(dom, "local");
        }
    }

    #[test]
    fn parse_txt_entry_handles_edge_cases() {
        assert_eq!(parse_txt_entry(b"u=alice"), Some(("u".into(), "alice".into())));
        assert_eq!(parse_txt_entry(b"k=a=b"), Some(("k".into(), "a=b".into())));
        assert_eq!(parse_txt_entry(b"k="), Some(("k".into(), String::new())));
        assert_eq!(parse_txt_entry(b"noval"), None);
        assert_eq!(parse_txt_entry(b"=nokey"), None);
        assert_eq!(parse_txt_entry(b""), None);
        let non_utf8 = b"u=bob\xff";
        assert_eq!(parse_txt_entry(non_utf8), Some(("u".into(), "bob\u{FFFD}".into())));
    }
}
