//! The origin secret Unix domain socket.

use std::sync::{Arc, Mutex};

use crate::ssh_secret::Secrets;

pub use crate::ssh_secret::Server;

pub fn start(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
    Server::start(secrets)
}

pub fn start_bind_keys(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
    Server::start_bind_keys(secrets)
}

pub fn scrub_error(e: String) -> String {
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh_secret::{Claim, fetch_from, valid};
    use std::time::Duration;

    #[test]
    fn unix_ssh_secret_starts_and_validates() {
        let secrets = Arc::new(Mutex::new(Secrets::default()));
        let name = crate::platform::ipc::test_name("unix-ssh-sec");
        let server = Server::start_on(&name, secrets.clone()).expect("ssh secret server should start on Unix");
        let got = fetch_from(&name, Duration::from_secs(2)).expect("client fetches secret");
        assert!(valid(&got));
        assert!(secrets.lock().unwrap().claim(&got, "") == Claim::Claimed);
        assert!(secrets.lock().unwrap().claim(&got, "") == Claim::Invalid);
        drop(server);
    }

    #[test]
    fn bind_key_socket_is_as_private_and_replaces_a_stale_file() {
        use std::os::unix::fs::PermissionsExt;
        let _g = crate::suite::SuiteGuard::new(Some("bind-key-test"));
        let name = crate::platform::ipc::bind_key_pipe_name().expect("a name");
        let path = std::path::Path::new(&name);
        assert!(path.file_name().is_some_and(|f| f == "ssh-bindkeys-suite-bind-key-test.sock"), "the bind key socket's name");
        // A dead host's file: std's listener leaves it behind.
        let _ = std::fs::remove_file(path);
        drop(std::os::unix::net::UnixListener::bind(path).unwrap());
        assert!(path.exists());
        let server = super::super::super::ssh_secret::start_bind_keys(Arc::default()).expect("a stale file does not block");
        assert_eq!(std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(crate::platform::ssh_secret::fetch_bind_key(Duration::from_secs(2)).is_some_and(|k| valid(&k)));
        drop(server);
        assert!(!path.exists());
    }
}
