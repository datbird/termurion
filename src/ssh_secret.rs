//! The origin secrets it2ssh fetches to prove a session started on this machine
//! (`SS:54-93`): 16 random bytes as lowercase hex, each accepted once.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::platform::ipc::{Listener, Pipe};

/// Random bytes in one secret (`SS:77`).
pub const SECRET_BYTES: usize = 16;
/// The most secrets remembered at once (iTerm2 keeps every one); past it the oldest goes.
pub const MAX_SECRETS: usize = 256;
/// How long one accept waits before the thread looks at its stop flag.
const ACCEPT_WAIT: Duration = Duration::from_millis(250);
/// The most bytes `fetch` reads; a secret is 32.
const READ_LIMIT: usize = 64;

/// The secrets handed out and not yet used.
#[derive(Default)]
pub struct Secrets {
    live: VecDeque<String>,
}

/// Only how many are live: a secret is never printed.
impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets").field("live_len", &self.live.len()).finish()
    }
}

impl Secrets {
    /// A new secret from `bytes`, remembered until checked (`SS:62-73`).
    pub fn mint(&mut self, bytes: [u8; SECRET_BYTES]) -> String {
        let s = hex(&bytes);
        self.live.push_back(s.clone());
        while self.live.len() > MAX_SECRETS {
            self.live.pop_front();
        }
        s
    }

    /// Whether `s` is a remembered secret; a true answer forgets it (`SS:54-60`).
    pub fn check(&mut self, s: &str) -> bool {
        match self.live.iter().position(|x| x == s) {
            Some(i) => {
                self.live.remove(i);
                true
            }
            None => false,
        }
    }
}

/// Lowercase `%02x` of each byte (`ND:424-432`).
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether `s` has the shape of a secret: exactly 32 characters of `0-9a-f`.
pub fn valid(s: &str) -> bool {
    s.len() == 2 * SECRET_BYTES && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The serving thread; dropping it stops and joins the thread.
pub struct Server {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    /// Serves on this user's secret pipe (`platform::ipc::secret_pipe_name`).
    pub fn start(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
        Server::start_on(&crate::platform::ipc::secret_pipe_name()?, secrets)
    }

    /// Serves on `name`. Fails when the name is taken (another Termurion of this user serves it).
    pub fn start_on(name: &str, secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
        let mut listener = Listener::bind(name)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::Builder::new()
            .name("ssh-secrets".into())
            .spawn(move || {
                while !stopping.load(Ordering::Acquire) {
                    match listener.accept(ACCEPT_WAIT) {
                        Ok(Some(pipe)) => serve(&pipe, &secrets),
                        Ok(None) => {}
                        // The waiting instance broke: make a new one and wait a beat, so an
                        // accept that keeps failing never spins the loop.
                        Err(_) => {
                            let _ = listener.renew();
                            std::thread::sleep(ACCEPT_WAIT);
                        }
                    }
                }
            })
            .map_err(|e| format!("could not start the SSH secret thread: {e}"))?;
        Ok(Server { stop, thread: Some(thread) })
    }
}

/// Hands one client a fresh secret and closes (`SS:62-73`). Nothing is written when the
/// system random source fails.
fn serve(pipe: &Pipe, secrets: &Mutex<Secrets>) {
    let mut bytes = [0u8; SECRET_BYTES];
    if getrandom::fill(&mut bytes).is_ok() {
        let secret = secrets.lock().unwrap_or_else(std::sync::PoisonError::into_inner).mint(bytes);
        let _ = pipe.write_all(secret.as_bytes());
    }
    pipe.shutdown();
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A secret from this user's Termurion. None when none serves one (`IS:44-56`).
pub fn fetch(wait: Duration) -> Option<String> {
    fetch_from(&crate::platform::ipc::secret_pipe_name().ok()?, wait)
}

/// A secret from the pipe or socket `name`: None when nothing listens, when the server is another
/// user or runs at another elevation, or when what it sent (up to its close, at most 64 bytes) is
/// not a secret. `wait` bounds the connect and, separately, the read.
pub fn fetch_from(name: &str, wait: Duration) -> Option<String> {
    let pipe = Arc::new(crate::platform::ipc::connect(name, wait).ok()??);
    pipe.server_is_this_user().ok()?;
    // A server that never closes must not hold the caller: the pipe is shut after `wait`.
    let (done, ended) = std::sync::mpsc::channel::<()>();
    let watched = pipe.clone();
    let watch = std::thread::spawn(move || {
        if ended.recv_timeout(wait) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            watched.shutdown();
        }
    });
    let mut buf = [0u8; READ_LIMIT];
    let mut n = 0;
    while n < READ_LIMIT {
        match pipe.read(&mut buf[n..]) {
            Ok(0) | Err(_) => break,
            Ok(k) => n += k,
        }
    }
    drop(done);
    let _ = watch.join();
    let text = std::str::from_utf8(&buf[..n]).ok()?;
    valid(text).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::ipc::test_name;

    #[test]
    fn secrets_follow_iterm2() {
        let mut s = Secrets::default();
        assert!(s.mint([0; SECRET_BYTES]) == "0".repeat(32));
        let ab = s.mint([0xab; SECRET_BYTES]);
        assert!(ab == "ab".repeat(16));
        assert!(s.check(&ab), "a minted secret is accepted");
        assert!(!s.check(&ab), "and only once");
        assert!(!s.check("x"));
        let mut s = Secrets::default();
        let minted: Vec<String> = (0..=MAX_SECRETS as u16).map(|i| {
            let mut b = [0u8; SECRET_BYTES];
            b[..2].copy_from_slice(&i.to_be_bytes());
            s.mint(b)
        }).collect();
        assert!(!s.check(&minted[0]), "past MAX_SECRETS the oldest is forgotten");
        assert!(s.check(&minted[MAX_SECRETS]), "the newest is kept");
        assert!(!valid(&"AB".repeat(16)), "uppercase is not iTerm2's hex");
        assert!(!valid(&"a".repeat(31)));
        assert!(valid(&minted[1]));
        assert!(hex(&[0, 15, 255]) == "000fff");
    }

    #[test]
    fn secrets_debug_hides_the_secrets() {
        let mut s = Secrets::default();
        let ab = s.mint([0xab; SECRET_BYTES]);
        let text = format!("{s:?}");
        assert!(!text.contains(&ab) && !text.contains("abab"));
        assert!(text.contains("live_len: 1"));
    }

    #[test]
    fn secret_pipe_round_trip() {
        let s = Arc::new(Mutex::new(Secrets::default()));
        let name = test_name("ssh-sec");
        let server = Server::start_on(&name, s.clone()).unwrap();
        let first = fetch_from(&name, Duration::from_secs(2)).expect("a secret");
        let second = fetch_from(&name, Duration::from_secs(2)).expect("a second secret");
        assert!(valid(&first) && valid(&second));
        assert!(first != second, "each client gets a fresh secret");
        assert!(s.lock().unwrap().check(&first));
        assert!(!s.lock().unwrap().check(&first), "a secret is used once");
        assert!(s.lock().unwrap().check(&second));
        assert!(fetch_from(&test_name("ssh-sec-missing"), Duration::from_millis(100)).is_none());
        drop(server);
        assert!(fetch_from(&name, Duration::from_millis(100)).is_none(), "nothing serves after the drop");
    }

    /// A server that answers `reply` to one client and holds the pipe open until `release`.
    fn fake_server(name: &str, reply: &'static [u8], release: std::sync::mpsc::Receiver<()>) -> JoinHandle<()> {
        let mut listener = Listener::bind(name).unwrap();
        std::thread::spawn(move || {
            if let Ok(Some(pipe)) = listener.accept(Duration::from_secs(5)) {
                let _ = pipe.write_all(reply);
                let _ = release.recv();
                pipe.shutdown();
            }
        })
    }

    #[test]
    fn fetch_refuses_what_is_not_a_secret() {
        let replies: [&'static [u8]; 3] = [b"0123456789abcdef0123456789abcdef0", b"0123456789ABCDEF0123456789ABCDEF", b""];
        for (i, reply) in replies.into_iter().enumerate() {
            let name = test_name(&format!("ssh-sec-refuse-{i}"));
            let (release, held) = std::sync::mpsc::channel();
            let server = fake_server(&name, reply, held);
            drop(release);
            assert!(fetch_from(&name, Duration::from_secs(2)).is_none(), "reply {i}");
            server.join().unwrap();
        }
    }

    #[test]
    fn fetch_gives_up_on_a_server_that_never_closes() {
        let name = test_name("ssh-sec-silent");
        let (release, held) = std::sync::mpsc::channel();
        let server = fake_server(&name, b"", held);
        let start = std::time::Instant::now();
        assert!(fetch_from(&name, Duration::from_millis(300)).is_none());
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(250) && took < Duration::from_secs(3), "{took:?}");
        release.send(()).unwrap();
        server.join().unwrap();
    }
}
