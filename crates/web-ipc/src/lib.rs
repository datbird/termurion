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

/// The variables the app passes on to the helper; the rest of its environment is dropped, so
/// nothing that loads code (`LD_*`, `GTK_MODULES`, `GTK_PATH`, `GIO_EXTRA_MODULES`, `GST_PLUGIN_*`)
/// and nothing that may hold a secret (proxy URLs with credentials, tokens, `SSH_AUTH_SOCK`)
/// reaches it. Each one is something GTK or WebKitGTK reads to work on X11, on Wayland, or on a
/// desktop without systemd:
pub const HELPER_ENV: &[&str] = &[
    // The display. An X server that asks for a cookie kept outside ~/.Xauthority (GDM, GNOME's
    // Xwayland, ssh -X) is opened only with XAUTHORITY; libXau matches the cookie with
    // XAUTHLOCALHOSTNAME after a hostname change.
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XAUTHLOCALHOSTNAME",
    // The runtime folder: the Wayland socket, and the session bus and sound server sockets
    // where systemd puts them.
    "XDG_RUNTIME_DIR",
    // The session bus where it is not in the runtime folder (dbus-launch, other inits): the
    // portals, notifications and the accessibility bus are reached through it.
    "DBUS_SESSION_BUS_ADDRESS",
    // The sound server where it is not in the runtime folder (media playback).
    "PULSE_SERVER",
    // Home and the user's folders: settings, caches, icon themes, GSettings schemas and MIME data
    // (XDG_DATA_DIRS is where a non-FHS system keeps them).
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_DATA_DIRS",
    // The desktop, which picks GTK's settings source and the portal backend.
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
    // The user's theme.
    "GTK_THEME",
    // Language and region (the glibc locale categories by name: other LC_ variables, such as
    // the ones people pass over ssh, are not locale), and the time zone a page's clock shows.
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_MESSAGES",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
    "TZ",
    // The documented WebKitGTK and Mesa switches for a graphics stack that cannot render; they
    // change only how pages are drawn.
    "WEBKIT_DISABLE_DMABUF_RENDERER",
    "WEBKIT_DISABLE_COMPOSITING_MODE",
    "LIBGL_ALWAYS_SOFTWARE",
];

/// Whether the app passes variable `name` on to the helper (`HELPER_ENV`). `GDK_BACKEND` and
/// `GDK_SCALE` are set by the app itself.
pub fn helper_keeps_env(name: &str) -> bool {
    HELPER_ENV.contains(&name)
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
