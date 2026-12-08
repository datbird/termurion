//! The Python API's sockets: an exclusive listener on each loopback family (never any other
//! address). The accept thread runs the peer check and the connection caps; a connection that
//! passes gets a thread (and a blocking reader thread, as iTerm2's) that reads and checks the
//! request (`api_http`), waits for the UI thread's verdict and then carries binary WebSocket
//! frames with tungstenite (framing only). No socket ever has a receive timeout. Events reach the
//! UI thread through a channel and the wake (`S:457-608`).

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use crate::lock_check::CheckedMutex;

use tungstenite::protocol::Role;
use tungstenite::{Message, WebSocket};

use crate::api_http;
use crate::platform::ipc::{ApiStream, ApiUnixListener};
use crate::platform::pty::Notify;

/// Maps a connection (peer, local) to the peer's pid, or refuses it with a reason (Task 3).
pub type PeerCheck = Arc<dyn Fn(SocketAddr, SocketAddr) -> Result<u32, String> + Send + Sync>;

/// Consumes a cookie, answering whether it was known (Task 4's jar).
pub type CookieCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// A connection whose request passed every check, waiting for `Server::verdict`.
#[derive(Clone, Debug)]
pub struct Pending {
    pub conn: u64,
    pub upgrade: api_http::Upgrade,
    pub peer_pid: u32,
}

#[derive(Debug)]
pub enum Event {
    Pending(Pending),
    /// A binary frame's payload.
    Message { conn: u64, bytes: Vec<u8> },
    /// An upgraded connection ended, whoever ended it, or a pending one's client went before
    /// its verdict.
    Closed { conn: u64 },
    /// A connection refused before any verdict: by the peer check, an unreadable request or an
    /// upgrade check. `key` is the client's `x-iterm2-key` where iTerm2 posts it.
    Rejected { key: Option<String>, reason: String },
}

/// Events waiting for the UI thread, bounded like iTerm2's 16 in-flight read chunks
/// (`W:33-40`), so a flooding client meets TCP back pressure.
const EVENT_QUEUE: usize = 16;

/// Read chunks a connection's reader queues before it stops draining the socket (`W:40`).
const INBOUND_CHUNKS: usize = 16;

/// The reader's chunk size.
const CHUNK: usize = 16 * 1024;

/// Live connection threads (each with its reader) and, among them, those not yet authorized.
/// iTerm2 has no cap; over one, a connection gets `503` and is closed on the accept thread.
pub(crate) const MAX_CONNECTIONS: usize = 32;
pub(crate) const MAX_UNAUTHORIZED: usize = 8;

/// The reason logged when a cap refuses a connection (Termurion's own text).
pub(crate) const TOO_MANY: &str = "Too many Python API connections";

/// The largest message and frame a client may send. iTerm2 has no cap (`iTermWebSocketFrame.m:
/// 101-150` takes any 64-bit length); 16 MiB is tungstenite's default frame cap, far above any
/// request the protocol has.
pub(crate) const MAX_MESSAGE: usize = 16 * 1024 * 1024;

/// Bytes queued for one client past which it is cut off, and separately tungstenite's write
/// buffer cap: at most 32 MiB queue plus tungstenite's 32 MiB buffer per client.
pub(crate) const OUTBOUND_LIMIT: usize = 2 * MAX_MESSAGE;

/// How often an accept loop polls its listener.
const POLL: Duration = Duration::from_millis(50);

/// How long a refused same-user connection waits for the client to close after the answer, so
/// the answer is not lost to a reset. Also how long stop waits for close frames.
const LINGER: Duration = Duration::from_secs(1);

/// The least time between two logged accept errors.
const ACCEPT_LOG_EVERY: Duration = Duration::from_secs(60);

pub struct Server {
    addrs: Vec<SocketAddr>,
    port: u16,
    port_file: Option<PathBuf>,
    unix: Option<PathBuf>,
    events: Option<Receiver<Event>>,
    shared: Arc<Shared>,
    accepts: Vec<JoinHandle<()>>,
}

/// The next connection id: unique for the life of the process, never reset when a server
/// stops and a new one starts, so no per-connection state of an old connection can ever be
/// taken for a new one's.
static NEXT_CONN: AtomicU64 = AtomicU64::new(1);

struct Shared {
    stop: AtomicBool,
    conns: Mutex<HashMap<u64, Control>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    /// Live connection threads and those among them not yet authorized, checked and raised in
    /// one step by either accept thread.
    counts: Mutex<Counts>,
    /// Connection threads ever started (tests): never lowered, it proves a refusal made none.
    spawned: AtomicUsize,
    peer: PeerCheck,
    cookie: CookieCheck,
    wake: Notify,
}

#[derive(Default)]
struct Counts {
    live: usize,
    unauthorized: usize,
    /// The highest of each ever reached (tests).
    peak: (usize, usize),
}

impl Shared {
    /// Takes a live, unauthorized place if both caps allow, in one step.
    fn reserve(&self) -> bool {
        let mut c = self.counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if c.live >= MAX_CONNECTIONS || c.unauthorized >= MAX_UNAUTHORIZED {
            return false;
        }
        c.live += 1;
        c.unauthorized += 1;
        c.peak = (c.peak.0.max(c.live), c.peak.1.max(c.unauthorized));
        true
    }

    /// Gives back a place; `authorized` places were already off the unauthorized count.
    fn release(&self, authorized: bool) {
        let mut c = self.counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        c.live -= 1;
        if !authorized {
            c.unauthorized -= 1;
        }
    }
}

/// A connection's place in the caps and the table and its reader, given back on every exit of
/// its thread, a panic included.
struct Slot {
    shared: Arc<Shared>,
    conn: u64,
    mailbox: Arc<Mailbox>,
    /// A handle on the socket, to end the reader's reads.
    stream: ApiStream,
    reader: Option<JoinHandle<()>>,
    authorized: bool,
}

impl Slot {
    /// The verdict allowed it: off the unauthorized count.
    fn authorize(&mut self) {
        if !self.authorized {
            self.authorized = true;
            self.shared.counts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).unauthorized -= 1;
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.mailbox.update(|m| m.done = true);
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
        self.shared.conns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.conn);
        self.shared.release(self.authorized);
    }
}

/// The UI thread's handles on one connection.
struct Control {
    mailbox: Arc<Mailbox>,
    /// A second handle on the socket, to cut the connection off.
    stream: ApiStream,
}

/// What a connection thread waits on (its reader's chunks, the UI's frames and verdict, the
/// stop) and what its reader waits on (room in the queue, its handed-over room to write being
/// used, the end). Each side has its own condition variable and is woken only when the other
/// changed something it looks at, so two waiting sides never wake each other in a loop.
struct Mailbox {
    /// Held while a wait's closure runs, so it is checked: `lock_order::API_MAIL`.
    mail: CheckedMutex<Mail>,
    to_conn: Condvar,
    to_reader: Condvar,
    /// Times a wait woke (tests).
    wakeups: AtomicUsize,
}

#[derive(Default)]
struct Mail {
    inbound: VecDeque<Vec<u8>>,
    /// The client closed its side, or the socket failed.
    eof: bool,
    outbound: VecDeque<Out>,
    /// Bytes of notifications queued (the cap's count).
    outbound_bytes: usize,
    /// Bytes of responses queued, counted apart (`refused`).
    response_bytes: usize,
    verdict: Option<bool>,
    /// The server stops (close frame, then end).
    stop: bool,
    /// Cut off at once: the outbound cap was passed.
    abort: bool,
    /// The connection thread is done; the reader ends.
    done: bool,
    /// tungstenite holds bytes the socket would not take; the reader watches for room.
    want_write: bool,
    /// The reader saw room to write.
    writable: bool,
}

enum Out {
    Frame(Vec<u8>),
    /// A response to a request: it may pass the cap (`refused`).
    Response(Vec<u8>),
    Close,
}

/// Whether a frame of `len` bytes cuts its client off, with `notes` bytes of notifications and
/// `responses` bytes of responses queued. Notifications keep the cap: past `OUTBOUND_LIMIT`
/// queued the client is not keeping up. A response is counted apart and always taken when no
/// other response waits, so one answer larger than the cap (a long styled GetBuffer) is sent
/// instead of dropping the connection (m11b ruling; the cost: that one answer's memory).
fn refused(notes: usize, responses: usize, len: usize, response: bool) -> bool {
    if response { responses > 0 && responses + len > OUTBOUND_LIMIT } else { notes + len > OUTBOUND_LIMIT }
}

impl Mail {
    /// What either side's waits look at; a change wakes the other side.
    fn view(&self) -> (usize, bool, bool, bool, bool) {
        (self.inbound.len(), self.eof, self.writable, self.want_write, self.done)
    }
}

impl Default for Mailbox {
    fn default() -> Mailbox {
        Mailbox { mail: CheckedMutex::new(crate::lock_order::API_MAIL, Mail::default()), to_conn: Condvar::new(), to_reader: Condvar::new(), wakeups: AtomicUsize::new(0) }
    }
}

impl Mailbox {
    /// The connection thread waits until `f` yields, `until` passes (None) or forever.
    fn wait_conn<T>(&self, until: Option<Instant>, f: impl FnMut(&mut Mail) -> Option<T>) -> Option<T> {
        self.wait(&self.to_conn, &self.to_reader, until, f)
    }

    /// The reader waits until `f` yields.
    fn wait_reader<T>(&self, f: impl FnMut(&mut Mail) -> Option<T>) -> Option<T> {
        self.wait(&self.to_reader, &self.to_conn, None, f)
    }

    /// Waits on `mine`, waking `theirs` only when `f` changed what the other side looks at.
    fn wait<T>(&self, mine: &Condvar, theirs: &Condvar, until: Option<Instant>, mut f: impl FnMut(&mut Mail) -> Option<T>) -> Option<T> {
        let mut m = self.mail.lock().unwrap();
        loop {
            let before = m.view();
            let got = f(&mut m);
            if m.view() != before {
                theirs.notify_all();
            }
            if got.is_some() {
                return got;
            }
            m = match until {
                None => m.wait(mine).unwrap(),
                Some(t) => {
                    let now = Instant::now();
                    if now >= t {
                        return None;
                    }
                    m.wait_timeout(mine, t - now).unwrap().0
                }
            };
            self.wakeups.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Changes the mail and wakes both sides.
    fn update(&self, f: impl FnOnce(&mut Mail)) {
        f(&mut self.mail.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        self.to_conn.notify_all();
        self.to_reader.notify_all();
    }
}

/// The socket as tungstenite sees it after the upgrade: reads come from the chunks the reader
/// thread queued (`WouldBlock` when none are left), writes go straight to the socket, which is
/// non-blocking from then on (`WouldBlock` when it has no room; tungstenite keeps the bytes).
struct Pipe {
    stream: ApiStream,
    buf: Vec<u8>,
    at: usize,
}

impl Read for Pipe {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.buf.len() {
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        let n = out.len().min(self.buf.len() - self.at);
        out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
        self.at += n;
        if self.at == self.buf.len() {
            self.buf.clear();
            self.at = 0;
        }
        Ok(n)
    }
}

impl Write for Pipe {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.stream.write(b)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

impl Server {
    /// Listens on 127.0.0.1 and [::1] at `port` (port 0: V4 takes an ephemeral port and V6 the
    /// same one), and on Unix also on the private Unix domain socket when `port != 0`. A missing
    /// IPv6 stack leaves V4 alone; a port in use on either is an error.
    pub fn start(port: u16, peer: PeerCheck, cookie: CookieCheck, wake: Notify) -> Result<Server, String> {
        let unix = if port != 0 { crate::platform::ipc::api_server_socket_path() } else { None };
        Self::start_with_unix(port, unix, peer, cookie, wake)
    }

    /// Listens on loopback TCP and optionally on a private Unix domain socket at `unix_path`.
    pub fn start_with_unix(port: u16, unix_path: Option<PathBuf>, peer: PeerCheck, cookie: CookieCheck, wake: Notify) -> Result<Server, String> {
        let tcp = bind_pair(port)?;
        let unix = match unix_path {
            Some(path) => Some(ApiUnixListener::bind(&path)?),
            None => None,
        };
        serve_all(tcp, unix, peer, cookie, wake)
    }

    /// Starts the API server using suite isolation when `-suite` is active (ephemeral TCP port
    /// recorded in `<local_dir()>/api-port`, plus the suite Unix socket on Unix), or the default
    /// port `1912` otherwise.
    pub fn start_suite_aware(peer: PeerCheck, cookie: CookieCheck, wake: Notify) -> Result<Server, String> {
        if crate::suite::active().is_none() {
            return Self::start(crate::api_http::PORT, peer, cookie, wake);
        }
        let unix = crate::platform::ipc::api_server_socket_path();
        let mut server = Self::start_with_unix(0, unix, peer, cookie, wake)?;
        let path = write_port_file(&crate::platform::paths::local_dir(), server.port())?;
        server.port_file = Some(path);
        Ok(server)
    }

    pub fn addrs(&self) -> Vec<SocketAddr> {
        self.addrs.clone()
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn unix_path(&self) -> Option<&Path> {
        self.unix.as_deref()
    }

    pub fn try_event(&self) -> Option<Event> {
        self.events.as_ref()?.try_recv().ok()
    }

    /// Blocks for the next event; None once stopped.
    pub fn wait_event(&self) -> Option<Event> {
        self.events.as_ref()?.recv().ok()
    }

    /// Answers a `Pending` connection: allow upgrades it, deny answers 401. The first answer
    /// counts.
    pub fn verdict(&self, conn: u64, allow: bool) {
        if let Some(m) = self.mailbox(conn) {
            m.update(|m| {
                m.verdict.get_or_insert(allow);
            });
        }
    }

    /// Sends a binary frame (a notification). A client that lets more than `OUTBOUND_LIMIT`
    /// bytes queue up is cut off (its connection ends with `Closed`).
    pub fn send(&self, conn: u64, bytes: Vec<u8>) {
        self.queue(conn, bytes, false);
    }

    /// Sends a response: like `send`, except that one response larger than the cap is still
    /// sent (`refused`).
    pub fn respond(&self, conn: u64, bytes: Vec<u8>) {
        self.queue(conn, bytes, true);
    }

    fn queue(&self, conn: u64, bytes: Vec<u8>, response: bool) {
        let conns = self.shared.conns.lock().unwrap();
        let Some(c) = conns.get(&conn) else { return };
        let mut m = c.mailbox.mail.lock().unwrap();
        if refused(m.outbound_bytes, m.response_bytes, bytes.len(), response) {
            m.abort = true;
            m.outbound.clear();
            m.outbound_bytes = 0;
            m.response_bytes = 0;
            // Unblocks a write stuck on a client that stopped reading.
            let _ = c.stream.shutdown(std::net::Shutdown::Both);
        } else if response {
            m.response_bytes += bytes.len();
            m.outbound.push_back(Out::Response(bytes));
        } else {
            m.outbound_bytes += bytes.len();
            m.outbound.push_back(Out::Frame(bytes));
        }
        c.mailbox.to_conn.notify_all();
    }

    /// Closes a connection with a close frame.
    pub fn close(&self, conn: u64) {
        if let Some(m) = self.mailbox(conn) {
            m.update(|m| m.outbound.push_back(Out::Close));
        }
    }

    fn mailbox(&self, conn: u64) -> Option<Arc<Mailbox>> {
        self.shared.conns.lock().unwrap().get(&conn).map(|c| c.mailbox.clone())
    }

    /// Stops listening and drops every connection (also on Drop).
    pub fn stop(self) {}

    /// Live connection threads and those not yet authorized.
    #[cfg(test)]
    fn counts(&self) -> (usize, usize) {
        let c = self.shared.counts.lock().unwrap();
        (c.live, c.unauthorized)
    }

    #[cfg(test)]
    fn spawned(&self) -> usize {
        self.shared.spawned.load(Ordering::SeqCst)
    }

    #[cfg(test)]
    fn peak(&self) -> (usize, usize) {
        self.shared.counts.lock().unwrap().peak
    }

    #[cfg(test)]
    fn conns_len(&self) -> usize {
        self.shared.conns.lock().unwrap().len()
    }

    /// Wake-ups of every live connection's waits so far.
    #[cfg(test)]
    fn wakeups(&self) -> usize {
        self.shared.conns.lock().unwrap().values().map(|c| c.mailbox.wakeups.load(Ordering::Relaxed)).sum()
    }
}

/// Serves already bound TCP listeners.
#[cfg(test)]
fn serve_on(listeners: Vec<TcpListener>, peer: PeerCheck, cookie: CookieCheck, wake: Notify) -> Result<Server, String> {
    serve_all(listeners, None, peer, cookie, wake)
}

/// Serves bound TCP listeners and an optional Unix domain socket listener.
fn serve_all(listeners: Vec<TcpListener>, unix: Option<ApiUnixListener>, peer: PeerCheck, cookie: CookieCheck, wake: Notify) -> Result<Server, String> {
    let mut addrs = Vec::new();
    for l in &listeners {
        l.set_nonblocking(true).map_err(|e| e.to_string())?;
        addrs.push(l.local_addr().map_err(|e| e.to_string())?);
    }
    let unix_path = unix.as_ref().map(|u| u.path().to_path_buf());
    let (tx, rx) = mpsc::sync_channel(EVENT_QUEUE);
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        conns: Mutex::new(HashMap::new()),
        threads: Mutex::new(Vec::new()),
        counts: Mutex::new(Counts::default()),
        spawned: AtomicUsize::new(0),
        peer,
        cookie,
        wake,
    });
    let mut accepts: Vec<JoinHandle<()>> = listeners
        .into_iter()
        .map(|l| {
            let (shared, tx) = (shared.clone(), tx.clone());
            std::thread::spawn(move || accept_loop(l, shared, tx))
        })
        .collect();
    if let Some(u) = unix {
        let (shared, tx) = (shared.clone(), tx.clone());
        accepts.push(std::thread::spawn(move || accept_loop_unix(u, shared, tx)));
    }
    let port = addrs.first().map_or(0, SocketAddr::port);
    Ok(Server { addrs, port, port_file: None, unix: unix_path, events: Some(rx), shared, accepts })
}

fn write_port_file(dir: &Path, port: u16) -> Result<PathBuf, String> {
    let judged_dir = crate::localfs::judge_io(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    crate::localfs::create_dir_all(&judged_dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let target = judged_dir.unfollowed(crate::suite::API_PORT_FILE).ok_or_else(|| crate::localfs::refused().to_string())?;
    let _ = crate::localfs::remove_unfollowed(&target);
    let path_str = target.path().to_str().ok_or_else(|| format!("{} is not text", target.path().display()))?;
    let mut f = crate::platform::ipc::create_new_for_write(path_str, true)?;
    writeln!(f, "{port}").map_err(|e| format!("{}: {e}", target.path().display()))?;
    Ok(target.path().to_path_buf())
}

fn port_file_matches(file: &crate::localfs::Unfollowed, expected_port: u16) -> bool {
    let Ok(f) = crate::localfs::open_unfollowed(file, |o| {
        o.read(true);
    }) else {
        return false;
    };
    if !crate::localfs::file_stat(&f).is_ok_and(|st| st.is_file && !st.is_reparse && st.len <= 64) {
        return false;
    }
    let mut text = String::new();
    f.take(65).read_to_string(&mut text).is_ok() && crate::suite::parse_port_str(&text) == Some(expected_port)
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // Unblocks any thread waiting for room in the event queue.
        drop(self.events.take());
        // The listeners close as their loops end, so new connects are refused from here on.
        for h in self.accepts.drain(..) {
            let _ = h.join();
        }
        if let Some(path) = self.port_file.take()
            && let Some(parent) = path.parent().and_then(crate::localfs::LocalPath::judge)
            && let Some(name) = path.file_name()
            && let Some(unfollowed) = parent.unfollowed(name)
            && port_file_matches(&unfollowed, self.port)
        {
            let _ = crate::localfs::remove_unfollowed(&unfollowed);
        }
        let mailboxes: Vec<Arc<Mailbox>> = self.shared.conns.lock().unwrap().values().map(|c| c.mailbox.clone()).collect();
        for m in mailboxes {
            m.update(|m| m.stop = true);
        }
        // Each connection sends its close frame; one stuck in a write to a client that stopped
        // reading is cut off.
        let deadline = Instant::now() + LINGER;
        while !self.shared.conns.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        for c in self.shared.conns.lock().unwrap().values() {
            let _ = c.stream.shutdown(std::net::Shutdown::Both);
        }
        let threads = std::mem::take(&mut *self.shared.threads.lock().unwrap());
        for h in threads {
            let _ = h.join();
        }
    }
}

/// Binds both loopback families at `port`.
fn bind_pair(port: u16) -> Result<Vec<TcpListener>, String> {
    bind_pair_with(port, &mut crate::platform::net::bind_exclusive)
}

/// Binds 127.0.0.1 at `port`, then [::1] with `bind6` on the port V4 got. With port 0, a V6
/// port already taken (in use, or held exclusively or reserved: `WSAEACCES`) retries a few
/// ephemeral ports; with a fixed port it is fatal.
fn bind_pair_with(port: u16, bind6: &mut dyn FnMut(SocketAddr) -> std::io::Result<TcpListener>) -> Result<Vec<TcpListener>, String> {
    use std::io::ErrorKind::{AddrInUse, PermissionDenied};
    let attempts = if port == 0 { 8 } else { 1 };
    for _ in 0..attempts {
        let v4 = crate::platform::net::bind_exclusive(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).map_err(|e| format!("127.0.0.1 port {port}: {e}"))?;
        let taken = v4.local_addr().map_err(|e| format!("127.0.0.1 port {port}: {e}"))?.port();
        match bind6(SocketAddr::from((Ipv6Addr::LOCALHOST, taken))) {
            Ok(v6) => return Ok(vec![v4, v6]),
            Err(e) if crate::platform::net::v6_unavailable(&e) => return Ok(vec![v4]),
            Err(e) if port == 0 && matches!(e.kind(), AddrInUse | PermissionDenied) => continue,
            Err(e) => return Err(format!("[::1] port {taken}: {e}")),
        }
    }
    Err("no ephemeral port was free on both 127.0.0.1 and [::1]".to_string())
}

fn log_accept_error(e: std::io::Error, last_log: &mut Option<Instant>, unlogged: &mut u32) {
    if last_log.is_none_or(|t| t.elapsed() >= ACCEPT_LOG_EVERY) {
        let more = if *unlogged > 0 { format!(" ({unlogged} more since the last)") } else { String::new() };
        eprintln!("termurion: the Python API could not accept a connection: {e}{more}");
        *last_log = Some(Instant::now());
        *unlogged = 0;
    } else {
        *unlogged += 1;
    }
}

/// The first and the longest wait after an accept error (iTerm2 76bd5c9f8: 100 ms doubling to
/// 1 s). A refused connection costs a descriptor until it closes, so retrying at once would
/// spin; waiting lets the descriptors come back.
const BACKOFF_FIRST: Duration = Duration::from_millis(100);
const BACKOFF_MAX: Duration = Duration::from_secs(1);

/// What an accept loop does after one `accept`.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Nothing to do but call again.
    Again,
    /// Wait this long, then call again.
    Wait(Duration),
}

/// An accept loop's memory of how it is failing: the current wait, and whether the error that
/// started it was said (once, and once when accepting works again).
#[derive(Default)]
struct AcceptState {
    backoff: Option<Duration>,
    last_log: Option<Instant>,
    unlogged: u32,
}

impl AcceptState {
    /// A connection arrived: a loop that was backing off is working again.
    fn accepted(&mut self) {
        if self.backoff.take().is_some() {
            eprintln!("termurion: the Python API accepts connections again");
        }
    }

    /// The accept call failed. Nothing waiting is the poll wait; an aborted connection or a
    /// signal costs nothing; anything else (out of descriptors, buffers or memory included) is
    /// waited out on a doubling timer. The loop never ends because of an error.
    fn failed(&mut self, e: std::io::Error) -> Next {
        use std::io::ErrorKind::{ConnectionAborted, Interrupted, WouldBlock};
        match e.kind() {
            WouldBlock => Next::Wait(POLL),
            ConnectionAborted | Interrupted => Next::Again,
            _ => {
                let wait = self.backoff.map_or(BACKOFF_FIRST, |d| (d * 2).min(BACKOFF_MAX));
                if self.backoff.is_none() {
                    eprintln!("termurion: the Python API cannot accept connections ({e}); retrying");
                } else {
                    log_accept_error(e, &mut self.last_log, &mut self.unlogged);
                }
                self.backoff = Some(wait);
                Next::Wait(wait)
            }
        }
    }
}

/// Accepts until stopped: `accept` is called, a connection goes to `serve`, an error to
/// `AcceptState::failed`, whose wait is `sleep`. Shared by the TCP and Unix loops.
fn accept_until_stopped<T>(stop: &AtomicBool, accept: &mut dyn FnMut() -> std::io::Result<T>, sleep: &mut dyn FnMut(Duration), serve: &mut dyn FnMut(T)) {
    let mut state = AcceptState::default();
    while !stop.load(Ordering::SeqCst) {
        match accept() {
            Ok(conn) => {
                state.accepted();
                serve(conn);
            }
            Err(e) => {
                if let Next::Wait(mut left) = state.failed(e) {
                    // In short steps, so a stop is never kept waiting for a long backoff.
                    while !left.is_zero() && !stop.load(Ordering::SeqCst) {
                        let step = left.min(POLL);
                        sleep(step);
                        left -= step;
                    }
                }
            }
        }
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>, tx: SyncSender<Event>) {
    accept_until_stopped(
        &shared.stop,
        &mut || listener.accept(),
        &mut std::thread::sleep,
        &mut |(stream, peer): (std::net::TcpStream, SocketAddr)| {
            let Ok(local) = stream.local_addr() else { return };
            let peer_res = (shared.peer)(peer, local);
            admit(ApiStream::from(stream), peer_res, &shared, &tx);
        },
    );
}

fn accept_loop_unix(mut listener: ApiUnixListener, shared: Arc<Shared>, tx: SyncSender<Event>) {
    accept_until_stopped(&shared.stop, &mut || listener.accept(), &mut std::thread::sleep, &mut |(stream, peer_res)| admit(stream, peer_res, &shared, &tx));
}

/// Queues an event without ever blocking the accept thread; a full queue drops it.
fn post_now(shared: &Shared, tx: &SyncSender<Event>, e: Event) {
    if tx.try_send(e).is_ok() {
        (shared.wake)();
    }
}

/// Answers `code` on the accept thread with one non-blocking write (the socket is still in the
/// listener's non-blocking mode) and closes; no thread, no linger.
fn refuse_now(mut stream: ApiStream, code: u16) {
    let _ = stream.write(api_http::status_response(code).as_bytes());
    let _ = stream.shutdown(std::net::Shutdown::Write);
}

/// Runs the peer check and the caps on the accept thread, then starts the connection's thread.
fn admit(stream: ApiStream, peer_res: Result<u32, String>, shared: &Arc<Shared>, tx: &SyncSender<Event>) {
    // iTerm2 checks the peer before reading anything (`S:457-472`); here also before any thread
    // exists, so another user's process never gets one.
    let peer_pid = match peer_res {
        Ok(pid) => pid,
        Err(reason) => {
            refuse_now(stream, 401);
            post_now(shared, tx, Event::Rejected { key: None, reason });
            return;
        }
    };
    if !shared.reserve() {
        refuse_now(stream, 503);
        post_now(shared, tx, Event::Rejected { key: None, reason: TOO_MANY.to_string() });
        return;
    }
    // An accepted socket inherits the listener's non-blocking mode.
    let _ = stream.set_nodelay(true);
    let (Ok(()), Ok(handle), Ok(slot_stream), Ok(reader_stream)) = (stream.set_nonblocking(false), stream.try_clone(), stream.try_clone(), stream.try_clone()) else {
        shared.release(false);
        return;
    };
    let conn = NEXT_CONN.fetch_add(1, Ordering::SeqCst);
    let mailbox = Arc::new(Mailbox::default());
    shared.conns.lock().unwrap().insert(conn, Control { mailbox: mailbox.clone(), stream: handle });
    // From here the slot gives everything back, whatever happens to the thread (and if the
    // thread cannot start, the closure drops it at once).
    let slot = Slot { shared: shared.clone(), conn, mailbox: mailbox.clone(), stream: slot_stream, reader: None, authorized: false };
    shared.spawned.fetch_add(1, Ordering::SeqCst);
    let (thread_shared, tx) = (shared.clone(), tx.clone());
    let spawned = std::thread::Builder::new().spawn(move || {
        let mut slot = slot;
        let reader_box = mailbox.clone();
        slot.reader = std::thread::Builder::new().spawn(move || read_into(reader_stream, &reader_box)).ok();
        if slot.reader.is_none() {
            return;
        }
        let mut c = Connection { conn, shared: thread_shared, tx, mailbox, slot };
        let last = c.serve(&stream, peer_pid);
        let Connection { slot, shared, tx, .. } = c;
        // The counts are settled before the last event is seen.
        drop(slot);
        if let Some(e) = last
            && tx.send(e).is_ok()
        {
            (shared.wake)();
        }
    });
    if let Ok(h) = spawned {
        let mut threads = shared.threads.lock().unwrap();
        threads.retain(|t| !t.is_finished());
        threads.push(h);
    }
}

/// A connection's reader, as iTerm2's (`W:231-256`): blocking reads with no timeout, queued for
/// the connection thread, stopping when `INBOUND_CHUNKS` wait so TCP flow control engages. It
/// reads only once the readiness poll says the socket is readable (so the read returns at once), and
/// between polls looks for the connection's end: on Windows neither `shutdown` nor the other
/// handle's close wakes a blocking read, and a poll timing out consumes and cancels nothing.
fn read_into(mut stream: ApiStream, mailbox: &Mailbox) {
    let mut buf = vec![0u8; CHUNK];
    loop {
        let want_write = mailbox.mail.lock().unwrap().want_write;
        let (read, write) = match stream.ready(want_write, READER_POLL) {
            Ok(r) => r,
            Err(_) => {
                mailbox.update(|m| m.eof = true);
                return;
            }
        };
        if write {
            // Hand the room over, then wait until the connection thread has used it.
            mailbox.update(|m| m.writable = true);
            let done = mailbox.wait_reader(|m| {
                if !m.want_write {
                    // Flushed meanwhile: nobody will take the room.
                    m.writable = false;
                }
                (m.done || !m.writable).then_some(m.done)
            });
            if done == Some(true) {
                return;
            }
        }
        if !read {
            if mailbox.mail.lock().unwrap().done {
                return;
            }
            continue;
        }
        let n = match stream.read(&mut buf) {
            Ok(n) => n,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock) => continue,
            Err(_) => 0,
        };
        if n == 0 {
            mailbox.update(|m| m.eof = true);
            return;
        }
        let chunk = buf[..n].to_vec();
        let queued = mailbox.wait_reader(|m| {
            if m.done {
                Some(false)
            } else if m.inbound.len() < INBOUND_CHUNKS {
                Some(true)
            } else {
                None
            }
        });
        if queued != Some(true) {
            return;
        }
        mailbox.update(|m| m.inbound.push_back(chunk));
    }
}

/// How long the reader's poll waits before it looks for the connection's end.
const READER_POLL: i32 = 50;

/// How the wait for a verdict ended.
enum Waited {
    Verdict(bool),
    /// The client closed its end first.
    Gone,
}

struct Connection {
    conn: u64,
    shared: Arc<Shared>,
    tx: SyncSender<Event>,
    mailbox: Arc<Mailbox>,
    slot: Slot,
}

impl Connection {
    /// Queues an event for the UI thread and wakes it; false once the server is gone.
    fn event(&self, e: Event) -> bool {
        let ok = self.tx.send(e).is_ok();
        if ok {
            (self.shared.wake)();
        }
        ok
    }

    /// iTerm2's sequence after the peer check (`S:497-608`): the request, the checks, the
    /// verdict, then the upgrade. Returns the connection's last event.
    fn serve(&mut self, stream: &ApiStream, peer_pid: u32) -> Option<Event> {
        let read_failed = || Some(Event::Rejected { key: None, reason: api_http::READ_FAILED.to_string() });
        let Some((head, tail)) = self.read_head() else {
            self.refuse(stream, 400);
            return read_failed();
        };
        let Some(request) = api_http::parse(&head) else {
            self.refuse(stream, 400);
            return read_failed();
        };
        let cookie = self.shared.cookie.clone();
        let upgrade = match api_http::check(&request, &mut |c| cookie(c), &mut crate::api_auth::fresh_key) {
            Ok(u) => u,
            Err(refusal) => {
                self.refuse(stream, refusal.code());
                // iTerm2 posts the client's key with an upgrade refusal, not with a bad path
                // (`S:513-526`, `S:596-601`).
                let key = if api_http::url_path(&request.path) == "/" { request.headers.get("x-iterm2-key").cloned() } else { None };
                return Some(Event::Rejected { key, reason: refusal.reason().to_string() });
            }
        };
        let (ws_key, ws_version) = (upgrade.ws_key.clone(), upgrade.ws_version);
        if !self.event(Event::Pending(Pending { conn: self.conn, upgrade, peer_pid })) {
            self.refuse(stream, 401);
            return None;
        }
        // The wait also ends when the client goes: its slot is freed at once, and `Closed`
        // tells the UI to drop its question about it.
        let answer = self.mailbox.wait_conn(None, |m| match (m.verdict, m.stop, m.eof) {
            (Some(v), ..) => Some(Waited::Verdict(v)),
            (None, true, _) => Some(Waited::Verdict(false)),
            (None, false, true) => Some(Waited::Gone),
            _ => None,
        });
        match answer {
            Some(Waited::Verdict(true)) => {}
            Some(Waited::Gone) => return Some(Event::Closed { conn: self.conn }),
            _ => {
                self.refuse(stream, 401);
                return None;
            }
        }
        self.slot.authorize();
        let mut writer = stream;
        if writer.write_all(api_http::accept_response(&ws_key, ws_version).as_bytes()).is_err() {
            return Some(Event::Closed { conn: self.conn });
        }
        let Ok(write_half) = stream.try_clone() else {
            return Some(Event::Closed { conn: self.conn });
        };
        // From here no write blocks, so a client that stops reading cannot hold the thread (or
        // the stop) hostage; the reader only reads what `WSAPoll` says is there.
        if write_half.set_nonblocking(true).is_err() {
            return Some(Event::Closed { conn: self.conn });
        }
        let config = tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE))
            .max_write_buffer_size(OUTBOUND_LIMIT);
        let pipe = Pipe { stream: write_half, buf: tail, at: 0 };
        self.carry(WebSocket::from_raw_socket(pipe, Role::Server, Some(config)));
        Some(Event::Closed { conn: self.conn })
    }

    /// Collects the reader's chunks until the end of the request head, `MAX_REQUEST` bytes,
    /// `REQUEST_DEADLINE`, the client's close or the stop; returns the head and whatever
    /// followed it. Each search resumes where the last one ended.
    fn read_head(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        let deadline = Instant::now() + api_http::REQUEST_DEADLINE;
        let mut buf = Vec::new();
        loop {
            let (chunks, eof, stop) = self.mailbox.wait_conn(Some(deadline), |m| {
                (!m.inbound.is_empty() || m.eof || m.stop).then(|| (std::mem::take(&mut m.inbound), m.eof, m.stop))
            })?;
            let mut chunks = chunks.into_iter();
            while let Some(chunk) = chunks.next() {
                let from = buf.len().saturating_sub(3);
                buf.extend_from_slice(&chunk);
                if let Some(end) = api_http::head_end(&buf[from..]).map(|e| from + e) {
                    if end > api_http::MAX_REQUEST {
                        return None;
                    }
                    // Bytes pipelined behind the head, in this chunk and any later one, are the
                    // WebSocket's.
                    let mut tail = buf.split_off(end);
                    chunks.for_each(|c| tail.extend_from_slice(&c));
                    return Some((buf, tail));
                }
                if buf.len() >= api_http::MAX_REQUEST {
                    return None;
                }
            }
            if eof || stop {
                return None;
            }
        }
    }

    /// Answers `code` and closes, as iTerm2's `sendResponseWithCode` does (`HC:85-120`), letting
    /// the client read the answer before the socket goes: the write side is shut and whatever the
    /// client still sends is discarded for up to `LINGER`.
    fn refuse(&self, mut stream: &ApiStream, code: u16) {
        if stream.write_all(api_http::status_response(code).as_bytes()).is_err() {
            return;
        }
        let _ = stream.shutdown(std::net::Shutdown::Write);
        self.mailbox.wait_conn(Some(Instant::now() + LINGER), |m| {
            m.inbound.clear();
            (m.eof || m.stop).then_some(())
        });
    }

    /// Carries frames until either side closes, an error, the outbound cap or the stop: the
    /// thread sleeps until the reader or the UI has something, feeds the reader's bytes to
    /// tungstenite, queues the UI's frames, flushes what the socket takes (the rest waits for the
    /// reader to see room), and posts binary frames (text frames are ignored, `S:1436-1447`;
    /// pings are answered by tungstenite).
    fn carry(&self, mut ws: WebSocket<Pipe>) {
        let would_block = |e: &tungstenite::Error| matches!(e, tungstenite::Error::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock);
        let mut closing = false;
        // The write buffer's cap while a response larger than usual is in it.
        let mut raised = OUTBOUND_LIMIT;
        loop {
            let got = self.mailbox.wait_conn(None, |m| {
                let any = !m.inbound.is_empty() || !m.outbound.is_empty() || m.eof || m.stop || m.abort || (m.want_write && m.writable);
                any.then(|| {
                    m.outbound_bytes = 0;
                    m.response_bytes = 0;
                    m.writable = false;
                    (std::mem::take(&mut m.inbound), std::mem::take(&mut m.outbound), m.eof, m.stop, m.abort)
                })
            });
            let Some((chunks, outs, eof, stop, abort)) = got else { return };
            if abort {
                return;
            }
            for chunk in chunks {
                ws.get_mut().buf.extend_from_slice(&chunk);
            }
            for out in outs {
                if closing {
                    break;
                }
                let queued = match out {
                    Out::Frame(bytes) => ws.write(Message::binary(bytes)),
                    // tungstenite's buffer takes one response past its cap; the cap comes
                    // back once the buffer is empty.
                    Out::Response(bytes) => {
                        let need = OUTBOUND_LIMIT + bytes.len();
                        if need > raised {
                            raised = need;
                            ws.set_config(|c| c.max_write_buffer_size = need);
                        }
                        ws.write(Message::binary(bytes))
                    }
                    Out::Close => {
                        closing = true;
                        ws.close(None)
                    }
                };
                match queued {
                    Ok(()) => {}
                    Err(e) if would_block(&e) => {}
                    // WriteBufferFull included: the client is not keeping up.
                    Err(_) => return,
                }
            }
            loop {
                match ws.read() {
                    Ok(Message::Binary(bytes)) => {
                        if !self.event(Event::Message { conn: self.conn, bytes: bytes.to_vec() }) {
                            return;
                        }
                    }
                    Ok(Message::Close(_)) => {
                        // tungstenite has queued the close reply; send it once the socket takes it.
                        closing = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(e) if would_block(&e) => break,
                    Err(_) => return,
                }
            }
            if stop && !closing {
                closing = true;
                let _ = ws.close(None);
            }
            let want_write = match ws.flush() {
                Ok(()) => {
                    if raised != OUTBOUND_LIMIT {
                        raised = OUTBOUND_LIMIT;
                        ws.set_config(|c| c.max_write_buffer_size = OUTBOUND_LIMIT);
                    }
                    false
                }
                Err(e) if would_block(&e) => true,
                Err(_) => return,
            };
            // A close waits for its frame to go out, except when the server stops.
            if (closing && !want_write) || stop || eof {
                return;
            }
            self.mailbox.update(|m| m.want_write = want_write);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;
    use crate::platform::net::bind_exclusive;
    use std::net::TcpStream;
    use tungstenite::client::IntoClientRequest;

    /// A wait's closure runs under the mail lock; one that took it again panics with the lock's
    /// name in tests instead of hanging the connection.
    #[test]
    #[should_panic(expected = "the lock api_server mail is taken twice on one thread")]
    fn the_mail_lock_is_checked() {
        let m = Mailbox::default();
        m.wait_conn(None, |_| Some(m.mail.lock().unwrap().eof));
    }

    fn allow() -> PeerCheck {
        Arc::new(|_, _| Ok(4242))
    }

    fn start_with(peer: PeerCheck) -> Server {
        Server::start(0, peer, Arc::new(|c: &str| c == "good"), Arc::new(|| {})).unwrap()
    }

    fn next(s: &Server) -> Event {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(e) = s.try_event() {
                return e;
            }
            assert!(Instant::now() < deadline, "no event");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn quiet(s: &Server) {
        std::thread::sleep(Duration::from_millis(200));
        assert!(s.try_event().is_none());
    }

    fn head(path: &str, library: &str, extra: &str) -> String {
        format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:1912\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Protocol: api.iterm2.com\r\norigin: ws://localhost/\r\n\
             x-iterm2-library-version: {library}\r\nx-iterm2-disable-auth-ui: true\r\n{extra}\r\n"
        )
    }

    /// Everything the server writes until it closes (a reset ends the read too).
    fn read_all(t: &mut TcpStream) -> String {
        t.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        while let Ok(n) = t.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn raw(addr: SocketAddr, request: &str) -> String {
        let mut t = TcpStream::connect(addr).unwrap();
        t.write_all(request.as_bytes()).unwrap();
        read_all(&mut t)
    }

    fn client(addr: SocketAddr) -> JoinHandle<Result<(WebSocket<TcpStream>, tungstenite::handshake::client::Response), String>> {
        let mut req = format!("ws://{addr}/").into_client_request().unwrap();
        let h = req.headers_mut();
        h.insert("Sec-WebSocket-Protocol", "api.iterm2.com".parse().unwrap());
        h.insert("origin", "ws://localhost/".parse().unwrap());
        h.insert("x-iterm2-library-version", "python 2.24".parse().unwrap());
        h.insert("x-iterm2-disable-auth-ui", "true".parse().unwrap());
        h.insert("x-iterm2-advisory-name", "demo.py".parse().unwrap());
        let stream = TcpStream::connect(addr).unwrap();
        std::thread::spawn(move || tungstenite::client::client(req, stream).map_err(|e| e.to_string()))
    }

    fn pending(s: &Server) -> Pending {
        match next(s) {
            Event::Pending(p) => p,
            e => panic!("expected Pending, got {e:?}"),
        }
    }

    #[test]
    fn server_listens_on_loopback_only() {
        let s = start_with(allow());
        let a = s.addrs();
        assert_eq!(a.len(), 2, "{a:?}");
        assert!(a.iter().all(|x| x.ip().is_loopback()), "{a:?}");
        assert!(a[0].is_ipv4() && a[1].is_ipv6(), "{a:?}");
        assert_eq!(a[0].port(), a[1].port());
        assert_ne!(a[0].port(), 0);
        let port = a[0].port();

        let e = Server::start(port, allow(), Arc::new(|_: &str| false), Arc::new(|| {})).err().expect("a second start on the port");
        assert!(e.contains(&port.to_string()), "{e}");
        assert!(TcpListener::bind(a[0]).is_err());
        assert!(TcpListener::bind(a[1]).is_err());

        let plain = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert!(bind_exclusive(plain.local_addr().unwrap()).is_err());
        let plain6 = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).unwrap();
        assert!(bind_exclusive(plain6.local_addr().unwrap()).is_err());
        // Loopback only, even if asked otherwise.
        assert!(bind_exclusive(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).is_err());
        assert!(bind_exclusive(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))).is_err());
        s.stop();
    }

    #[test]
    fn server_upgrades_and_carries_frames() {
        let s = start_with(allow());
        for addr in s.addrs() {
            let c = client(addr);
            let p = pending(&s);
            assert_eq!(p.peer_pid, 4242);
            assert_eq!(p.upgrade.advisory_name.as_deref(), Some("demo.py"));
            assert!(!p.upgrade.preauthorized);
            s.verdict(p.conn, true);
            let (mut ws, resp) = c.join().unwrap().unwrap();
            assert_eq!(resp.headers()["x-iterm2-protocol-version"], crate::api_proto::PROTOCOL_VERSION);
            assert_eq!(resp.headers()["sec-websocket-protocol"], "api.iterm2.com");

            ws.send(Message::text("ignored")).unwrap();
            ws.send(Message::binary(vec![1u8, 2, 3])).unwrap();
            match next(&s) {
                Event::Message { conn, bytes } => {
                    assert_eq!(conn, p.conn);
                    assert_eq!(bytes, [1, 2, 3]);
                }
                e => panic!("{e:?}"),
            }

            s.send(p.conn, vec![9, 8]);
            ws.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            match ws.read().unwrap() {
                Message::Binary(b) => assert_eq!(&b[..], &[9, 8]),
                m => panic!("{m:?}"),
            }

            ws.close(None).unwrap();
            while ws.read().is_ok() {}
            match next(&s) {
                Event::Closed { conn } => assert_eq!(conn, p.conn),
                e => panic!("{e:?}"),
            }
        }
        quiet(&s);
    }

    #[test]
    fn server_refusals_follow_iterm2() {
        let s = start_with(allow());
        let addr = s.addrs()[0];

        let out = raw(addr, &head("/x", "python 2.24", ""));
        assert!(out.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{out}");
        match next(&s) {
            Event::Rejected { key, reason } => {
                assert_eq!(key, None);
                assert_eq!(reason, "Bad request. URL path was /x, but should be /");
            }
            e => panic!("{e:?}"),
        }

        let out = raw(addr, &head("/", "python 0.1", "x-iterm2-key: K\r\n"));
        assert_eq!(out, "HTTP/1.1 406 Unacceptable (upgrade Python library)\r\n\r\n");
        match next(&s) {
            Event::Rejected { key, reason } => {
                assert_eq!(key.as_deref(), Some("K"));
                assert!(reason.starts_with("Library version too old."), "{reason}");
            }
            e => panic!("{e:?}"),
        }

        let mut t = TcpStream::connect(addr).unwrap();
        t.write_all(head("/", "python 2.24", "x-iterm2-cookie: good\r\n").as_bytes()).unwrap();
        let p = pending(&s);
        assert!(p.upgrade.preauthorized);
        s.verdict(p.conn, false);
        assert_eq!(read_all(&mut t), "HTTP/1.1 401 Unauthorized\r\n\r\n");

        for garbage in ["garbage\r\n\r\n", "GET / HTTP/1.1\r\nno colon\r\n\r\n"] {
            let out = raw(addr, garbage);
            assert!(out.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{out}");
            match next(&s) {
                Event::Rejected { key: None, reason } => assert_eq!(reason, api_http::READ_FAILED),
                e => panic!("{e:?}"),
            }
        }
        drop(TcpStream::connect(addr).unwrap());
        match next(&s) {
            Event::Rejected { key: None, reason } => assert_eq!(reason, api_http::READ_FAILED),
            e => panic!("{e:?}"),
        }
        quiet(&s);

        // A peer refused before any request is read.
        let refusing = start_with(Arc::new(|_, _| Err("nope".to_string())));
        let mut t = TcpStream::connect(refusing.addrs()[1]).unwrap();
        assert_eq!(read_all(&mut t), "HTTP/1.1 401 Unauthorized\r\n\r\n");
        match refusing.wait_event() {
            Some(Event::Rejected { key: None, reason }) => assert_eq!(reason, "nope"),
            e => panic!("{e:?}"),
        }
        // Refused on the accept thread: no connection thread ever existed.
        assert_eq!(refusing.counts(), (0, 0));
        assert_eq!(refusing.spawned(), 0);
    }

    fn rejected(s: &Server) -> String {
        match next(s) {
            Event::Rejected { reason, .. } => reason,
            e => panic!("expected Rejected, got {e:?}"),
        }
    }

    fn settle(s: &Server, counts: (usize, usize)) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while s.counts() != counts {
            assert!(Instant::now() < deadline, "counts {:?}, want {counts:?}", s.counts());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn connection_caps_refuse_the_excess() {
        let s = start_with(allow());
        let addr = s.addrs()[0];
        // Connections still before authorization are capped first.
        let idle: Vec<TcpStream> = (0..MAX_UNAUTHORIZED).map(|_| TcpStream::connect(addr).unwrap()).collect();
        settle(&s, (MAX_UNAUTHORIZED, MAX_UNAUTHORIZED));
        let mut t = TcpStream::connect(addr).unwrap();
        assert_eq!(read_all(&mut t), "HTTP/1.1 503 Service Unavailable\r\n\r\n");
        assert_eq!(rejected(&s), TOO_MANY);
        drop(idle);
        for _ in 0..MAX_UNAUTHORIZED {
            assert_eq!(rejected(&s), api_http::READ_FAILED);
        }
        settle(&s, (0, 0));

        // Then every live connection, with room left before authorization.
        let mut open = Vec::new();
        for _ in 0..MAX_CONNECTIONS - MAX_UNAUTHORIZED + 1 {
            let c = client(addr);
            let p = pending(&s);
            s.verdict(p.conn, true);
            open.push(c.join().unwrap().unwrap().0);
        }
        let idle: Vec<TcpStream> = (0..MAX_UNAUTHORIZED - 1).map(|_| TcpStream::connect(addr).unwrap()).collect();
        settle(&s, (MAX_CONNECTIONS, MAX_UNAUTHORIZED - 1));
        let mut t = TcpStream::connect(addr).unwrap();
        assert_eq!(read_all(&mut t), "HTTP/1.1 503 Service Unavailable\r\n\r\n");
        assert_eq!(rejected(&s), TOO_MANY);
        // Under the cap again, a valid client still gets through.
        drop(open.pop());
        assert!(matches!(next(&s), Event::Closed { .. }));
        let c = client(addr);
        let p = pending(&s);
        s.verdict(p.conn, true);
        c.join().unwrap().unwrap();
        drop(idle);
        drop(open);
    }

    #[test]
    fn connection_ids_are_never_reused() {
        let first = start_with(allow());
        let mut t = TcpStream::connect(first.addrs()[0]).unwrap();
        t.write_all(head("/", "python 2.24", "").as_bytes()).unwrap();
        let a = pending(&first).conn;
        drop(t);
        drop(first);
        // A new server (the API turned off and on) goes on from the last id.
        let second = start_with(allow());
        let mut t = TcpStream::connect(second.addrs()[0]).unwrap();
        t.write_all(head("/", "python 2.24", "").as_bytes()).unwrap();
        assert!(pending(&second).conn > a);
    }

    #[test]
    fn a_client_gone_before_its_verdict_frees_its_slot() {
        let s = start_with(allow());
        let mut t = TcpStream::connect(s.addrs()[0]).unwrap();
        t.write_all(head("/", "python 2.24", "").as_bytes()).unwrap();
        let p = pending(&s);
        settle(&s, (1, 1));
        drop(t);
        // The wait ends with the client, not with the verdict: the slot is free at once and
        // the UI hears the connection is gone.
        match next(&s) {
            Event::Closed { conn } => assert_eq!(conn, p.conn),
            e => panic!("{e:?}"),
        }
        settle(&s, (0, 0));
        // A late verdict for it does nothing.
        s.verdict(p.conn, true);
        quiet(&s);
    }

    #[test]
    fn pending_verdict_does_not_spin() {
        let s = start_with(allow());
        let mut t = TcpStream::connect(s.addrs()[0]).unwrap();
        t.write_all(head("/", "python 2.24", "").as_bytes()).unwrap();
        let p = pending(&s);
        // Fill the reader's queue while the verdict waits: the reader then waits for room.
        let mut flood = t.try_clone().unwrap();
        let writer = std::thread::spawn(move || {
            let junk = vec![0u8; 64 * 1024];
            while flood.write_all(&junk).is_ok() {}
        });
        std::thread::sleep(Duration::from_millis(500));
        let before = s.wakeups();
        std::thread::sleep(Duration::from_millis(200));
        let woke = s.wakeups() - before;
        assert!(woke < 10, "{woke} wake-ups in 200 ms");
        s.verdict(p.conn, false);
        drop(t);
        let _ = writer.join();
    }

    #[test]
    fn panicking_connection_frees_its_slot() {
        let cookie: CookieCheck = Arc::new(|c: &str| {
            assert!(c != "boom", "cookie check failed on purpose");
            c == "good"
        });
        let s = Server::start(0, allow(), cookie, Arc::new(|| {})).unwrap();
        let addr = s.addrs()[0];
        let mut t = TcpStream::connect(addr).unwrap();
        t.write_all(head("/", "python 2.24", "x-iterm2-cookie: boom\r\n").as_bytes()).unwrap();
        let _ = read_all(&mut t);
        settle(&s, (0, 0));
        assert_eq!(s.conns_len(), 0);
        let c = client(addr);
        let p = pending(&s);
        s.verdict(p.conn, true);
        c.join().unwrap().unwrap();
    }

    #[test]
    fn caps_hold_across_both_listeners() {
        let s = start_with(allow());
        let racers: Vec<_> = s
            .addrs()
            .into_iter()
            .map(|addr| std::thread::spawn(move || (0..3 * MAX_UNAUTHORIZED).filter_map(|_| TcpStream::connect(addr).ok()).collect::<Vec<_>>()))
            .collect();
        let held: Vec<Vec<TcpStream>> = racers.into_iter().map(|r| r.join().unwrap()).collect();
        settle(&s, (MAX_UNAUTHORIZED, MAX_UNAUTHORIZED));
        std::thread::sleep(Duration::from_millis(200));
        let (live, unauthorized) = s.peak();
        assert!(live <= MAX_CONNECTIONS && unauthorized <= MAX_UNAUTHORIZED, "peak {live}, {unauthorized}");
        drop(held);
        settle(&s, (0, 0));
    }

    #[test]
    fn v4_serves_alone_without_ipv6() {
        use crate::platform::net::{codes::{ACCESS_DENIED as WSAEACCES, ADDR_IN_USE as WSAEADDRINUSE, AF_UNSUPPORTED as WSAEAFNOSUPPORT}, v6_unavailable};
        let err = |c| std::io::Error::from_raw_os_error(c);
        assert!(v6_unavailable(&err(WSAEAFNOSUPPORT)));
        assert!(!v6_unavailable(&err(WSAEADDRINUSE)));
        assert!(!v6_unavailable(&err(WSAEACCES)));

        let listeners = bind_pair_with(0, &mut |_| Err(err(WSAEAFNOSUPPORT))).unwrap();
        let s = serve_on(listeners, allow(), Arc::new(|_: &str| false), Arc::new(|| {})).unwrap();
        let a = s.addrs();
        assert_eq!(a.len(), 1);
        assert!(a[0].is_ipv4() && a[0].ip().is_loopback());
        let c = client(a[0]);
        let p = pending(&s);
        s.verdict(p.conn, true);
        c.join().unwrap().unwrap();

        // A fixed port in use (or held exclusively) on V6 is fatal; port 0 retries both.
        assert!(bind_pair_with(0, &mut |_| Err(err(WSAEADDRINUSE))).is_err());
        for code in [WSAEADDRINUSE, WSAEACCES] {
            let mut tries = 0;
            let pair = bind_pair_with(0, &mut |addr| {
                tries += 1;
                if tries == 1 { Err(err(code)) } else { bind_exclusive(addr) }
            })
            .unwrap();
            assert_eq!(pair.len(), 2);
            assert_eq!(tries, 2);
        }
    }

    #[test]
    fn frames_arrive_whole_and_in_order() {
        let s = start_with(allow());
        let c = client(s.addrs()[1]);
        let p = pending(&s);
        s.verdict(p.conn, true);
        let (mut ws, _) = c.join().unwrap().unwrap();
        let big: Vec<u8> = (0..1 << 20).map(|i| i as u8).collect();
        ws.send(Message::binary(big.clone())).unwrap();
        for i in 0..500u32 {
            ws.send(Message::binary(i.to_le_bytes().to_vec())).unwrap();
        }
        match next(&s) {
            Event::Message { bytes, .. } => assert!(bytes == big),
            e => panic!("{e:?}"),
        }
        for i in 0..500u32 {
            match next(&s) {
                Event::Message { bytes, .. } => assert_eq!(bytes, i.to_le_bytes()),
                e => panic!("{e:?}"),
            }
        }

        // Frames larger than the socket takes at once go out as the client makes room.
        let frame = |k: u8| vec![k; MAX_MESSAGE / 2];
        for k in 1..=3 {
            s.send(p.conn, frame(k));
        }
        std::thread::sleep(Duration::from_millis(300));
        ws.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        for k in 1..=3 {
            match ws.read().unwrap() {
                Message::Binary(b) => assert!(b[..] == frame(k)[..], "frame {k}"),
                m => panic!("{m:?}"),
            }
        }
    }

    #[test]
    fn stop_cuts_off_a_client_that_never_reads() {
        let s = start_with(allow());
        let c = client(s.addrs()[0]);
        let p = pending(&s);
        s.verdict(p.conn, true);
        let (_ws, _) = c.join().unwrap().unwrap();
        // More than any socket buffer, less than the outbound cap: the writer blocks.
        s.send(p.conn, vec![0u8; MAX_MESSAGE]);
        s.send(p.conn, vec![0u8; MAX_MESSAGE / 2]);
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        s.stop();
        assert!(t.elapsed() < Duration::from_secs(5), "stop took {:?}", t.elapsed());
    }

    #[test]
    fn one_response_may_pass_the_cap() {
        // Notifications keep the cap; a response is counted apart, one at a time.
        assert!(refused(OUTBOUND_LIMIT, 0, 1, false));
        assert!(!refused(OUTBOUND_LIMIT - 1, 0, 1, false));
        assert!(!refused(0, 0, OUTBOUND_LIMIT + 1, true), "one answer larger than the cap is sent");
        assert!(!refused(OUTBOUND_LIMIT, 0, 10, true), "queued notifications do not refuse an answer");
        assert!(!refused(0, OUTBOUND_LIMIT + 1, 10, false), "a queued answer does not refuse a notification");
        assert!(refused(0, OUTBOUND_LIMIT, 1, true), "answers waiting together share the cap");
        assert!(!refused(0, 10, 10, true));

        // A reading client gets the whole answer, and a notification after it.
        let s = start_with(allow());
        let c = client(s.addrs()[0]);
        let p = pending(&s);
        s.verdict(p.conn, true);
        let (mut ws, _) = c.join().unwrap().unwrap();
        ws.set_config(|c| {
            c.max_message_size = None;
            c.max_frame_size = None;
        });
        ws.get_ref().set_read_timeout(Some(Duration::from_secs(30))).unwrap();
        s.respond(p.conn, vec![7u8; OUTBOUND_LIMIT + 1]);
        s.send(p.conn, vec![1, 2]);
        match ws.read() {
            Ok(Message::Binary(b)) => assert_eq!((b.len(), b[0]), (OUTBOUND_LIMIT + 1, 7)),
            m => panic!("{m:?}"),
        }
        match ws.read() {
            Ok(Message::Binary(b)) => assert_eq!(&b[..], &[1, 2]),
            m => panic!("{m:?}"),
        }
        assert_eq!(s.counts(), (1, 0), "still connected");
    }

    #[test]
    fn limits_close_the_connection() {
        let s = start_with(allow());
        let addr = s.addrs()[0];
        // A message over the cap ends the connection; nothing reaches the UI.
        let c = client(addr);
        let p = pending(&s);
        s.verdict(p.conn, true);
        let (mut ws, _) = c.join().unwrap().unwrap();
        let _ = ws.send(Message::binary(vec![0u8; MAX_MESSAGE + 1]));
        match next(&s) {
            Event::Closed { conn } => assert_eq!(conn, p.conn),
            e => panic!("{e:?}"),
        }

        // A client that stops reading while more than the outbound cap is queued is cut off.
        let c = client(addr);
        let p = pending(&s);
        s.verdict(p.conn, true);
        let (_ws, _) = c.join().unwrap().unwrap();
        for _ in 0..(OUTBOUND_LIMIT / MAX_MESSAGE) + 2 {
            s.send(p.conn, vec![0u8; MAX_MESSAGE]);
        }
        match next(&s) {
            Event::Closed { conn } => assert_eq!(conn, p.conn),
            e => panic!("{e:?}"),
        }
        settle(&s, (0, 0));
    }

    #[test]
    fn stop_drops_connections() {
        let s = start_with(allow());
        let addr = s.addrs()[0];
        let c = client(addr);
        let p = pending(&s);
        s.verdict(p.conn, true);
        let (mut ws, _) = c.join().unwrap().unwrap();
        ws.get_ref().set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        s.stop();
        match ws.read() {
            Ok(Message::Close(_)) | Err(tungstenite::Error::ConnectionClosed) | Err(tungstenite::Error::AlreadyClosed) => {}
            Err(tungstenite::Error::Io(e)) => assert!(!matches!(e.kind(), std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock), "{e}"),
            other => panic!("{other:?}"),
        }
        assert!(TcpStream::connect_timeout(&addr, Duration::from_secs(5)).is_err());
    }

    fn ws_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(if fin { 0x80 } else { 0x00 } | (opcode & 0x0f));
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        if payload.len() < 126 {
            out.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= u16::MAX as usize {
            out.push(0x80 | 126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        out.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            out.push(b ^ mask[i % 4]);
        }
        out
    }

    fn ws_frame_64bit(len64: u64, trailing: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0x82); // FIN=1, opcode=binary
        out.push(0x80 | 127); // MASK=1, 64-bit length
        out.extend_from_slice(&len64.to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(trailing);
        out
    }

    fn raw_upgrade(s: &Server) -> (TcpStream, u64) {
        let mut stream = TcpStream::connect(s.addrs()[0]).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.write_all(head("/", "python 2.24", "").as_bytes()).unwrap();
        let p = pending(s);
        s.verdict(p.conn, true);
        let mut resp = Vec::new();
        let mut byte = [0u8; 1];
        while !resp.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            resp.push(byte[0]);
        }
        assert!(String::from_utf8_lossy(&resp).starts_with("HTTP/1.1 101"), "{resp:?}");
        (stream, p.conn)
    }

    fn read_ws_frame(stream: &mut TcpStream) -> (bool, u8, Vec<u8>) {
        let mut hdr = [0u8; 2];
        stream.read_exact(&mut hdr).unwrap();
        let fin = (hdr[0] & 0x80) != 0;
        let opcode = hdr[0] & 0x0f;
        assert_eq!(hdr[1] & 0x80, 0, "server frames must be unmasked");
        let len = match hdr[1] & 0x7f {
            126 => {
                let mut b = [0u8; 2];
                stream.read_exact(&mut b).unwrap();
                u16::from_be_bytes(b) as usize
            }
            127 => {
                let mut b = [0u8; 8];
                stream.read_exact(&mut b).unwrap();
                u64::from_be_bytes(b) as usize
            }
            n => n as usize,
        };
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).unwrap();
        (fin, opcode, payload)
    }

    #[test]
    fn rejects_64bit_length_with_msb_set() {
        let s = start_with(allow());
        for bad_len in [0x8000_0000_0000_0000u64, 0x8000_0000_0000_0001u64, 0xffff_ffff_ffff_ffffu64] {
            let (mut stream, conn) = raw_upgrade(&s);
            stream.write_all(&ws_frame_64bit(bad_len, b"hello")).unwrap();
            match next(&s) {
                Event::Closed { conn: closed } => assert_eq!(closed, conn),
                other => panic!("expected Closed for MSB length 0x{bad_len:016x}, got {other:?}"),
            }
            // Connection closes without delivering a message; client sees close or EOF.
            let mut buf = [0u8; 64];
            let _ = stream.read(&mut buf);
        }
        settle(&s, (0, 0));
    }

    #[test]
    fn fragmented_binary_with_interleaved_ping() {
        let s = start_with(allow());
        let (mut stream, conn) = raw_upgrade(&s);
        stream.write_all(&ws_frame(false, 2, b"hello ")).unwrap();
        stream.write_all(&ws_frame(true, 9, b"ping1")).unwrap();
        let (fin, opcode, pong) = read_ws_frame(&mut stream);
        assert!(fin);
        assert_eq!(opcode, 10, "expected Pong");
        assert_eq!(pong, b"ping1");
        assert!(s.try_event().is_none(), "incomplete fragmented message must not emit yet");

        stream.write_all(&ws_frame(false, 0, b"world")).unwrap();
        stream.write_all(&ws_frame(true, 0, b"!")).unwrap();
        match next(&s) {
            Event::Message { conn: c, bytes } => {
                assert_eq!(c, conn);
                assert_eq!(bytes, b"hello world!");
            }
            other => panic!("expected assembled Message, got {other:?}"),
        }
        s.send(conn, vec![4, 5, 6]);
        let (fin, opcode, reply) = read_ws_frame(&mut stream);
        assert!(fin);
        assert_eq!(opcode, 2);
        assert_eq!(reply, [4, 5, 6]);
        stream.write_all(&ws_frame(true, 8, &[])).unwrap();
        match next(&s) {
            Event::Closed { conn: c } => assert_eq!(c, conn),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn rejects_oversized_fragmented_message() {
        let s = start_with(allow());
        let (mut stream, conn) = raw_upgrade(&s);
        let half = vec![0xabu8; MAX_MESSAGE / 2 + 1];
        stream.write_all(&ws_frame(false, 2, &half)).unwrap();
        // Server may close the socket mid-write once the second frame header exceeds MAX_MESSAGE.
        let _ = stream.write_all(&ws_frame(true, 0, &half));
        match next(&s) {
            Event::Closed { conn: c } => assert_eq!(c, conn),
            other => panic!("expected Closed for oversized fragmented message, got {other:?}"),
        }
        settle(&s, (0, 0));
    }

    /// A Python with the stock `iterm2` package: `target\\api-venv` when someone prepared it,
    /// else `py -3`. Nothing is ever installed or downloaded here.
    fn python_with_iterm2() -> Option<(std::path::PathBuf, Vec<&'static str>)> {
        let venv = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("api-venv").join("Scripts").join("python.exe");
        let candidates = [(venv, vec![]), (std::path::PathBuf::from("py"), vec!["-3"])];
        candidates.into_iter().find(|(exe, args)| {
            std::process::Command::new(exe)
                .args(args)
                .args(["-c", "import iterm2"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    /// The stock `iterm2` package, unmodified, connects on port 1912 with a session cookie and
    /// builds its App from Termurion's answers (the fixture model through `route` and `answer`).
    /// Run with `scripts/xt test --lib stock_iterm2 -- --ignored`.
    #[test]
    #[ignore]
    fn stock_iterm2_package_connects() {
        let Some((python, args)) = python_with_iterm2() else {
            eprintln!(
                "skipped: no Python with the iterm2 package. This test never installs anything; to run it, \
                 prepare target\\api-venv yourself (py -3 -m venv target\\api-venv, then its pip install iterm2 \"websockets<14\")."
            );
            return;
        };
        let jar = Arc::new(Mutex::new(crate::api_auth::Jar::default()));
        let cookie = jar.lock().unwrap().mint(crate::api_auth::CookieUse::Session);
        let check: CookieCheck = {
            let jar = jar.clone();
            Arc::new(move |c: &str| jar.lock().unwrap().consume(c))
        };
        let s = match Server::start(api_http::PORT, Arc::new(crate::platform::ipc::check_peer), check, Arc::new(|| {})) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("skipped: port {} is taken: {e}", api_http::PORT);
                return;
            }
        };
        let _td = TempDir::new("stock");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("stock_get_app.py");
        std::fs::write(&script, "import iterm2\n\nasync def main(connection):\n    print(len((await iterm2.async_get_app(connection)).windows))\n\niterm2.run_until_complete(main)\n").unwrap();
        /// The script's process, killed on every way out of the test (a failed assert included).
        struct Script(Option<std::process::Child>);
        impl Drop for Script {
            fn drop(&mut self) {
                if let Some(c) = self.0.as_mut() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
        let child = std::process::Command::new(&python)
            .args(&args)
            .arg(&script)
            .env("ITERM2_COOKIE", &cookie)
            .env_remove("ITERM2_KEY")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut script_process = Script(Some(child));
        let child = script_process.0.as_mut().unwrap();
        let model = crate::api_model::fixture();
        let mut subs = crate::api_dispatch::Subscriptions::default();
        let mut rejected = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(60);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                break;
            }
            match s.try_event() {
                Some(Event::Pending(p)) => {
                    assert!(p.upgrade.preauthorized, "the session cookie authorizes the package");
                    s.verdict(p.conn, true);
                }
                Some(Event::Message { conn, bytes }) => {
                    let Some(req) = crate::api_proto::decode(&bytes) else { continue };
                    let reply = match crate::api_dispatch::route(&mut subs, conn, req) {
                        crate::api_dispatch::Route::Reply(m) => m,
                        crate::api_dispatch::Route::App(req) => crate::api_model::answer(&req, &model).unwrap_or_else(|| crate::api_proto::malformed(&req)),
                    };
                    s.send(conn, crate::api_proto::encode(&reply));
                }
                Some(Event::Rejected { reason, .. }) => rejected.push(reason),
                Some(Event::Closed { .. }) => {}
                None => std::thread::sleep(Duration::from_millis(5)),
            }
        }
        let out = script_process.0.take().unwrap().wait_with_output().unwrap();
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(stdout.trim(), "2", "stderr: {stderr}\nrefusals: {rejected:?}");
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_upgrades_and_carries_frames() {
        use std::os::unix::fs::MetadataExt;
        let td = TempDir::new("api-unix");
        let priv_dir = td.path().join("app").join("priv");
        let sock = priv_dir.join("api.sock");
        let s = Server::start_with_unix(0, Some(sock.clone()), allow(), Arc::new(|c: &str| c == "good"), Arc::new(|| {})).unwrap();
        assert_eq!(s.unix_path(), Some(sock.as_path()));
        assert_eq!(std::fs::symlink_metadata(&priv_dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(std::fs::symlink_metadata(&sock).unwrap().mode() & 0o777, 0o600);

        let sock_c = sock.clone();
        let client_t = std::thread::spawn(move || {
            let mut c = crate::api_client::Client::connect_unix(&sock_c, Some("good"), None, "demo.py", Duration::from_secs(5))?;
            use crate::cc_status::Api;
            c.invoke("42", "iterm2.set_status(status: \"idle\")")
        });

        let p = pending(&s);
        assert_eq!(p.peer_pid, std::process::id());
        assert!(p.upgrade.preauthorized);
        s.verdict(p.conn, true);

        match next(&s) {
            Event::Message { conn, bytes } => {
                let req = crate::api_proto::decode(&bytes).unwrap();
                let m = crate::api_proto::pb::ServerOriginatedMessage {
                    id: req.id,
                    submessage: Some(crate::api_proto::pb::server_originated_message::Submessage::InvokeFunctionResponse(
                        crate::api_proto::pb::InvokeFunctionResponse {
                            disposition: Some(crate::api_proto::pb::invoke_function_response::Disposition::Success(
                                crate::api_proto::pb::invoke_function_response::Success { json_result: Some("{\"ok\":true}".into()) },
                            )),
                        },
                    )),
                };
                s.respond(conn, crate::api_proto::encode(&m));
            }
            e => panic!("expected Message, got {e:?}"),
        }

        let res = client_t.join().unwrap().unwrap();
        assert_eq!(res, serde_json::json!({"ok": true}));

        s.stop();
        assert!(!sock.exists(), "clean stop removes the Unix socket");
    }

    /// The accept loop never ends for an error and never spins: out of descriptors it waits 100 ms,
    /// doubling to 1 s, and once descriptors are back the next connection is served (iTerm2 76bd5c9f8).
    #[test]
    fn the_server_accepts_after_fd_exhaustion() {
        let stop = AtomicBool::new(false);
        let exhausted = || std::io::Error::from_raw_os_error(24);
        let mut script: VecDeque<std::io::Result<u32>> = VecDeque::from([
            Err(exhausted()),
            Err(exhausted()),
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionAborted)),
            Err(exhausted()),
            Err(exhausted()),
            Ok(7),
            Err(std::io::Error::from(std::io::ErrorKind::WouldBlock)),
            Err(exhausted()),
            Ok(8),
        ]);
        let (mut slept, mut served) = (Vec::new(), Vec::new());
        accept_until_stopped(
            &stop,
            &mut || {
                script.pop_front().unwrap_or_else(|| {
                    stop.store(true, Ordering::SeqCst);
                    Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
                })
            },
            &mut |d| slept.push(d),
            &mut |c| served.push(c),
        );
        // Both connections were served, the second after more exhaustion than the first.
        assert_eq!(served, [7, 8]);
        // No wait is ever zero, so a failing accept cannot spin, and none is over the poll step.
        assert!(slept.iter().all(|d| !d.is_zero() && *d <= POLL), "{slept:?}");
        // 100 + 200, the abort free, 400 + 800 (the doubling went on past it); the connection (7)
        // starts it over, so the poll step for nothing waiting (50) and a fresh 100. The last empty
        // accept stops the loop, which does not wait first.
        let total: Duration = slept.iter().sum();
        assert_eq!(total, Duration::from_millis(100 + 200 + 400 + 800 + 50 + 100));
    }

    #[test]
    fn accept_errors_back_off_and_reset() {
        use std::io::ErrorKind;
        let mut s = AcceptState::default();
        let exhausted = || std::io::Error::from_raw_os_error(24);
        let waits: Vec<Next> = (0..6).map(|_| s.failed(exhausted())).collect();
        let ms = [100, 200, 400, 800, 1000, 1000].map(|m| Next::Wait(Duration::from_millis(m)));
        assert_eq!(waits, ms, "doubling to a second, then level");
        // A connection that was aborted before it was taken, or a signal, costs nothing and keeps the wait.
        assert_eq!(s.failed(std::io::Error::from(ErrorKind::ConnectionAborted)), Next::Again);
        assert_eq!(s.failed(std::io::Error::from(ErrorKind::Interrupted)), Next::Again);
        assert_eq!(s.failed(exhausted()), Next::Wait(Duration::from_secs(1)));
        // Nothing waiting is the poll step and does not count as a failure.
        assert_eq!(s.failed(std::io::Error::from(ErrorKind::WouldBlock)), Next::Wait(POLL));
        // Working again starts the next failure over at 100 ms.
        s.accepted();
        assert_eq!(s.failed(exhausted()), Next::Wait(Duration::from_millis(100)));
    }

    #[test]
    fn suite_server_binds_ephemeral_port_and_cleans_port_file() {
        let _g = crate::suite::SuiteGuard::new(Some("api-srv-test"));
        let dir = crate::platform::paths::local_dir();
        let port_path = dir.join(crate::suite::API_PORT_FILE);
        let s = Server::start_suite_aware(allow(), Arc::new(|_: &str| false), Arc::new(|| {})).unwrap();
        let bound = s.port();
        assert!(bound > 0);
        assert_ne!(bound, crate::api_http::PORT);
        let recorded = std::fs::read_to_string(&port_path).unwrap();
        assert_eq!(recorded, format!("{bound}\n"));
        assert_eq!(crate::api_client::resolve_suite_port().unwrap(), bound);
        s.stop();
        assert!(!port_path.exists(), "stop removes suite api-port file");
    }

    #[test]
    fn dropping_old_server_preserves_newer_port_file() {
        let _g = crate::suite::SuiteGuard::new(Some("api-srv-race"));
        let dir = crate::platform::paths::local_dir();
        let port_path = dir.join(crate::suite::API_PORT_FILE);
        let s1 = Server::start_suite_aware(allow(), Arc::new(|_: &str| false), Arc::new(|| {})).unwrap();
        let p1 = s1.port();
        let newer_port = p1.saturating_add(1).max(1);
        write_port_file(&dir, newer_port).unwrap();
        s1.stop();
        assert!(port_path.exists(), "old server drop must not delete newer api-port file");
        assert_eq!(std::fs::read_to_string(&port_path).unwrap(), format!("{newer_port}\n"));
        let _ = std::fs::remove_file(&port_path);
    }
}
