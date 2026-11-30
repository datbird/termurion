//! The origin secret Unix domain socket.

use std::sync::{Arc, Mutex};

use crate::ssh_secret::Secrets;

pub use crate::ssh_secret::Server;

pub fn start(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
    Server::start(secrets)
}

pub fn scrub_error(e: String) -> String {
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh_secret::{fetch_from, valid};
    use std::time::Duration;

    #[test]
    fn unix_ssh_secret_starts_and_validates() {
        let secrets = Arc::new(Mutex::new(Secrets::default()));
        let name = crate::platform::ipc::test_name("unix-ssh-sec");
        let server = Server::start_on(&name, secrets.clone()).expect("ssh secret server should start on Unix");
        let got = fetch_from(&name, Duration::from_secs(2)).expect("client fetches secret");
        assert!(valid(&got));
        assert!(secrets.lock().unwrap().check(&got));
        assert!(!secrets.lock().unwrap().check(&got));
        drop(server);
    }
}
