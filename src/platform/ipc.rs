//! The session host's local IPC: named pipes on Windows, private Unix domain sockets on Unix.

#[cfg(unix)]
use super::unix::ipc as imp;
#[cfg(windows)]
use super::windows::ipc as imp;

pub use imp::{
    ApiStream, ApiUnixListener, ConnectError, Listener, Pipe, api_server_socket_path, api_socket_path, bind_key_pipe_name, connect, connect_api_unix, connect_owned, elevated, host_pipe_name, own_peer,
    secret_pipe_name, suite_api_env, thread_peer, url_pipe_name, user_sid,
};

/// Classification of a Unix API socket connection failure.
#[derive(Debug)]
pub enum UnixConnectError {
    /// No live listener at the socket path (`ENOENT` / `ECONNREFUSED`), so TCP fallback may proceed.
    Absent(String),
    /// Connected or refused for security/timeout reasons; must not fall back to TCP.
    Failed(String),
}

impl UnixConnectError {
    pub fn into_message(self) -> String {
        match self {
            Self::Absent(s) | Self::Failed(s) => s,
        }
    }
}

/// A pipe or socket name no other test run shares, for the live host tests.
#[cfg(all(test, unix))]
pub(crate) use super::unix::ipc::test_name;
#[cfg(all(test, windows))]
pub(crate) use super::windows::ipc::tests::test_name;

/// The pid of the process that owns the other end of a local API connection, when its token passes the
/// same-user check; otherwise the reason it is refused. Every failure refuses.
pub fn check_peer(peer: std::net::SocketAddr, local: std::net::SocketAddr) -> Result<u32, String> {
    imp::check_peer(peer, local)
}

/// Ok where the allow-all file of the automation API can be written.
pub fn available() -> Result<(), super::Unsupported> {
    imp::available()
}

/// Makes this user the owner of `file` (and restricts permissions on Unix).
pub fn set_file_owner_to_user(file: &std::fs::File) -> Result<(), String> {
    imp::set_file_owner_to_user(file)
}

/// Creates the new file `path` for writing, owned by this user when `set_owner`. Fails when it exists.
pub fn create_new_for_write(path: &str, set_owner: bool) -> Result<std::fs::File, String> {
    imp::create_new_for_write(path, set_owner)
}

/// Reads the automation API's allow-all file without following a link.
pub fn read_noauth_file(path: &str) -> Option<crate::api_auth::NoauthFile> {
    imp::read_noauth_file(path)
}
