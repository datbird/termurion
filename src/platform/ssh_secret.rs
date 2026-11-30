//! The origin secret pipe/socket it2ssh asks for a secret.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::ssh_secret::Secrets;

#[cfg(unix)]
use super::unix::ssh_secret as imp;
#[cfg(windows)]
use super::windows::ssh_secret as imp;

/// The serving thread; dropping it stops the pipe or socket.
pub use imp::Server;

/// Serves secrets on this user's pipe or socket.
pub fn start(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
    imp::start(secrets)
}

/// Fetches an origin secret from this user's Termurion.
pub fn fetch(wait: Duration) -> Option<String> {
    crate::ssh_secret::fetch(wait)
}

/// The text of a start error with this user's account id left out (the pipe name carries it).
pub fn scrub_error(e: String) -> String {
    imp::scrub_error(e)
}
