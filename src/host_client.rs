//! Termurion's side of the session host: one connection, and a `HostedPty` per session with the
//! same methods as `Pty`, so a pane runs its shell in the host or in Termurion alike.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use crate::lock_check::{CheckedGuard, CheckedMutex};
use crate::host_proto::{ACK_EVERY, DIRECT_VERSION, Decoder, FLOW_VERSION, Live, MIN_VERSION, Msg, VERSION, encode};
use crate::platform::pty::{Notify, Read};
use crate::ssh_transport::Transport;
use crate::platform::ipc::Pipe;

/// What the host said at the handshake.
#[derive(Clone, Debug)]
pub struct Welcome {
    /// The protocol version both ends speak.
    pub version: u32,
    pub instance: String,
    pub host_pid: u32,
    pub sessions: Vec<Live>,
}

/// Why Termurion could not use the host.
#[derive(Debug)]
pub enum HostError {
    /// Another Termurion is attached: this one is a second copy.
    Busy(String),
    Failed(String),
    /// A host listens but never answers (stuck, or left over): with its process id when known.
    Unresponsive(String, Option<u32>),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            HostError::Busy(s) | HostError::Failed(s) | HostError::Unresponsive(s, _) => f.write_str(s),
        }
    }
}

impl From<String> for HostError {
    fn from(s: String) -> HostError {
        HostError::Failed(s)
    }
}

/// `Client::launch_transport`'s answer when the host speaks a protocol older than
/// `ssh_transport::HOST_VERSION`.
pub const HOST_TOO_OLD: &str = "the session host is too old for this transport";

/// Whether Termurion can read a session's pty itself on this OS.
pub const DIRECT_READ: bool = cfg!(unix);

/// How long a launch or an attach waits for the host's answer.
const REPLY_WAIT: Duration = Duration::from_secs(10);

/// Who reads a session's pty.
#[derive(Default)]
enum Source {
    /// The host, which relays the output.
    #[default]
    Relay,
    /// `Direct` went out: typing waits here until the host answers, so none can pass it.
    Asked(Vec<Vec<u8>>),
    /// Termurion, on the fd the host handed over.
    #[cfg(unix)]
    Reading(crate::platform::pty::Direct),
    /// `stop_direct` ended Termurion's reads; `Released` is still to go.
    #[cfg(unix)]
    Stopped,
}

/// One session's incoming side, filled by the reader thread.
#[derive(Default)]
struct Incoming {
    /// Chunks to give out, each with how many of its bytes count toward the host's offsets
    /// (none for what Termurion read itself).
    queue: VecDeque<(Vec<u8>, u64)>,
    /// The output offset after the last byte queued.
    end: u64,
    /// The output offset after the last byte `try_read` gave out.
    taken: u64,
    /// The offset last sent to the host in `Consumed`.
    acked: u64,
    exited: Option<u32>,
    /// When `Exited` came, and `direct_read` then: a background writer that outlives the shell
    /// holds a direct read unsettled, so the end waits no longer than the host's would.
    exit_at: Option<(std::time::Instant, u64)>,
    /// Bytes Termurion read from the pty itself.
    direct_read: u64,
    host_pending: u64,
    /// The connection to the host is gone.
    lost: bool,
    notify: Option<Notify>,
    /// The host's last word on its console: at a password prompt (debounced).
    password_input: bool,
    source: Source,
    /// Undo Close paused the pane: a direct read starts paused.
    paused: bool,
    /// A `HostedReader` reads for the parse thread: the pane's own `try_read` reads nothing.
    lent: bool,
}

/// Held while it wakes the pane (`wake`), so it is checked: `lock_order::HOST_SLOT`.
type Slot = Arc<CheckedMutex<Incoming>>;

struct Inner {
    pipe: Arc<Pipe>,
    out: mpsc::Sender<Vec<u8>>,
    /// Bytes handed to the writer thread and not yet written to the pipe.
    queued: Arc<AtomicUsize>,
    sessions: Mutex<HashMap<u64, Slot>>,
    launches: Mutex<HashMap<u64, (mpsc::Sender<Result<(u64, u32), String>>, Notify)>>,
    attaches: Mutex<HashMap<u64, mpsc::Sender<(u64, bool)>>>,
    next_tag: AtomicUsize,
    lost: AtomicBool,
    /// The protocol version agreed at the handshake (version 2 reads password prompts).
    version: std::sync::atomic::AtomicU32,
    /// The last `WatchPrompts` sent: None before any.
    watching: Mutex<Option<Option<u32>>>,
    /// `ReadSessionOutputInApp`, read at each launch and attach.
    direct: AtomicBool,
    /// `close` began: a pty handed over now goes straight back.
    closing: AtomicBool,
}

#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

pub struct HostedPty {
    inner: Arc<Inner>,
    id: u64,
    pid: u32,
    slot: Slot,
    detached: bool,
}

/// Tells the host this is a quit, then writes out: a process that dies during the write-out has
/// still quit on purpose.
pub fn after_goodbye<R>(host: Option<Client>, write_out: impl FnOnce() -> R) -> R {
    if let Some(host) = &host {
        host.goodbye();
    }
    write_out()
}

/// How long a signal's quit waits for the app thread to start on it (a dialog is up, the event
/// loop is stuck).
pub const SIGNAL_ACK_LIMIT: Duration = Duration::from_secs(5);

/// How long the started write-out may take. Inside the grace a system shutdown gives a process.
pub const SIGNAL_WRITE_LIMIT: Duration = Duration::from_secs(20);

/// What the app thread tells a signal's thread about its quit.
#[derive(Clone, Default)]
pub struct QuitProgress {
    pub started: Arc<AtomicBool>,
    pub done: Arc<AtomicBool>,
}

/// A signal asked Termurion to end. `post` hands the app thread the flags it sets as it quits, as
/// the Quit command does. An app that has not started after `ack`, or not finished `write` after
/// it started, still leaves the host as the settings say: `keep_jobs` is what the app last
/// published.
pub fn signal_quit(post: impl FnOnce(QuitProgress), ack: Duration, write: Duration, host: Option<&Client>, keep_jobs: &AtomicBool) {
    let progress = QuitProgress::default();
    let (started, done) = (progress.started.clone(), progress.done.clone());
    post(progress);
    if set_within(&started, ack) && set_within(&done, write) {
        return;
    }
    if let Some(host) = host {
        if !keep_jobs.load(Ordering::Acquire) {
            host.kill_all();
        }
        host.farewell(Duration::from_secs(1));
    }
}

/// Waits until `flag` is set, at most `limit`; true when it was.
fn set_within(flag: &AtomicBool, limit: Duration) -> bool {
    let end = std::time::Instant::now() + limit;
    while !flag.load(Ordering::Acquire) {
        if std::time::Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

/// Waits until nothing is queued for the host, at most `wait`; true when it is empty.
fn wait_drained(queued: &AtomicUsize, wait: Duration) -> bool {
    let end = std::time::Instant::now() + wait;
    while queued.load(Ordering::Relaxed) > 0 {
        if std::time::Instant::now() >= end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

impl Inner {
    fn send(&self, m: &Msg) -> Result<(), String> {
        if self.lost.load(Ordering::Acquire) {
            return Err("the session host went away".into());
        }
        let f = encode(m);
        self.queued.fetch_add(f.len(), Ordering::Relaxed);
        self.out.send(f).map_err(|_| "the session host went away".to_string())
    }

    /// Every session's slot, copied out: the map is unlocked before any slot is taken, and a wake
    /// may reach code that looks a session up.
    fn slots(&self) -> Vec<Slot> {
        self.sessions.lock().unwrap().values().cloned().collect()
    }

    fn slot(&self, id: u64) -> Option<Slot> {
        self.sessions.lock().unwrap().get(&id).cloned()
    }

    fn direct_allowed(&self) -> bool {
        DIRECT_READ && self.direct.load(Ordering::Acquire) && self.version.load(Ordering::Acquire) >= DIRECT_VERSION
    }

    /// Typing held while `Direct` was in flight goes to the host after all.
    fn send_held(&self, id: u64, held: Vec<Vec<u8>>) {
        for bytes in held {
            let _ = self.send(&Msg::Write { id, bytes });
        }
    }

    /// The handover is off: the session stays on the relay, its held typing goes through the
    /// host, and the pane is woken, since an exit that came meanwhile shows only now
    /// (`exit_of` holds it while `Direct` is in flight).
    fn stay_relayed(&self, id: u64, s: &mut Incoming, held: Vec<Vec<u8>>) {
        s.source = Source::Relay;
        self.send_held(id, held);
        wake(s);
    }
}

fn wake(slot: &Incoming) {
    if let Some(n) = &slot.notify {
        n();
    }
}

/// Reads the host's messages until the connection ends, then marks every session lost.
fn read_loop(inner: Arc<Inner>, welcome: mpsc::Sender<Result<Welcome, HostError>>) {
    let mut welcome = Some(welcome);
    let mut d = Decoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    let mut fds = Fds::default();
    'read: loop {
        #[cfg(unix)]
        let n = inner.pipe.read_with_fds(&mut buf, &mut fds.got);
        #[cfg(not(unix))]
        let n = inner.pipe.read(&mut buf);
        let Ok(n) = n else { break };
        if n == 0 {
            break;
        }
        if !fds.arrived(n) {
            crate::rlog!("session host: too many fds waiting for a Handover; the connection is dropped");
            break;
        }
        d.push(&buf[..n]);
        loop {
            // Where this frame starts in the stream (a Handover's fd is matched by it).
            #[cfg_attr(not(unix), allow(unused_variables))]
            let start = fds.pos - d.buffered() as u64;
            let Some(m) = d.next() else { break };
            let Ok(m) = m else { break 'read };
            match m {
                #[cfg(unix)]
                Msg::Handover { id, offset } => handover(&inner, id, offset, fds.take(start)),
                m => dispatch(&inner, m, &mut welcome),
            }
            fds.passed(fds.pos - d.buffered() as u64);
        }
    }
    inner.lost.store(true, Ordering::Release);
    crate::rlog!("session host connection lost");
    inner.launches.lock().unwrap().clear();
    inner.attaches.lock().unwrap().clear();
    // Every handed over pty is let go at once: the host reads it again (or takes it down with
    // it), and must never share it with a reader here.
    let mut dropped = Vec::new();
    for slot in inner.slots() {
        let mut s = slot.lock().unwrap();
        s.lost = true;
        dropped.push(std::mem::take(&mut s.source));
        wake(&s);
    }
    drop(dropped);
    drop(fds);
    inner.pipe.shutdown();
}

/// Most fds that may wait for their Handover (one per frame the host has yet to finish sending).
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_QUEUED_FDS: usize = 32;

/// The fds that came with the host's bytes, each with the stream range of the read it came
/// in. A Handover's fd rides on its frame's first byte, but one read can also hold the tail of
/// the frame before it, so an fd belongs to the Handover whose first byte its read holds.
#[derive(Default)]
struct Fds {
    /// Bytes read so far.
    pos: u64,
    #[cfg(unix)]
    got: VecDeque<std::os::fd::OwnedFd>,
    #[cfg(unix)]
    queue: VecDeque<(std::os::fd::OwnedFd, u64, u64)>,
}

impl Fds {
    /// A read of `n` bytes ended (its fds are in `got`). False when more than `MAX_QUEUED_FDS` now
    /// wait for a Handover: no host sends that many, so the connection is dropped (the queue closes).
    fn arrived(&mut self, n: usize) -> bool {
        #[cfg(unix)]
        for fd in self.got.drain(..) {
            self.queue.push_back((fd, self.pos, self.pos + n as u64));
        }
        self.pos += n as u64;
        #[cfg(unix)]
        return self.queue.len() <= MAX_QUEUED_FDS;
        #[cfg(not(unix))]
        true
    }

    /// The fd of a Handover whose frame starts at stream offset `start`.
    #[cfg(unix)]
    fn take(&mut self, start: u64) -> Option<std::os::fd::OwnedFd> {
        self.passed(start);
        let &(_, from, _) = self.queue.front()?;
        (from <= start).then(|| self.queue.pop_front().unwrap().0)
    }

    /// Every frame up to `end` was handled: an fd whose read lies wholly before it came with
    /// no Handover, and closes.
    fn passed(&mut self, _end: u64) {
        #[cfg(unix)]
        while self.queue.front().is_some_and(|&(_, _, to)| to <= _end) {
            self.queue.pop_front();
            crate::rlog!("session host: an fd came with a message that carries none; closed");
        }
    }
}

/// `Handover`: the host parked its reader and sent the pty. Termurion reads it from here on,
/// or, when it cannot, lets it go (`Released`) and stays on the relay.
#[cfg(unix)]
fn handover(inner: &Inner, id: u64, offset: u64, fd: Option<std::os::fd::OwnedFd>) {
    let released = || {
        let _ = inner.send(&Msg::Released { id });
    };
    let Some(slot) = inner.slot(id) else {
        drop(fd);
        released();
        return;
    };
    let mut s = slot.lock().unwrap();
    let held = match std::mem::take(&mut s.source) {
        Source::Asked(held) => held,
        // A quit gave up waiting (`end_handovers`): the session stays on the relay.
        Source::Relay if inner.closing.load(Ordering::Acquire) => {
            drop(fd);
            crate::rlog!("session {}: a pty came after Termurion began to leave; let go", id);
            released();
            return;
        }
        other => {
            s.source = other;
            drop(fd);
            crate::rlog!("session {}: a pty came that nobody asked for; let go", id);
            released();
            return;
        }
    };
    let why = match fd {
        _ if inner.closing.load(Ordering::Acquire) => Err("Termurion is leaving the host".to_string()),
        None => Err("no fd came with it".to_string()),
        // Every relayed byte before it must be here, or bytes would be lost or doubled.
        Some(_) if s.end != offset => Err(format!("the output here ends at {}, the host's at {offset}", s.end)),
        Some(fd) => crate::platform::pty::read_direct(fd, s.notify.clone().unwrap_or_else(|| Arc::new(|| {})), s.paused),
    };
    match why {
        Ok(d) => {
            for bytes in held {
                if let Err(e) = d.write(&bytes) {
                    crate::rlog!("session {}: typing lost at the handover: {}", id, crate::dlog::name(&e));
                }
            }
            s.source = Source::Reading(d);
            wake(&s);
        }
        Err(e) => {
            crate::rlog!("session {}: the handover failed, output stays relayed: {}", id, crate::dlog::name(&e));
            released();
            inner.stay_relayed(id, &mut s, held);
        }
    }
}

fn dispatch(inner: &Inner, m: Msg, welcome: &mut Option<mpsc::Sender<Result<Welcome, HostError>>>) {
    match m {
        Msg::Welcome { version, instance, host_pid, sessions } => {
            inner.version.store(version, Ordering::Release);
            if let Some(w) = welcome.take() {
                let _ = w.send(Ok(Welcome { version, instance, host_pid, sessions }));
            }
        }
        Msg::PasswordInput { id, on } => {
            if let Some(slot) = inner.slot(id) {
                let mut s = slot.lock().unwrap();
                if s.password_input != on {
                    s.password_input = on;
                    wake(&s);
                }
            }
        }
        Msg::Refused { busy, reason } => {
            if let Some(w) = welcome.take() {
                let text = format!("the session host refused Termurion: {reason}");
                let _ = w.send(Err(if busy { HostError::Busy(text) } else { HostError::Failed(text) }));
            }
        }
        Msg::Launched { tag, id, pid } => {
            let waiting = inner.launches.lock().unwrap().remove(&tag);
            match waiting {
                Some((tx, notify)) => {
                    inner.sessions.lock().unwrap().insert(id, Arc::new(CheckedMutex::new(crate::lock_order::HOST_SLOT, Incoming { notify: Some(notify), ..Default::default() })));
                    let _ = tx.send(Ok((id, pid)));
                }
                // Nobody waits for it any more (the launch timed out): no shell runs unseen.
                None => {
                    let _ = inner.send(&Msg::Kill { id });
                }
            }
        }
        Msg::LaunchFailed { tag, error } => {
            if let Some((tx, _)) = inner.launches.lock().unwrap().remove(&tag) {
                let _ = tx.send(Err(error));
            }
        }
        Msg::Attached { id, from, dropped } => {
            if let Some(slot) = inner.slot(id) {
                let mut s = slot.lock().unwrap();
                (s.end, s.taken, s.acked) = (from, from, from);
            }
            if let Some(tx) = inner.attaches.lock().unwrap().remove(&id) {
                let _ = tx.send((from, dropped));
            }
        }
        Msg::Output { id, offset, mut bytes } => {
            if let Some(slot) = inner.slot(id) {
                let mut s = slot.lock().unwrap();
                let end = offset + bytes.len() as u64;
                // Bytes already here (a replay overlapping live output) are not taken twice.
                if end > s.end {
                    let skip = s.end.saturating_sub(offset) as usize;
                    // Live output has nothing to skip: the message's bytes are queued as they are.
                    if skip > 0 {
                        bytes.drain(..skip);
                    }
                    let n = bytes.len() as u64;
                    s.queue.push_back((bytes, n));
                    s.end = end;
                    wake(&s);
                }
            }
        }
        Msg::Pending { id, bytes } => {
            if let Some(slot) = inner.slot(id) {
                slot.lock().unwrap().host_pending = bytes;
            }
        }
        Msg::Exited { id, code } => {
            if let Some(slot) = inner.slot(id) {
                let mut s = slot.lock().unwrap();
                s.exited = Some(code);
                let read = s.direct_read;
                s.exit_at.get_or_insert((std::time::Instant::now(), read));
                wake(&s);
            }
            // An attach to a session the host no longer has ends here.
            if let Some(tx) = inner.attaches.lock().unwrap().remove(&id) {
                let _ = tx.send((0, false));
            }
        }
        Msg::HandoverFailed { id, reason } => {
            crate::rlog!("session {}: the host kept the pty, output stays relayed: {}", id, crate::dlog::name(&reason));
            if let Some(slot) = inner.slot(id) {
                let mut s = slot.lock().unwrap();
                match std::mem::take(&mut s.source) {
                    Source::Asked(held) => inner.stay_relayed(id, &mut s, held),
                    other => s.source = other,
                }
            }
        }
        // No pty is handed over on this OS: give it straight back.
        #[cfg(not(unix))]
        Msg::Handover { id, .. } => {
            crate::rlog!("session {}: a handover came where none is read; let go", id);
            let _ = inner.send(&Msg::Released { id });
        }
        _ => {}
    }
}

impl Client {
    /// Connects to the host at `pipe` and says hello. None when no host listens there. The
    /// host must run as this user.
    pub fn connect(pipe: &str, wait: Duration) -> Result<Option<(Client, Welcome)>, HostError> {
        Client::connect_replying(pipe, wait, wait.max(REPLY_WAIT))
    }

    /// `connect`, waiting `reply` for the host's answer to hello.
    fn connect_replying(pipe: &str, wait: Duration, reply: Duration) -> Result<Option<(Client, Welcome)>, HostError> {
        let mut version = VERSION;
        loop {
            match Client::connect_as(pipe, wait, reply, version) {
                // A host from an older Termurion refuses this version (and says so, not busy): try
                // the next lower one on a new connection, so a version 2 host keeps password
                // prompts and signals. Only a version 3 host gives new sessions their environment;
                // a version 1 host's password prompts read as unknown.
                Err(HostError::Failed(_)) if version > MIN_VERSION => version -= 1,
                other => return other,
            }
        }
    }

    fn connect_as(pipe: &str, wait: Duration, reply: Duration, version: u32) -> Result<Option<(Client, Welcome)>, HostError> {
        let found = crate::platform::ipc::connect(pipe, wait).map_err(|e| if e.ends_with(" is busy") { HostError::Unresponsive(e, None) } else { HostError::Failed(e) })?;
        let Some(p) = found else { return Ok(None) };
        p.server_is_this_user()?;
        let host_pid = p.server_pid().ok();
        let pipe = Arc::new(p);
        let (out, frames) = mpsc::channel::<Vec<u8>>();
        let queued = Arc::new(AtomicUsize::new(0));
        let (writer, left) = (pipe.clone(), queued.clone());
        std::thread::spawn(move || {
            for f in frames {
                let r = writer.write_all(&f);
                left.fetch_sub(f.len(), Ordering::Relaxed);
                if r.is_err() {
                    writer.shutdown();
                    break;
                }
            }
        });
        let inner = Arc::new(Inner {
            pipe,
            out,
            queued,
            sessions: Mutex::new(HashMap::new()),
            launches: Mutex::new(HashMap::new()),
            attaches: Mutex::new(HashMap::new()),
            next_tag: AtomicUsize::new(1),
            lost: AtomicBool::new(false),
            version: std::sync::atomic::AtomicU32::new(version),
            watching: Mutex::new(None),
            direct: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::channel();
        let reader = inner.clone();
        std::thread::spawn(move || read_loop(reader, tx));
        let client = Client { inner };
        client.inner.send(&Msg::Hello { version })?;
        match rx.recv_timeout(reply) {
            Ok(Ok(w)) => {
                crate::rlog!("session host connected, protocol {}", version);
                if version < FLOW_VERSION {
                    crate::rlog!("session host speaks protocol {}: hosted output has no flow control", version);
                }
                Ok(Some((client, w)))
            }
            Ok(Err(e)) => {
                client.close();
                Err(e)
            }
            Err(_) => {
                client.close();
                Err(HostError::Unresponsive("the session host did not answer".into(), host_pid))
            }
        }
    }

    /// Starts a session in the host. `env` goes over the host's environment; a host older than
    /// version 3 ignores it (the field was always on the wire).
    pub fn launch(&self, cmdline: &str, cwd: Option<&Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<HostedPty, String> {
        self.launch_transport(Transport::Conpty, cmdline, cwd, env, cols, rows, notify)
    }

    /// `launch` on transport `t`: Conpty sends `Launch`, any other `LaunchWith`, which only a
    /// host speaking `ssh_transport::HOST_VERSION` or later understands; an older one gives
    /// `Err(HOST_TOO_OLD)` and is sent nothing.
    #[allow(clippy::too_many_arguments)]
    pub fn launch_transport(&self, t: Transport, cmdline: &str, cwd: Option<&Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<HostedPty, String> {
        if t != Transport::Conpty && self.inner.version.load(Ordering::Acquire) < crate::ssh_transport::HOST_VERSION {
            return Err(HOST_TOO_OLD.into());
        }
        let tag = self.inner.next_tag.fetch_add(1, Ordering::Relaxed) as u64;
        let (tx, rx) = mpsc::channel();
        self.inner.launches.lock().unwrap().insert(tag, (tx, notify));
        let cwd = cwd.map(|d| d.display().to_string()).unwrap_or_default();
        let (cmdline, env) = (cmdline.to_string(), env.to_vec());
        let m = match t {
            Transport::Conpty => Msg::Launch { tag, cmdline, cwd, env, cols, rows },
            _ => Msg::LaunchWith { tag, cmdline, cwd, env, cols, rows, transport: crate::ssh_transport::wire(t) },
        };
        if let Err(e) = self.inner.send(&m) {
            self.inner.launches.lock().unwrap().remove(&tag);
            return Err(e);
        }
        match rx.recv_timeout(REPLY_WAIT) {
            Ok(Ok((id, pid))) => {
                let slot = self.inner.slot(id).ok_or("the session host lost the new session")?;
                let pty = HostedPty { inner: self.inner.clone(), id, pid, slot, detached: false };
                // A pipes session has no pty to hand over.
                if t != Transport::Pipes {
                    pty.ask_direct();
                }
                Ok(pty)
            }
            Ok(Err(e)) => Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.inner.launches.lock().unwrap().remove(&tag);
                Err("the session host did not start the shell in time".into())
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err("the session host went away".into()),
        }
    }

    /// Takes over a running session: its output from `since` on. Returns the pty, the offset
    /// the output starts at, and whether bytes before it were dropped.
    pub fn attach(&self, id: u64, pid: u32, since: u64, notify: Notify) -> Result<(HostedPty, u64, bool), String> {
        self.attach_within(id, pid, since, notify, REPLY_WAIT)
    }

    fn attach_within(&self, id: u64, pid: u32, since: u64, notify: Notify, wait: Duration) -> Result<(HostedPty, u64, bool), String> {
        let slot: Slot = Arc::new(CheckedMutex::new(crate::lock_order::HOST_SLOT, Incoming { notify: Some(notify), end: since, taken: since, acked: since, ..Default::default() }));
        self.inner.sessions.lock().unwrap().insert(id, slot.clone());
        let (tx, rx) = mpsc::channel();
        self.inner.attaches.lock().unwrap().insert(id, tx);
        let pty = HostedPty { inner: self.inner.clone(), id, pid, slot, detached: false };
        self.inner.send(&Msg::Attach { id, since })?;
        match rx.recv_timeout(wait) {
            Ok((from, dropped)) => {
                pty.ask_direct();
                Ok((pty, from, dropped))
            }
            Err(_) => {
                // The shell keeps running in the host (a later launch adopts it). A late attach
                // there would hold it at the window with nobody here to ack: say so.
                self.inner.attaches.lock().unwrap().remove(&id);
                if self.inner.version.load(Ordering::Acquire) >= FLOW_VERSION {
                    let _ = self.inner.send(&Msg::Detach { id });
                }
                let mut pty = pty;
                pty.detach();
                Err("the session host did not hand over the session".into())
            }
        }
    }

    /// Asks the host to read its sessions' consoles for password prompts with this debounce
    /// (seconds), or to stop (None). Sent when it changes, and only to a version 2 host; a
    /// change clears every session's prompt state until the host reads again.
    pub fn watch_prompts(&self, debounce: Option<f64>) {
        if self.inner.version.load(Ordering::Acquire) < 2 {
            return;
        }
        let ms = debounce.map(|d| (d.max(0.0) * 1000.0).round().min(u32::MAX as f64) as u32);
        let mut last = self.inner.watching.lock().unwrap();
        if *last != Some(ms) && self.inner.send(&Msg::WatchPrompts { debounce_ms: ms }).is_ok() {
            *last = Some(ms);
            // The host starts its readings over: what it said before no longer holds (it
            // also says so for each session that was on, and an older host would not).
            for slot in self.inner.slots() {
                let mut s = slot.lock().unwrap();
                if s.password_input {
                    s.password_input = false;
                    wake(&s);
                }
            }
        }
    }

    /// An ended session nobody claimed: the host drops it.
    pub fn forget(&self, id: u64) {
        let _ = self.inner.send(&Msg::Forget { id });
    }

    /// Quit: the host ends every session.
    pub fn kill_all(&self) {
        let _ = self.inner.send(&Msg::KillAll);
    }

    /// The host went away (it crashed or was ended).
    pub fn is_lost(&self) -> bool {
        self.inner.lost.load(Ordering::Acquire)
    }

    /// `ReadSessionOutputInApp`: whether the sessions launched or attached from now on are
    /// read here (`direct_allowed`).
    pub fn set_direct(&self, on: bool) {
        self.inner.direct.store(on, Ordering::Release);
    }

    /// The switch is on, this OS reads ptys itself, and the host speaks `DIRECT_VERSION`.
    pub fn direct_allowed(&self) -> bool {
        self.inner.direct_allowed()
    }

    /// A quit begins: no pty is handed over from now on. Typing held for a handover in flight
    /// goes to the host now, in order after its `Direct`, and that session stays on the relay
    /// (a late Handover is let go), so nothing it reads is lost with Termurion.
    pub fn end_handovers(&self) {
        self.inner.closing.store(true, Ordering::Release);
        let slots: Vec<(u64, Slot)> = self.inner.sessions.lock().unwrap().iter().map(|(id, s)| (*id, s.clone())).collect();
        for (id, slot) in slots {
            let mut s = slot.lock().unwrap();
            if matches!(s.source, Source::Asked(_))
                && let Source::Asked(held) = std::mem::take(&mut s.source)
            {
                self.inner.stay_relayed(id, &mut s, held);
            }
        }
    }

    /// This client is ending on purpose, so the host must not take the end for a crash. Sent as
    /// soon as a quit is confirmed, and again by `close`.
    pub fn goodbye(&self) {
        // A host that speaks version 5 tells a clean leave from a vanish by this (an older one
        // would break on the unknown message, so it is not sent there).
        if self.inner.version.load(Ordering::Acquire) >= 5 {
            let _ = self.inner.send(&Msg::Goodbye);
        }
    }

    /// `goodbye` and a wait, at most `wait`, for it to leave: the process is about to end.
    pub fn farewell(&self, wait: Duration) {
        self.goodbye();
        wait_drained(&self.inner.queued, wait);
    }

    /// Leaves the host: the sessions keep running there. Waits (briefly) for queued frames.
    pub fn close(&self) {
        self.inner.closing.store(true, Ordering::Release);
        // A pty still read here goes back before the goodbye (a quit hands them back first;
        // what this one read and nobody took is lost).
        if self.inner.version.load(Ordering::Acquire) >= DIRECT_VERSION {
            let slots: Vec<(u64, Slot)> = self.inner.sessions.lock().unwrap().iter().map(|(id, s)| (*id, s.clone())).collect();
            for (id, slot) in slots {
                let source = {
                    let mut s = slot.lock().unwrap();
                    match std::mem::take(&mut s.source) {
                        Source::Asked(held) => {
                            s.source = Source::Asked(held);
                            continue;
                        }
                        other => other,
                    }
                };
                if matches!(source, Source::Relay) {
                    continue;
                }
                crate::rlog!("session {}: still read here at the goodbye; let go", id);
                drop(source);
                let _ = self.inner.send(&Msg::Released { id });
            }
        }
        self.goodbye();
        wait_drained(&self.inner.queued, Duration::from_secs(2));
        self.inner.pipe.shutdown();
    }

    /// Ends every session and waits, at most `wait`, for the request to be written to the host
    /// (logoff: the process may end as soon as the handler returns). False when it was not.
    pub fn kill_all_and_wait(&self, wait: Duration) -> bool {
        self.kill_all();
        wait_drained(&self.inner.queued, wait)
    }
}

impl HostedPty {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// The output offset after the last byte read: a reattach asks for output from here. While
    /// Termurion reads the pty it stays at the handover (those bytes have no host offset).
    pub fn offset(&self) -> u64 {
        self.slot.lock().unwrap().taken
    }

    /// Ends the program now: the host drops the session, which kills the process. The session
    /// reads as exited here at once, so the pane closes like any program that ended.
    pub fn terminate(&self) {
        let _ = self.inner.send(&Msg::Kill { id: self.id });
        let (notify, _source) = {
            let mut s = self.slot.lock().unwrap();
            s.exited.get_or_insert(1);
            // The app's copy of the pty closes too, so nothing holds it open.
            (s.notify.clone(), std::mem::take(&mut s.source))
        };
        if let Some(n) = notify {
            n();
        }
    }

    /// Termurion reads this session's pty itself.
    pub fn is_direct(&self) -> bool {
        #[cfg(unix)]
        return matches!(self.slot.lock().unwrap().source, Source::Reading(_));
        #[cfg(not(unix))]
        false
    }

    /// Ends Termurion's reads of the pty (a quit with jobs kept): what was read and not taken
    /// waits for `try_read`, then `released` gives the pty back.
    pub fn stop_direct(&self) {
        #[cfg(unix)]
        {
            // Stopped at once: from here on nothing reads the pty, and Released is owed.
            let d = {
                let mut s = self.slot.lock().unwrap();
                match std::mem::replace(&mut s.source, Source::Stopped) {
                    Source::Reading(d) => d,
                    other => {
                        s.source = other;
                        return;
                    }
                }
            };
            let left = d.stop();
            self.slot.lock().unwrap().queue.extend(left.into_iter().map(|c| (c, 0)));
        }
    }

    /// Gives a stopped pty back: the host reads it again.
    pub fn released(&self) {
        #[cfg(unix)]
        {
            let mut s = self.slot.lock().unwrap();
            if matches!(s.source, Source::Stopped) {
                s.source = Source::Relay;
                let _ = self.inner.send(&Msg::Released { id: self.id });
            }
        }
    }

    /// Asks the host for the pty when the switch and the host allow it. Under the slot's lock,
    /// so the answer finds it asked.
    fn ask_direct(&self) {
        if !self.inner.direct_allowed() {
            return;
        }
        let mut s = self.slot.lock().unwrap();
        if !matches!(s.source, Source::Relay) || s.exited.is_some() {
            return;
        }
        s.source = Source::Asked(Vec::new());
        if self.inner.send(&Msg::Direct { id: self.id }).is_err() {
            s.source = Source::Relay;
        }
    }

    /// Test seam: `Direct` went out (its answer is the test's to send).
    #[cfg(all(test, unix))]
    pub(crate) fn ask_for_test(&self) {
        self.slot.lock().unwrap().source = Source::Asked(Vec::new());
    }

    /// Test seam: the host's message `m` arrives, as the reader thread hands it on.
    #[cfg(all(test, unix))]
    pub(crate) fn arrive_for_test(&self, m: Msg) {
        dispatch(&self.inner, m, &mut None);
    }

    #[cfg(all(test, unix))]
    fn direct_fd_for_test(&self) -> Option<std::os::fd::RawFd> {
        match &self.slot.lock().unwrap().source {
            Source::Reading(d) => Some(d.raw_fd()),
            _ => None,
        }
    }

    /// The session stays in the host when this goes (quit with jobs kept).
    pub fn detach(&mut self) {
        self.detached = true;
    }

    /// Every `ACK_EVERY` bytes taken, tells a version 6 host, so it sends more (from whichever
    /// thread parses).
    pub fn try_read(&self) -> Read {
        let s = self.slot.lock().unwrap();
        if s.lent {
            return Read::Empty;
        }
        read_slot(&self.inner, self.id, s)
    }

    /// The reads, for the parse thread: from now until `return_reader`, this pane's own
    /// `try_read` reads nothing, so the output has one reader. The direct read and its stop
    /// stay here, so no read half is ever split off a session that `stop_direct` may end.
    pub fn lend_reader(&self) -> HostedReader {
        self.slot.lock().unwrap().lent = true;
        HostedReader { inner: self.inner.clone(), id: self.id, slot: self.slot.clone() }
    }

    /// The parse thread let go: the pane reads its output again.
    pub fn return_reader(&self, r: HostedReader) {
        if Arc::ptr_eq(&r.slot, &self.slot) {
            self.slot.lock().unwrap().lent = false;
        }
    }

    pub fn write(&self, bytes: &[u8]) -> Result<(), String> {
        let mut s = self.slot.lock().unwrap();
        match &mut s.source {
            Source::Asked(held) => {
                held.push(bytes.to_vec());
                Ok(())
            }
            #[cfg(unix)]
            Source::Reading(d) => d.write(bytes),
            _ => self.inner.send(&Msg::Write { id: self.id, bytes: bytes.to_vec() }),
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.inner.send(&Msg::Resize { id: self.id, cols, rows })
    }

    pub fn clear(&self) -> Result<(), String> {
        self.inner.send(&Msg::Clear { id: self.id })
    }

    /// The host's reader is parked while Termurion reads, so the pause goes to Termurion's
    /// reader too; the host still hears it, for when it reads again.
    pub fn set_paused(&self, paused: bool) {
        let mut s = self.slot.lock().unwrap();
        s.paused = paused;
        #[cfg(unix)]
        if let Source::Reading(d) = &s.source {
            if paused {
                d.pause_after_reads();
            } else {
                d.set_paused(false);
            }
        }
        let _ = self.inner.send(&Msg::Pause { id: self.id, paused });
    }

    /// Send Signal's Ctrl+C (or Ctrl+Break) to this session's console, sent by the host (the
    /// console is the host's: Termurion never attaches to it). A version 1 host cannot.
    pub fn signal(&self, ctrl_break: bool) -> Result<(), String> {
        if self.inner.version.load(Ordering::Acquire) < 2 {
            return Err("the session host is too old to send console signals; quit Termurion with no sessions kept to update it".into());
        }
        self.inner.send(&Msg::Signal { id: self.id, ctrl_break })
    }

    /// Bytes on their way to the shell: queued here, plus what the host has not written.
    pub fn pending(&self) -> usize {
        let s = self.slot.lock().unwrap();
        match &s.source {
            #[cfg(unix)]
            Source::Reading(d) => d.pending(),
            Source::Asked(held) => held.iter().map(Vec::len).sum::<usize>() + self.inner.queued.load(Ordering::Relaxed) + s.host_pending as usize,
            _ => self.inner.queued.load(Ordering::Relaxed) + s.host_pending as usize,
        }
    }

    /// The host's session is at a password prompt (debounced); false when the host never
    /// said (an older host), or the connection is gone.
    pub fn password_input(&self) -> bool {
        let s = self.slot.lock().unwrap();
        s.password_input && !s.lost
    }

    /// The exit code; a host that went away took the shell with it (0xFFFFFFFF). While
    /// Termurion reads the pty, the host's exit waits until all of the output was taken.
    pub fn exit_code(&self) -> Option<u32> {
        exit_of(&self.slot.lock().unwrap())
    }
}

/// `HostedPty::exit_code`, for a slot already locked.
fn exit_of(s: &Incoming) -> Option<u32> {
    if s.lost {
        return s.exited.or(Some(u32::MAX));
    }
    match &s.source {
        // The answer may still bring the last of the output.
        Source::Asked(_) => None,
        // The host's rule (`host::exit_due`): all read, or the cap passed and more came after
        // the exit than the shell can have left behind.
        #[cfg(unix)]
        Source::Reading(d) => s.exited.filter(|_| {
            let drained = s.queue.is_empty() && d.output_settled() && d.budget().queued() == 0;
            drained || s.exit_at.is_some_and(|(at, from)| crate::host::exit_due(false, at, std::time::Instant::now(), s.direct_read - from))
        }),
        _ => s.exited,
    }
}

/// One read of a session's output: the relayed queue first, then the direct read. Every
/// `ACK_EVERY` bytes taken tells a version 6 host, so it sends more.
fn read_slot(inner: &Inner, id: u64, mut s: CheckedGuard<'_, Incoming>) -> Read {
    match s.queue.pop_front() {
        Some((d, counted)) => {
            s.taken += counted;
            let ack = (counted > 0 && s.taken - s.acked >= ACK_EVERY && inner.version.load(Ordering::Acquire) >= FLOW_VERSION).then(|| {
                s.acked = s.taken;
                s.taken
            });
            drop(s);
            if let Some(offset) = ack {
                let _ = inner.send(&Msg::Consumed { id, offset });
            }
            Read::Data(d)
        }
        None if s.lost => Read::Closed,
        // The relayed bytes from before the handover come first (above). The end of the
        // pty is no end here: the host says when the program ended.
        #[cfg(unix)]
        None if let Source::Reading(d) = &s.source => match d.try_read() {
            Read::Data(d) => {
                s.direct_read += d.len() as u64;
                Read::Data(d)
            }
            _ => Read::Empty,
        },
        None => Read::Empty,
    }
}

/// A hosted session's output, read on the parse thread (`HostedPty::lend_reader`).
pub struct HostedReader {
    inner: Arc<Inner>,
    id: u64,
    slot: Slot,
}

impl HostedReader {
    pub fn try_read(&self) -> Read {
        read_slot(&self.inner, self.id, self.slot.lock().unwrap())
    }

    /// What the pane acts on with no output to show it: the exit as `exit_code` gives it, the
    /// host's `Exited` itself (held back while `Direct` is in flight), the host gone, and the
    /// host's word on a password prompt.
    pub fn signal(&self) -> u64 {
        let s = self.slot.lock().unwrap();
        exit_of(&s).is_some() as u64 | (s.lost as u64) << 1 | ((s.password_input && !s.lost) as u64) << 2 | (s.exited.is_some() as u64) << 3
    }
}

impl Drop for HostedPty {
    fn drop(&mut self) {
        let source = std::mem::take(&mut self.slot.lock().unwrap().source);
        let handed = !matches!(source, Source::Relay | Source::Asked(_));
        // Typing held for a handover still in flight: a kept shell gets it through the host (the
        // late Handover finds no session here and is let go); a killed one needs none.
        let source = match source {
            Source::Asked(held) if self.detached && !held.is_empty() => {
                crate::rlog!("session {}: kept in the host with a handover in flight; its typing goes through the host", self.id);
                self.inner.send_held(self.id, held);
                Source::Relay
            }
            other => other,
        };
        // Closes the app's copy of the pty first.
        drop(source);
        self.inner.sessions.lock().unwrap().remove(&self.id);
        if !self.detached {
            let _ = self.inner.send(&Msg::Kill { id: self.id });
        } else if handed {
            crate::rlog!("session {}: kept in the host while read here; let go", self.id);
            let _ = self.inner.send(&Msg::Released { id: self.id });
        }
    }
}

/// The session host program beside the app; `start_host_process` starts it by this file name.
pub use crate::host_base::host_exe;

/// Starts `termurion-host.exe` from `exe_dir`, detached from Termurion (its own process group,
/// out of Termurion's job when Windows allows), so it outlives Termurion.
pub fn start_host_process(exe_dir: &Path) -> Result<(), String> {
    crate::platform::proc::start_detached(&exe_dir.join(host_exe()))
}

/// Connects to this user's host, starting it when none runs, waiting up to `wait`. A host that
/// listens but never answers (stuck, or left over from an earlier session) is stopped and
/// replaced, so a launch always ends with a live host or an error, never a silent wait.
pub fn connect_or_start(exe_dir: &Path, wait: Duration) -> Result<(Client, Welcome), HostError> {
    let pipe = crate::platform::ipc::host_pipe_name()?;
    connect_or_replace(&pipe, wait, REPLY_WAIT, &|| start_host_process(exe_dir), &stop_host)
}

/// `connect_or_start` with the start, the stop and the answer wait given (tests).
fn connect_or_replace(pipe: &str, wait: Duration, reply: Duration, start: &dyn Fn() -> Result<(), String>, stop: &dyn Fn(u32) -> Result<(), String>) -> Result<(Client, Welcome), HostError> {
    match Client::connect_replying(pipe, Duration::from_secs(1), reply) {
        Ok(Some(c)) => return Ok(c),
        Ok(None) => {}
        Err(HostError::Unresponsive(why, Some(pid))) => {
            crate::rlog!("session host does not answer; stopping process {} and starting a new one", pid);
            stop(pid).map_err(|e| HostError::Failed(format!("{why}, and it could not be replaced: {e}")))?;
        }
        Err(e) => return Err(e),
    }
    start()?;
    let end = std::time::Instant::now() + wait;
    loop {
        if let Some(c) = Client::connect_replying(pipe, Duration::from_secs(1), reply)? {
            return Ok(c);
        }
        if std::time::Instant::now() >= end {
            return Err(HostError::Failed(format!("termurion-host did not start within {} s", wait.as_secs_f64())));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Ends a host process that does not answer (it runs as this user: the connect checked), asking
/// first and insisting after 3 s. Its shells end with it.
#[cfg(unix)]
fn stop_host(pid: u32) -> Result<(), String> {
    let pid = libc::pid_t::try_from(pid).map_err(|_| "no such process".to_string())?;
    if pid <= 1 || pid as u32 == std::process::id() {
        return Err("not a host process".into());
    }
    let gone = |wait: Duration| {
        let end = std::time::Instant::now() + wait;
        // SAFETY: signal 0 only asks whether the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            if std::time::Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    };
    for (sig, wait) in [(libc::SIGTERM, 3), (libc::SIGKILL, 2)] {
        // SAFETY: a plain signal to a process of this user.
        if unsafe { libc::kill(pid, sig) } != 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        if gone(Duration::from_secs(wait)) {
            return Ok(());
        }
    }
    Err("it would not end".into())
}

#[cfg(not(unix))]
fn stop_host(_pid: u32) -> Result<(), String> {
    Err("not supported on this system".into())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::host::tests::{Conn, start_host};
    use std::time::Instant;

    /// A slot is held while it wakes its pane; a wake that took the slot again panics with the
    /// lock's name in tests instead of hanging the host's reader.
    #[test]
    #[should_panic(expected = "the lock host_client slot is taken twice on one thread")]
    fn the_slot_lock_is_checked() {
        let slot: Slot = Arc::new(CheckedMutex::new(crate::lock_order::HOST_SLOT, Incoming::default()));
        let s2 = slot.clone();
        slot.lock().unwrap().notify = Some(Arc::new(move || drop(s2.lock())));
        let s = slot.lock().unwrap();
        wake(&s);
    }

    /// A wake that looks a session up (the app's notify may) while the prompts are cleared: the
    /// session map is unlocked before any slot is woken. It hung when the loop held the map.
    #[test]
    fn a_cleared_prompt_wakes_with_the_sessions_unlocked() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (client, _) = connect(&name);
        let inner: Arc<std::sync::OnceLock<std::sync::Weak<Inner>>> = Arc::default();
        let looked = Arc::new(AtomicUsize::new(0));
        let (i2, l2) = (inner.clone(), looked.clone());
        let notify: Notify = Arc::new(move || {
            if let Some(i) = i2.get().and_then(std::sync::Weak::upgrade) {
                let _ = i.sessions.lock().unwrap().len();
                l2.fetch_add(1, Ordering::SeqCst);
            }
        });
        let pty = client.launch_reaped(crate::platform::by_os("cmd.exe /d /k", "env PS1=> ENV= /bin/sh -i"), None, &[], 80, 24, notify).unwrap();
        client.watch_prompts(Some(0.2));
        let _ = inner.set(Arc::downgrade(&client.inner));
        pty.slot.lock().unwrap().password_input = true;
        let before = looked.load(Ordering::SeqCst);
        client.watch_prompts(Some(0.5));
        assert!(!pty.password_input(), "the change cleared the prompt");
        assert!(looked.load(Ordering::SeqCst) > before, "the wake looked the session up");
        client.kill_all();
    }

    fn quiet() -> Notify {
        Arc::new(|| {})
    }

    /// `launch` and `launch_transport` for tests: the session's shell is handed to the test
    /// thread's reaper, so it dies with the test (passed, failed or panicked).
    impl Client {
        fn launch_reaped(&self, cmdline: &str, cwd: Option<&Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<HostedPty, String> {
            let p = self.launch(cmdline, cwd, env, cols, rows, notify)?;
            crate::test_tmp::track(p.pid());
            Ok(p)
        }

        #[allow(clippy::too_many_arguments)]
        fn launch_transport_reaped(&self, t: Transport, cmdline: &str, cwd: Option<&Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<HostedPty, String> {
            let p = self.launch_transport(t, cmdline, cwd, env, cols, rows, notify)?;
            crate::test_tmp::track(p.pid());
            Ok(p)
        }
    }

    /// A test body that floods and then panics leaves no shell behind: the guard kills the
    /// session's process tree when the test thread ends.
    #[cfg(unix)]
    #[test]
    fn a_panicking_flood_test_leaves_no_shell() {
        let marker = format!("reapmark{}", std::process::id());
        let m = marker.clone();
        let body = std::thread::spawn(move || {
            let (name, _host) = start_host(Duration::from_secs(1));
            let (c, _) = connect(&name);
            let p = c.launch_reaped(&format!("/bin/sh -c 'stty -opost; : {m}; (while :; do echo x; done) & while :; do echo y; done'"), None, &[], 80, 24, quiet()).unwrap();
            take(&p, 100 * 1024);
            assert!(!running(&m).is_empty(), "the flood never started");
            panic!("a test that fails while its shell floods");
        });
        assert!(body.join().is_err(), "the body was to panic");
        let end = Instant::now() + Duration::from_secs(10);
        while !running(&marker).is_empty() {
            assert!(Instant::now() < end, "left running: {:?}", running(&marker));
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Pids of the live processes with `marker` on their command line.
    #[cfg(unix)]
    fn running(marker: &str) -> Vec<String> {
        let out = std::process::Command::new("pgrep").args(["-f", marker]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn a_changed_watch_clears_hosted_prompts() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (client, _) = connect(&name);
        let pty = client.launch_reaped(crate::platform::by_os("cmd.exe /d /k", "env PS1=> ENV= /bin/sh -i"), None, &[], 80, 24, quiet()).unwrap();
        client.watch_prompts(Some(0.2));
        pty.slot.lock().unwrap().password_input = true;
        assert!(pty.password_input());
        client.watch_prompts(Some(0.2));
        assert!(pty.password_input(), "the same request again changes nothing");
        client.watch_prompts(Some(0.5));
        assert!(!pty.password_input(), "a changed request clears what the host said before");
        pty.slot.lock().unwrap().password_input = true;
        client.watch_prompts(None);
        assert!(!pty.password_input(), "turning detection off clears it too");
        client.kill_all();
    }

    /// A logoff waits for the kill request to be written: the queue empties while it waits, and a
    /// queue that never empties costs the wait once and reports it.
    #[test]
    fn a_wait_for_the_host_lasts_until_the_queue_is_empty() {
        let q = Arc::new(AtomicUsize::new(7));
        let l = q.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            l.store(0, Ordering::Relaxed);
        });
        assert!(super::wait_drained(&q, Duration::from_secs(5)), "the queue emptied");
        assert_eq!(q.load(Ordering::Relaxed), 0, "it waited for the write");
        let stuck = AtomicUsize::new(3);
        let t = std::time::Instant::now();
        assert!(!super::wait_drained(&stuck, Duration::from_millis(200)), "a stuck queue is reported");
        assert!(t.elapsed() >= Duration::from_millis(190), "and waited the whole time");
    }

    /// A host from an older Termurion that speaks up to `speaks`: it refuses each higher version
    /// (not busy), welcomes the client at `speaks`, and returns the first message after that.
    fn older_host(name: String, speaks: u32) -> std::thread::JoinHandle<Msg> {
        let h = older_host_taking(name, speaks, 1);
        std::thread::spawn(move || h.join().unwrap().remove(0))
    }

    /// `older_host`, returning the first `count` messages after the welcome.
    fn older_host_taking(name: String, speaks: u32, count: usize) -> std::thread::JoinHandle<Vec<Msg>> {
        use crate::host_proto::Decoder;
        let mut listener = crate::platform::ipc::Listener::bind(&name).unwrap();
        std::thread::spawn(move || {
            let hello = |p: &Pipe| {
                let mut d = Decoder::default();
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = p.read(&mut buf).unwrap();
                    d.push(&buf[..n]);
                    if let Some(m) = d.next() {
                        return (m.unwrap(), d, buf);
                    }
                }
            };
            for refused in (speaks + 1..=VERSION).rev() {
                let conn = listener.accept(Duration::from_secs(10)).unwrap().expect("a connection");
                let (m, _, _) = hello(&conn);
                assert_eq!(m, Msg::Hello { version: refused }, "one version lower each time");
                conn.write_all(&encode(&Msg::Refused { busy: false, reason: format!("the session host speaks versions 1 to {speaks}, not {refused}") })).unwrap();
                conn.shutdown();
            }
            let conn = listener.accept(Duration::from_secs(10)).unwrap().expect("the last connection");
            let (m, mut d, mut buf) = hello(&conn);
            assert_eq!(m, Msg::Hello { version: speaks });
            conn.write_all(&encode(&Msg::Welcome { version: speaks, host_pid: 1, instance: "old".into(), sessions: vec![] })).unwrap();
            let mut got = Vec::new();
            while got.len() < count {
                if let Some(m) = d.next() {
                    got.push(m.unwrap());
                    continue;
                }
                // The client closed: no more messages come.
                match conn.read(&mut buf) {
                    Ok(n) if n > 0 => d.push(&buf[..n]),
                    _ => break,
                }
            }
            got
        })
    }

    /// A version 1 host refuses versions 3 and 2; the client speaks version 1 to it and never
    /// sends it a version 2 message.
    #[test]
    fn an_older_host_is_spoken_to_in_version_one() {
        let name = crate::platform::ipc::test_name("oldhost");
        let old_host = older_host(name.clone(), 1);
        let (client, welcome) = Client::connect(&name, Duration::from_secs(5)).unwrap().expect("the old host answers");
        assert_eq!(welcome.version, 1);
        client.watch_prompts(Some(0.2));
        client.kill_all();
        assert_eq!(old_host.join().unwrap(), Msg::KillAll, "no version 2 message reached the old host");
        client.close();
    }

    /// A version 2 host (milestone 10b) refuses version 3; the client speaks version 2 to it, so
    /// password prompts still work there.
    #[test]
    fn a_version_two_host_keeps_version_two() {
        let name = crate::platform::ipc::test_name("v2host");
        let old_host = older_host(name.clone(), 2);
        let (client, welcome) = Client::connect(&name, Duration::from_secs(5)).unwrap().expect("the version 2 host answers");
        assert_eq!(welcome.version, 2);
        client.watch_prompts(Some(0.2));
        assert_eq!(old_host.join().unwrap(), Msg::WatchPrompts { debounce_ms: Some(200) }, "a version 2 message reaches it");
        client.close();
    }

    /// A version 3 host never sees LaunchWith: a transport launch is refused in Termurion, and a
    /// ConPTY launch still goes out as Launch.
    #[test]
    fn a_version_three_host_is_too_old_for_a_transport() {
        let name = crate::platform::ipc::test_name("v3host");
        let old_host = older_host(name.clone(), 3);
        let (client, welcome) = Client::connect(&name, Duration::from_secs(5)).unwrap().expect("the version 3 host answers");
        assert_eq!(welcome.version, 3);
        let err = client.launch_transport_reaped(Transport::Passthrough, "ssh.exe host", None, &[], 80, 24, quiet()).err();
        assert_eq!(err.as_deref(), Some(HOST_TOO_OLD));
        client.kill_all();
        assert_eq!(old_host.join().unwrap(), Msg::KillAll, "nothing reached the old host before KillAll");
        client.close();
    }

    #[test]
    fn a_transport_launch_runs_in_the_host() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (client, welcome) = connect(&name);
        assert_eq!(welcome.version, VERSION);
        let pty = client.launch_transport_reaped(Transport::Pipes, crate::platform::by_os("cmd.exe /d /c echo client-pipes", "/bin/sh -c 'echo client-pipes'"), None, &[], 80, 24, quiet()).unwrap();
        read_until(&pty, "client-pipes");
        client.kill_all();
    }

    fn connect(name: &str) -> (Client, Welcome) {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(c) = Client::connect(name, Duration::from_secs(5)).unwrap() {
                return c;
            }
            assert!(Instant::now() < end, "no host");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn read_until(p: &HostedPty, needle: &str) -> String {
        let end = Instant::now() + Duration::from_secs(10);
        let mut all = String::new();
        while !all.contains(needle) {
            assert!(Instant::now() < end, "never saw {needle:?} in {all:?}");
            match p.try_read() {
                Read::Data(d) => all.push_str(&String::from_utf8_lossy(&d)),
                _ => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        all
    }

    fn flood() -> &'static str {
        crate::platform::by_os(r#"cmd.exe /d /c "for /l %i in (0,0,1) do @echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx""#, "/bin/sh -c yes")
    }

    /// Takes at least `n` bytes through `try_read`, within 300 s. It returns once they came; the
    /// 300 s is only the failure exit: a parallel test run floods many ConPTYs at once, and each
    /// then makes as little as 30 KB/s (measured in a full Windows run).
    fn take(p: &HostedPty, n: u64) {
        let end = Instant::now() + Duration::from_secs(300);
        let mut got = 0u64;
        while got < n {
            assert!(Instant::now() < end, "only {got} of {n} bytes came");
            match p.try_read() {
                Read::Data(d) => got += d.len() as u64,
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// An attach the host answers too late leaves nothing attached there: the client says it
    /// gave up, so the host never holds a session nobody here reads.
    #[test]
    fn a_timed_out_attach_tells_the_host() {
        use crate::host_proto::{Decoder, FLOW_VERSION};
        let name = crate::platform::ipc::test_name("slowhost");
        let mut listener = crate::platform::ipc::Listener::bind(&name).unwrap();
        let host = std::thread::spawn(move || {
            let conn = listener.accept(Duration::from_secs(10)).unwrap().expect("a connection");
            let (mut d, mut buf, mut got) = (Decoder::default(), vec![0u8; 4096], Vec::new());
            while got.len() < 3 {
                match d.next() {
                    Some(m) => {
                        let m = m.unwrap();
                        if matches!(m, Msg::Hello { .. }) {
                            conn.write_all(&encode(&Msg::Welcome { version: FLOW_VERSION, host_pid: 1, instance: "slow".into(), sessions: vec![] })).unwrap();
                        }
                        got.push(m);
                    }
                    // The client closed: no more messages come.
                    None => match conn.read(&mut buf) {
                        Ok(n) if n > 0 => d.push(&buf[..n]),
                        _ => break,
                    },
                }
            }
            got
        });
        let (c, _) = Client::connect(&name, Duration::from_secs(5)).unwrap().expect("the host answers");
        assert!(c.attach_within(5, 0, 7, quiet(), Duration::from_millis(200)).is_err());
        // Closing ends the fake host's reads, so a missing Detach fails here instead of hanging
        // (the Goodbye would come third).
        c.close();
        assert_eq!(host.join().unwrap(), vec![Msg::Hello { version: VERSION }, Msg::Attach { id: 5, since: 7 }, Msg::Detach { id: 5 }]);
    }

    /// A version 5 host would drop the whole connection on Detach (an unknown message): a
    /// timed-out attach sends it nothing.
    #[test]
    fn a_version_five_host_never_gets_detach() {
        let name = crate::platform::ipc::test_name("v5host");
        let old_host = older_host_taking(name.clone(), 5, 2);
        let (client, welcome) = Client::connect(&name, Duration::from_secs(5)).unwrap().expect("the version 5 host answers");
        assert_eq!(welcome.version, 5);
        assert!(client.attach_within(5, 0, 7, quiet(), Duration::from_millis(200)).is_err());
        client.kill_all();
        // Closing ends the fake host's reads, so a lost message fails here instead of hanging.
        client.close();
        assert_eq!(old_host.join().unwrap(), vec![Msg::Attach { id: 5, since: 7 }, Msg::KillAll], "KillAll follows the Attach: no Detach between");
    }

    /// A quit the person confirmed stays a quit even when the process dies during the write-out:
    /// the host was told first.
    #[test]
    fn an_end_during_the_write_out_is_clean() {
        let (name, _host) = start_host(Duration::from_secs(30));
        let (client, _) = connect(&name);
        after_goodbye(Some(client.clone()), || {
            // The process dies here: the pipe just ends, with no `close`.
            assert!(wait_drained(&client.inner.queued, Duration::from_secs(60)));
            client.inner.pipe.shutdown();
        });
        assert!(crate::host::tests::client_left_clean(&name));
    }

    #[test]
    fn taking_output_acks_every_256k() {
        use crate::host_proto::{ACK_EVERY, WINDOW};
        let (name, _host) = start_host(Duration::from_secs(1));
        let (c, _) = connect(&name);
        let p = c.launch_reaped(flood(), None, &[], 80, 24, quiet()).unwrap();
        take(&p, 300 * 1024);
        assert!(p.slot.lock().unwrap().acked >= ACK_EVERY, "no ack after 300 KiB");
        // The acks keep the host sending past its window.
        take(&p, 3 * WINDOW);
        c.kill_all();
    }

    #[test]
    fn a_version_five_host_gets_no_consumed() {
        use crate::host_proto::WINDOW;
        let (name, _host) = start_host(Duration::from_secs(1));
        let end = Instant::now() + Duration::from_secs(5);
        let (c, w) = loop {
            if let Some(c) = Client::connect_as(&name, Duration::from_secs(5), Duration::from_secs(10), 5).unwrap() {
                break c;
            }
            assert!(Instant::now() < end, "no host");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(w.version, 5);
        let p = c.launch_reaped(flood(), None, &[], 80, 24, quiet()).unwrap();
        take(&p, 1 << 20);
        // A held session stops at WINDOW plus one read; the 300 s is only the failure exit (`take`).
        let end = Instant::now() + Duration::from_secs(300);
        while p.slot.lock().unwrap().end <= 2 * WINDOW {
            assert!(Instant::now() < end, "a version 5 host held its output at the window");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(p.slot.lock().unwrap().acked, 0, "a version 5 host was sent an ack");
        c.kill_all();
    }

    #[test]
    fn hosted_pane_runs_a_shell() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (c, w) = connect(&name);
        assert!(w.sessions.is_empty() && !w.instance.is_empty());
        let woke = Arc::new(AtomicUsize::new(0));
        let w2 = woke.clone();
        let p = c.launch_reaped(crate::platform::by_os("cmd.exe /d /c echo hosted-hi & ping -n 30 127.0.0.1 >nul", "/bin/sh -c 'echo hosted-hi; sleep 30'"), None, &[], 80, 24, Arc::new(move || {
            w2.fetch_add(1, Ordering::Relaxed);
        })).unwrap();
        assert!(p.pid() > 0);
        let text = read_until(&p, "hosted-hi");
        assert_eq!(p.offset(), text.len() as u64, "the offset counts what was read");
        assert!(woke.load(Ordering::Relaxed) > 0, "output wakes the window");
        p.write(b"x").unwrap();
        p.resize(100, 30).unwrap();
        assert_eq!(p.exit_code(), None);
    }

    /// A host left over from an earlier session that listens but never answers: the launch stops
    /// it and starts a new one, instead of waiting on it or ending with no window.
    #[cfg(unix)]
    #[test]
    fn a_stale_host_that_never_answers_is_replaced() {
        let name = crate::platform::ipc::test_name("stale");
        let stale = std::cell::RefCell::new(Some(crate::platform::ipc::Listener::bind(&name).unwrap()));
        let stopped = std::cell::Cell::new(None);
        let (stop_name, started) = (name.clone(), std::cell::Cell::new(false));
        let stop = |pid: u32| {
            stopped.set(Some(pid));
            drop(stale.borrow_mut().take());
            Ok(())
        };
        let start = || {
            started.set(true);
            let _ = crate::host::tests::start_host_on(&stop_name, Duration::from_secs(1));
            Ok(())
        };
        let (client, welcome) = connect_or_replace(&name, Duration::from_secs(10), Duration::from_millis(500), &start, &stop).expect("a live host after the replacement");
        assert_eq!(stopped.get(), Some(std::process::id()), "the silent host was the one stopped");
        assert!(started.get());
        assert_ne!(welcome.host_pid, 0);
        client.close();
    }

    #[test]
    fn a_busy_host_says_so() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let _first = connect(&name);
        match Client::connect(&name, Duration::from_secs(5)) {
            Err(HostError::Busy(_)) => {}
            Err(e) => panic!("not busy: {e}"),
            Ok(_) => panic!("a second Termurion was let in"),
        }
    }

    #[test]
    fn an_attached_pane_sets_its_size() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (c, _) = connect(&name);
        let mut p = c.launch_reaped(crate::platform::by_os("cmd.exe /d /c ping -n 30 127.0.0.1 >nul", "/bin/sh -c 'sleep 30'"), None, &[], 80, 24, quiet()).unwrap();
        let (id, pid) = (p.id(), p.pid());
        p.detach();
        drop(p);
        c.close();
        std::thread::sleep(Duration::from_millis(300));
        let (c, _) = connect(&name);
        let (pty, _, _) = c.attach(id, pid, 0, quiet()).unwrap();
        let mut pane = crate::pane::Pane::attached(1, pty, 100, 30);
        pane.detach();
        drop(pane);
        std::thread::sleep(Duration::from_millis(300));
        c.close();
        std::thread::sleep(Duration::from_millis(300));
        let raw = Conn::open(&name);
        let s = raw.hello().into_iter().find(|l| l.id == id).unwrap();
        assert_eq!((s.cols, s.rows), (100, 30), "the host's pty took the pane's size");
        raw.send(&Msg::KillAll);
    }

    #[test]
    fn hosted_exit_code_arrives() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (c, _) = connect(&name);
        let p = c.launch_reaped(crate::platform::by_os("cmd.exe /d /c exit 7", "/bin/sh -c 'exit 7'"), None, &[], 80, 24, quiet()).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while p.exit_code().is_none() {
            assert!(Instant::now() < end, "no exit");
            let _ = p.try_read();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(p.exit_code(), Some(7));
    }

    #[test]
    fn drop_kills_the_session() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (c, _) = connect(&name);
        let kept = c.launch_reaped(crate::platform::by_os("cmd.exe /d /c ping -n 30 127.0.0.1 >nul", "/bin/sh -c 'sleep 30'"), None, &[], 80, 24, quiet()).unwrap();
        let gone = c.launch_reaped(crate::platform::by_os("cmd.exe /d /c ping -n 30 127.0.0.1 >nul", "/bin/sh -c 'sleep 30'"), None, &[], 80, 24, quiet()).unwrap();
        let (kept_id, gone_id) = (kept.id(), gone.id());
        drop(gone);
        let mut detached = kept;
        detached.detach();
        drop(detached);
        std::thread::sleep(Duration::from_millis(300));
        c.close();
        std::thread::sleep(Duration::from_millis(300));
        let raw = Conn::open(&name);
        let ids: Vec<u64> = raw.hello().iter().map(|l| l.id).collect();
        assert_eq!(ids, vec![kept_id], "the dropped session ended ({gone_id}); the detached one runs on");
        raw.send(&Msg::KillAll);
    }

    /// A host that speaks up to `speaks` (refusing each higher version, as `older_host` does),
    /// answers Launch and Attach, sends what `extra` gives for each message, and returns every
    /// message after the welcome until the client closes.
    fn answering_host(name: String, speaks: u32, extra: impl Fn(&Msg) -> Vec<Msg> + Send + 'static) -> std::thread::JoinHandle<Vec<Msg>> {
        use crate::host_proto::Decoder;
        let mut listener = crate::platform::ipc::Listener::bind(&name).unwrap();
        std::thread::spawn(move || {
            let mut refused = VERSION;
            loop {
                let conn = listener.accept(Duration::from_secs(10)).unwrap().expect("a connection");
                let (mut d, mut buf) = (Decoder::default(), vec![0u8; 4096]);
                let hello = loop {
                    if let Some(m) = d.next() {
                        break m.unwrap();
                    }
                    let n = conn.read(&mut buf).unwrap();
                    d.push(&buf[..n]);
                };
                assert_eq!(hello, Msg::Hello { version: refused });
                if refused > speaks {
                    conn.write_all(&encode(&Msg::Refused { busy: false, reason: format!("not {refused}") })).unwrap();
                    conn.shutdown();
                    refused -= 1;
                    continue;
                }
                conn.write_all(&encode(&Msg::Welcome { version: speaks, host_pid: 1, instance: "fake".into(), sessions: vec![] })).unwrap();
                let mut got = Vec::new();
                loop {
                    match d.next() {
                        Some(m) => {
                            let m = m.unwrap();
                            let mut answers = match &m {
                                Msg::Launch { tag, .. } => vec![Msg::Launched { tag: *tag, id: 40 + *tag, pid: 1 }],
                                Msg::Attach { id, since } => vec![Msg::Attached { id: *id, from: *since, dropped: false }],
                                _ => vec![],
                            };
                            answers.extend(extra(&m));
                            for a in answers {
                                conn.write_all(&encode(&a)).unwrap();
                            }
                            got.push(m);
                        }
                        // The client closed: no more messages come.
                        None => match conn.read(&mut buf) {
                            Ok(n) if n > 0 => d.push(&buf[..n]),
                            _ => return got,
                        },
                    }
                }
            }
        })
    }

    /// The same session work every relay test does: a launch and an attach, typing, a resize,
    /// a pause and a resume, then both panes close and the client leaves.
    fn the_script(c: &Client) {
        let p = c.launch_reaped("/bin/sh", None, &[], 80, 24, quiet()).unwrap();
        let (q, _, _) = c.attach(77, 5, 9, quiet()).unwrap();
        p.write(b"typed").unwrap();
        q.write(b"more").unwrap();
        p.resize(100, 30).unwrap();
        p.set_paused(true);
        p.set_paused(false);
        drop(p);
        drop(q);
        c.close();
    }

    fn fake_connect(name: &str) -> (Client, Welcome) {
        Client::connect(name, Duration::from_secs(5)).unwrap().expect("the fake host answers")
    }

    /// A version 6 host never hears of a direct read, with the switch on.
    #[test]
    fn a_version_six_host_gets_the_relay() {
        let name = crate::platform::ipc::test_name("v6direct");
        let host = answering_host(name.clone(), 6, |_| vec![]);
        let (c, w) = fake_connect(&name);
        assert_eq!(w.version, 6);
        c.set_direct(true);
        assert!(!c.direct_allowed());
        the_script(&c);
        let got = host.join().unwrap();
        assert!(got.iter().any(|m| matches!(m, Msg::Launch { .. })), "{got:?}");
        assert!(!got.iter().any(|m| matches!(m, Msg::Direct { .. } | Msg::Released { .. })), "{got:?}");
    }

    /// With the switch off a version 7 host is sent exactly what a version 6 one is.
    #[test]
    fn the_switch_off_sends_what_1_1_12_sent() {
        let run = |speaks: u32, on: bool| {
            let name = crate::platform::ipc::test_name("switchoff");
            let host = answering_host(name.clone(), speaks, |_| vec![]);
            let (c, w) = fake_connect(&name);
            assert_eq!(w.version, speaks);
            c.set_direct(on);
            the_script(&c);
            host.join().unwrap()
        };
        let old = run(6, true);
        assert_eq!(run(VERSION, false), old);
        if DIRECT_READ {
            assert!(run(VERSION, true).iter().any(|m| matches!(m, Msg::Direct { .. })), "the switch on asks for the pty");
        }
    }

    /// A Handover whose fd never came: Termurion lets the pty go and reads through the host.
    #[cfg(unix)]
    #[test]
    fn a_handover_without_an_fd_releases_and_stays_on_the_relay() {
        let name = crate::platform::ipc::test_name("nofd");
        let host = answering_host(name.clone(), VERSION, |m| match m {
            Msg::Direct { id } => vec![Msg::Handover { id: *id, offset: 0 }],
            Msg::Released { id } => vec![Msg::Output { id: *id, offset: 0, bytes: b"relay-ok".to_vec() }],
            _ => vec![],
        });
        let (c, _) = fake_connect(&name);
        c.set_direct(true);
        let p = c.launch_reaped("/bin/sh", None, &[], 80, 24, quiet()).unwrap();
        p.write(b"typed").unwrap();
        read_until(&p, "relay-ok");
        assert!(!p.is_direct());
        drop(p);
        c.close();
        let got: Vec<Msg> = host.join().unwrap().into_iter().filter(|m| matches!(m, Msg::Direct { .. } | Msg::Released { .. } | Msg::Write { .. })).collect();
        assert_eq!(got, vec![Msg::Direct { id: 41 }, Msg::Released { id: 41 }, Msg::Write { id: 41, bytes: b"typed".to_vec() }]);
    }

    /// Connects again once the host has let the last client go.
    #[cfg(unix)]
    pub(crate) fn reconnect(name: &str) -> Client {
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match Client::connect(name, Duration::from_secs(5)) {
                Ok(Some((c, _))) => return c,
                Ok(None) | Err(HostError::Busy(_)) => {}
                Err(e) => panic!("{e}"),
            }
            assert!(Instant::now() < end, "the host never let the last client go");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(unix)]
    pub(crate) fn wait_direct(p: &HostedPty) {
        let end = Instant::now() + Duration::from_secs(10);
        while !p.is_direct() {
            assert!(Instant::now() < end, "the pty was never handed over");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Takes at least `n` bytes into `all` (60 s failure exit, as `take`).
    #[cfg(unix)]
    fn take_into(p: &HostedPty, all: &mut Vec<u8>, n: usize) {
        let (end, want) = (Instant::now() + Duration::from_secs(60), all.len() + n);
        while all.len() < want {
            assert!(Instant::now() < end, "only {} of {want} bytes came", all.len());
            match p.try_read() {
                Read::Data(d) => all.extend_from_slice(&d),
                _ => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }

    /// Takes what waits, until a read finds nothing.
    #[cfg(unix)]
    fn drain_into(p: &HostedPty, all: &mut Vec<u8>) {
        while let Read::Data(d) = p.try_read() {
            all.extend_from_slice(&d);
        }
    }

    /// Launch or attach, hand over, hand back, 20 times during a flood of numbered lines: each
    /// line comes once, in order.
    #[cfg(unix)]
    #[test]
    fn a_direct_session_gets_every_byte_once() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let mut c = reconnect(&name);
        c.set_direct(true);
        let mut p = c.launch_reaped("/bin/sh -c 'stty -opost; i=0; while :; do i=$((i+1)); echo $i; done'", None, &[], 80, 24, quiet()).unwrap();
        let (id, pid) = (p.id(), p.pid());
        let mut all = Vec::new();
        for _ in 0..20 {
            wait_direct(&p);
            take_into(&p, &mut all, 64 * 1024);
            p.stop_direct();
            drain_into(&p, &mut all);
            p.released();
            let at = p.offset();
            p.detach();
            drop(p);
            c.close();
            c = reconnect(&name);
            c.set_direct(true);
            let (q, from, dropped) = c.attach(id, pid, at, quiet()).unwrap();
            assert_eq!((from, dropped), (at, false));
            p = q;
        }
        wait_direct(&p);
        take_into(&p, &mut all, 64 * 1024);
        c.kill_all();
        let text = String::from_utf8(all).unwrap();
        // `stty -opost` keeps the tty from adding a \r (macOS adds an extra one when the writer
        // blocks on a full buffer), so the lines are the program's own: whole lines only.
        let lines: Vec<&str> = text.split('\n').collect();
        // The last line may still be coming.
        for (i, l) in lines[..lines.len() - 1].iter().enumerate() {
            assert_eq!(*l, (i + 1).to_string(), "line {}", i + 1);
        }
        assert!(lines.len() > 20_000, "{} lines", lines.len());
    }

    /// Keys typed before the handover (through the host), while it is in flight (held here) and
    /// after it (straight to the pty) reach the program in typed order.
    #[cfg(unix)]
    #[test]
    fn typing_across_the_handover_keeps_its_order() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        let p = c.launch_reaped("/bin/sh -c 'stty -echo; echo ready; exec cat'", None, &[], 80, 24, quiet()).unwrap();
        read_until(&p, "ready");
        let mut typed = Vec::new();
        let mut key = |p: &HostedPty, k: String| {
            p.write(format!("{k}\n").as_bytes()).unwrap();
            typed.push(k);
        };
        for i in 0..5 {
            key(&p, format!("a{i}"));
        }
        c.set_direct(true);
        {
            // The reader cannot look the session up meanwhile, so the Handover waits and these
            // keys are typed while it is in flight.
            let _hold = c.inner.sessions.lock().unwrap();
            p.ask_direct();
            for i in 0..10 {
                key(&p, format!("b{i}"));
            }
        }
        wait_direct(&p);
        for i in 0..5 {
            key(&p, format!("c{i}"));
        }
        let text = read_until(&p, "c4\r\n");
        let got: Vec<&str> = text.split_whitespace().filter(|w| *w != "ready").collect();
        assert_eq!(got, typed);
        c.kill_all();
    }

    /// The host says Exited while the app still holds output it read itself: the exit waits for
    /// the last byte.
    #[cfg(unix)]
    #[test]
    fn exited_follows_all_direct_output() {
        const TOTAL: usize = 2 << 20;
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        c.set_direct(true);
        let p = c.launch_reaped(&format!("/bin/sh -c 'yes xxxxxxx | head -c {TOTAL}; exit 3'"), None, &[], 80, 24, quiet()).unwrap();
        wait_direct(&p);
        let mut got = 0usize;
        let mut take = |p: &HostedPty, upto: usize| {
            let end = Instant::now() + Duration::from_secs(60);
            while got < upto {
                assert!(Instant::now() < end, "only {got} of {upto} bytes came");
                assert_eq!(p.exit_code(), None, "exited with {} bytes unread", TOTAL - got);
                match p.try_read() {
                    Read::Data(d) => got += d.iter().filter(|&&b| b != b'\r').count(),
                    _ => std::thread::sleep(Duration::from_millis(2)),
                }
            }
        };
        take(&p, TOTAL - (600 << 10));
        // The rest fits in the app's budget: the program ends meanwhile.
        let end = Instant::now() + Duration::from_secs(10);
        while p.slot.lock().unwrap().exited.is_none() {
            assert!(Instant::now() < end, "the host never said the program ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(p.exit_code(), None, "the output is not all taken");
        take(&p, TOTAL);
        assert!(p.is_direct());
        let end = Instant::now() + Duration::from_secs(5);
        while p.exit_code().is_none() {
            assert!(Instant::now() < end, "no exit after the last byte");
            let _ = p.try_read();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(p.exit_code(), Some(3));
    }

    /// Keys typed while `Direct` was in flight, in a pane detached (its shell kept in the host)
    /// before the answer came: they go through the host, not nowhere.
    #[cfg(unix)]
    #[test]
    fn typing_held_for_a_handover_survives_a_detach() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        let mut p = c.launch_reaped("cat", None, &[], 80, 24, quiet()).unwrap();
        let (id, pid) = (p.id(), p.pid());
        p.slot.lock().unwrap().source = Source::Asked(vec![b"held one\n".to_vec(), b"held two\n".to_vec()]);
        p.detach();
        drop(p);
        c.close();
        let c = reconnect(&name);
        let (q, _, _) = c.attach(id, pid, 0, quiet()).unwrap();
        read_until(&q, "held two");
        c.kill_all();
    }

    /// A background writer that outlives the shell keeps a direct read busy for good: the end
    /// waits no longer than the host's own rule would (`host::exit_due`).
    #[cfg(unix)]
    #[test]
    fn a_background_writer_cannot_hold_a_direct_exit() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        c.set_direct(true);
        let p = c.launch_reaped("/bin/sh -c 'echo ready; (trap \"\" HUP; yes background | head -c 4000000000) & sleep 0.3; exit 5'", None, &[], 80, 24, quiet()).unwrap();
        wait_direct(&p);
        let end = Instant::now() + Duration::from_secs(30);
        while p.slot.lock().unwrap().exited.is_none() {
            assert!(Instant::now() < end, "the host never said the shell ended");
            let _ = p.try_read();
        }
        let said = Instant::now();
        let mut after = 0usize;
        // A pane slower than the writer: the tty and the budget stay full, so the read never
        // settles. The first end seen is the pane's (`Pane::pump` keeps it): a later call may say
        // None again, when a writer starved for a moment (all read) writes on.
        let code = loop {
            if let Some(code) = p.exit_code() {
                break code;
            }
            assert!(said.elapsed() < Duration::from_secs(20), "the background writer held the end ({after} bytes read since the exit)");
            if let Read::Data(d) = p.try_read() {
                after += d.len();
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(code, 5);
        // Which rule of `host::exit_due` ended it depends on the load: the cap (the writer outran this
        // reader) or all-read (the writer was starved, or stopped when the tty hung up, so the read
        // settled). Both are right, and the cap's timing is measured from the host's own sighting of
        // the exit, which this side sees a little later, so no minimum delay can be asserted here;
        // `host::tests` pins the cap rule itself.
        assert!(p.is_direct(), "the writer was still writing");
        c.kill_all();
    }

    /// Undo Close pauses a direct pane: the app's own reader stops (the host's is parked).
    #[cfg(unix)]
    #[test]
    fn a_paused_direct_pane_reads_nothing() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        c.set_direct(true);
        let p = c.launch_reaped(flood(), None, &[], 80, 24, quiet()).unwrap();
        wait_direct(&p);
        let mut all = Vec::new();
        take_into(&p, &mut all, 100 * 1024);
        p.set_paused(true);
        // What was read before the pause still comes.
        std::thread::sleep(Duration::from_millis(200));
        drain_into(&p, &mut all);
        let before = all.len();
        std::thread::sleep(Duration::from_millis(500));
        drain_into(&p, &mut all);
        assert_eq!(all.len(), before, "a paused pane read on");
        p.set_paused(false);
        take_into(&p, &mut all, 100 * 1024);
        c.kill_all();
    }

    /// The file `fd` names now, None once it is closed: device, inode and which pty. Every pty
    /// master shares the ptmx inode, and the tests of this module hold many at once, so a reused
    /// fd number or another test's master would read as the same file by inode alone: macOS gives
    /// each master its own rdev, Linux its pty number.
    #[cfg(unix)]
    fn file_id(fd: std::os::fd::RawFd) -> Option<(u64, u64, u64)> {
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return None;
        }
        let which = st.st_rdev as u64;
        #[cfg(target_os = "linux")]
        let which = {
            let mut n: libc::c_uint = 0;
            if unsafe { libc::ioctl(fd, libc::TIOCGPTN, &mut n) } == 0 { 1 << 32 | n as u64 } else { which }
        };
        Some((st.st_dev as u64, st.st_ino as u64, which))
    }

    /// The host connection dies: the app lets the pty go at once, the session reads as ended,
    /// and the shell ends with the host as in 1.1.12.
    #[cfg(unix)]
    #[test]
    fn a_host_that_dies_ends_a_direct_session_as_before() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        c.set_direct(true);
        let p = c.launch_reaped("/bin/sh -c 'echo up; sleep 60'", None, &[], 80, 24, quiet()).unwrap();
        wait_direct(&p);
        let fd = p.direct_fd_for_test().expect("a handed over fd");
        let held = file_id(fd).expect("the fd is open");
        let with_app = copies(held);
        c.inner.pipe.shutdown();
        let end = Instant::now() + Duration::from_secs(5);
        while p.exit_code().is_none() {
            assert!(Instant::now() < end, "the session never read as ended");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(p.exit_code(), Some(u32::MAX));
        assert!(!p.is_direct());
        // The session reads as ended under the slot's lock; its read is dropped just after
        // (the reader thread drops every session's read once all are marked), so wait for it.
        let end = Instant::now() + Duration::from_secs(5);
        while file_id(fd) == Some(held) {
            assert!(Instant::now() < end, "the app still holds the pty");
            std::thread::sleep(Duration::from_millis(5));
        }
        app_copies_close(held, with_app);
        // The host goes too: nothing of Termurion's keeps the shell's pty open.
        std::thread::sleep(Duration::from_millis(300));
        let raw = Conn::open(&name);
        raw.hello();
        raw.send(&Msg::KillAll);
        shell_gone(p.pid());
    }

    /// A pipe's write end, an fd to queue.
    #[cfg(unix)]
    fn some_fd() -> std::os::fd::OwnedFd {
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        unsafe {
            drop(std::os::fd::OwnedFd::from_raw_fd(fds[0]));
            std::os::fd::OwnedFd::from_raw_fd(fds[1])
        }
    }

    /// A Handover's first byte came in a read that ends inside its frame: the rest of the frame
    /// comes in the next read, and the fd is still its.
    #[cfg(unix)]
    #[test]
    fn a_handover_split_across_reads_keeps_its_fd() {
        let mut f = Fds::default();
        // The tail of an earlier frame (bytes 0..10), then the Handover's first 3 bytes.
        f.got.push_back(some_fd());
        f.arrived(13);
        f.arrived(20);
        f.passed(10);
        assert!(f.take(10).is_some(), "the fd of the read holding byte 10");
        f.passed(33);
        assert!(f.queue.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn two_handovers_in_one_read_take_one_fd_each() {
        let mut f = Fds::default();
        f.got.push_back(some_fd());
        f.got.push_back(some_fd());
        f.arrived(40);
        let first = f.take(0).expect("the first Handover's");
        f.passed(20);
        let second = f.take(20).expect("the second Handover's");
        assert_ne!(std::os::fd::AsRawFd::as_raw_fd(&first), std::os::fd::AsRawFd::as_raw_fd(&second));
        f.passed(40);
        assert!(f.queue.is_empty());
    }

    /// A peer that keeps sending fds with no Handover to claim them is cut off at the cap, and
    /// every queued fd closes with the queue, never a panic or unbounded growth.
    #[cfg(unix)]
    #[test]
    fn a_peer_that_floods_fds_is_cut_off() {
        let mut f = Fds::default();
        let mut raws = Vec::new();
        for _ in 0..MAX_QUEUED_FDS {
            let fd = some_fd();
            raws.push(file_id(std::os::fd::AsRawFd::as_raw_fd(&fd)).unwrap());
            f.got.push_back(fd);
        }
        assert!(f.arrived(1), "the cap itself is fine");
        f.got.push_back(some_fd());
        assert!(!f.arrived(1), "one past the cap is a protocol error");
        let before = f.queue.len();
        drop(f);
        assert!(before > MAX_QUEUED_FDS);
    }

    /// An fd that came with a frame that is no Handover closes once that frame is handled; a
    /// later Handover without one of its own gets none.
    #[cfg(unix)]
    #[test]
    fn a_stray_fd_is_closed() {
        let mut f = Fds::default();
        let fd = some_fd();
        let raw = std::os::fd::AsRawFd::as_raw_fd(&fd);
        let held = file_id(raw).unwrap();
        f.got.push_back(fd);
        f.arrived(10);
        f.passed(10);
        assert!(f.queue.is_empty());
        assert_ne!(file_id(raw), Some(held), "the stray fd closed");
        f.arrived(20);
        assert!(f.take(10).is_none());
    }

    /// How many fds of this process name the file `id` (the test host's own copies too: it
    /// runs in this process).
    #[cfg(unix)]
    fn copies(id: (u64, u64, u64)) -> usize {
        (0..4096).filter(|&fd| file_id(fd) == Some(id)).count()
    }

    /// Waits up to 5 s for Termurion's two copies of a handed over pty (the reader's and the
    /// writer's) to close, leaving the host's.
    #[cfg(unix)]
    fn app_copies_close(id: (u64, u64, u64), with_app: usize) {
        let end = Instant::now() + Duration::from_secs(5);
        while copies(id) > with_app - 2 {
            assert!(Instant::now() < end, "{} copies of the pty open, {} of them the host's", copies(id), with_app - 2);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Takes everything until `done` says the text is complete (60 s failure exit).
    #[cfg(unix)]
    fn take_until(p: &HostedPty, all: &mut Vec<u8>, done: impl Fn(&str) -> bool) {
        let end = Instant::now() + Duration::from_secs(60);
        while !done(&String::from_utf8_lossy(all)) {
            assert!(Instant::now() < end, "never complete: {} bytes", all.len());
            match p.try_read() {
                Read::Data(d) => all.extend_from_slice(&d),
                _ => std::thread::sleep(Duration::from_millis(2)),
            }
        }
    }

    /// A quit between Direct and Handover: the held keys go through the host once, in order,
    /// the late Handover is refused, and what Termurion took plus the host's ring is every
    /// byte, so the next launch misses nothing.
    /// The tty has one writer and no output processing: with ONLCR a macOS tty whose reader
    /// lags writes `\r\r\n` for a newline, and two writers interleave mid-line, so the keys
    /// `cat` reads go to a file and the output is the counting loop's bytes exactly. The loop ends
    /// when the tty hangs up: a hang up signals only the session leader (`cat`), so a loop that
    /// ignored its failed writes would outlive the test burning a CPU.
    #[cfg(unix)]
    #[test]
    fn a_quit_mid_handover_keeps_every_key_and_byte() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        let td = crate::test_tmp::TempDir::new("quit-handover");
        let keys_file = td.path().join("keys");
        let cmd = format!("/bin/sh -c 'stty -echo -opost; echo ready; (i=0; while :; do i=$((i+1)); echo n$i || exit; done) & exec cat > \"{}\"'", keys_file.display());
        let p = c.launch_reaped(&cmd, None, &[], 80, 24, quiet()).unwrap();
        let (id, pid) = (p.id(), p.pid());
        let mut all = Vec::new();
        take_until(&p, &mut all, |t| t.contains("ready\n"));
        let typed: Vec<String> = (0..10).map(|i| format!("k{i}")).collect();
        c.set_direct(true);
        crate::host::tests::with_host_held(&name, || {
            p.ask_direct();
            for k in &typed {
                p.write(format!("{k}\n").as_bytes()).unwrap();
            }
            assert!(matches!(&p.slot.lock().unwrap().source, Source::Asked(h) if h.len() == typed.len()), "the keys wait for the handover");
            // The quit's first step.
            c.end_handovers();
        });
        // The host reads again once the late Handover is let go: relayed output flows.
        let flowing = all.len();
        take_into(&p, &mut all, 64 * 1024);
        assert!(!p.is_direct());
        assert!(all.len() > flowing);
        // The rest of the quit: the state keeps the offset, the session stays in the host.
        p.stop_direct();
        p.released();
        let at = p.offset();
        let mut p = p;
        p.detach();
        drop(p);
        c.close();
        let c = reconnect(&name);
        let (p, from, dropped) = c.attach(id, pid, at, quiet()).unwrap();
        assert_eq!((from, dropped), (at, false));
        let want: String = typed.iter().map(|k| format!("{k}\n")).collect();
        let end = Instant::now() + Duration::from_secs(60);
        let keys = loop {
            let got = std::fs::read_to_string(&keys_file).unwrap_or_default();
            if got.len() >= want.len() || Instant::now() > end {
                break got;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        take_into(&p, &mut all, 16 * 1024);
        c.kill_all();
        assert_eq!(keys, want, "every key once, in order");
        let text = String::from_utf8(all).unwrap();
        let lines: Vec<&str> = text.split('\n').collect();
        assert_eq!(lines[0], "ready");
        // The last piece may be a line still being written.
        let lines = &lines[1..lines.len() - 1];
        assert!(lines.len() > 1000, "only {} lines", lines.len());
        for (i, l) in lines.iter().enumerate() {
            assert_eq!(*l, format!("n{}", i + 1), "line {}", i + 1);
        }
    }

    /// A pane paused (Undo Close) before its handover reads nothing after it.
    #[cfg(unix)]
    #[test]
    fn a_pane_paused_before_the_handover_reads_nothing() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        let p = c.launch_reaped(flood(), None, &[], 80, 24, quiet()).unwrap();
        let mut all = Vec::new();
        take_into(&p, &mut all, 64 * 1024);
        p.set_paused(true);
        c.set_direct(true);
        p.ask_direct();
        wait_direct(&p);
        drain_into(&p, &mut all);
        let before = all.len();
        std::thread::sleep(Duration::from_millis(500));
        drain_into(&p, &mut all);
        assert_eq!(all.len(), before, "a paused pane read after its handover");
        p.set_paused(false);
        take_into(&p, &mut all, 64 * 1024);
        c.kill_all();
    }

    /// Typing stuck in a full tty (a big paste into a program that never reads) cannot keep
    /// the pty open: once the host connection is lost Termurion holds no copy of it, so the
    /// shell ends with its host.
    #[cfg(unix)]
    #[test]
    fn a_stuck_paste_never_keeps_a_lost_session_alive() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let c = reconnect(&name);
        c.set_direct(true);
        // Raw, so the tty's input queue fills and holds (a canonical one drops the excess).
        let p = c.launch_reaped("/bin/sh -c 'stty raw -echo; echo ready; sleep 60'", None, &[], 80, 24, quiet()).unwrap();
        wait_direct(&p);
        read_until(&p, "ready");
        let held = file_id(p.direct_fd_for_test().unwrap()).unwrap();
        p.write(&vec![b'x'; 1 << 20]).unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(p.pending() > 0, "the paste is stuck in the tty");
        let with_app = copies(held);
        c.inner.pipe.shutdown();
        app_copies_close(held, with_app);
        std::thread::sleep(Duration::from_millis(300));
        let raw = Conn::open(&name);
        raw.hello();
        raw.send(&Msg::KillAll);
        shell_gone(p.pid());
    }

    #[cfg(unix)]
    fn shell_gone(pid: u32) {
        let end = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            assert!(Instant::now() < end, "the shell {pid} outlived its host");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn reattach_continues_the_output() {
        let (name, _host) = start_host(Duration::from_secs(1));
        let (c, _) = connect(&name);
        let mut p = c.launch_reaped(crate::platform::by_os("cmd.exe /d /c echo first-part & ping -n 3 127.0.0.1 >nul & echo second-part & ping -n 30 127.0.0.1 >nul", "/bin/sh -c 'echo first-part; sleep 3; echo second-part; sleep 30'"), None, &[], 80, 24, quiet()).unwrap();
        let first = read_until(&p, "first-part");
        let (id, at) = (p.id(), p.offset());
        p.detach();
        drop(p);
        c.close();
        std::thread::sleep(Duration::from_secs(3));
        let (c, w) = connect(&name);
        assert!(w.sessions.iter().any(|l| l.id == id));
        let (p, from, dropped) = c.attach(id, 0, at, quiet()).unwrap();
        assert_eq!((from, dropped), (at, false));
        let rest = read_until(&p, "second-part");
        assert!(!rest.contains("first-part"), "nothing read before comes again: {first:?} then {rest:?}");
        c.kill_all();
    }
}
