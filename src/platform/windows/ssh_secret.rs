//! The origin secret pipe on Windows.

use std::sync::{Arc, Mutex};

use crate::ssh_secret::Secrets;

pub use crate::ssh_secret_win::Server;

pub fn start(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
    Server::start(secrets)
}

pub fn start_bind_keys(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
    Server::start_bind_keys(secrets)
}

#[cfg(test)]
mod tests {
    use crate::ssh_secret::{Claim, Secrets, valid};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// Both named pipes really serve: a token from one, a bind key from the other.
    #[test]
    fn bind_key_pipe_serves_beside_the_secret_pipe() {
        let _g = crate::suite::SuiteGuard::new(Some("bind-key-test"));
        let sid = super::super::ipc::user_sid().unwrap();
        let name = crate::platform::ipc::bind_key_pipe_name().unwrap();
        assert!(name.starts_with(&format!(r"\\.\pipe\termurion-ssh-bindkeys-{sid}")) && name.ends_with("-suite-bind-key-test"), "the bind key pipe's name");
        let secrets = Arc::new(Mutex::new(Secrets::default()));
        let tokens = crate::platform::ssh_secret::start(secrets.clone()).expect("the secret pipe");
        let keys = crate::platform::ssh_secret::start_bind_keys(secrets.clone()).expect("the bind key pipe");
        let t = crate::platform::ssh_secret::fetch(Duration::from_secs(2)).expect("a token");
        let k = crate::platform::ssh_secret::fetch_bind_key(Duration::from_secs(2)).expect("a bind key");
        assert!(valid(&t) && valid(&k));
        let mut s = secrets.lock().unwrap();
        assert!(s.bind(&t, &k, "a"));
        assert!(s.claim(&t, "a") == Claim::ClaimedWithBoundArguments);
        drop(s);
        drop((tokens, keys));
        assert!(crate::platform::ssh_secret::fetch_bind_key(Duration::from_millis(100)).is_none());
    }
}

pub fn scrub_error(e: String) -> String {
    match super::ipc::user_sid() {
        Ok(sid) => e.replace(&sid, "<SID>"),
        Err(_) => e,
    }
}
