#![cfg(unix)]

pub const PROTO: u32 = 1;
pub const MAX_PACKET: usize = 64 * 1024 + 1024;
pub const MAX_FDS: usize = 1;
pub const MAX_VIEWS: usize = 64;
pub const MAX_BLOB: usize = 64 * 1024 * 1024;

/// The helper's `Fatal` reason when GTK could not open the display, sent before it exits.
pub const FATAL_NO_DISPLAY: &str = "no display";
/// The helper's exit code when GTK could not open the display.
pub const EXIT_NO_DISPLAY: i32 = 5;

/// Whether the app passes variable `name` on to the helper. The rest of its environment is
/// dropped. These are what GTK needs to reach the display (an X server that asks for a cookie
/// is reached only with `XAUTHORITY` when the cookie is not in `~/.Xauthority`, as under GDM and
/// GNOME's Xwayland), plus home and locale.
pub fn helper_keeps_env(name: &str) -> bool {
    matches!(
        name,
        "DISPLAY" | "WAYLAND_DISPLAY" | "XAUTHORITY" | "XAUTHLOCALHOSTNAME" | "XDG_RUNTIME_DIR" | "HOME" | "LANG"
    ) || name.starts_with("LC_")
}

/// The rows of a frame this wide that fit one blob. The helper cuts a taller view to this, and the app
/// draws such a frame at its own height.
pub const fn max_rows(width: u32) -> u32 {
    let row = if width == 0 { 4 } else { width as u64 * 4 };
    (MAX_BLOB as u64 / row) as u32
}

pub mod msg;
#[cfg(target_os = "linux")]
pub mod sock;
mod tree;

pub use msg::{
    AnswerWire, BytesWire, DecodeError, EncodeError, EventWire, FrameResourcesWire, FromHelper, InputWire,
    KeyEventWire, KeyKindWire, MenuEntryWire, MenuTargetWire, MouseButtonWire, MouseEventWire, MouseKindWire,
    NavInfoWire, NoteReportWire, Op, PayloadWire, PolicyActWire, ProtoError, StoreWire, ToHelper,
    ViewSetupWire, WorldWire, check_hello, decode_from_helper, decode_to_helper, encode_from_helper,
    encode_to_helper,
};

#[cfg(target_os = "linux")]
pub use sock::{
    FrameMapping, MapError, Mapping, RecvError, SendError, map_frame, map_ro, memfd, memfd_unsealed, pair,
    peer_is, peer_pid, recv, seal_ro, seal_size, send,
};

#[cfg(test)]
mod tests;

/// Returns a canonical URI string for navigation comparison, or `None` if `raw` does not start
/// with a valid RFC 3986 scheme without leading whitespace.
pub fn canonical_nav_uri(raw: &str, strip_fragment: bool) -> Option<String> {
    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    fn norm_pct(s: &str) -> String {
        let bytes = s.as_bytes();
        let mut out = String::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                let v = (hi << 4) | lo;
                if v.is_ascii_alphanumeric() || matches!(v, b'-' | b'.' | b'_' | b'~') {
                    out.push(v as char);
                } else {
                    use std::fmt::Write;
                    let _ = write!(out, "%{v:02X}");
                }
                i += 3;
            } else if b == b' ' || b < 0x20 || b >= 0x80 || matches!(b, b'"' | b'<' | b'>' | b'`')
            {
                use std::fmt::Write;
                let _ = write!(out, "%{b:02X}");
                i += 1;
            } else {
                out.push(b as char);
                i += 1;
            }
        }
        out
    }

    let colon = raw.find(':')?;
    let scheme_bytes = raw[..colon].as_bytes();
    let valid_scheme = !scheme_bytes.is_empty()
        && scheme_bytes[0].is_ascii_alphabetic()
        && scheme_bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !valid_scheme {
        return None;
    }

    let scheme = raw[..colon].to_ascii_lowercase();
    let rest = &raw[colon + 1..];
    let rest = if strip_fragment {
        rest.split('#').next().unwrap_or(rest)
    } else {
        rest
    };
    if let Some(after_slashes) = rest.strip_prefix("//") {
        let auth_end = after_slashes.find(['/', '?', '#']).unwrap_or(after_slashes.len());
        let auth = &after_slashes[..auth_end];
        let tail = &after_slashes[auth_end..];
        let norm_auth = match auth.rfind('@') {
            Some(at) => format!("{}@{}", &auth[..at], auth[at + 1..].to_ascii_lowercase()),
            None => auth.to_ascii_lowercase(),
        };
        let norm_tail = if tail.is_empty() || tail.starts_with(['?', '#']) {
            format!("/{}", norm_pct(tail))
        } else {
            norm_pct(tail)
        };
        Some(format!("{scheme}://{norm_auth}{norm_tail}"))
    } else {
        Some(format!("{scheme}:{}", norm_pct(rest)))
    }
}

/// Returns `true` when `a` and `b` have valid RFC 3986 schemes and identical canonical URIs.
pub fn same_canonical_nav_uri(a: &str, b: &str, strip_fragment: bool) -> bool {
    match (canonical_nav_uri(a, strip_fragment), canonical_nav_uri(b, strip_fragment)) {
        (Some(ca), Some(cb)) => ca == cb,
        _ => false,
    }
}
