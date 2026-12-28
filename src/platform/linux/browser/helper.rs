//! Lifecycle, scrubbed spawning, non-blocking IPC, timeout watchdog, and probe runner for
//! `termurion-web-gtk`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use termurion_web_ipc::msg::MAX_INLINE_BYTES;
use termurion_web_ipc::{
    AnswerWire, BytesWire, EncodeError, EventWire, FrameResourcesWire, FromHelper, InputWire, MAX_BLOB, MAX_PACKET,
    NavInfoWire, NoteReportWire, Op, PROTO, PayloadWire, PolicyActWire, SendError, StoreWire,
    ToHelper, ViewSetupWire, check_hello, decode_from_helper, encode_to_helper,
};

use super::frames::ViewFrames;
use crate::layout::Rect;
use crate::localfs::LocalPath;
use crate::platform::browser::ViewSetup;
use crate::scene::ImageQuad;
use crate::webhost::{
    self, Event, FrameResources, MenuTarget, NewWindowLimiter, NotificationLimiter, PageFrameId,
    PermissionLimiter, Posted, Sink, ViewGate, WindowCount,
};

/// Maximum wall-clock wait for any unanswered helper request before killing the helper.
pub(crate) const HELPER_REPLY_BUDGET: Duration = Duration::from_secs(10);

const PROBE_DEADLINE: Duration = Duration::from_secs(3);
const MAX_PENDING_ACKS: usize = 128;
const MAX_PENDING_BLOBS: usize = 256;
const MAX_PENDING_CALLS: usize = 1024;
const MAX_PENDING_REQUESTS: usize = 256;
const WORLD_EVENTS_PER_SEC: usize = 300;
const NON_DROPPABLE_EVENTS_PER_SEC: usize = 128;
const ABUSE_EVENTS_PER_SEC: usize = 2048;
pub(crate) const MAX_PRINT_THREADS: usize = 4;

static PRINT_THREADS: AtomicUsize = AtomicUsize::new(0);
static PRINT_CAP_LOGGED: AtomicBool = AtomicBool::new(false);

pub(crate) struct PrintThreadSlot;

impl Drop for PrintThreadSlot {
    fn drop(&mut self) {
        PRINT_THREADS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn try_acquire_print_slot() -> Option<PrintThreadSlot> {
    PRINT_THREADS
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < MAX_PRINT_THREADS).then_some(n + 1)
        })
        .ok()
        .map(|_| PrintThreadSlot)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PendingKey {
    Hello,
    CreateView(u64),
    Call(u64, u64),
    Extensions(u64),
}

struct PendingReq {
    at: Instant,
    key: PendingKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PermKind {
    Permission,
    BasicAuth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlobKind {
    ResourceRead(usize),
    Capture,
    PrintPdf,
}

impl BlobKind {
    fn cap(self) -> usize {
        match self {
            Self::ResourceRead(c) => c.min(MAX_BLOB),
            Self::Capture => 16 * 1024 * 1024,
            Self::PrintPdf => MAX_BLOB,
        }
    }
}

pub(crate) struct ViewEntry {
    pub sink: Sink,
    pub view_gate: Arc<ViewGate>,
    pub frames: ViewFrames,
    pub scale: f64,
    pub local_root: Option<crate::browser_pages::PageRoot>,
    pub muted: bool,
    pub frame_ids: HashSet<u64>,
    pub perm_limiter: PermissionLimiter,
    pub pending_perms: HashSet<(PermKind, u64)>,
    pub note_limiter: NotificationLimiter,
    pub held_notes: HashSet<u64>,
    pub dl_limiter: PermissionLimiter,
    pub pending_downloads: HashMap<u64, String>,
    pub active_downloads: HashMap<u64, (PathBuf, String)>,
    pub pending_menus: HashSet<u64>,
    pub active_menus: VecDeque<u64>,
    pub pending_requests: HashSet<u64>,
    pub world_limiter: WindowCount,
    pub non_droppable_limiter: WindowCount,
    pub abuse_limiter: WindowCount,
    pub pending_clears: usize,
    pub pending_ext_lists: usize,
    pub setup: ViewSetup,
    pub termurion_uri: Option<(String, Instant)>,
    pub termurion_nav: Option<u64>,
    pub model_load: Option<Instant>,
    pub model_nav: Option<u64>,
    pub new_windows: NewWindowLimiter,
    pub last_new_window: Option<(String, Instant)>,
}

#[derive(Default)]
pub(crate) struct HelperState {
    pub views: HashMap<u64, ViewEntry>,
    pending: VecDeque<PendingReq>,
    pending_blobs: HashMap<(u64, u64), BlobKind>,
    pending_trees: HashSet<(u64, u64)>,
    pending_scripts: HashSet<(u64, u64)>,
    pending_ext_adds: HashMap<(u64, u64), PathBuf>,
    pending_acks: VecDeque<(u64, u8)>,
    pending_closes: VecDeque<u64>,
    /// Answers to the helper that met a full socket.
    pending_replies: VecDeque<ToHelper>,
}

pub(crate) struct Helper {
    sock: OwnedFd,
    pid: u32,
    child: Mutex<Option<Child>>,
    #[cfg(test)]
    kill_external_pid: bool,
    env_dropped: AtomicBool,
    dead: AtomicBool,
    congested: AtomicBool,
    congested_probes: AtomicU32,
    next_internal_token: AtomicU64,
    wake_write: Option<OwnedFd>,
    pub state: Mutex<HelperState>,
}

static HELPERS: OnceLock<Mutex<Vec<Arc<Helper>>>> = OnceLock::new();

fn helpers_reg() -> &'static Mutex<Vec<Arc<Helper>>> {
    HELPERS.get_or_init(|| Mutex::new(Vec::new()))
}

enum ProbeState {
    Idle,
    Running,
    Done(Result<String, i32>),
}

static PROBE_CACHE: OnceLock<Mutex<ProbeState>> = OnceLock::new();

fn probe_cache() -> &'static Mutex<ProbeState> {
    PROBE_CACHE.get_or_init(|| Mutex::new(ProbeState::Idle))
}

/// Builds the helper `Command` with a scrubbed environment: only `HELPER_ENV` (the display and
/// its X cookie, the session bus, home, the user's folders, locale and time zone), a clamped
/// `GDK_SCALE`, and the app's own window system as `GDK_BACKEND`, so GTK in the helper never
/// picks the other one (an app forced onto X11 under Wayland gets an X11 helper). `session` is
/// None before the app has a window: GTK chooses as usual.
pub(crate) fn build_helper_command(
    bin: &Path,
    gdk_scale: u32,
    env_vars: &[(OsString, OsString)],
    session: crate::platform::unix::global_keys::SessionKind,
) -> Command {
    use crate::platform::unix::global_keys::SessionKind;
    let mut cmd = Command::new(bin);
    cmd.env_clear();
    for (k, v) in env_vars {
        let Some(ks) = k.to_str() else { continue };
        // On X11 the Wayland socket is not offered, so nothing in GTK or WebKit reaches for it.
        if ks == "WAYLAND_DISPLAY" && session == SessionKind::X11 {
            continue;
        }
        if termurion_web_ipc::helper_keeps_env(ks) {
            cmd.env(k, v);
        }
    }
    cmd.env("GDK_SCALE", gdk_scale.clamp(1, 16).to_string());
    match session {
        SessionKind::X11 => {
            cmd.env("GDK_BACKEND", "x11");
        }
        SessionKind::Wayland => {
            cmd.env("GDK_BACKEND", "wayland");
        }
        SessionKind::None => {}
    }
    cmd
}

/// The app's window system now (the first window's).
pub(crate) fn app_session() -> crate::platform::unix::global_keys::SessionKind {
    crate::platform::unix::global_keys::session_kind()
}

/// Whether the no-display cause was logged this run: a helper started again fails the same way.
static NO_DISPLAY_LOGGED: AtomicBool = AtomicBool::new(false);

/// Which display variables the helper's own command sets, as words (never their values):
/// DISPLAY, WAYLAND_DISPLAY and XAUTHORITY, then the `GDK_BACKEND` it was given.
pub(crate) fn display_env_words(cmd: &Command) -> [&'static str; 4] {
    let get = |name: &str| cmd.get_envs().find(|(k, _)| *k == name).and_then(|(_, v)| v).filter(|v| !v.is_empty()).map(|v| v.to_os_string());
    let set = |name: &str| if get(name).is_some() { "set" } else { "unset" };
    let backend = match get("GDK_BACKEND").as_ref().and_then(|v| v.to_str()) {
        Some("x11") => "x11",
        Some("wayland") => "wayland",
        _ => "unset",
    };
    [set("DISPLAY"), set("WAYLAND_DISPLAY"), set("XAUTHORITY"), backend]
}

/// A helper said, or showed by its exit code, that GTK could not open the display: the cause is
/// logged once, with which display variables it was given.
fn note_no_display() {
    if NO_DISPLAY_LOGGED.swap(true, Ordering::SeqCst) {
        return;
    }
    // The helper's environment is built the same way at every start: these are its words.
    let cmd = build_helper_command(Path::new("termurion-web-gtk"), 1, &current_env_pairs(), app_session());
    let [d, w, x, b] = display_env_words(&cmd);
    crate::rlog!("webhost: the web helper could not open the display (DISPLAY {}, WAYLAND_DISPLAY {}, XAUTHORITY {}, GDK_BACKEND {})", d, w, x, b);
}

/// Logs the cause of a helper's exit when its code names one.
fn note_exit(status: std::process::ExitStatus) {
    if status.code() == Some(termurion_web_ipc::EXIT_NO_DISPLAY) {
        note_no_display();
    }
}

pub(crate) fn current_env_pairs() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

pub(crate) fn parse_proxy_args(args: &str) -> Option<(String, u16)> {
    if args.is_empty() || !crate::adblock::proxy_args_ok(args) {
        return None;
    }
    let rest = args.strip_prefix("--proxy-server=http://")?;
    let (host, port_str) = rest.rsplit_once(':')?;
    let port: u16 = port_str.parse().ok()?;
    let clean_host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    Some((clean_host.to_string(), port))
}

fn pipe_nonblock_cloexec() -> Result<(OwnedFd, OwnedFd), std::io::Error> {
    let mut fds = [-1i32; 2];
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if rc < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `pipe2` succeeded and returned two newly owned file descriptors.
    unsafe { Ok((OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))) }
}

fn write_all_fd(fd: std::os::fd::BorrowedFd<'_>, mut bytes: &[u8]) -> Result<(), ()> {
    while !bytes.is_empty() {
        let n = unsafe {
            libc::write(
                fd.as_raw_fd(),
                bytes.as_ptr().cast::<libc::c_void>(),
                bytes.len(),
            )
        };
        if n > 0 {
            bytes = &bytes[n as usize..];
            continue;
        }
        if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(());
    }
    Ok(())
}

pub(crate) fn pack_payload(text: &str) -> Result<(PayloadWire, Option<OwnedFd>), &'static str> {
    if text.len() <= MAX_INLINE_BYTES {
        return Ok((PayloadWire::Inline { text: text.to_string() }, None));
    }
    if text.len() > MAX_BLOB {
        return Err("payload too large");
    }
    let mfd = termurion_web_ipc::memfd_unsealed("web-script", text.len())
        .map_err(|_| "memfd failed")?;
    write_all_fd(mfd.as_fd(), text.as_bytes()).map_err(|_| "memfd write failed")?;
    termurion_web_ipc::seal_ro(mfd.as_fd()).map_err(|_| "memfd seal failed")?;
    Ok((PayloadWire::Blob { len: text.len() }, Some(mfd)))
}

pub(crate) fn pack_bytes(data: &[u8]) -> Result<(BytesWire, Option<OwnedFd>), &'static str> {
    if data.len() <= MAX_INLINE_BYTES {
        return Ok((BytesWire::Inline { data: data.to_vec() }, None));
    }
    if data.len() > MAX_BLOB {
        return Err("body too large");
    }
    let mfd = termurion_web_ipc::memfd_unsealed("web-body", data.len())
        .map_err(|_| "memfd failed")?;
    write_all_fd(mfd.as_fd(), data).map_err(|_| "memfd write failed")?;
    termurion_web_ipc::seal_ro(mfd.as_fd()).map_err(|_| "memfd seal failed")?;
    Ok((BytesWire::Blob { len: data.len() }, Some(mfd)))
}

impl Helper {
    pub(crate) fn spawn(
        bin: &Path,
        env_id: u32,
        store: StoreWire,
        data_dir: Option<&LocalPath>,
        ephemeral: bool,
        proxy: Option<(String, u16)>,
        gdk_scale: u32,
    ) -> Result<Arc<Self>, String> {
        let data_str = match data_dir {
            Some(p) => Some(
                p.path()
                    .to_str()
                    .ok_or_else(|| "browser data folder is not valid UTF-8".to_string())?
                    .to_string(),
            ),
            None => None,
        };
        let (parent_fd, child_fd) =
            termurion_web_ipc::pair().map_err(|e| format!("ipc pair failed: {e}"))?;
        let (wake_read, wake_write) =
            pipe_nonblock_cloexec().map_err(|e| format!("wake pipe failed: {e}"))?;
        let raw_child_fd = child_fd.as_raw_fd();

        let mut cmd = build_helper_command(bin, gdk_scale, &current_env_pairs(), app_session());
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        // SAFETY: `pre_exec` performs only async-signal-safe `dup2`/`fcntl` syscalls on
        // `raw_child_fd` to expose the socketpair endpoint on fd 3 after `exec`.
        unsafe {
            use std::os::unix::process::CommandExt;
            cmd.pre_exec(move || {
                if raw_child_fd != 3 {
                    if libc::dup2(raw_child_fd, 3) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                } else {
                    let flags = libc::fcntl(3, libc::F_GETFD);
                    if flags < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if (flags & libc::FD_CLOEXEC) != 0
                        && libc::fcntl(3, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0
                    {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }

        let child = cmd.spawn().map_err(|e| format!("spawn helper failed: {e}"))?;
        drop(child_fd);

        let pid = child.id();
        if !termurion_web_ipc::peer_is(parent_fd.as_fd(), std::process::id()) {
            if pid > 0 && pid <= i32::MAX as u32 {
                // SAFETY: `child` has not been reaped yet (`pid` still refers to our child).
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            reap_child_detached(child);
            return Err("helper socket peer verification failed".to_string());
        }

        let helper = Arc::new(Self {
            sock: parent_fd,
            pid,
            child: Mutex::new(Some(child)),
            #[cfg(test)]
            kill_external_pid: false,
            env_dropped: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            congested: AtomicBool::new(false),
            congested_probes: AtomicU32::new(0),
            next_internal_token: AtomicU64::new(1u64 << 63),
            wake_write: Some(wake_write),
            state: Mutex::new(HelperState::default()),
        });

        // Handshake + CreateEnv are non-blocking; if either cannot send, abort cleanly.
        if let Err(why) = helper.send_raw(&ToHelper::Hello { proto: PROTO }, None) {
            helper.fail_all_views(why);
            if let Some(c) = helper.child.lock().ok().and_then(|mut g| g.take()) {
                reap_child_detached(c);
            }
            return Err(why.to_string());
        }
        helper.push_pending(PendingKey::Hello);

        if let Err(why) = helper.send_raw(
            &ToHelper::CreateEnv {
                env: env_id,
                store,
                data_dir: data_str,
                ephemeral,
                proxy,
                scale: gdk_scale.clamp(1, 16),
            },
            None,
        ) {
            helper.fail_all_views(why);
            if let Some(c) = helper.child.lock().ok().and_then(|mut g| g.take()) {
                reap_child_detached(c);
            }
            return Err(why.to_string());
        }

        spawn_reader(Arc::clone(&helper), wake_read);
        if let Ok(mut reg) = helpers_reg().lock() {
            reg.retain(|h| !h.is_dead());
            reg.push(Arc::clone(&helper));
        }
        Ok(helper)
    }

    #[cfg(test)]
    pub(crate) fn for_test(sock: OwnedFd, pid: u32) -> Arc<Self> {
        Self::make_for_test(sock, pid, false)
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_external_pid(sock: OwnedFd, pid: u32) -> Arc<Self> {
        Self::make_for_test(sock, pid, true)
    }

    #[cfg(test)]
    fn make_for_test(sock: OwnedFd, pid: u32, kill_external_pid: bool) -> Arc<Self> {
        // Keep the test socket buffer small so `SendError::Full` engages immediately rather than
        // buffering ~1,500 packets in the default 425 KiB Linux `SO_SNDBUF`.
        let small: libc::c_int = 4096;
        unsafe {
            libc::setsockopt(
                sock.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const small).cast::<libc::c_void>(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        Arc::new(Self {
            sock,
            pid,
            child: Mutex::new(None),
            kill_external_pid,
            env_dropped: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            congested: AtomicBool::new(false),
            congested_probes: AtomicU32::new(0),
            next_internal_token: AtomicU64::new(1u64 << 63),
            wake_write: None,
            state: Mutex::new(HelperState::default()),
        })
    }

    pub(crate) fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Relaxed)
    }

    pub(crate) fn next_internal_token(&self) -> u64 {
        self.next_internal_token.fetch_add(1, Ordering::Relaxed)
    }

    fn poll_writable(&self) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.sock.as_raw_fd(),
            events: libc::POLLOUT,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        rc < 0 || (pfd.revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) != 0
    }

    /// Fast non-blocking check for whether the helper socket is currently backpressured.
    pub(crate) fn fast_busy(&self) -> Option<&'static str> {
        if self.is_dead() {
            return Some("browser helper exited");
        }
        if !self.congested.load(Ordering::Relaxed) {
            return None;
        }
        if (self.congested_probes.fetch_add(1, Ordering::Relaxed) & 255) != 255 {
            return Some("browser helper is busy");
        }
        if !self.poll_writable() {
            return Some("browser helper is busy");
        }
        self.congested.store(false, Ordering::Relaxed);
        None
    }

    fn push_pending(&self, key: PendingKey) {
        if let Ok(mut st) = self.state.lock() {
            st.pending.push_back(PendingReq { at: Instant::now(), key });
        }
    }

    fn remove_pending(&self, key: PendingKey) -> bool {
        if let Ok(mut st) = self.state.lock() {
            remove_pending_locked(&mut st, key)
        } else {
            false
        }
    }

    fn take_pending_create(&self, view: u64) -> Result<bool, ()> {
        let Ok(mut st) = self.state.lock() else {
            return Ok(false);
        };
        if remove_pending_locked(&mut st, PendingKey::CreateView(view)) {
            return Ok(st.views.contains_key(&view));
        }
        if let Some(entry) = st.views.get_mut(&view)
            && !entry.record_abuse_or_ok(Instant::now())
        {
            return Err(());
        }
        Ok(false)
    }

    #[cfg(test)]
    pub(crate) fn has_pending_call(&self, view: u64, token: u64) -> bool {
        self.state
            .lock()
            .is_ok_and(|st| st.pending.iter().any(|r| r.key == PendingKey::Call(view, token)))
    }

    pub(crate) fn register_view(
        &self,
        view: u64,
        sink: Sink,
        view_gate: Arc<ViewGate>,
        scale: f64,
        local_root: Option<crate::browser_pages::PageRoot>,
        setup: ViewSetup,
    ) {
        view_gate.set_local_root(local_root.clone());
        if let Ok(mut st) = self.state.lock() {
            st.views.insert(
                view,
                ViewEntry {
                    sink,
                    view_gate,
                    frames: ViewFrames::default(),
                    scale: scale.max(1.0),
                    local_root,
                    muted: false,
                    frame_ids: HashSet::new(),
                    perm_limiter: PermissionLimiter::default(),
                    pending_perms: HashSet::new(),
                    note_limiter: NotificationLimiter::default(),
                    held_notes: HashSet::new(),
                    dl_limiter: PermissionLimiter::default(),
                    pending_downloads: HashMap::new(),
                    active_downloads: HashMap::new(),
                    pending_menus: HashSet::new(),
                    active_menus: VecDeque::new(),
                    pending_requests: HashSet::new(),
                    world_limiter: WindowCount::default(),
                    non_droppable_limiter: WindowCount::default(),
                    abuse_limiter: WindowCount::default(),
                    pending_clears: 0,
                    pending_ext_lists: 0,
                    setup,
                    termurion_uri: None,
                    termurion_nav: None,
                    model_load: None,
                    model_nav: None,
                    new_windows: NewWindowLimiter::default(),
                    last_new_window: None,
                },
            );
        }
    }

    pub(crate) fn note_termurion_uri(&self, view: u64, url: &str) {
        if let Ok(mut st) = self.state.lock()
            && let Some(entry) = st.views.get_mut(&view)
        {
            entry.termurion_uri = Some((url.to_string(), Instant::now()));
        }
    }

    pub(crate) fn note_model_load(&self, view: u64) {
        if let Ok(mut st) = self.state.lock()
            && let Some(entry) = st.views.get_mut(&view)
        {
            entry.model_load = Some(Instant::now());
        }
    }

    pub(crate) fn on_env_drop(&self) {
        self.env_dropped.store(true, Ordering::SeqCst);
        let empty = self.state.lock().is_ok_and(|st| st.views.is_empty());
        if empty {
            self.fail_all_views("env dropped");
        }
    }

    pub(crate) fn unregister_view(&self, view: u64) {
        let mut empty = false;
        if let Ok(mut st) = self.state.lock() {
            st.views.remove(&view);
            st.pending.retain(|r| match r.key {
                PendingKey::CreateView(v) | PendingKey::Call(v, _) | PendingKey::Extensions(v) => v != view,
                PendingKey::Hello => true,
            });
            st.pending_blobs.retain(|(v, _), _| *v != view);
            st.pending_trees.retain(|(v, _)| *v != view);
            st.pending_scripts.retain(|(v, _)| *v != view);
            st.pending_ext_adds.retain(|(v, _), _| *v != view);
            st.pending_acks.retain(|(v, _)| *v != view);
            empty = st.views.is_empty();
        }
        if !self.is_dead() {
            if let Err("browser helper is busy") = self.send_raw(&ToHelper::CloseView { view }, None)
            {
                if let Ok(mut st) = self.state.lock() {
                    if st.pending_closes.len() < MAX_PENDING_ACKS {
                        st.pending_closes.push_back(view);
                    }
                }
            }
        }
        if empty && self.env_dropped.load(Ordering::SeqCst) {
            self.fail_all_views("env dropped");
        }
    }

    fn send_raw(
        &self,
        msg: &ToHelper,
        fd: Option<std::os::fd::BorrowedFd<'_>>,
    ) -> Result<(), &'static str> {
        if let Some(why) = self.fast_busy() {
            return Err(why);
        }
        let pkt = match encode_to_helper(msg) {
            Ok(p) => p,
            Err(EncodeError::TooBig) => return Err("packet too big"),
            Err(EncodeError::Json) => return Err("packet encode failed"),
        };
        let fds: &[std::os::fd::BorrowedFd<'_>] = match &fd {
            Some(f) => std::slice::from_ref(f),
            None => &[],
        };
        match termurion_web_ipc::send(self.sock.as_fd(), &pkt, fds) {
            Ok(()) => Ok(()),
            Err(SendError::Full) => {
                self.congested.store(true, Ordering::Relaxed);
                Err("browser helper is busy")
            }
            Err(SendError::Closed) => Err("browser helper exited"),
            Err(SendError::TooBig) => Err("packet too big"),
            Err(SendError::Io(_)) => Err("browser helper io error"),
        }
    }

    /// Sends an answer, or keeps it for the next tick while the socket is full.
    fn send_reply(&self, msg: ToHelper) {
        if let Err("browser helper is busy") = self.send_raw(&msg, None)
            && let Ok(mut st) = self.state.lock()
            && st.pending_replies.len() < MAX_PENDING_ACKS
        {
            st.pending_replies.push_back(msg);
        }
    }

    pub(crate) fn create_view(
        &self,
        env_id: u32,
        view: u64,
        setup: ViewSetupWire,
        w: u32,
        h: u32,
    ) {
        self.push_pending(PendingKey::CreateView(view));
        let msg = ToHelper::CreateView { env: env_id, view, setup, w, h };
        if let Err(why) = self.send_raw(&msg, None) {
            self.remove_pending(PendingKey::CreateView(view));
            self.post_event(view, Event::Failed(view, why.to_string()));
        }
    }

    pub(crate) fn send_call(
        &self,
        view: u64,
        token: u64,
        op: Op,
        fd: Option<OwnedFd>,
        expects_reply: bool,
        direct: Option<(&Sink, &Arc<ViewGate>)>,
    ) {
        #[derive(Clone, Copy)]
        enum Track {
            None,
            Script,
            Tree,
            Blob(BlobKind),
        }
        if let Op::NotificationReport {
            report_token,
            report: NoteReportWire::Closed | NoteReportWire::Release,
        } = &op
        {
            if let Ok(mut st) = self.state.lock() {
                if let Some(entry) = st.views.get_mut(&view) {
                    entry.held_notes.remove(report_token);
                }
            }
        }
        let (kind_for_err, track) = match &op {
            Op::ResourceTree => (1, Track::Tree),
            Op::ReadFrameResource { cap, .. } => (2, Track::Blob(BlobKind::ResourceRead(*cap))),
            Op::Capture { .. } => (3, Track::Blob(BlobKind::Capture)),
            Op::PrintPdf => (4, Track::Blob(BlobKind::PrintPdf)),
            Op::ClearBrowsingData => {
                let can = if let Ok(mut st) = self.state.lock()
                    && let Some(entry) = st.views.get_mut(&view)
                    && entry.pending_clears < MAX_PENDING_CALLS
                {
                    // No reply deadline: iTerm2 waits for `removeData` however long it takes.
                    entry.pending_clears += 1;
                    true
                } else {
                    false
                };
                if !can {
                    self.post_event_direct(view, direct, Event::DataCleared { view, ok: false });
                    return;
                }
                let msg = ToHelper::Call { view, token, op };
                if self.send_raw(&msg, fd.as_ref().map(|f| f.as_fd())).is_err() {
                    if let Ok(mut st) = self.state.lock()
                        && let Some(entry) = st.views.get_mut(&view)
                    {
                        entry.pending_clears = entry.pending_clears.saturating_sub(1);
                    }
                    self.post_event_direct(view, direct, Event::DataCleared { view, ok: false });
                }
                return;
            }
            Op::ListExtensions | Op::SetExtensionEnabled { .. } | Op::RemoveExtension { .. } => {
                let can = if let Ok(mut st) = self.state.lock()
                    && let Some(entry) = st.views.get_mut(&view)
                    && entry.pending_ext_lists < MAX_PENDING_CALLS
                {
                    entry.pending_ext_lists += 1;
                    st.pending.push_back(PendingReq { at: Instant::now(), key: PendingKey::Extensions(view) });
                    true
                } else {
                    false
                };
                if !can {
                    self.post_event_direct(view, direct, Event::Extensions { view, list: Vec::new() });
                    return;
                }
                let msg = ToHelper::Call { view, token, op };
                if self.send_raw(&msg, fd.as_ref().map(|f| f.as_fd())).is_err() {
                    if let Ok(mut st) = self.state.lock()
                        && let Some(entry) = st.views.get_mut(&view)
                    {
                        entry.pending_ext_lists = entry.pending_ext_lists.saturating_sub(1);
                    }
                    self.remove_pending(PendingKey::Extensions(view));
                    self.post_event_direct(view, direct, Event::Extensions { view, list: Vec::new() });
                }
                return;
            }
            Op::AddExtension { folder } => {
                let path = PathBuf::from(folder);
                let registered = if let Ok(mut st) = self.state.lock() {
                    if st.pending_ext_adds.len() >= MAX_PENDING_CALLS
                        || st.pending_ext_adds.contains_key(&(view, token))
                    {
                        false
                    } else {
                        st.pending.push_back(PendingReq {
                            at: Instant::now(),
                            key: PendingKey::Call(view, token),
                        });
                        st.pending_ext_adds.insert((view, token), path.clone());
                        true
                    }
                } else {
                    false
                };
                if !registered {
                    self.post_event_direct(
                        view,
                        direct,
                        Event::ExtensionAdded {
                            view,
                            folder: path,
                            result: Err("browser helper is busy".to_string()),
                        },
                    );
                    return;
                }
                let msg = ToHelper::Call { view, token, op };
                if let Err(why) = self.send_raw(&msg, fd.as_ref().map(|f| f.as_fd())) {
                    if let Ok(mut st) = self.state.lock() {
                        remove_pending_locked(&mut st, PendingKey::Call(view, token));
                        st.pending_ext_adds.remove(&(view, token));
                    }
                    self.post_event_direct(
                        view,
                        direct,
                        Event::ExtensionAdded { view, folder: path, result: Err(why.to_string()) },
                    );
                }
                return;
            }
            _ => (0, if expects_reply { Track::Script } else { Track::None }),
        };
        if expects_reply {
            let registered = if let Ok(mut st) = self.state.lock() {
                let full_or_dup = match track {
                    Track::Blob(_) => {
                        st.pending_blobs.len() >= MAX_PENDING_BLOBS
                            || st.pending_blobs.contains_key(&(view, token))
                    }
                    Track::Tree => {
                        st.pending_trees.len() >= MAX_PENDING_BLOBS
                            || st.pending_trees.contains(&(view, token))
                    }
                    Track::Script => {
                        st.pending_scripts.len() >= MAX_PENDING_CALLS
                            || st.pending_scripts.contains(&(view, token))
                    }
                    Track::None => false,
                };
                if full_or_dup {
                    false
                } else {
                    st.pending.push_back(PendingReq {
                        at: Instant::now(),
                        key: PendingKey::Call(view, token),
                    });
                    match track {
                        Track::Blob(kind) => {
                            st.pending_blobs.insert((view, token), kind);
                        }
                        Track::Tree => {
                            st.pending_trees.insert((view, token));
                        }
                        Track::Script => {
                            st.pending_scripts.insert((view, token));
                        }
                        Track::None => {}
                    }
                    true
                }
            } else {
                false
            };
            if !registered {
                match kind_for_err {
                    1 => self.post_event_direct(
                        view,
                        direct,
                        Event::ResourceTree {
                            view,
                            token,
                            result: Err("browser helper is busy".to_string()),
                        },
                    ),
                    2 => self.post_event_direct(
                        view,
                        direct,
                        Event::ResourceRead {
                            view,
                            token,
                            result: Err("browser helper is busy".to_string()),
                        },
                    ),
                    4 => crate::dlog!("webhost: browser print busy"),
                    _ => self.post_event_direct(
                        view,
                        direct,
                        Event::ScriptDone {
                            view,
                            token,
                            json: Err("browser helper is busy".to_string()),
                        },
                    ),
                }
                return;
            }
        }
        let msg = ToHelper::Call { view, token, op };
        if let Err(why) = self.send_raw(&msg, fd.as_ref().map(|f| f.as_fd())) {
            if expects_reply {
                if let Ok(mut st) = self.state.lock() {
                    remove_pending_locked(&mut st, PendingKey::Call(view, token));
                    match track {
                        Track::Blob(_) => {
                            st.pending_blobs.remove(&(view, token));
                        }
                        Track::Tree => {
                            st.pending_trees.remove(&(view, token));
                        }
                        Track::Script => {
                            st.pending_scripts.remove(&(view, token));
                        }
                        Track::None => {}
                    }
                }
            }
            if token != 0 || expects_reply {
                match kind_for_err {
                    1 => self.post_event_direct(
                        view,
                        direct,
                        Event::ResourceTree { view, token, result: Err(why.to_string()) },
                    ),
                    2 => self.post_event_direct(
                        view,
                        direct,
                        Event::ResourceRead { view, token, result: Err(why.to_string()) },
                    ),
                    4 => crate::dlog!("webhost: browser print failed to send"),
                    _ => self.post_event_direct(
                        view,
                        direct,
                        Event::ScriptDone { view, token, json: Err(why.to_string()) },
                    ),
                }
            }
        }
    }

    pub(crate) fn post_event_direct(
        &self,
        view: u64,
        direct: Option<(&Sink, &Arc<ViewGate>)>,
        ev: Event,
    ) {
        if let Some((sink, vg)) = direct {
            if let Ok(charge) = vg.admit(&ev) {
                let _ = sink.send(Posted::event(ev, Some(charge)));
            }
            return;
        }
        self.post_event(view, ev);
    }

    pub(crate) fn send_input(&self, view: u64, ev: InputWire) {
        let _ = self.send_raw(&ToHelper::Input { view, ev }, None);
    }

    pub(crate) fn send_answer(
        &self,
        view: u64,
        token: u64,
        answer: AnswerWire,
        fd: Option<OwnedFd>,
    ) {
        if let Ok(mut st) = self.state.lock()
            && let Some(entry) = st.views.get_mut(&view)
        {
            match &answer {
                AnswerWire::Permission { .. } => {
                    entry.pending_perms.remove(&(PermKind::Permission, token));
                }
                AnswerWire::BasicAuth { .. } => {
                    entry.pending_perms.remove(&(PermKind::BasicAuth, token));
                }
                AnswerWire::RequestContinue
                | AnswerWire::RequestBlock
                | AnswerWire::RequestRespond { .. } => {
                    entry.pending_requests.remove(&token);
                }
                AnswerWire::ContextMenu { entries } => {
                    if entry.pending_menus.remove(&token) && !entries.is_empty() {
                        if entry.active_menus.len() >= webhost::MAX_PENDING_MENUS {
                            entry.active_menus.pop_front();
                        }
                        if !entry.active_menus.contains(&token) {
                            entry.active_menus.push_back(token);
                        }
                    }
                }
                _ => {}
            }
        }
        let _ = self.send_raw(
            &ToHelper::Answer { view, token, answer },
            fd.as_ref().map(|f| f.as_fd()),
        );
    }

    pub(crate) fn answer_download(
        &self,
        view: u64,
        token: u64,
        id: u64,
        valid_path: Option<(PathBuf, String)>,
    ) {
        let wire_path = if let Some((dest_path, path_str)) = valid_path {
            let recorded = if let Ok(mut st) = self.state.lock() {
                if let Some(entry) = st.views.get_mut(&view)
                    && let Some(dl_url) = entry.pending_downloads.remove(&token)
                {
                    if entry.setup.downloads && id != 0 && !entry.active_downloads.contains_key(&id) {
                        entry.active_downloads.insert(id, (dest_path, dl_url));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if recorded { Some(path_str) } else { None }
        } else {
            if let Ok(mut st) = self.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                entry.pending_downloads.remove(&token);
            }
            None
        };
        self.send_reply(ToHelper::Answer { view, token, answer: AnswerWire::Download { id, path: wire_path } });
    }

    pub(crate) fn post_event(&self, view: u64, ev: Event) {
        let target = if let Ok(st) = self.state.lock() {
            st.views.get(&view).map(|e| (e.sink.clone(), Arc::clone(&e.view_gate)))
        } else {
            None
        };
        if let Some((sink, vg)) = target {
            if let Ok(charge) = vg.admit(&ev) {
                let _ = sink.send(Posted::event(ev, Some(charge)));
            }
        }
    }

    fn kill_pid_and_reap(&self) {
        if let Ok(mut guard) = self.child.lock() {
            if let Some(child) = guard.as_mut() {
                if matches!(child.try_wait(), Ok(None)) {
                    if self.pid > 0 && self.pid <= i32::MAX as u32 {
                        // SAFETY: `child.try_wait()` returned `Ok(None)`, so `self.pid` is still our live child.
                        unsafe {
                            libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
                        }
                    }
                    let _ = child.try_wait();
                }
                if let Ok(Some(status)) = child.try_wait() {
                    note_exit(status);
                    *guard = None;
                }
                return;
            }
        }
        #[cfg(test)]
        if self.kill_external_pid && self.pid > 0 && self.pid <= i32::MAX as u32 {
            // SAFETY: test-only path where `Helper::for_test` holds a child pid owned outside `Helper`.
            unsafe {
                libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }

    pub(crate) fn fail_all_views(&self, _why: &str) {
        if self.dead.swap(true, Ordering::SeqCst) {
            return;
        }
        crate::rlog!("webhost: helper process {} failed", self.pid);
        self.kill_pid_and_reap();
        if let Some(w) = &self.wake_write {
            let b = [1u8; 1];
            let _ = unsafe { libc::write(w.as_raw_fd(), b.as_ptr().cast(), 1) };
        }
        let targets: Vec<(u64, Sink, Arc<ViewGate>, bool)> = if let Ok(mut st) = self.state.lock() {
            st.pending.clear();
            st.pending_blobs.clear();
            st.pending_trees.clear();
            st.pending_scripts.clear();
            st.pending_ext_adds.clear();
            st.pending_acks.clear();
            st.pending_closes.clear();
            st.pending_replies.clear();
            st.views
                .drain()
                .map(|(id, e)| (id, e.sink, e.view_gate, e.pending_clears > 0))
                .collect()
        } else {
            Vec::new()
        };
        for (view, sink, vg, clearing) in targets {
            if clearing {
                let ev = Event::DataCleared { view, ok: false };
                if let Ok(charge) = vg.admit(&ev) {
                    let _ = sink.send(Posted::event(ev, Some(charge)));
                }
            }
            let ev = Event::ProcessFailed {
                view,
                kind: webhost::PROCESS_BROWSER_EXITED,
            };
            if let Ok(charge) = vg.admit(&ev) {
                let _ = sink.send(Posted::event(ev, Some(charge)));
            }
        }
    }

    pub(crate) fn frame_quad(&self, view: u64, rect: Rect) -> Option<ImageQuad> {
        let st = self.state.lock().ok()?;
        st.views.get(&view)?.frames.frame_quad(view, rect)
    }

    pub(crate) fn take_frame_dirty(&self, view: u64) -> bool {
        let Ok(mut st) = self.state.lock() else { return false };
        st.views
            .get_mut(&view)
            .is_some_and(|v| v.frames.take_dirty())
    }

    pub(crate) fn frames_drawn(&self, view: u64) -> Option<u64> {
        let st = self.state.lock().ok()?;
        Some(st.views.get(&view)?.frames.seq())
    }

    pub(crate) fn latest_rgba(&self, view: u64) -> Option<(u32, u32, Arc<Vec<u8>>)> {
        let st = self.state.lock().ok()?;
        let cur = st.views.get(&view)?.frames.current()?;
        Some((cur.w, cur.h, Arc::clone(&cur.pixels)))
    }

    pub(crate) fn record_pending_ack(&self, view: u64, slot: u8) {
        if let Ok(mut st) = self.state.lock() {
            if !st.pending_acks.contains(&(view, slot)) && st.pending_acks.len() < MAX_PENDING_ACKS {
                st.pending_acks.push_back((view, slot));
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_acks_snapshot(&self) -> Vec<(u64, u8)> {
        self.state
            .lock()
            .map_or_else(|_| Vec::new(), |st| st.pending_acks.iter().copied().collect())
    }

    /// A tick's sends: once the socket takes bytes again, what was held back goes out.
    pub(crate) fn tick_send(&self) {
        if self.congested.load(Ordering::Relaxed) && self.poll_writable() {
            self.congested.store(false, Ordering::Relaxed);
        }
        self.flush_pending();
    }

    fn flush_pending(&self) {
        loop {
            let ack = if let Ok(mut st) = self.state.lock() {
                st.pending_acks.pop_front()
            } else {
                None
            };
            let Some((view, buf)) = ack else { break };
            if let Err("browser helper is busy") = self.send_raw(&ToHelper::FrameAck { view, buf }, None) {
                if let Ok(mut st) = self.state.lock() {
                    if !st.pending_acks.contains(&(view, buf)) {
                        st.pending_acks.push_front((view, buf));
                    }
                }
                break;
            }
        }
        loop {
            let view = if let Ok(mut st) = self.state.lock() {
                st.pending_closes.pop_front()
            } else {
                None
            };
            let Some(view) = view else { break };
            if let Err("browser helper is busy") = self.send_raw(&ToHelper::CloseView { view }, None) {
                if let Ok(mut st) = self.state.lock() {
                    st.pending_closes.push_front(view);
                }
                break;
            }
        }
        loop {
            let msg = self.state.lock().ok().and_then(|mut st| st.pending_replies.pop_front());
            let Some(msg) = msg else { break };
            if let Err("browser helper is busy") = self.send_raw(&msg, None) {
                if let Ok(mut st) = self.state.lock() {
                    st.pending_replies.push_front(msg);
                }
                break;
            }
        }
    }

    fn oldest_pending(&self) -> Option<Instant> {
        let st = self.state.lock().ok()?;
        st.pending.front().map(|r| r.at)
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.send_raw(&ToHelper::Quit, None);
        if let Some(w) = &self.wake_write {
            let b = [1u8; 1];
            let _ = unsafe { libc::write(w.as_raw_fd(), b.as_ptr().cast(), 1) };
        }
        if let Ok(mut guard) = self.child.lock() {
            if let Some(mut child) = guard.take() {
                if matches!(child.try_wait(), Ok(None)) {
                    if self.pid > 0 && self.pid <= i32::MAX as u32 {
                        unsafe {
                            libc::kill(self.pid as libc::pid_t, libc::SIGKILL);
                        }
                    }
                    reap_child_detached(child);
                }
            }
        }
    }
}

fn remove_pending_locked(st: &mut HelperState, key: PendingKey) -> bool {
    if let Some(pos) = st.pending.iter().position(|r| r.key == key) {
        st.pending.remove(pos);
        true
    } else {
        false
    }
}

impl ViewEntry {
    fn allow_world_event(&mut self, now: Instant) -> bool {
        self.world_limiter
            .allow(now, Duration::from_secs(1), WORLD_EVENTS_PER_SEC)
    }

    fn allow_non_droppable(&mut self, now: Instant) -> bool {
        self.non_droppable_limiter
            .allow(now, Duration::from_secs(1), NON_DROPPABLE_EVENTS_PER_SEC)
    }

    fn record_abuse_or_ok(&mut self, now: Instant) -> bool {
        self.abuse_limiter
            .allow(now, Duration::from_secs(1), ABUSE_EVENTS_PER_SEC)
    }
}

fn check_and_record_perm(helper: &Helper, view: u64, kind: PermKind, token: u64) -> Option<bool> {
    let mut st = helper.state.lock().ok()?;
    let entry = st.views.get_mut(&view)?;
    let enabled = match kind {
        PermKind::Permission => entry.setup.permissions,
        PermKind::BasicAuth => entry.setup.basic_auth,
    };
    if !enabled {
        return Some(false);
    }
    let key = (kind, token);
    if entry.pending_perms.contains(&key) {
        return Some(false);
    }
    let pending = entry.pending_perms.len();
    if entry.perm_limiter.allow(Instant::now(), pending) {
        entry.pending_perms.insert(key);
        Some(true)
    } else {
        Some(false)
    }
}

fn check_and_record_note(helper: &Helper, view: u64, token: u64) -> Option<bool> {
    let mut st = helper.state.lock().ok()?;
    let entry = st.views.get_mut(&view)?;
    if !entry.setup.permissions {
        return Some(false);
    }
    if entry.held_notes.contains(&token) {
        return Some(false);
    }
    let held = entry.held_notes.len();
    if entry.note_limiter.allow(Instant::now(), held) {
        entry.held_notes.insert(token);
        Some(true)
    } else {
        Some(false)
    }
}

fn maybe_new_window(entry: &mut ViewEntry, view: u64, uri: &str, user: bool) -> Option<Event> {
    let suppressed = entry
        .setup
        .suppress_interruptions
        .as_ref()
        .is_some_and(|f| f.load(Ordering::SeqCst));
    let capped = webhost::cap_url(uri).0;
    if !entry.setup.new_windows || suppressed || !webhost::new_window_scheme_ok(&capped) {
        return None;
    }
    if let Some((ref prev, at)) = entry.last_new_window
        && at.elapsed() <= Duration::from_millis(250)
        && *prev == capped
    {
        entry.last_new_window = None;
        return None;
    }
    let pending = entry.view_gate.new_windows_pending();
    if !entry.new_windows.allow(Instant::now(), user, pending) {
        return None;
    }
    entry.last_new_window = Some((capped.clone(), Instant::now()));
    Some(Event::NewWindow { view, url: capped })
}

fn decide_policy(entry: &mut ViewEntry, view: u64, info: NavInfoWire) -> (PolicyActWire, Vec<Event>) {
    if info.new_window {
        let ev = maybe_new_window(entry, view, &info.target, info.user);
        return (PolicyActWire::Ignore, ev.into_iter().collect());
    }

    let mut by_termurion = false;
    if let Some((t_url, at)) = entry.termurion_uri.clone() {
        if at.elapsed() > Duration::from_secs(30) {
            entry.termurion_uri = None;
        } else if termurion_web_ipc::same_canonical_nav_uri(&t_url, &info.target, false) {
            entry.termurion_uri = None;
            by_termurion = true;
        }
    }

    if !info.is_main_frame && !by_termurion {
        let suppressed = entry
            .setup
            .suppress_interruptions
            .as_ref()
            .is_some_and(|f| f.load(Ordering::SeqCst));
        let by_model = entry.model_nav.is_some();
        let scheme = webhost::scheme_of(&info.target);
        let local_src_escape = info
            .source
            .as_deref()
            .is_some_and(|src| matches!(webhost::scheme_of(src).as_str(), "iterm2-file" | "iterm2-ssh"));
        let (_, over) = webhost::cap_url(&info.target);
        let gate = entry
            .setup
            .nav_gate
            .as_ref()
            .map(|g| g.load(Ordering::SeqCst));
        let gate_blocked =
            webhost::nav_gate(gate, &info.target, false, over) != webhost::GateAct::Open;
        let cancel = local_src_escape
            || gate_blocked
            || webhost::frame_nav_cancelled(&info.target)
            || (entry.setup.guard_local_schemes && scheme == "file")
            || entry
                .setup
                .allowed_schemes
                .as_ref()
                .is_some_and(|list| !webhost::scheme_ok(&info.target, list))
            || ((by_model || suppressed) && webhost::private_host(&info.target))
            || (suppressed
                && entry
                    .setup
                    .hover_allowlist
                    .as_ref()
                    .is_some_and(|a| info.target != "about:blank" && !a.allows(&info.target)));
        let act = if cancel {
            PolicyActWire::Ignore
        } else {
            PolicyActWire::Use
        };
        return (act, Vec::new());
    }

    let nav_id = info.nav;
    if by_termurion {
        entry.termurion_nav = (nav_id != 0).then_some(nav_id);
    } else if !info.redirect {
        entry.termurion_nav = None;
    }
    let termurion_chain = info.redirect && nav_id != 0 && entry.termurion_nav == Some(nav_id);

    if !info.redirect {
        let model = !by_termurion
            && nav_id != 0
            && entry
                .model_load
                .take()
                .is_some_and(|at| at.elapsed() <= Duration::from_secs(30));
        entry.model_nav = model.then_some(nav_id);
    }
    let by_model = nav_id != 0 && entry.model_nav == Some(nav_id);

    let suppressed = entry
        .setup
        .suppress_interruptions
        .as_ref()
        .is_some_and(|f| f.load(Ordering::SeqCst));
    let hover_allowlist = if suppressed {
        entry.setup.hover_allowlist.clone()
    } else {
        None
    };
    let policy = webhost::NavPolicy {
        guard_local_schemes: entry.setup.guard_local_schemes,
        allowed_schemes: entry.setup.allowed_schemes.clone(),
        local_root: entry.view_gate.local_root(),
        hover_allowlist,
    };
    let nav_info = webhost::NavInfo {
        target: &info.target,
        source: webhost::redirect_source(info.source.as_deref(), termurion_chain),
        user: info.user,
        redirect: info.redirect,
        by_termurion,
        by_model,
    };
    let kind = if info.is_history { webhost::NAV_KIND_HISTORY } else { 0 };
    let web_to_about = !by_termurion
        && webhost::scheme_of(&info.target) == "iterm2-about"
        && (info.redirect
            || info
                .source
                .as_deref()
                .is_some_and(|src| webhost::scheme_of(src) != "iterm2-about"));
    let allowed = !webhost::history_refused(kind, &info.target)
        && !web_to_about
        && webhost::nav_verdict(&nav_info, &policy, &super::linux_file_url_local);
    let (capped, over) = webhost::cap_url(&info.target);

    if !allowed {
        let ev = (!suppressed && webhost::refused_click(&nav_info, allowed)).then_some(
            Event::Refused {
                view,
                url: capped,
                user: info.user,
            },
        );
        return (PolicyActWire::Ignore, ev.into_iter().collect());
    }

    let gate = entry
        .setup
        .nav_gate
        .as_ref()
        .map(|g| g.load(Ordering::SeqCst));
    match webhost::nav_gate(gate, &info.target, by_termurion, over) {
        webhost::GateAct::Cancel => (PolicyActWire::Ignore, Vec::new()),
        webhost::GateAct::Park => (
            PolicyActWire::Park,
            vec![Event::Parked {
                view,
                url: capped,
                user: info.user,
                redirect: info.redirect,
                by_termurion,
                history: info.is_history,
                source: info.source,
            }],
        ),
        webhost::GateAct::Open => {
            if entry.setup.redirect_file_urls && webhost::scheme_of(&info.target) == "file" {
                let ev = (!over && webhost::file_redirect_allowed(info.source.as_deref(), by_termurion))
                    .then_some(Event::FileRedirect { view, uri: capped });
                (PolicyActWire::Ignore, ev.into_iter().collect())
            } else {
                (PolicyActWire::Use, Vec::new())
            }
        }
    }
}

/// Checks helper reply deadlines against `now`. Any helper whose oldest unanswered request
/// exceeds `HELPER_REPLY_BUDGET` is killed by PID and all its views receive `ProcessFailed`.
pub(crate) fn check_timeouts_at(helpers: &[Arc<Helper>], now: Instant) {
    for h in helpers {
        if h.is_dead() {
            continue;
        }
        if let Some(oldest) = h.oldest_pending() {
            if now.saturating_duration_since(oldest) > HELPER_REPLY_BUDGET {
                h.fail_all_views("helper reply timeout");
            }
        }
    }
}

pub(crate) fn web_tick_helpers() {
    let live: Vec<Arc<Helper>> = if let Ok(mut reg) = helpers_reg().lock() {
        reg.retain(|h| !h.is_dead());
        reg.clone()
    } else {
        return;
    };
    for h in &live {
        h.tick_send();
        if let Ok(mut guard) = h.child.lock() {
            if let Some(child) = guard.as_mut() {
                if let Ok(Some(status)) = child.try_wait() {
                    *guard = None;
                    drop(guard);
                    note_exit(status);
                    h.fail_all_views("helper exited");
                    continue;
                }
            }
        }
    }
    check_timeouts_at(&live, Instant::now());
}

pub(crate) fn close_all_helpers() {
    let list: Vec<Arc<Helper>> = if let Ok(mut reg) = helpers_reg().lock() {
        std::mem::take(&mut *reg)
    } else {
        Vec::new()
    };
    for h in list {
        h.fail_all_views("shutdown");
    }
}

pub(crate) fn take_any_frame_dirty(view: u64) -> bool {
    let Ok(reg) = helpers_reg().lock() else { return false };
    for h in reg.iter() {
        if h.take_frame_dirty(view) {
            return true;
        }
    }
    false
}

pub(crate) fn any_frames_drawn(view: u64) -> u64 {
    let Ok(reg) = helpers_reg().lock() else { return 0 };
    reg.iter().find_map(|h| h.frames_drawn(view)).unwrap_or(0)
}

pub(crate) fn any_frame_quad(view: u64, rect: Rect) -> Option<ImageQuad> {
    let Ok(reg) = helpers_reg().lock() else { return None };
    for h in reg.iter() {
        if let Some(q) = h.frame_quad(view, rect) {
            return Some(q);
        }
    }
    None
}

/// Non-blocking WebKitGTK runtime check. Spawns at most one background probe worker running
/// `termurion-web-gtk --probe` with a 3-second deadline and returns `Ok("pending")` while running.
pub(crate) fn probe_runtime_version(helper_bin: Option<std::path::PathBuf>) -> Result<String, i32> {
    let mut cache = probe_cache().lock().unwrap_or_else(|e| e.into_inner());
    match &*cache {
        ProbeState::Done(res) => return res.clone(),
        ProbeState::Running => return Ok("pending".to_string()),
        ProbeState::Idle => {}
    }
    let Some(bin) = helper_bin else {
        return Err(-1);
    };
    *cache = ProbeState::Running;
    drop(cache);
    let started = std::thread::Builder::new()
        .name("web-gtk-probe".into())
        .spawn(move || {
            let res = run_probe_with_deadline(&bin);
            let mut cache = probe_cache().lock().unwrap_or_else(|e| e.into_inner());
            *cache = ProbeState::Done(res);
        });
    if started.is_err() {
        let mut cache = probe_cache().lock().unwrap_or_else(|e| e.into_inner());
        *cache = ProbeState::Done(Err(-1));
        return Err(-1);
    }
    Ok("pending".to_string())
}

fn parse_probe_output(text: &str) -> Result<String, i32> {
    let line = text.lines().next().unwrap_or("").trim();
    let ver = line.strip_prefix("webkit ").ok_or(-1)?.trim();
    let mut parts = ver.split('.');
    let maj: u32 = parts.next().ok_or(-1)?.parse().map_err(|_| -1)?;
    let min: u32 = parts.next().ok_or(-1)?.parse().map_err(|_| -1)?;
    let mic: u32 = parts.next().ok_or(-1)?.parse().map_err(|_| -1)?;
    if parts.next().is_some() {
        return Err(-1);
    }
    if maj > 2 || (maj == 2 && min >= 40) {
        Ok(format!("{maj}.{min}.{mic}"))
    } else {
        Err(-1)
    }
}

fn quarantine_finished(path: &Path, dl_url: &str) -> Result<(), String> {
    let source = crate::browser_download::mark_url(dl_url);
    if crate::inert_files::mark_strict(path, source.as_deref()).is_err() {
        if let Ok(local) = crate::localfs::judge_io(path) {
            let _ = crate::localfs::remove_file(&local);
        }
        return Err("Failed to quarantine".to_string());
    }
    Ok(())
}

fn allow_non_droppable_view(helper: &Helper, view: u64) -> Result<bool, ()> {
    let Ok(mut st) = helper.state.lock() else {
        return Ok(false);
    };
    let Some(entry) = st.views.get_mut(&view) else {
        return Ok(false);
    };
    let now = Instant::now();
    if entry.allow_non_droppable(now) {
        return Ok(true);
    }
    if !entry.record_abuse_or_ok(now) {
        return Err(());
    }
    Ok(false)
}

/// Takes the tree request a reply answers; false when none was asked.
fn take_pending_tree(helper: &Helper, view: u64, token: u64) -> bool {
    let Ok(mut st) = helper.state.lock() else {
        return false;
    };
    let asked = st.views.contains_key(&view) && st.pending_trees.remove(&(view, token));
    if asked {
        remove_pending_locked(&mut st, PendingKey::Call(view, token));
    }
    asked
}

fn tree_from_wire(frames: Vec<FrameResourcesWire>) -> Vec<FrameResources> {
    frames
        .into_iter()
        .map(|f| FrameResources { frame: f.frame.map(webhost::FrameId), url: f.url, resources: f.resources })
        .collect()
}

fn read_tree_blob(len: usize, fd: Option<&OwnedFd>) -> Result<Vec<FrameResources>, String> {
    let bad = || "bad resource tree".to_string();
    let fd = fd.filter(|_| len <= termurion_web_ipc::msg::MAX_TREE_BLOB).ok_or_else(bad)?;
    let mapping = termurion_web_ipc::map_ro(fd.as_fd(), len).map_err(|_| bad())?;
    let frames = termurion_web_ipc::msg::decode_resource_tree(&mapping.as_slice()[..len]).map_err(|_| bad())?;
    Ok(tree_from_wire(frames))
}

fn record_view_abuse(helper: &Helper, view: u64) -> Result<(), ()> {
    let Ok(mut st) = helper.state.lock() else {
        return Ok(());
    };
    if let Some(entry) = st.views.get_mut(&view)
        && !entry.record_abuse_or_ok(Instant::now())
    {
        return Err(());
    }
    Ok(())
}

fn map_event_wire(helper: &Helper, view: u64, ev: EventWire) -> Result<Option<Event>, ()> {
    match ev {
        EventWire::Created => {
            if helper.take_pending_create(view)? {
                Ok(Some(Event::Created(view)))
            } else {
                Ok(None)
            }
        }
        EventWire::Failed { why } => {
            if helper.take_pending_create(view)? {
                Ok(Some(Event::Failed(view, why)))
            } else {
                Ok(None)
            }
        }
        EventWire::ProcessFailed { kind } => {
            Ok(allow_non_droppable_view(helper, view)?.then_some(Event::ProcessFailed { view, kind }))
        }
        EventWire::Navigated { ok, status, http, url, nav } => Ok(
            allow_non_droppable_view(helper, view)?.then(|| Event::Navigated {
                view,
                ok,
                status,
                http,
                url: webhost::cap_url(&url).0,
                nav,
            }),
        ),
        EventWire::Source { url } => Ok(Some(Event::Source(view, webhost::cap_url(&url).0))),
        EventWire::Title { title } => Ok(Some(Event::Title(view, webhost::clean_title(&title)))),
        EventWire::Favicon { bytes } => {
            Ok(webhost::favicon_ok(&bytes).then_some(Event::Favicon(view, bytes)))
        }
        EventWire::Message { json, source } => Ok((json.len() <= webhost::MAX_MESSAGE)
            .then(|| Event::Message { view, json, source: webhost::cap_url(&source).0 })),
        EventWire::ScriptDone { token, ok, text } => {
            enum ScriptMatch {
                Script,
                CaptureErr,
                Unexpected,
            }
            let matched = if let Ok(mut st) = helper.state.lock() {
                if !st.views.contains_key(&view) {
                    ScriptMatch::Unexpected
                } else if st.pending_scripts.remove(&(view, token)) {
                    remove_pending_locked(&mut st, PendingKey::Call(view, token));
                    ScriptMatch::Script
                } else if !ok
                    && matches!(st.pending_blobs.get(&(view, token)), Some(BlobKind::Capture))
                {
                    st.pending_blobs.remove(&(view, token));
                    remove_pending_locked(&mut st, PendingKey::Call(view, token));
                    ScriptMatch::CaptureErr
                } else {
                    ScriptMatch::Unexpected
                }
            } else {
                ScriptMatch::Unexpected
            };
            match matched {
                ScriptMatch::Script => Ok(Some(Event::ScriptDone {
                    view,
                    token,
                    json: if ok { Ok(text) } else { Err(text) },
                })),
                ScriptMatch::CaptureErr => Ok(Some(Event::ScriptDone {
                    view,
                    token,
                    json: Err(text),
                })),
                ScriptMatch::Unexpected => {
                    crate::dlog!("webhost: dropped unsolicited script reply");
                    record_view_abuse(helper, view)?;
                    Ok(None)
                }
            }
        }
        EventWire::NewWindow { url } => {
            let Ok(mut st) = helper.state.lock() else { return Ok(None) };
            let Some(entry) = st.views.get_mut(&view) else { return Ok(None) };
            Ok(maybe_new_window(entry, view, &url, true))
        }
        EventWire::Key { .. } => {
            crate::dlog!("webhost: dropped spoofed helper event");
            record_view_abuse(helper, view)?;
            Ok(None)
        }
        EventWire::Focus { gained } => {
            Ok(allow_non_droppable_view(helper, view)?.then_some(Event::Focus(view, gained)))
        }
        EventWire::History { back, forward } => Ok(Some(Event::History { view, back, forward })),
        EventWire::Loading { loading } => Ok(Some(Event::Loading(view, loading))),
        EventWire::Request { token, url, context, top_url } => {
            let accepted = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                if entry.pending_requests.contains(&token)
                    || entry.pending_requests.len() >= MAX_PENDING_REQUESTS
                {
                    if !entry.record_abuse_or_ok(Instant::now()) {
                        return Err(());
                    }
                    Some(false)
                } else {
                    entry.pending_requests.insert(token);
                    Some(true)
                }
            } else {
                None
            };
            match accepted {
                Some(true) => Ok(Some(Event::Request {
                    view,
                    token,
                    url: webhost::cap_url(&url).0,
                    context,
                    top_url: webhost::cap_url(&top_url).0,
                })),
                Some(false) => {
                    helper.send_reply(ToHelper::Answer {
                        view,
                        token,
                        answer: AnswerWire::RequestBlock,
                    });
                    Ok(None)
                }
                None => Ok(None),
            }
        }
        EventWire::ExternalUri { url, user } => {
            Ok(Some(Event::ExternalUri { view, url: webhost::cap_url(&url).0, user }))
        }
        EventWire::Refused { url, user } => Ok(
            allow_non_droppable_view(helper, view)?
                .then(|| Event::Refused { view, url: webhost::cap_url(&url).0, user }),
        ),
        EventWire::DataCleared { ok } => {
            let expected = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
                && entry.pending_clears > 0
            {
                entry.pending_clears -= 1;
                true
            } else {
                false
            };
            if !expected {
                record_view_abuse(helper, view)?;
            }
            Ok(expected.then_some(Event::DataCleared { view, ok }))
        }
        EventWire::FrameCreated { frame, name } => {
            Ok(Some(Event::FrameCreated { view, frame: PageFrameId(frame), name }))
        }
        EventWire::FrameGone { frame } => {
            Ok(Some(Event::FrameGone { view, frame: PageFrameId(frame) }))
        }
        EventWire::FrameMessage { frame, json, source } => Ok((json.len() <= webhost::MAX_MESSAGE)
            .then(|| Event::FrameMessage {
                view,
                frame: PageFrameId(frame),
                json,
                source: webhost::cap_url(&source).0,
            })),
        EventWire::Starting { url, kind, user, redirect, nav } => Ok(
            allow_non_droppable_view(helper, view)?.then(|| Event::Starting {
                view,
                url: webhost::cap_url(&url).0,
                kind,
                user,
                redirect,
                nav,
            }),
        ),
        EventWire::Policy { token, info } => {
            let decision = {
                let Ok(mut st) = helper.state.lock() else { return Ok(None) };
                let Some(entry) = st.views.get_mut(&view) else { return Ok(None) };
                decide_policy(entry, view, info)
            };
            let (act, mut events) = decision;
            helper.send_reply(ToHelper::Answer {
                view,
                token,
                answer: AnswerWire::Policy { act },
            });
            let mut gated = Vec::with_capacity(events.len());
            for ev in events.drain(..) {
                let keep = match &ev {
                    Event::Parked { .. } | Event::FileRedirect { .. } | Event::Refused { .. } => {
                        allow_non_droppable_view(helper, view)?
                    }
                    _ => true,
                };
                if keep {
                    gated.push(ev);
                }
            }
            let last = gated.pop();
            for ev in gated {
                helper.post_event(view, ev);
            }
            Ok(last)
        }
        EventWire::DocumentMethod { nav, method } => Ok(
            allow_non_droppable_view(helper, view)?
                .then(|| Event::DocumentMethod { view, nav, method: webhost::bounded_method(&method) }),
        ),
        EventWire::ContextMenu { token, target } => {
            let accepted = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                if !entry.setup.context_menu
                    || entry.pending_menus.contains(&token)
                    || entry.active_menus.contains(&token)
                    || entry.pending_menus.len() >= webhost::MAX_PENDING_MENUS
                {
                    if !entry.record_abuse_or_ok(Instant::now()) {
                        return Err(());
                    }
                    Some(false)
                } else {
                    entry.pending_menus.insert(token);
                    Some(true)
                }
            } else {
                None
            };
            match accepted {
                Some(true) => {
                    let target = MenuTarget {
                        kind: target.kind,
                        editable: target.editable,
                        main_frame: target.main_frame,
                        page_uri: target.page_uri,
                        frame_uri: target.frame_uri,
                        link: target.link,
                        link_text: target.link_text,
                        source: target.source,
                        selection: target.selection,
                        x: target.x,
                        y: target.y,
                    }
                    .capped();
                    Ok(Some(Event::ContextMenu { view, token, target }))
                }
                Some(false) => {
                    helper.send_reply(ToHelper::Answer {
                        view,
                        token,
                        answer: AnswerWire::ContextMenu { entries: Vec::new() },
                    });
                    Ok(None)
                }
                None => Ok(None),
            }
        }
        EventWire::ContextMenuPicked { token, id } => {
            let tracked = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                if let Some(pos) = entry.active_menus.iter().position(|t| *t == token) {
                    entry.active_menus.remove(pos);
                    true
                } else {
                    if !entry.record_abuse_or_ok(Instant::now()) {
                        return Err(());
                    }
                    false
                }
            } else {
                false
            };
            Ok(tracked.then_some(Event::ContextMenuPicked { view, token, id }))
        }
        EventWire::Permission { token, kind, uri } => {
            let Some(allowed) = check_and_record_perm(helper, view, PermKind::Permission, token) else {
                return Ok(None);
            };
            if !allowed {
                record_view_abuse(helper, view)?;
                helper.send_reply(ToHelper::Answer { view, token, answer: AnswerWire::Permission { allow: false } });
                return Ok(None);
            }
            Ok(Some(Event::Permission { view, token, kind, uri: webhost::cap_url(&uri).0 }))
        }
        EventWire::NotificationShown { token, origin, title, body } => {
            let Some(allowed) = check_and_record_note(helper, view, token) else {
                return Ok(None);
            };
            if !allowed {
                record_view_abuse(helper, view)?;
                helper.send_reply(ToHelper::Call {
                    view,
                    token: 0,
                    op: Op::NotificationReport {
                        report_token: token,
                        report: NoteReportWire::Release,
                    },
                });
                return Ok(None);
            }
            Ok(Some(Event::NotificationShown {
                view,
                token,
                origin: webhost::cap_url(&origin).0,
                title: webhost::cap_note_title(&title),
                body: webhost::cap_note_body(&body),
            }))
        }
        EventWire::NotificationClosed { token } => {
            let tracked = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                if entry.held_notes.remove(&token) {
                    true
                } else {
                    if !entry.record_abuse_or_ok(Instant::now()) {
                        return Err(());
                    }
                    false
                }
            } else {
                false
            };
            Ok(tracked.then_some(Event::NotificationClosed { view, token }))
        }
        EventWire::AudioPlaying { playing } => Ok(Some(Event::AudioPlaying { view, playing })),
        EventWire::Committed { nav } => {
            Ok(allow_non_droppable_view(helper, view)?.then_some(Event::Committed { view, nav }))
        }
        EventWire::Response { nav, status } => Ok(
            allow_non_droppable_view(helper, view)?.then_some(Event::Response { view, nav, status }),
        ),
        EventWire::BasicAuth { token, uri, challenge } => {
            let Some(allowed) = check_and_record_perm(helper, view, PermKind::BasicAuth, token) else {
                return Ok(None);
            };
            if !allowed {
                record_view_abuse(helper, view)?;
                helper.send_reply(ToHelper::Answer {
                    view,
                    token,
                    answer: AnswerWire::BasicAuth { credentials: None },
                });
                return Ok(None);
            }
            Ok(Some(Event::BasicAuth {
                view,
                token,
                uri: webhost::cap_url(&uri).0,
                challenge: webhost::cap_note_body(&challenge),
            }))
        }
        EventWire::DownloadStarting { token, url, total } => {
            let capped = webhost::cap_url(&url).0;
            let outcome = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                if !entry.setup.downloads {
                    Err(false)
                } else if entry.pending_downloads.contains_key(&token)
                    || entry.pending_downloads.len() >= 64
                    || !entry.dl_limiter.allow(
                        Instant::now(),
                        entry.pending_downloads.len() + entry.active_downloads.len(),
                    )
                {
                    Err(true)
                } else {
                    entry.pending_downloads.insert(token, capped.clone());
                    Ok(())
                }
            } else {
                return Ok(None);
            };
            match outcome {
                Ok(()) => Ok(Some(Event::DownloadStarting { view, token, url: capped, total })),
                Err(notify_refused) => {
                    helper.send_reply(ToHelper::Answer {
                        view,
                        token,
                        answer: AnswerWire::Download { id: 0, path: None },
                    });
                    if notify_refused && allow_non_droppable_view(helper, view)? {
                        Ok(Some(Event::DownloadRefused { view }))
                    } else {
                        Ok(None)
                    }
                }
            }
        }
        EventWire::DownloadProgress { id, received, total } => {
            let active = helper.state.lock().is_ok_and(|st| {
                st.views
                    .get(&view)
                    .is_some_and(|e| e.active_downloads.contains_key(&id))
            });
            Ok(active.then_some(Event::DownloadProgress { view, id, received, total }))
        }
        EventWire::DownloadDone { id, ok, why } => {
            let tracked = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                entry.active_downloads.remove(&id)
            } else {
                None
            };
            let Some((dest_path, dl_url)) = tracked else {
                record_view_abuse(helper, view)?;
                return Ok(None);
            };
            let result = if ok {
                quarantine_finished(&dest_path, &dl_url)
            } else {
                Err(why.unwrap_or_else(|| "download failed".to_string()))
            };
            Ok(Some(Event::DownloadDone { view, id, result }))
        }
        EventWire::DownloadRefused => {
            let enabled = helper
                .state
                .lock()
                .is_ok_and(|st| st.views.get(&view).is_some_and(|e| e.setup.downloads));
            if !enabled {
                record_view_abuse(helper, view)?;
                return Ok(None);
            }
            Ok(allow_non_droppable_view(helper, view)?.then_some(Event::DownloadRefused { view }))
        }
        EventWire::Extensions { list } => {
            let expected = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
                && entry.pending_ext_lists > 0
            {
                entry.pending_ext_lists -= 1;
                remove_pending_locked(&mut st, PendingKey::Extensions(view));
                true
            } else {
                false
            };
            if !expected {
                record_view_abuse(helper, view)?;
            }
            Ok(expected.then_some(Event::Extensions { view, list }))
        }
        EventWire::ExtensionAdded { token, ok, id, name, why } => {
            let folder = if let Ok(mut st) = helper.state.lock() {
                if st.views.contains_key(&view) {
                    let removed = st.pending_ext_adds.remove(&(view, token));
                    if removed.is_some() {
                        remove_pending_locked(&mut st, PendingKey::Call(view, token));
                    }
                    removed
                } else {
                    None
                }
            } else {
                None
            };
            let Some(folder) = folder else {
                record_view_abuse(helper, view)?;
                return Ok(None);
            };
            let result = if ok { Ok((id, name)) } else { Err(why) };
            Ok(Some(Event::ExtensionAdded { view, folder, result }))
        }
        EventWire::WorldMessage { frame, origin, payload } => Ok((payload.len() <= webhost::MAX_MESSAGE)
            .then(|| Event::WorldMessage {
                view,
                frame: frame.map(webhost::FrameId),
                origin: webhost::cap_url(&origin).0,
                payload,
            })),
        EventWire::WorldFrame { frame, alive } => {
            let emit = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                let now = Instant::now();
                let valid = match frame {
                    Some(fid) if alive => {
                        !entry.frame_ids.contains(&fid)
                            && entry.frame_ids.len() < crate::devtools::MAX_FRAMES
                    }
                    Some(fid) => entry.frame_ids.contains(&fid),
                    None => true,
                };
                if !valid {
                    if !entry.record_abuse_or_ok(now) {
                        return Err(());
                    }
                    false
                } else if !entry.allow_world_event(now) {
                    if !entry.record_abuse_or_ok(now) {
                        return Err(());
                    }
                    false
                } else {
                    if let Some(fid) = frame {
                        if alive {
                            entry.frame_ids.insert(fid);
                        } else {
                            entry.frame_ids.remove(&fid);
                        }
                    }
                    true
                }
            } else {
                false
            };
            Ok(emit.then(|| Event::WorldFrame {
                view,
                frame: frame.map(webhost::FrameId),
                alive,
            }))
        }
        EventWire::WorldReset => {
            let emit = if let Ok(mut st) = helper.state.lock()
                && let Some(entry) = st.views.get_mut(&view)
            {
                entry.frame_ids.clear();
                let now = Instant::now();
                if entry.allow_world_event(now) {
                    true
                } else {
                    if !entry.record_abuse_or_ok(now) {
                        return Err(());
                    }
                    false
                }
            } else {
                false
            };
            Ok(emit.then_some(Event::WorldReset { view }))
        }
        EventWire::ResourceTree { token, ok, frames, err } => {
            if !take_pending_tree(helper, view, token) {
                crate::dlog!("webhost: dropped unsolicited tree");
                record_view_abuse(helper, view)?;
                return Ok(None);
            }
            let result = if ok {
                Ok(tree_from_wire(frames))
            } else {
                Err(err.unwrap_or_else(|| "resource tree failed".to_string()))
            };
            Ok(Some(Event::ResourceTree { view, token, result }))
        }
        EventWire::ResourceReadFailed { token, why } => {
            let kind = if let Ok(mut st) = helper.state.lock() {
                if st.views.contains_key(&view) {
                    let k = st.pending_blobs.remove(&(view, token));
                    if k.is_some() {
                        remove_pending_locked(&mut st, PendingKey::Call(view, token));
                    }
                    k
                } else {
                    None
                }
            } else {
                None
            };
            match kind {
                Some(BlobKind::ResourceRead(_)) => {
                    Ok(Some(Event::ResourceRead { view, token, result: Err(why) }))
                }
                Some(BlobKind::Capture) => {
                    Ok(Some(Event::ScriptDone { view, token, json: Err(why) }))
                }
                Some(BlobKind::PrintPdf) => {
                    crate::dlog!("webhost: browser print failed");
                    Ok(None)
                }
                None => {
                    crate::dlog!("webhost: dropped unsolicited blob failure");
                    record_view_abuse(helper, view)?;
                    Ok(None)
                }
            }
        }
    }
}

/// Processes one decoded helper packet and its attached file descriptors.
/// Returns `false` when the helper violated protocol/FD invariants and was torn down.
pub(crate) fn process_helper_packet(
    helper: &Helper,
    hello_ok: &mut bool,
    msg: FromHelper,
    fds: Vec<OwnedFd>,
) -> bool {
    match msg {
        FromHelper::Hello { proto, webkit } => {
            if !fds.is_empty() {
                crate::dlog!("webhost: unexpected fd from helper");
                helper.fail_all_views("unexpected fd");
                return false;
            }
            helper.remove_pending(PendingKey::Hello);
            if check_hello(proto).is_err()
                || !(webkit.0 > 2 || (webkit.0 == 2 && webkit.1 >= 40))
            {
                helper.fail_all_views("incompatible helper");
                return false;
            }
            *hello_ok = true;
            true
        }
        FromHelper::Frame { view, buf: slot, w, h, stride, damage } => {
            if !*hello_ok {
                helper.fail_all_views("helper protocol order");
                return false;
            }
            let mut wake_sink = None;
            let applied = if let Ok(mut st) = helper.state.lock() {
                if let Some(entry) = st.views.get_mut(&view) {
                    let ok = entry.frames.apply_frame(
                        view,
                        slot,
                        w,
                        h,
                        stride,
                        damage,
                        fds.first().map(|f| f.as_fd()),
                    );
                    if ok {
                        wake_sink = Some(entry.sink.clone());
                    }
                    ok
                } else {
                    false
                }
            } else {
                false
            };
            if applied {
                if let Err("browser helper is busy") =
                    helper.send_raw(&ToHelper::FrameAck { view, buf: slot }, None)
                {
                    helper.record_pending_ack(view, slot);
                }
                if let Some(sink) = wake_sink {
                    sink.wake_now();
                }
            }
            true
        }
        FromHelper::Blob { view, token, len } => {
            if !*hello_ok {
                helper.fail_all_views("helper protocol order");
                return false;
            }
            let kind = if let Ok(mut st) = helper.state.lock() {
                if !st.views.contains_key(&view) {
                    None
                } else if let Some(kind) = st.pending_blobs.remove(&(view, token)) {
                    remove_pending_locked(&mut st, PendingKey::Call(view, token));
                    Some(kind)
                } else {
                    None
                }
            } else {
                None
            };
            // A tree too large for one packet comes as a blob.
            if kind.is_none() && take_pending_tree(helper, view, token) {
                let result = read_tree_blob(len, fds.first());
                helper.post_event(view, Event::ResourceTree { view, token, result });
                return true;
            }
            let Some(kind) = kind else {
                crate::dlog!("web blob dropped: view {} unexpected", view);
                return true;
            };
            let result = if len > kind.cap() || len > MAX_BLOB {
                crate::dlog!("web blob dropped: view {} over cap", view);
                Err("response too large".to_string())
            } else if let Some(fd) = fds.first() {
                match termurion_web_ipc::map_ro(fd.as_fd(), len) {
                    Ok(mapping) => Ok(mapping.as_slice()[..len].to_vec()),
                    Err(_) => {
                        crate::dlog!("web blob dropped: view {} unmapped", view);
                        Err("bad resource blob".to_string())
                    }
                }
            } else {
                crate::dlog!("web blob dropped: view {} missing fd", view);
                Err("missing resource blob".to_string())
            };
            match kind {
                BlobKind::ResourceRead(_) => {
                    helper.post_event(view, Event::ResourceRead { view, token, result });
                }
                BlobKind::Capture => {
                    let json = result.map(|bytes| {
                        use base64::Engine as _;
                        base64::engine::general_purpose::STANDARD.encode(&bytes)
                    });
                    helper.post_event(view, Event::ScriptDone { view, token, json });
                }
                BlobKind::PrintPdf => {
                    if let Ok(bytes) = result
                        && bytes.starts_with(b"%PDF-")
                    {
                        if let Some(slot) = try_acquire_print_slot() {
                            let _ = std::thread::Builder::new()
                                .name("web-gtk-print".into())
                                .spawn(move || {
                                    let _slot = slot;
                                    let mut setup = crate::platform::linux::print::Setup::default();
                                    if crate::platform::linux::print::print_pdf(
                                        "Web Page",
                                        &mut setup,
                                        &bytes,
                                    )
                                    .is_err()
                                    {
                                        crate::rlog!("webhost: browser print failed");
                                    }
                                });
                        } else if !PRINT_CAP_LOGGED.swap(true, Ordering::Relaxed) {
                            crate::dlog!("webhost: print concurrency limit reached, dropping print job");
                        }
                    }
                }
            }
            true
        }
        FromHelper::Event { view, ev } => {
            if !fds.is_empty() {
                crate::dlog!("webhost: unexpected fd from helper");
                helper.fail_all_views("unexpected fd");
                return false;
            }
            if !*hello_ok {
                helper.fail_all_views("helper protocol order");
                return false;
            }
            match map_event_wire(helper, view, ev) {
                Ok(Some(mapped)) => helper.post_event(view, mapped),
                Ok(None) => {}
                Err(()) => {
                    helper.fail_all_views("helper event flood");
                    return false;
                }
            }
            true
        }
        FromHelper::Fatal { why } => {
            if !fds.is_empty() {
                crate::dlog!("webhost: unexpected fd from helper");
                helper.fail_all_views("unexpected fd");
                return false;
            }
            if why == termurion_web_ipc::FATAL_NO_DISPLAY {
                note_no_display();
            }
            helper.fail_all_views(&why);
            false
        }
    }
}

// --- reader_thread ---

fn reap_child_detached(mut child: Child) {
    let _ = std::thread::Builder::new()
        .name("web-gtk-reap".into())
        .spawn(move || {
            let pid = child.id();
            if matches!(child.try_wait(), Ok(None)) && pid > 0 && pid <= i32::MAX as u32 {
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            let _ = child.wait();
        });
}

fn reap_child_on_exit(helper: &Helper) {
    let child = helper.child.lock().ok().and_then(|mut g| g.take());
    if let Some(mut child) = child {
        if matches!(child.try_wait(), Ok(None)) && helper.pid > 0 && helper.pid <= i32::MAX as u32 {
            unsafe {
                libc::kill(helper.pid as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = child.wait();
    }
}

fn run_probe_with_deadline(bin: &Path) -> Result<String, i32> {
    let mut cmd = build_helper_command(bin, 1, &current_env_pairs(), app_session());
    cmd.arg("--probe")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| -1)?;
    let pid = child.id();
    let Some(stdout) = child.stdout.take() else {
        if pid > 0 && pid <= i32::MAX as u32 {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = child.wait();
        return Err(-1);
    };
    let out_fd = stdout.as_raw_fd();
    unsafe {
        let flags = libc::fcntl(out_fd, libc::F_GETFL);
        if flags >= 0 {
            let _ = libc::fcntl(out_fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
    let start = Instant::now();
    let mut buf = [0u8; 256];
    let mut len = 0usize;
    let mut timed_out = false;
    loop {
        let elapsed = start.elapsed();
        if elapsed >= PROBE_DEADLINE {
            timed_out = true;
            break;
        }
        let rem_ms = (PROBE_DEADLINE - elapsed).as_millis().min(i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd { fd: out_fd, events: libc::POLLIN, revents: 0 };
        let rc = unsafe { libc::poll(&mut pfd, 1, rem_ms) };
        if rc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            break;
        }
        if rc == 0 {
            timed_out = true;
            break;
        }
        if len < buf.len() {
            let n = unsafe { libc::read(out_fd, buf[len..].as_mut_ptr().cast(), buf.len() - len) };
            if n > 0 {
                len += n as usize;
                continue;
            }
            if n == 0 {
                break;
            }
            let err = std::io::Error::last_os_error().raw_os_error();
            if err == Some(libc::EINTR) || err == Some(libc::EAGAIN) {
                continue;
            }
            break;
        } else {
            break;
        }
    }
    drop(stdout);
    if timed_out && pid > 0 && pid <= i32::MAX as u32 {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let status = match child.try_wait() {
        Ok(Some(st)) => Some(st),
        _ => {
            if !timed_out {
                // Probe wrote EOF; wait briefly before killing.
                let mut pfd = libc::pollfd { fd: -1, events: 0, revents: 0 };
                let _ = unsafe { libc::poll(&mut pfd, 0, 50) };
                if let Ok(Some(st)) = child.try_wait() {
                    Some(st)
                } else {
                    if pid > 0 && pid <= i32::MAX as u32 {
                        unsafe {
                            libc::kill(pid as libc::pid_t, libc::SIGKILL);
                        }
                    }
                    child.wait().ok()
                }
            } else {
                child.wait().ok()
            }
        }
    };
    if timed_out || !status.is_some_and(|s| s.success()) {
        return Err(-1);
    }
    let text = std::str::from_utf8(&buf[..len]).map_err(|_| -1)?;
    parse_probe_output(text)
}

fn spawn_reader(helper: Arc<Helper>, wake_read: OwnedFd) {
    let _ = std::thread::Builder::new()
        .name("web-gtk-reader".into())
        .spawn(move || reader_loop(&helper, wake_read));
}

fn reader_loop(helper: &Helper, wake_read: OwnedFd) {
    run_reader_loop(helper, wake_read);
    reap_child_on_exit(helper);
}

fn run_reader_loop(helper: &Helper, wake_read: OwnedFd) {
    let mut buf = Box::new([0u8; MAX_PACKET]);
    let mut hello_ok = false;
    loop {
        if helper.is_dead() {
            break;
        }
        let mut pfds = [
            libc::pollfd { fd: helper.sock.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: wake_read.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            helper.fail_all_views("helper poll failed");
            break;
        }
        if (pfds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
        if (pfds[0].revents & (libc::POLLERR | libc::POLLNVAL)) != 0 {
            helper.fail_all_views("helper socket error");
            break;
        }
        loop {
            let pkt = match termurion_web_ipc::recv(helper.sock.as_fd(), &mut *buf) {
                Ok(Some(got)) => {
                    helper.congested.store(false, Ordering::Relaxed);
                    got
                }
                Ok(None) => {
                    if (pfds[0].revents & libc::POLLHUP) != 0 {
                        helper.fail_all_views("helper exited");
                        return;
                    }
                    break;
                }
                Err(_) => {
                    helper.fail_all_views("helper socket closed");
                    return;
                }
            };
            let msg = match decode_from_helper(&buf[..pkt.0]) {
                Ok(m) => m,
                Err(_) => {
                    crate::dlog!("webhost: malformed helper packet");
                    helper.fail_all_views("malformed helper packet");
                    return;
                }
            };
            if !process_helper_packet(helper, &mut hello_ok, msg, pkt.1) {
                return;
            }
        }
    }
}
