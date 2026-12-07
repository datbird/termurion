//! The HTTP client for AI chat, the Keeper adapter, and remote settings. Windows uses WinHTTP
//! (and `curl.exe` for `fetch_text`); Unix uses `ureq` with `rustls` and OS certificate verification.

use std::sync::Arc;

use crate::ai_transport::Transport;

#[cfg(unix)]
use super::unix::http as imp;
#[cfg(windows)]
use super::windows::http as imp;

/// A fetch of a URL as text: the body, or the error/exit code and message.
pub type Fetched = Result<String, (i32, String)>;

/// Loads `url` as text: the body, or the error/exit code and message. URLs are restricted to
/// http and https only, never opened or executed from the reply.
pub fn fetch_text(url: &str, timeout: Option<f64>) -> Fetched {
    imp::fetch_text(url, timeout)
}

/// The system's HTTP transport.
pub fn system() -> Arc<dyn Transport> {
    imp::system()
}
