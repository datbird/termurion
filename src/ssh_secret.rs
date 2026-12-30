//! The origin secrets it2ssh fetches to prove a session started on this machine
//! (`SS:54-93`): 16 random bytes as lowercase hex, each accepted once. it2ssh sends its secret
//! to the host, which prints it back, so it also binds its arguments to the secret here, with a
//! bind key from a second pipe that it never sends anywhere (iTerm2 254b69486).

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

/// What claiming a secret found (iTerm2 254b69486 `SecretClaim`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Claim {
    /// Not a secret given out here, or already claimed.
    #[default]
    Invalid,
    /// it2ssh here asked for it, but whoever claims it may have chosen the arguments.
    Claimed,
    /// And with the arguments it2ssh here bound to it.
    ClaimedWithBoundArguments,
}

/// iTerm2's two levels (254b69486, `PTYSession.m`): every consumer of a connection's claim
/// asks for one of them. Never read from a state file.
impl Claim {
    /// it2ssh here started the connection: it may have this computer's variables and files.
    pub fn token_is_ours(self) -> bool {
        self != Claim::Invalid
    }

    /// Its ssh arguments are the ones it2ssh bound here: they may run again on this computer.
    pub fn arguments_are_bound(self) -> bool {
        self == Claim::ClaimedWithBoundArguments
    }
}

/// The secrets handed out and not yet used.
#[derive(Default)]
pub struct Secrets {
    /// Each with the arguments bound to it.
    live: VecDeque<(String, Option<String>)>,
    /// From the second pipe. No secret can be one.
    bind_keys: VecDeque<String>,
}

/// Only how many are live: a secret is never printed.
impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secrets").field("live_len", &self.live.len()).field("bind_keys_len", &self.bind_keys.len()).finish()
    }
}

impl Secrets {
    /// A new secret from `bytes`, remembered until claimed (`SS:62-73`).
    pub fn mint(&mut self, bytes: [u8; SECRET_BYTES]) -> String {
        let s = hex(&bytes);
        self.live.push_back((s.clone(), None));
        while self.live.len() > MAX_SECRETS {
            self.live.pop_front();
        }
        s
    }

    /// A new bind key from `bytes`, remembered until it binds.
    pub fn mint_bind_key(&mut self, bytes: [u8; SECRET_BYTES]) -> String {
        let s = hex(&bytes);
        self.bind_keys.push_back(s.clone());
        while self.bind_keys.len() > MAX_SECRETS {
            self.bind_keys.pop_front();
        }
        s
    }

    fn secret_at(&self, secret: &str) -> Option<usize> {
        self.live.iter().position(|(s, _)| s == secret)
    }

    fn key_at(&self, key: &str) -> Option<usize> {
        self.bind_keys.iter().position(|k| k == key)
    }

    /// Binds `arguments` to a live secret that has none, using up the live `key`. Only the first
    /// binding counts: the host learns the secret after it, so a second one is the host's.
    pub fn bind(&mut self, secret: &str, key: &str, arguments: &str) -> bool {
        let (Some(s), Some(k)) = (self.secret_at(secret), self.key_at(key)) else { return false };
        if self.live[s].1.is_some() {
            return false;
        }
        self.bind_keys.remove(k);
        self.live[s].1 = Some(arguments.to_string());
        true
    }

    /// Whether `secret` was given out here and is unused; it stays so.
    pub fn is_live(&self, secret: &str) -> bool {
        self.secret_at(secret).is_some()
    }

    /// Uses up `secret`; `arguments` are what the claimant says it2ssh ran with.
    pub fn claim(&mut self, secret: &str, arguments: &str) -> Claim {
        match self.secret_at(secret).and_then(|i| self.live.remove(i)) {
            None => Claim::Invalid,
            Some((_, Some(bound))) if bound == arguments => Claim::ClaimedWithBoundArguments,
            Some(_) => Claim::Claimed,
        }
    }

    /// Uses up a live secret and a live bind key together: a binding that will not be kept.
    pub fn forgo(&mut self, secret: &str, key: &str) -> bool {
        let (Some(s), Some(k)) = (self.secret_at(secret), self.key_at(key)) else { return false };
        self.live.remove(s);
        self.bind_keys.remove(k);
        true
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

/// `Secrets::mint` or `Secrets::mint_bind_key`: which of the two a pipe gives out.
type Mint = fn(&mut Secrets, [u8; SECRET_BYTES]) -> String;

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

    /// Serves bind keys on this user's second pipe (`platform::ipc::bind_key_pipe_name`).
    pub fn start_bind_keys(secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
        Server::start_bind_keys_on(&crate::platform::ipc::bind_key_pipe_name()?, secrets)
    }

    /// Serves secrets on `name`. Fails when the name is taken (another Termurion of this user serves it).
    pub fn start_on(name: &str, secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
        Server::serve_on(name, secrets, Secrets::mint)
    }

    /// Serves bind keys on `name`, as `start_on`.
    pub fn start_bind_keys_on(name: &str, secrets: Arc<Mutex<Secrets>>) -> Result<Server, String> {
        Server::serve_on(name, secrets, Secrets::mint_bind_key)
    }

    fn serve_on(name: &str, secrets: Arc<Mutex<Secrets>>, mint: Mint) -> Result<Server, String> {
        let mut listener = Listener::bind(name)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::Builder::new()
            .name("ssh-secrets".into())
            .spawn(move || {
                while !stopping.load(Ordering::Acquire) {
                    match listener.accept(ACCEPT_WAIT) {
                        Ok(Some(pipe)) => serve(&pipe, &secrets, mint),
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
fn serve(pipe: &Pipe, secrets: &Mutex<Secrets>, mint: Mint) {
    let mut bytes = [0u8; SECRET_BYTES];
    if getrandom::fill(&mut bytes).is_ok() {
        let secret = mint(&mut secrets.lock().unwrap_or_else(std::sync::PoisonError::into_inner), bytes);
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

/// A bind key from this user's Termurion, as `fetch`.
pub fn fetch_bind_key(wait: Duration) -> Option<String> {
    fetch_from(&crate::platform::ipc::bind_key_pipe_name().ok()?, wait)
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
        assert!(live(&mut s, &ab), "a minted secret is accepted");
        assert!(!live(&mut s, &ab), "and only once");
        assert!(!live(&mut s, "x"));
        let mut s = Secrets::default();
        let minted: Vec<String> = (0..=MAX_SECRETS as u16).map(|i| {
            let mut b = [0u8; SECRET_BYTES];
            b[..2].copy_from_slice(&i.to_be_bytes());
            s.mint(b)
        }).collect();
        assert!(!live(&mut s, &minted[0]), "past MAX_SECRETS the oldest is forgotten");
        assert!(live(&mut s, &minted[MAX_SECRETS]), "the newest is kept");
        assert!(!valid(&"AB".repeat(16)), "uppercase is not iTerm2's hex");
        assert!(!valid(&"a".repeat(31)));
        assert!(valid(&minted[1]));
        assert!(hex(&[0, 15, 255]) == "000fff");
    }

    fn live(s: &mut Secrets, secret: &str) -> bool {
        s.claim(secret, "") != Claim::Invalid
    }

    fn token(s: &mut Secrets, n: u8) -> String {
        s.mint([n; SECRET_BYTES])
    }

    fn key(s: &mut Secrets, n: u8) -> String {
        s.mint_bind_key([n; SECRET_BYTES])
    }

    #[test]
    fn secrets_debug_shows_counts_only() {
        let mut s = Secrets::default();
        let ab = token(&mut s, 0xab);
        let cd = key(&mut s, 0xcd);
        let ef = key(&mut s, 0xef);
        assert!(s.bind(&ab, &cd, "1 Yg== bGVhaw=="));
        let text = format!("{s:?}");
        for hidden in [&ab, &cd, &ef] {
            assert!(!text.contains(hidden.as_str()), "a secret in Debug");
        }
        assert!(!text.contains("bGVhaw"), "bound arguments in Debug");
        assert!(text.contains("live_len: 1") && text.contains("bind_keys_len: 1"), "{text}");
    }

    #[test]
    fn bind_needs_a_live_key_and_a_live_unbound_secret() {
        let mut s = Secrets::default();
        let (t, k) = (token(&mut s, 1), key(&mut s, 2));
        let guessed = "0".repeat(32);
        assert!(!s.bind(&t, &guessed, "a"), "an unknown key");
        assert!(!s.bind(&t, &t, "a"), "the secret as its own key");
        assert!(!s.bind(&guessed, &k, "a"), "an unknown secret");
        assert!(s.bind(&t, &k, "a"), "and the refusals left the key live");
        let other = key(&mut s, 3);
        assert!(!s.bind(&t, &other, "b"), "already bound");
        assert!(s.claim(&t, "b") == Claim::Claimed);
        let k4 = key(&mut s, 4);
        assert!(!s.bind(&t, &k4, "a"), "a claimed secret");
    }

    #[test]
    fn a_key_binds_once() {
        let mut s = Secrets::default();
        let (first, second, k) = (token(&mut s, 1), token(&mut s, 2), key(&mut s, 3));
        assert!(s.bind(&first, &k, "a"));
        assert!(!s.bind(&second, &k, "a"));
        assert!(s.claim(&k, "a") == Claim::Invalid, "a key is no token");
    }

    #[test]
    fn a_token_is_never_a_bind_key() {
        let mut s = Secrets::default();
        let (held, t) = (token(&mut s, 1), token(&mut s, 2));
        assert!(!s.bind(&t, &held, "a"));
        assert!(s.claim(&t, "a") == Claim::Claimed);
        let k = key(&mut s, 3);
        assert!(s.bind(&held, &k, "a"), "control");
    }

    #[test]
    fn claim_with_bound_arguments_is_local() {
        let mut s = Secrets::default();
        let (t, k) = (token(&mut s, 1), key(&mut s, 2));
        assert!(s.bind(&t, &k, "1 ba args"));
        assert!(s.claim(&t, "1 ba args") == Claim::ClaimedWithBoundArguments);
    }

    #[test]
    fn claim_with_other_arguments_is_not_local() {
        let mut s = Secrets::default();
        for (n, other) in ["1 ba evil", "1 ba args ", "1 ba arg", "1  ba args", ""].into_iter().enumerate() {
            let (t, k) = (token(&mut s, 2 * n as u8), key(&mut s, 2 * n as u8 + 1));
            assert!(s.bind(&t, &k, "1 ba args"));
            assert!(s.claim(&t, other) == Claim::Claimed, "{other:?}");
        }
        let t = token(&mut s, 100);
        assert!(s.claim(&t, "1 ba args") == Claim::Claimed, "never bound");
        assert!(s.claim(&t, "") == Claim::Invalid);
    }

    #[test]
    fn claim_uses_the_secret_up() {
        let mut s = Secrets::default();
        let (t, k) = (token(&mut s, 1), key(&mut s, 2));
        assert!(s.bind(&t, &k, "a"));
        assert!(s.claim(&t, "a") == Claim::ClaimedWithBoundArguments);
        assert!(s.claim(&t, "a") == Claim::Invalid);
        // A binding goes with a secret that is pushed out.
        let (old, k) = (token(&mut s, 3), key(&mut s, 4));
        assert!(s.bind(&old, &k, "a"));
        for i in 0..MAX_SECRETS as u16 {
            let mut b = [9u8; SECRET_BYTES];
            b[..2].copy_from_slice(&i.to_be_bytes());
            s.mint(b);
        }
        assert!(s.claim(&old, "a") == Claim::Invalid);
    }

    #[test]
    fn claim_is_given_up_by_forgo_only_with_a_live_pair() {
        let mut s = Secrets::default();
        let (t, k) = (token(&mut s, 1), key(&mut s, 2));
        let guessed = "0".repeat(32);
        assert!(!s.forgo(&t, &guessed) && !s.forgo(&guessed, &k));
        assert!(s.forgo(&t, &k), "both are live");
        assert!(s.claim(&t, "a") == Claim::Invalid);
        let t2 = token(&mut s, 3);
        assert!(!s.bind(&t2, &k, "a"), "the key is used up too");
    }

    /// iTerm2's two sockets: the second gives bind keys, which are no tokens.
    #[test]
    fn bind_keys_come_from_their_own_pipe() {
        let s = Arc::new(Mutex::new(Secrets::default()));
        let (tokens, keys) = (test_name("ssh-bind-t"), test_name("ssh-bind-k"));
        let token_server = Server::start_on(&tokens, s.clone()).unwrap();
        let key_server = Server::start_bind_keys_on(&keys, s.clone()).unwrap();
        let t = fetch_from(&tokens, Duration::from_secs(2)).expect("a token");
        let k = fetch_from(&keys, Duration::from_secs(2)).expect("a bind key");
        let k2 = fetch_from(&keys, Duration::from_secs(2)).expect("another bind key");
        assert!(valid(&t) && valid(&k) && valid(&k2) && k != k2 && k != t);
        {
            let mut s = s.lock().unwrap();
            assert!(!s.bind(&t, &t, "a"));
            assert!(s.claim(&k2, "a") == Claim::Invalid, "a bind key is no token");
            assert!(s.bind(&t, &k, "a"));
            assert!(s.claim(&t, "a") == Claim::ClaimedWithBoundArguments);
        }
        assert!(Server::start_bind_keys_on(&tokens, s.clone()).is_err(), "a taken name");
        assert!(fetch_from(&tokens, Duration::from_secs(2)).is_some(), "and tokens still work");
        drop(key_server);
        assert!(fetch_from(&keys, Duration::from_millis(100)).is_none(), "nothing serves after the drop");
        assert!(fetch_from(&tokens, Duration::from_secs(2)).is_some(), "tokens go on without it");
        drop(token_server);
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
        assert!(live(&mut s.lock().unwrap(), &first));
        assert!(!live(&mut s.lock().unwrap(), &first), "a secret is used once");
        assert!(live(&mut s.lock().unwrap(), &second));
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
