//! A child process on a Unix pseudo terminal (Linux and macOS), made with `openpty`. Not
//! alacritty's tty: that one sets `ALACRITTY_WINDOW_ID` and `WINDOWID`, wraps macOS shells in
//! `login`, and ties exit detection to its own event loop, none of which fits the `Pty` contract
//! (pause, pending, exit code, `read_until`) the pane and the session host use.
//!
//! One reader thread reads the master non-blocking (it polls the master and a wake pipe only
//! once reads run dry), one writer thread writes a dup of the master, and one waiter thread per
//! child collects its exit. A process wide `SIGCHLD` handler would reap children
//! `std::process::Command` waits on elsewhere (git, curl), so none is used.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::platform::pty::{EdgeWake, Notify, Read};
use crate::pty_budget::{Budget, ChunkPool};
use crate::ssh_transport::Transport;

/// Nothing to load on Unix.
#[derive(Clone, Debug, Default)]
pub struct PtyApi;

/// How long Drop lets a hung-up child end before the group is killed.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// Variables of the terminal Termurion was started from. A pane's shell is on a terminal of its
/// own, so none of them may reach it (tmux refuses to nest on `TMUX`, programs draw for the
/// wrong terminal on `TERM`).
const OUTER_TERMINAL_VARS: &[&str] = &[
    "TERM", "TERM_PROGRAM", "TERM_PROGRAM_VERSION", "TERM_SESSION_ID", "TERM_FEATURES", "COLORTERM", "ITERM_SESSION_ID", "ITERM_PROFILE", "LC_TERMINAL", "LC_TERMINAL_VERSION",
    "TMUX", "TMUX_PANE", "STY", "WINDOWID", "KITTY_WINDOW_ID", "KITTY_PID", "KITTY_LISTEN_ON", "ALACRITTY_WINDOW_ID", "ALACRITTY_SOCKET", "ALACRITTY_LOG", "VTE_VERSION", "WT_SESSION",
    "WEZTERM_PANE", "COLUMNS", "LINES", "XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID",
    // Helpers of GNOME Terminal, Konsole, WezTerm, kitty, Ghostty and Terminator talk to their own terminal through these.
    "GNOME_TERMINAL_SCREEN", "GNOME_TERMINAL_SERVICE", "KONSOLE_VERSION", "KONSOLE_DBUS_SESSION", "KONSOLE_DBUS_SERVICE", "KONSOLE_DBUS_WINDOW", "SHELL_SESSION_ID",
    "WEZTERM_EXECUTABLE", "WEZTERM_EXECUTABLE_DIR", "WEZTERM_UNIX_SOCKET", "WEZTERM_CONFIG_DIR", "WEZTERM_CONFIG_FILE", "KITTY_PUBLIC_KEY", "KITTY_INSTALLATION_DIR",
    "GHOSTTY_RESOURCES_DIR", "GHOSTTY_BIN_DIR", "GHOSTTY_SHELL_FEATURES", "TERMINATOR_UUID", "TERMINATOR_DBUS_NAME", "TERMINATOR_DBUS_PATH",
];

/// Every pty child's master by child pid, from spawn to drop: the foreground group and the input
/// mode are read off it.
static REGISTRY: Mutex<Option<HashMap<u32, Arc<OwnedFd>>>> = Mutex::new(None);

/// Held from creating the descriptors until the child has started, so another spawn of ours never
/// forks inside the gap between `openpty` and the close-on-exec flag.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Runs `f` (a spawn) while holding the spawn gate.
pub fn spawn_gated<T>(f: impl FnOnce() -> T) -> T {
    let _gate = spawn_gate();
    f()
}

/// The spawn gate, for any other code that makes a descriptor which must not leak into a child.
pub(super) fn spawn_gate() -> std::sync::MutexGuard<'static, ()> {
    SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn registry<T>(f: impl FnOnce(&mut HashMap<u32, Arc<OwnedFd>>) -> T) -> T {
    let mut g = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(HashMap::new))
}

/// A park request and the reader's answer. The answer is under the lock, so a park that gives
/// up and a reader about to park always agree on which happened.
#[derive(Default)]
struct Park {
    /// Park before the next read.
    want: AtomicBool,
    /// The reader is parked: it holds no bytes and reads nothing until `want` clears.
    parked: Mutex<bool>,
    said: Condvar,
    /// Drop closes the pty: a byte on the wake pipe then means stop, not a park or an unpark.
    closing: AtomicBool,
    /// Test only: how long the reader takes to park, in ms (a reader slow to see the request).
    #[cfg(test)]
    delay_ms: std::sync::atomic::AtomicU64,
}

/// A park asked for (`Pty::ask_park`), to wait for apart from the pty.
pub struct Parking {
    park: Arc<Park>,
    settled: Arc<AtomicU8>,
}

impl Parking {
    /// Waits up to `wait` for the reader to park. Err withdraws the request (the reader keeps
    /// running): it did not park in time, or it has ended.
    pub fn wait(self, wait: Duration) -> Result<(), String> {
        let k = &self.park;
        let p = k.parked.lock().unwrap_or_else(|e| e.into_inner());
        let p = k.said.wait_timeout_while(p, wait, |p| !*p && self.settled.load(Ordering::SeqCst) != DONE).unwrap_or_else(|e| e.into_inner()).0;
        if *p {
            return Ok(());
        }
        k.want.store(false, Ordering::SeqCst);
        Err(if self.settled.load(Ordering::SeqCst) == DONE {
            "the pty reader has ended".to_string()
        } else {
            format!("the pty reader did not park within {} ms", wait.as_millis())
        })
    }
}

/// The child's exit, set once by its waiter thread.
struct Exit {
    code: Mutex<Option<u32>>,
    done: Condvar,
    /// Set before `code`, for the reader, which must not take the lock per read.
    ended: AtomicBool,
}

pub struct Pty {
    pid: u32,
    /// A pty child (not a pipes one): registered, and its group is hung up on drop.
    tty: Option<Arc<OwnedFd>>,
    /// Input goes through a writer thread, so a child that is slow to read never blocks the
    /// caller. Dropping the sender ends the thread.
    writer: Option<mpsc::Sender<Vec<u8>>>,
    write_error: Arc<Mutex<Option<String>>>,
    /// Bytes sent to the writer and not yet written.
    pending: Arc<AtomicUsize>,
    /// Undo Close: the reader holds off, so the program waits on the pty.
    paused: Arc<AtomicBool>,
    /// The read half; None while it is split off (`split_output`).
    output: Option<Output>,
    /// Output read and not yet taken: the reader stops at the budget.
    budget: Arc<Budget>,
    /// Whether a chunk notifies (`set_edge_notify`).
    edge: Arc<EdgeWake>,
    /// Writing to it wakes the reader out of its poll.
    wake: OwnedFd,
    /// What the reader is doing (`BUSY`, `ASLEEP`, `DONE`), for `output_settled`.
    settled: Arc<AtomicU8>,
    /// What the reader reads (the master, or the output pipe).
    out: Arc<OwnedFd>,
    /// Asks the reader to stop reading so the master can be handed to the app (`park`).
    park: Arc<Park>,
    exit: Arc<Exit>,
    /// Something kept alive as long as the pty.
    held: Option<Box<dyn std::any::Any + Send>>,
}

fn os_err(what: &str) -> String {
    format!("{what} failed: {}", std::io::Error::last_os_error())
}

fn check_size(cols: u16, rows: u16) -> Result<(), String> {
    if cols == 0 || rows == 0 || cols > i16::MAX as u16 || rows > i16::MAX as u16 {
        return Err(format!("bad pty size {cols}x{rows}"));
    }
    Ok(())
}

pub fn spawn(api: &PtyApi, cmdline: &str, cols: u16, rows: u16) -> Result<Pty, String> {
    spawn_notify(api, cmdline, None, &[], cols, rows, Arc::new(|| {}))
}

/// Starts `cmdline` on a new pty, in `cwd` when given. `env`'s `NAME=value` entries go over the
/// inherited environment (less the outer terminal's variables).
pub fn spawn_notify(api: &PtyApi, cmdline: &str, cwd: Option<&std::path::Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<Pty, String> {
    spawn_transport(api, Transport::Conpty, cmdline, cwd, env, cols, rows, notify)
}

/// Starts `cmdline` on transport `t`: Passthrough and Conpty are the pty, Pipes is two pipes
/// with no tty (resize and clear then do nothing).
#[allow(clippy::too_many_arguments)]
pub fn spawn_transport(_api: &PtyApi, t: Transport, cmdline: &str, cwd: Option<&std::path::Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<Pty, String> {
    spawn_with_env(inherited_env(), t, cmdline, cwd, env, cols, rows, notify)
}

/// `spawn_transport` over a given inherited environment (a test hands it one).
#[allow(clippy::too_many_arguments)]
fn spawn_with_env(inherited: Vec<(OsString, OsString)>, t: Transport, cmdline: &str, cwd: Option<&std::path::Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<Pty, String> {
    check_size(cols, rows)?;
    // The error already names the line.
    let mut words = crate::posix_words::split(cmdline)?;
    let arg0 = login_arg0(&mut words);
    let mut cmd = Command::new(&words[0]);
    cmd.args(&words[1..]);
    if let Some(arg0) = arg0 {
        cmd.arg0(arg0);
    }
    cmd.env_clear();
    cmd.envs(child_env(inherited, env));
    if let Some(dir) = working_folder(cwd) {
        cmd.current_dir(dir.path());
    }
    let fd_limit = fd_limit();
    let _gate = SPAWN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (wake_r, wake) = make_pipe()?;
    let (master, input, child) = match t {
        Transport::Passthrough | Transport::Conpty => {
            let (master, slave) = open_pty(cols, rows)?;
            let (a, b) = (clone_fd(&slave)?, clone_fd(&slave)?);
            cmd.stdin(Stdio::from(a)).stdout(Stdio::from(b)).stderr(Stdio::from(slave));
            // A session of its own with the pty as its controlling terminal.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::setsid() < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    cloexec_from_3(fd_limit);
                    Ok(())
                });
            }
            set_nonblocking(master.as_raw_fd())?;
            let master = Arc::new(master);
            let input = clone_fd(&master)?;
            let child = cmd.spawn().map_err(|e| spawn_error(cmdline, cwd, &e))?;
            (Source::Tty(master), input, child)
        }
        Transport::Pipes => {
            let (stdin_r, stdin_w) = make_pipe()?;
            let (out_r, out_w) = make_pipe()?;
            let err_w = clone_fd(&out_w)?;
            set_nonblocking(out_r.as_raw_fd())?;
            cmd.stdin(Stdio::from(stdin_r)).stdout(Stdio::from(out_w)).stderr(Stdio::from(err_w));
            unsafe {
                cmd.pre_exec(move || {
                    cloexec_from_3(fd_limit);
                    Ok(())
                });
            }
            let child = cmd.spawn().map_err(|e| spawn_error(cmdline, cwd, &e))?;
            (Source::Pipe(out_r), stdin_w, child)
        }
    };
    drop(cmd);
    drop(_gate);
    let pid = child.id();
    let paused = Arc::new(AtomicBool::new(false));
    let exit = Exit::new();
    let (read_fd, tty) = match master {
        Source::Tty(m) => {
            registry(|r| r.insert(pid, m.clone()));
            (m.clone(), Some(m))
        }
        Source::Pipe(fd) => (Arc::new(fd), None),
    };
    let budget = Budget::new();
    let edge = Arc::new(EdgeWake::default());
    let settled = Arc::new(AtomicU8::new(BUSY));
    let park = Arc::new(Park::default());
    let shared = Shared { paused: paused.clone(), budget: budget.clone(), edge: edge.clone(), exit: exit.clone(), settled: settled.clone(), park: park.clone(), pool: crate::pty_budget::chunks().clone(), room_wait: room_wait() };
    let out = read_fd.clone();
    let (rx, _reader) = start_reader(read_fd, wake_r, notify.clone(), shared);
    let output = Some(Output { rx, budget: budget.clone(), edge: edge.clone(), settled: settled.clone(), out: out.clone(), parks: true, exit: Some(exit.clone()) });
    let pending = Arc::new(AtomicUsize::new(0));
    let (writer, write_error) = start_writer(input, pending.clone(), notify.clone());
    start_waiter(child, exit.clone(), notify);
    Ok(Pty { pid, tty, writer: Some(writer), write_error, pending, paused, output, budget, edge, wake, settled, out, park, exit, held: None })
}

enum Source {
    Tty(Arc<OwnedFd>),
    Pipe(OwnedFd),
}

fn spawn_error(cmdline: &str, cwd: Option<&std::path::Path>, e: &std::io::Error) -> String {
    match cwd {
        Some(dir) => format!("spawn ({cmdline}) in {} failed: {e}", dir.display()),
        None => format!("spawn ({cmdline}) failed: {e}"),
    }
}

/// The working folder the child starts in: judged like any probe. One the judge refuses is
/// replaced by the home folder when that passes, else the child inherits Termurion's own.
fn working_folder(cwd: Option<&std::path::Path>) -> Option<crate::localfs::LocalPath> {
    let cwd = cwd?;
    crate::localfs::LocalPath::judge(cwd).or_else(|| crate::platform::paths::home_dir().and_then(crate::localfs::LocalPath::judge))
}

fn inherited_env() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

/// The child's environment: the inherited set less the outer terminal's variables, with the
/// session's `NAME=value` entries merged over it. Never logged: it can hold the session's cookie.
pub(crate) fn child_env(inherited: Vec<(OsString, OsString)>, env: &[String]) -> Vec<(OsString, OsString)> {
    // The locale the session sets, if any: an inherited LC_ALL or LC_CTYPE that says otherwise
    // would beat it (LC_ALL beats everything), so it goes. No locale set: the env stays as it came.
    let set = |name: &str| env.iter().rev().find_map(|e| e.strip_prefix(name).and_then(|r| r.strip_prefix('=')));
    let profile_locale = set("LC_CTYPE").or_else(|| set("LANG")).map(str::to_owned);
    let kept = inherited
        .into_iter()
        .filter(|(n, _)| !OUTER_TERMINAL_VARS.iter().any(|o| n.as_bytes() == o.as_bytes()))
        .filter(|(n, v)| match (&profile_locale, n.as_bytes()) {
            (Some(want), b"LC_ALL" | b"LC_CTYPE") => v.as_bytes() == want.as_bytes(),
            _ => true,
        })
        .collect();
    merge_env(kept, env)
}

/// `session_env::merge` for Unix: names are case-sensitive (`http_proxy` and `HTTP_PROXY` are two
/// variables) and values stay raw bytes. Same rules otherwise: `NEVER_INHERITED` names are
/// dropped from `base`, an entry holding a NUL is ignored, `-NAME` removes, `NAME=value` sets.
fn merge_env(base: Vec<(OsString, OsString)>, extra: &[String]) -> Vec<(OsString, OsString)> {
    let mut out = base;
    out.retain(|(n, _)| !crate::session_env::NEVER_INHERITED.iter().any(|x| n.as_bytes().eq_ignore_ascii_case(x.as_bytes())));
    for e in extra.iter().filter(|e| !e.contains('\0')) {
        if let Some(gone) = e.strip_prefix('-').filter(|n| !n.is_empty() && !n.contains('=')) {
            out.retain(|(n, _)| n.as_bytes() != gone.as_bytes());
            continue;
        }
        // The name ends at the first `=` after its first character, as `session_env::merge` reads it.
        let Some(at) = e.char_indices().skip(1).find(|(_, c)| *c == '=').map(|(i, _)| i) else { continue };
        let (name, value) = (&e[..at], &e[at + 1..]);
        out.retain(|(n, _)| n.as_bytes() != name.as_bytes());
        out.push((OsString::from(name), OsString::from(value)));
    }
    out
}

/// One past the highest descriptor this process can hold, read before the fork.
fn fd_limit() -> libc::c_int {
    // getdtablesize is already capped by the kernel's per-process limit.
    unsafe { libc::getdtablesize() }.max(256)
}

/// In the child, between fork and exec: every descriptor from 3 up becomes close-on-exec, so a
/// descriptor another thread made just before its own flag (std's pipes on macOS) never reaches
/// the shell. Flags, not closes: std's exec-error pipe must live until the exec. Only
/// async-signal-safe calls.
fn cloexec_from_3(limit: libc::c_int) {
    #[cfg(target_os = "linux")]
    if unsafe { libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC) } == 0 {
        return;
    }
    for fd in 3..limit {
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// A pipe, close-on-exec from the start where the OS can (`pipe2`), else flagged at once.
#[cfg(target_os = "linux")]
fn make_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0 as RawFd; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(os_err("pipe2"));
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// macOS has no `pipe2`: flagged right after, under `SPAWN_LOCK` against our own spawns.
#[cfg(not(target_os = "linux"))]
fn make_pipe() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0 as RawFd; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
        return Err(os_err("pipe"));
    }
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    cloexec(&r)?;
    cloexec(&w)?;
    Ok((r, w))
}

#[cfg(not(target_os = "linux"))]
fn cloexec(fd: &OwnedFd) -> Result<(), String> {
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(os_err("fcntl(FD_CLOEXEC)"));
    }
    Ok(())
}

/// A duplicate that is close-on-exec too.
fn clone_fd(fd: &OwnedFd) -> Result<OwnedFd, String> {
    fd.try_clone().map_err(|e| format!("dup failed: {e}"))
}

/// A pty of this size, the master and our copy of the slave both close-on-exec; the slave
/// reads UTF-8 (`IUTF8`, so erasing a multi-byte character takes the whole character).
fn open_pty(cols: u16, rows: u16) -> Result<(OwnedFd, OwnedFd), String> {
    let (master, slave) = open_pair(cols, rows)?;
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut tio) } < 0 {
        return Err(os_err("tcgetattr"));
    }
    tio.c_iflag |= libc::IUTF8;
    if unsafe { libc::tcsetattr(slave.as_raw_fd(), libc::TCSANOW, &tio) } < 0 {
        return Err(os_err("tcsetattr"));
    }
    Ok((master, slave))
}

/// Linux: both ends are opened close-on-exec (`O_CLOEXEC`, and `TIOCGPTPEER` for the slave), so
/// no fork on another thread can ever inherit one.
#[cfg(target_os = "linux")]
fn open_pair(cols: u16, rows: u16) -> Result<(OwnedFd, OwnedFd), String> {
    let flags = libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC;
    let m = unsafe { libc::posix_openpt(flags) };
    if m < 0 {
        return Err(os_err("posix_openpt"));
    }
    let master = unsafe { OwnedFd::from_raw_fd(m) };
    if unsafe { libc::grantpt(m) } < 0 || unsafe { libc::unlockpt(m) } < 0 {
        return Err(os_err("grantpt/unlockpt"));
    }
    let s = unsafe { libc::ioctl(m, libc::TIOCGPTPEER as _, flags) };
    if s < 0 {
        return Err(os_err("ioctl(TIOCGPTPEER), which needs Linux 4.13 or later,"));
    }
    let slave = unsafe { OwnedFd::from_raw_fd(s) };
    let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    if unsafe { libc::ioctl(m, libc::TIOCSWINSZ as _, &ws) } < 0 {
        return Err(os_err("ioctl(TIOCSWINSZ)"));
    }
    Ok((master, slave))
}

/// macOS: `openpty`, then close-on-exec at once, under `SPAWN_LOCK` against our own spawns.
#[cfg(not(target_os = "linux"))]
fn open_pair(cols: u16, rows: u16) -> Result<(OwnedFd, OwnedFd), String> {
    let (mut m, mut s) = (0 as RawFd, 0 as RawFd);
    let mut ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // (null_mut and &mut: macOS declares the last two arguments mutable, Linux const.)
    if unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) } < 0 {
        return Err(os_err("openpty"));
    }
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
    cloexec(&master)?;
    cloexec(&slave)?;
    Ok((master, slave))
}

/// Writes input on its own thread. The thread owns the descriptor and closes it when the sender
/// is dropped or a write fails.
fn start_writer(fd: OwnedFd, pending: Arc<AtomicUsize>, notify: Notify) -> (mpsc::Sender<Vec<u8>>, Arc<Mutex<Option<String>>>) {
    let (tx, error, _) = start_writer_until(fd, pending, notify, Arc::new(AtomicBool::new(false)));
    (tx, error)
}

/// `start_writer` that gives up once `stop` is set (between chunks, or while it waits for room),
/// so its copy of the descriptor closes even when the child never reads.
fn start_writer_until(fd: OwnedFd, pending: Arc<AtomicUsize>, notify: Notify, stop: Arc<AtomicBool>) -> (mpsc::Sender<Vec<u8>>, Arc<Mutex<Option<String>>>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let error = Arc::new(Mutex::new(None));
    let seen = error.clone();
    let writer = std::thread::spawn(move || {
        'chunks: for chunk in rx {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let mut done = 0;
            while done < chunk.len() {
                let rest = &chunk[done..];
                let n = unsafe { libc::write(fd.as_raw_fd(), rest.as_ptr().cast(), rest.len()) };
                if n < 0 {
                    match std::io::Error::last_os_error().kind() {
                        std::io::ErrorKind::Interrupted => continue,
                        // The reader made the shared file non-blocking: wait for room. The
                        // timeout only bounds a missed wake.
                        std::io::ErrorKind::WouldBlock => {
                            if stop.load(Ordering::Acquire) {
                                break 'chunks;
                            }
                            let mut w = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLOUT, revents: 0 }];
                            // A failed poll or a hung up tty would turn this into a spin.
                            if !poll(&mut w, 100) {
                                *seen.lock().unwrap() = Some(os_err("poll"));
                                break 'chunks;
                            }
                            if w[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                                *seen.lock().unwrap() = Some("write failed: the pty hung up".to_string());
                                break 'chunks;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    *seen.lock().unwrap() = Some(os_err("write"));
                    break 'chunks;
                }
                done += n as usize;
            }
            let before = pending.fetch_sub(chunk.len(), Ordering::Relaxed);
            // Room again for a coprocess's output: wake the window to send more.
            let limit = crate::coprocess::WRITE_LIMIT;
            if before >= limit && before - chunk.len() < limit {
                notify();
            }
        }
    });
    (tx, error, writer)
}

/// Each thread's count of `poll` calls, and what each ended reader counted (by thread).
#[cfg(test)]
thread_local!(static POLLS_HERE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });
#[cfg(test)]
static POLLS_BY: Mutex<Vec<(std::thread::ThreadId, usize)>> = Mutex::new(Vec::new());

/// Polls `fds` for at most `ms` (-1 forever), retrying an interrupted call.
fn poll(fds: &mut [libc::pollfd], ms: i32) -> bool {
    #[cfg(test)]
    POLLS_HERE.with(|c| c.set(c.get() + 1));
    loop {
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
        if n >= 0 {
            return true;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Joined reads go out as one chunk of at most this many bytes.
const CHUNK: usize = crate::pty_budget::CHUNK;
/// A chunk shorter than this (half a buffer) goes out as an exact-size copy, so a queued chunk
/// holds at most twice its bytes.
const SHORT: usize = CHUNK / 2;
/// How long the reader keeps reading an empty tty before it sleeps in `poll`: the writer is
/// about to refill it, and a sleep and wake costs more than the wait. 50 us measured best on
/// macOS (118.9 MB/s against 109.9 at 75 and 107.7 at 100, three passes each).
const SPIN: Duration = Duration::from_micros(50);
/// A part filled chunk goes out this long after its first byte at the latest.
const TRICKLE: Duration = Duration::from_millis(2);

/// What the reader does after a read that found nothing.
enum Miss {
    /// Read again.
    Spin,
    /// Send what is joined, then read again.
    Send,
    /// Send what is joined, then sleep in `poll`.
    Poll,
}

/// When the reader sends what it joined. A macOS pty read returns at most 1 KiB, and a poll per
/// read costs as much as the read, so a flood is read without polls and sent in `CHUNK`s.
#[derive(Default)]
struct Gather {
    /// Bytes read and not yet sent.
    fill: usize,
    /// When the first of them was read.
    since: Option<Instant>,
    /// When the reads in a row that found nothing began.
    idle: Option<Instant>,
    /// Woken from `poll` and nothing sent since: a typed key's echo, sent without the spins.
    fresh: bool,
}

impl Gather {
    /// `n` more bytes were read at `now`. True: send the chunk now.
    fn got(&mut self, n: usize, now: Instant) -> bool {
        self.idle = None;
        self.fill += n;
        let since = *self.since.get_or_insert(now);
        self.fill >= CHUNK || now - since >= TRICKLE
    }

    /// A read found nothing. After the child `ended`, nothing more is joined: its last bytes
    /// go out at once, ahead of its exit.
    fn missed(&mut self, ended: bool, now: Instant) -> Miss {
        let since = *self.idle.get_or_insert(now);
        if now.saturating_duration_since(since) >= SPIN {
            self.idle = None;
            return Miss::Poll;
        }
        if (self.fresh || ended) && self.fill > 0 {
            return Miss::Send;
        }
        Miss::Spin
    }

    /// `poll` said there is something to read.
    fn woke(&mut self) {
        self.fresh = true;
    }

    fn sent(&mut self) {
        self.fill = 0;
        self.since = None;
        self.fresh = false;
    }
}

/// Sets `O_NONBLOCK` on what the reader reads, before the child starts. On a pty master it is
/// on the open file, so the writer's dup is non-blocking too. The reader needs it: a blocking
/// read would wait with joined bytes held.
fn set_nonblocking(fd: RawFd) -> Result<(), String> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0 {
        return Ok(());
    }
    let e = std::io::Error::last_os_error();
    crate::rlog!("pty: fcntl(O_NONBLOCK) failed with errno {}", e.raw_os_error().unwrap_or(0));
    Err(format!("fcntl(O_NONBLOCK) failed: {e}"))
}

/// The reader's states: it may hold read bytes, it holds none and sleeps in its poll, it has
/// ended and sent everything, or it is parked (holds nothing, reads nothing: what the tty holds
/// is the app's).
const BUSY: u8 = 0;
const ASLEEP: u8 = 1;
const DONE: u8 = 2;
const PARKED: u8 = 3;

/// What the reader shares with its `Pty`.
struct Shared {
    paused: Arc<AtomicBool>,
    budget: Arc<Budget>,
    edge: Arc<EdgeWake>,
    exit: Arc<Exit>,
    settled: Arc<AtomicU8>,
    park: Arc<Park>,
    /// Where chunks come from.
    pool: Arc<ChunkPool>,
    /// How often a reader held at a full budget asks again whether a park wants it.
    room_wait: Duration,
}

/// The wake-up interval of a reader waiting for room (a poke from `park` ends the wait sooner).
const ROOM_WAIT: Duration = Duration::from_millis(100);

#[cfg(test)]
thread_local! {
    /// A test's own interval for the pty it spawns on this thread, so a poke and a timeout land far apart.
    static TEST_ROOM_WAIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

fn room_wait() -> Duration {
    #[cfg(test)]
    if let Some(d) = TEST_ROOM_WAIT.with(|c| c.get()) {
        return d;
    }
    ROOM_WAIT
}

/// Drains the child's output on its own thread. While paused, or while `budget` is full, it
/// reads nothing, so the child blocks once the pty's buffer is full (as on Windows). EOF, EIO
/// or a write to `wake` after `Park::closing` ends it; any other wake byte is a park or an unpark.
/// `Park::closing` is looked at before every read, so a flood ends without a poll per chunk.
/// A park request is looked at before every read, so once it parks nothing more is read until
/// the request clears. `fd` is non-blocking: it is read without a poll per read (`Gather`).
fn start_reader(fd: Arc<OwnedFd>, wake: OwnedFd, notify: Notify, sh: Shared) -> (Receiver<Vec<u8>>, JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let raw = fd.as_raw_fd();
        let Shared { paused, budget, edge, exit, settled, park, pool, room_wait } = sh;
        let mut buf = pool.take();
        let mut g = Gather::default();
        let pfd = |fd: RawFd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // The wake pipe is readable: true when it says stop. One byte is taken per wake (each
        // writer sends one), so the read never blocks. Drop sets `closing` before its write, so
        // a read that took that byte sees it after.
        let stop = || {
            let mut b = [0u8; 1];
            unsafe { libc::read(wake.as_raw_fd(), b.as_mut_ptr().cast(), 1) };
            park.closing.load(Ordering::SeqCst)
        };
        let woken = |ms: i32| {
            let mut w = [pfd(wake.as_raw_fd())];
            poll(&mut w, ms) && w[0].revents != 0 && stop()
        };
        let want_park = || park.want.load(Ordering::SeqCst);
        // False: nobody takes chunks any more.
        let send = |buf: &mut Vec<u8>| {
            if buf.is_empty() {
                return true;
            }
            budget.add(buf.len());
            // A short chunk goes as an exact copy and the pooled buffer stays for the next read:
            // the budget counts bytes, so a queue of short chunks must not each hold a `CHUNK`.
            let out = if buf.len() < SHORT {
                let copy = buf.to_vec();
                buf.clear();
                copy
            } else {
                std::mem::replace(buf, pool.take())
            };
            if tx.send(out).is_err() {
                return false;
            }
            if edge.queued() {
                notify();
            }
            true
        };
        // Sleeps until the master has something (true) or the wake pipe says stop. Nothing is
        // held here, so the consumer may count an empty queue as all of the output; once the
        // child has ended it gets a notify to look again (`output_settled`).
        let sleep = || {
            settled.store(ASLEEP, Ordering::SeqCst);
            if exit.ended.load(Ordering::SeqCst) {
                notify();
            }
            let mut fds = [pfd(raw), pfd(wake.as_raw_fd())];
            let go = poll(&mut fds, -1) && (fds[1].revents == 0 || !stop());
            settled.store(BUSY, Ordering::SeqCst);
            go
        };
        // Parks until the request clears. False: stop.
        let parked = || {
            #[cfg(test)]
            std::thread::sleep(Duration::from_millis(park.delay_ms.load(Ordering::SeqCst)));
            {
                let mut p = park.parked.lock().unwrap_or_else(|e| e.into_inner());
                // The park gave up first.
                if !want_park() {
                    return true;
                }
                *p = true;
                settled.store(PARKED, Ordering::SeqCst);
                park.said.notify_all();
            }
            let mut go = true;
            loop {
                while want_park() {
                    let mut w = [pfd(wake.as_raw_fd())];
                    // A failed poll would spin here: stop instead.
                    if !poll(&mut w, -1) || (w[0].revents != 0 && stop()) {
                        go = false;
                        break;
                    }
                }
                // Under the lock: a park that came after the unpark finds the reader still
                // parked and returns at once, so the reader must not leave then.
                let mut p = park.parked.lock().unwrap_or_else(|e| e.into_inner());
                if go && want_park() {
                    continue;
                }
                *p = false;
                settled.store(BUSY, Ordering::SeqCst);
                break go;
            }
        };
        loop {
            // What was joined goes out before the reader parks.
            if want_park() {
                if !send(&mut buf) {
                    break;
                }
                g.sent();
                if !parked() {
                    break;
                }
                continue;
            }
            // A flood never reaches a poll, so the close is looked for here. What was joined
            // still goes out.
            if park.closing.load(Ordering::Relaxed) {
                send(&mut buf);
                break;
            }
            // While paused, what was read waits here and nothing more is read.
            if paused.load(Ordering::Acquire) {
                if woken(20) {
                    break;
                }
                continue;
            }
            // Drop closes the budget, so this never outlives the pty.
            budget.wait_for_room(room_wait, &want_park);
            // A park that came during the wait is taken at the top, before any read.
            if want_park() {
                continue;
            }
            if g.fill == CHUNK {
                // Full when a pause came.
                if !send(&mut buf) {
                    break;
                }
                g.sent();
            }
            // Read into the chunk's spare room: `buf.len()` is `g.fill`.
            let n = unsafe { libc::read(raw, buf.as_mut_ptr().add(g.fill).cast(), CHUNK - g.fill) };
            if n < 0 {
                match std::io::Error::last_os_error().kind() {
                    std::io::ErrorKind::Interrupted => continue,
                    std::io::ErrorKind::WouldBlock => {
                        let miss = g.missed(exit.ended.load(Ordering::Relaxed), Instant::now());
                        if !matches!(miss, Miss::Spin) {
                            if !send(&mut buf) {
                                break;
                            }
                            g.sent();
                        }
                        if !matches!(miss, Miss::Poll) {
                            std::hint::spin_loop();
                            continue;
                        }
                        if !sleep() {
                            break;
                        }
                        g.woke();
                        continue;
                    }
                    _ => {}
                }
            }
            if n <= 0 {
                // The end: every byte read goes out first.
                send(&mut buf);
                break;
            }
            unsafe { buf.set_len(g.fill + n as usize) };
            if g.got(n as usize, Instant::now()) && !paused.load(Ordering::Acquire) {
                if !send(&mut buf) {
                    break;
                }
                g.sent();
            }
        }
        drop(tx);
        #[cfg(test)]
        {
            let mut by = POLLS_BY.lock().unwrap();
            // Bounded: a test takes its own entry, and any left over age out.
            if by.len() >= 64 {
                by.remove(0);
            }
            by.push((std::thread::current().id(), POLLS_HERE.with(|c| c.get())));
        }
        {
            // Under the park lock, so a park waiting for an answer hears this one.
            let _p = park.parked.lock().unwrap_or_else(|e| e.into_inner());
            settled.store(DONE, Ordering::SeqCst);
            park.said.notify_all();
        }
        notify();
    });
    (rx, reader)
}

/// Waits for the child to end without reaping it, then reaps it under the lock `terminate`
/// and the group kills take, so a signal never lands on a reused pid.
fn start_waiter(mut child: std::process::Child, exit: Arc<Exit>, notify: Notify) {
    let pid = child.id() as libc::pid_t;
    std::thread::spawn(move || {
        loop {
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOWAIT) };
            if rc == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                break;
            }
        }
        exit.ended.store(true, Ordering::SeqCst);
        let mut code = exit.code.lock().unwrap();
        let status = child.wait();
        *code = Some(status.map(|s| s.code().map_or_else(|| 128 + s.signal().unwrap_or(0) as u32, |c| c as u32)).unwrap_or(1));
        drop(code);
        exit.done.notify_all();
        notify();
    });
}

impl Exit {
    fn new() -> Arc<Exit> {
        Arc::new(Exit { code: Mutex::new(None), done: Condvar::new(), ended: AtomicBool::new(false) })
    }

    /// Sends `sig` to `pid` (or its group) only while the child has not been reaped.
    fn signal(&self, pid: u32, group: bool, sig: libc::c_int) {
        let code = self.code.lock().unwrap();
        if code.is_none() {
            unsafe {
                if group {
                    libc::killpg(pid as libc::pid_t, sig);
                } else {
                    libc::kill(pid as libc::pid_t, sig);
                }
            }
        }
    }
}

/// The foreground process group of the pty whose shell is `pid` (what a job watcher asks).
pub(crate) fn foreground_group(pid: u32) -> Option<i32> {
    let master = registry(|r| r.get(&pid).cloned())?;
    let g = unsafe { libc::tcgetpgrp(master.as_raw_fd()) };
    (g > 0).then_some(g)
}

/// The input mode of the pty `pid` runs on, as the console-mode bits `pwm_prompt` tests: `ICANON`
/// is `ENABLE_LINE_INPUT`, `ECHO` is `ENABLE_ECHO_INPUT`. Refused while `paused`.
pub fn console_mode_unless(pid: u32, paused: &AtomicBool) -> Result<u32, String> {
    if paused.load(Ordering::Acquire) {
        return Err("the console is paused".to_string());
    }
    let master = registry(|r| r.get(&pid).cloned()).ok_or_else(|| format!("no pty for process {pid}"))?;
    let mut tio: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(master.as_raw_fd(), &mut tio) } < 0 {
        return Err(os_err("tcgetattr"));
    }
    let mut mode = 0;
    if tio.c_lflag & libc::ICANON != 0 {
        mode |= crate::pwm_prompt::ENABLE_LINE_INPUT;
    }
    if tio.c_lflag & libc::ECHO != 0 {
        mode |= crate::pwm_prompt::ENABLE_ECHO_INPUT;
    }
    Ok(mode)
}

/// The shell a new pane starts: `$SHELL`, else the password database's, as a login shell.
pub fn default_shell() -> String {
    let pw = super::paths::passwd_field(|pw| pw.pw_shell).and_then(|s| s.into_string().ok());
    login_shell(std::env::var("SHELL").ok().as_deref(), pw.as_deref())
}

/// `command` run by the login shell `shell` (a `default_shell` line) as a login, interactive
/// shell, so its startup files set PATH first (iTerm2's `-i -c` under `login`). csh and tcsh
/// take no `-l` here; `login_arg0` makes them login shells at spawn.
pub fn in_login_shell(shell: &str, command: &str) -> String {
    let Some(path) = crate::posix_words::split(shell).ok().and_then(|w| w.into_iter().next()) else { return command.to_string() };
    let quote = crate::codecierge::sh_quote;
    if matches!(path.rsplit('/').next(), Some("csh" | "tcsh")) {
        format!("{} -i -c {} {LOGIN_MARK}", quote(&path), quote(command))
    } else {
        format!("{} -l -i -c {}", quote(&path), quote(command))
    }
}

/// The last word of a csh or tcsh line `in_login_shell` built: the spawn takes it off and makes
/// the shell a login shell. A person's own command of the same shape has no such word.
const LOGIN_MARK: &str = "--termurion-login-argv0";

/// Takes `LOGIN_MARK` off `words` and gives the `argv[0]` that makes csh or tcsh a login shell
/// (`-tcsh`, as `login` passes it): they take `-l` only as their sole flag.
fn login_arg0(words: &mut Vec<String>) -> Option<String> {
    if words.len() != 5 || words[4] != LOGIN_MARK {
        return None;
    }
    let name = words[0].rsplit('/').next().filter(|n| matches!(*n, "csh" | "tcsh"))?;
    let arg0 = format!("-{name}");
    words.truncate(4);
    Some(arg0)
}

/// The first absolute, executable candidate, else `/bin/sh`, followed by ` -l`. A path with a
/// byte outside `[A-Za-z0-9/._+-]` is single-quoted so the line splits back to one word.
pub(crate) fn login_shell(env_shell: Option<&str>, pw_shell: Option<&str>) -> String {
    let path = [env_shell, pw_shell].into_iter().flatten().find(|c| executable_file(c)).unwrap_or("/bin/sh");
    let plain = path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._+-".contains(&b));
    if plain { format!("{path} -l") } else { format!("{} -l", crate::codecierge::sh_quote(path)) }
}

fn executable_file(path: &str) -> bool {
    let Ok(c) = std::ffi::CString::new(path) else { return false };
    if !path.starts_with('/') {
        return false;
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::stat(c.as_ptr(), &mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFREG && libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// Unix hands the child a `TERM` of the profile's choosing, never the one Termurion was started
/// under (`OUTER_TERMINAL_VARS`).
pub fn inherits_term() -> bool {
    false
}

/// Nothing to load on Unix.
pub fn load_for_app(_exe_dir: &std::path::Path) -> Result<(PtyApi, Option<String>), String> {
    Ok((PtyApi, None))
}

pub fn api_has_pack(_api: &PtyApi) -> bool {
    false
}

/// No pack on Unix.
pub fn shipped_has_pack(_exe_dir: &std::path::Path) -> bool {
    false
}

#[cfg(test)]
pub fn test_api() -> PtyApi {
    PtyApi
}

impl Pty {
    /// Keeps `what` alive until the pty is dropped.
    pub fn hold(&mut self, what: Box<dyn std::any::Any + Send>) {
        self.held = Some(what);
    }

    /// Ends the shell at once (SIGKILL to the shell only, as `TerminateProcess` ends only the shell).
    pub fn terminate(&self) {
        self.exit.signal(self.pid, false, libc::SIGKILL);
    }

    /// Queues `bytes` for the child. Returns at once. A failed earlier write is reported here.
    pub fn write(&self, bytes: &[u8]) -> Result<(), String> {
        if let Some(e) = self.write_error.lock().unwrap().clone() {
            return Err(e);
        }
        match &self.writer {
            Some(w) => {
                self.pending.fetch_add(bytes.len(), Ordering::Relaxed);
                w.send(bytes.to_vec()).map_err(|_| "the pty writer has stopped".to_string())
            }
            None => Err("the pty is closed".to_string()),
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        check_size(cols, rows)?;
        let Some(master) = &self.tty else { return Ok(()) };
        let ws = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
        if unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ as _, &ws) } < 0 {
            return Err(os_err("ioctl(TIOCSWINSZ)"));
        }
        Ok(())
    }

    /// A Unix pty keeps no screen of its own, so there is nothing to clear: the one allowed
    /// no-op (Windows clears ConPTY's buffer to match a cleared screen).
    pub fn clear(&self) -> Result<(), String> {
        Ok(())
    }

    pub fn try_read(&self) -> Read {
        self.output.as_ref().map_or(Read::Empty, Output::try_read)
    }

    /// The read half, for a thread that parses the output; `try_read` reads nothing until
    /// `join_output` gives it back.
    pub fn split_output(&mut self) -> Option<Output> {
        self.output.take()
    }

    pub fn join_output(&mut self, o: Output) {
        self.output = Some(o);
    }

    /// On (the session host): a chunk notifies only when the consumer was idle, that is the
    /// first since its last `rearm_notify`. Off (the default): every chunk notifies.
    pub fn set_edge_notify(&self, on: bool) {
        self.edge.set_on(on);
    }

    /// With edge notify on, the consumer found `try_read` empty: the next chunk notifies. Call
    /// `try_read` once more after it: a chunk that came just before did not notify.
    pub fn rearm_notify(&self) {
        self.edge.rearm();
    }

    /// No output waits in the tty or in the reader: everything read is in the queue. Once the
    /// child has ended, this and then an empty `try_read` mean all of its output was taken (the
    /// reader joins reads, so an empty queue alone does not). If it says no after the child
    /// ended, a notify follows once the reader holds nothing.
    pub fn output_settled(&self) -> bool {
        settled_now(&self.out, &self.settled, true)
    }

    /// Stops the reader so the app can read the master itself, and returns a close-on-exec dup
    /// of the master for it. Everything the reader read before goes to the output queue first;
    /// nothing more is read until `unpark`. Err (the reader keeps running) when the reader does
    /// not park within `wait`, has ended, or there is no master (a pipes child).
    pub fn park(&self, wait: Duration) -> Result<OwnedFd, String> {
        self.ask_park()?.wait(wait)?;
        self.parked_fd()
    }

    /// `park` in parts: asks the reader to park and returns at once. `Parking::wait` then waits
    /// with no lock of the caller's held, and `parked_fd` takes the master.
    pub fn ask_park(&self) -> Result<Parking, String> {
        if self.tty.is_none() {
            return Err("a pipes child has no pty to hand over".to_string());
        }
        let k = &self.park;
        let p = k.parked.lock().unwrap_or_else(|e| e.into_inner());
        // Set under the lock even when still parked (an unpark the reader has not acted on).
        k.want.store(true, Ordering::SeqCst);
        if !*p {
            self.poke();
        }
        Ok(Parking { park: self.park.clone(), settled: self.settled.clone() })
    }

    /// The master's close-on-exec dup, once the reader is parked (`Parking::wait`).
    pub fn parked_fd(&self) -> Result<OwnedFd, String> {
        let Some(master) = &self.tty else { return Err("a pipes child has no pty to hand over".to_string()) };
        let fd = unsafe { libc::fcntl(master.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            let e = os_err("fcntl(F_DUPFD_CLOEXEC)");
            self.unpark();
            return Err(e);
        }
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Test only: the reader takes this long to park.
    #[cfg(test)]
    pub fn delay_park_for_test(&self, d: Duration) {
        self.park.delay_ms.store(d.as_millis() as u64, Ordering::SeqCst);
    }

    /// The reader reads the master again (the app has let it go).
    pub fn unpark(&self) {
        self.park.want.store(false, Ordering::SeqCst);
        self.poke();
    }

    /// Parked (`park`) and not asked back (`unpark`).
    pub fn is_parked(&self) -> bool {
        let p = self.park.parked.lock().unwrap_or_else(|e| e.into_inner());
        *p && self.park.want.load(Ordering::SeqCst)
    }

    /// Wakes the reader to look at the park request, wherever it waits: its poll, or a full
    /// budget (a flood held at the window, the usual state when a handover comes).
    fn poke(&self) {
        unsafe { libc::write(self.wake.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
        self.budget.poke();
    }

    /// The shell's process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Undo Close: stop reading the program's output (it then waits), or go on.
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    /// `set_paused(true)`. Reading the input mode never blocks on Unix, so there is no read to
    /// wait out; readers still check `is_paused` (`console_mode_unless`).
    pub fn pause_after_reads(&self) {
        self.set_paused(true);
    }

    /// Paused for Undo Close.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// The pause flag, for a reader that checks it (`console_mode_unless`).
    pub fn pause_flag(&self) -> Arc<AtomicBool> {
        self.paused.clone()
    }

    /// Bytes queued for the child that it has not taken yet.
    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::Relaxed)
    }

    /// Output read from the child and not yet taken.
    pub fn queued(&self) -> usize {
        self.budget.queued()
    }

    /// The budget itself, for a console reader that skips a full one.
    pub fn budget(&self) -> Arc<Budget> {
        self.budget.clone()
    }

    /// The child's exit code (`128 + signal` for a killed one), or None while it runs.
    pub fn exit_code(&self) -> Option<u32> {
        self.wait_exit(Duration::ZERO)
    }

    /// Returns the next chunk of output, or None if nothing came within `wait`.
    pub fn read_timeout(&self, wait: Duration) -> Option<Vec<u8>> {
        let Some(o) = &self.output else {
            std::thread::sleep(wait);
            return None;
        };
        match o.rx.recv_timeout(wait) {
            Ok(chunk) => {
                self.budget.take(chunk.len());
                Some(chunk)
            }
            Err(RecvTimeoutError::Timeout) => None,
            // The output closed. Sleep, so callers that poll do not spin.
            Err(RecvTimeoutError::Disconnected) => {
                std::thread::sleep(wait);
                None
            }
        }
    }

    /// Reads until `needle` appears. Ok with everything read on a hit, Err with everything read
    /// on timeout.
    pub fn read_until(&self, needle: &[u8], wait: Duration) -> Result<Vec<u8>, Vec<u8>> {
        crate::platform::pty::read_until_with(|d| self.read_timeout(d), needle, wait)
    }

    /// Waits for the child to exit and returns its exit code.
    pub fn wait_exit(&self, wait: Duration) -> Option<u32> {
        let g = self.exit.code.lock().unwrap();
        let (g, _) = self.exit.done.wait_timeout_while(g, wait, |c| c.is_none()).unwrap();
        *g
    }
}

/// The read half of a `Pty` or a `Direct`: the queue its reader fills, split off so another
/// thread can parse the output.
pub struct Output {
    rx: Receiver<Vec<u8>>,
    budget: Arc<Budget>,
    edge: Arc<EdgeWake>,
    settled: Arc<AtomicU8>,
    out: Arc<OwnedFd>,
    /// A `Pty`'s parked reader holds nothing back; a `Direct`'s settles only at its end.
    parks: bool,
    /// A `Pty`'s child (a `Direct`'s is the host's, which says when it ends).
    exit: Option<Arc<Exit>>,
}

impl Output {
    pub fn try_read(&self) -> Read {
        match self.rx.try_recv() {
            Ok(chunk) => {
                self.budget.take(chunk.len());
                Read::Data(chunk)
            }
            Err(TryRecvError::Empty) => Read::Empty,
            Err(TryRecvError::Disconnected) => Read::Closed,
        }
    }

    pub fn rearm_notify(&self) {
        self.edge.rearm();
    }

    pub fn output_settled(&self) -> bool {
        settled_now(&self.out, &self.settled, self.parks)
    }

    /// The child's exit code is in: `Pty::exit_code` sees it now.
    pub fn exited(&self) -> bool {
        self.exit.as_ref().is_some_and(|e| e.code.lock().unwrap_or_else(|e| e.into_inner()).is_some())
    }
}

/// No output waits in the tty or in the reader. `pty`: a `Pty`'s reader (a parked one counts,
/// and any poll event on the tty means unread); else a `Direct`'s.
fn settled_now(out: &OwnedFd, settled: &AtomicU8, pty: bool) -> bool {
    let mut w = [libc::pollfd { fd: out.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
    // The tty first: what it still holds was read by nobody yet.
    let unread = !poll(&mut w, 0) || if pty { w[0].revents != 0 } else { w[0].revents & libc::POLLIN != 0 };
    match settled.load(Ordering::SeqCst) {
        DONE => true,
        PARKED if pty => true,
        ASLEEP => !unread,
        _ => false,
    }
}

/// A pty the session host handed over: the app reads and writes its master with the same
/// reader, `Gather` and `Budget` as a `Pty` of its own. The child is the host's, so there is no
/// exit here: EOF or EIO only ends the reader (`output_settled`), and the host says the code.
pub struct Direct {
    writer: Option<mpsc::Sender<Vec<u8>>>,
    /// Ends the writer thread even with typing stuck in a full tty, so no copy of the pty
    /// outlives the `Direct` and no old key lands after a hand back.
    writer_stop: Arc<AtomicBool>,
    writer_thread: Option<JoinHandle<()>>,
    write_error: Arc<Mutex<Option<String>>>,
    pending: Arc<AtomicUsize>,
    paused: Arc<AtomicBool>,
    /// The read half (a session's reads are lent whole, never split: `HostedPty::lend_reader`).
    output: Option<Output>,
    budget: Arc<Budget>,
    wake: OwnedFd,
    settled: Arc<AtomicU8>,
    out: Arc<OwnedFd>,
    park: Arc<Park>,
    reader: Option<JoinHandle<()>>,
}

/// How long `Direct::stop` waits for the reader to give up what it joined, and for typing
/// already queued to reach the pty.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// Starts reading `fd`, a handed over master, paused from the start when `paused` (Undo Close
/// came first). It must be non-blocking (the host's is, and the flag is on the shared open
/// file); it is set again here in case.
pub fn read_direct(fd: OwnedFd, notify: Notify, paused: bool) -> Result<Direct, String> {
    set_nonblocking(fd.as_raw_fd())?;
    let (wake_r, wake) = {
        let _gate = spawn_gate();
        make_pipe()?
    };
    let input = clone_fd(&fd)?;
    let fd = Arc::new(fd);
    let paused = Arc::new(AtomicBool::new(paused));
    let budget = Budget::new();
    let settled = Arc::new(AtomicU8::new(BUSY));
    let park = Arc::new(Park::default());
    let edge = Arc::new(EdgeWake::default());
    let shared = Shared { paused: paused.clone(), budget: budget.clone(), edge: edge.clone(), exit: Exit::new(), settled: settled.clone(), park: park.clone(), pool: crate::pty_budget::chunks().clone(), room_wait: room_wait() };
    let (rx, reader) = start_reader(fd.clone(), wake_r, notify.clone(), shared);
    let output = Some(Output { rx, budget: budget.clone(), edge, settled: settled.clone(), out: fd.clone(), parks: false, exit: None });
    let pending = Arc::new(AtomicUsize::new(0));
    let writer_stop = Arc::new(AtomicBool::new(false));
    let (writer, write_error, writer_thread) = start_writer_until(input, pending.clone(), notify, writer_stop.clone());
    Ok(Direct { writer: Some(writer), writer_stop, writer_thread: Some(writer_thread), write_error, pending, paused, output, budget, wake, settled, out: fd, park, reader: Some(reader) })
}

impl Direct {
    pub fn try_read(&self) -> Read {
        self.output.as_ref().map_or(Read::Empty, Output::try_read)
    }

    pub fn write(&self, bytes: &[u8]) -> Result<(), String> {
        if let Some(e) = self.write_error.lock().unwrap().clone() {
            return Err(e);
        }
        match &self.writer {
            Some(w) => {
                self.pending.fetch_add(bytes.len(), Ordering::Relaxed);
                w.send(bytes.to_vec()).map_err(|_| "the pty writer has stopped".to_string())
            }
            None => Err("the pty is closed".to_string()),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn pause_after_reads(&self) {
        self.set_paused(true);
    }

    pub fn pending(&self) -> usize {
        self.pending.load(Ordering::Relaxed)
    }

    pub fn budget(&self) -> Arc<Budget> {
        self.budget.clone()
    }

    /// Nothing waits in the tty or the reader (as `Pty::output_settled`): after EOF or EIO, or
    /// asleep with the tty empty.
    pub fn output_settled(&self) -> bool {
        settled_now(&self.out, &self.settled, false)
    }

    #[cfg(test)]
    pub fn raw_fd(&self) -> RawFd {
        self.out.as_raw_fd()
    }

    fn poke(&self) {
        unsafe { libc::write(self.wake.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
        self.budget.poke();
    }

    /// Ends the reader and joins it, and returns the chunks it read that were not taken. The
    /// reader is parked first, so what it had joined goes out and nothing is lost; typing
    /// already queued gets `STOP_WAIT` to reach the pty.
    pub fn stop(mut self) -> Vec<Vec<u8>> {
        let k = self.park.clone();
        {
            let p = k.parked.lock().unwrap_or_else(|e| e.into_inner());
            k.want.store(true, Ordering::SeqCst);
            self.poke();
            let (p, _) = k.said.wait_timeout_while(p, STOP_WAIT, |p| !*p && self.settled.load(Ordering::SeqCst) != DONE).unwrap_or_else(|e| e.into_inner());
            if !*p && self.settled.load(Ordering::SeqCst) != DONE {
                crate::rlog!("pty: a handed over reader did not stop within {} ms; what it joined is lost", STOP_WAIT.as_millis());
            }
        }
        self.end_reader();
        let end = Instant::now() + STOP_WAIT;
        while self.pending() > 0 && self.write_error.lock().unwrap().is_none() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.pending() > 0 {
            crate::rlog!("pty: {} bytes of typing never reached a handed over pty; dropped", self.pending());
        }
        self.end_writer();
        self.output.as_ref().map(|o| o.rx.try_iter().inspect(|c| self.budget.take(c.len())).collect()).unwrap_or_default()
    }

    /// Ends the writer and waits for it (its poll wakes at least every 100 ms), so its copy of
    /// the fd is closed.
    fn end_writer(&mut self) {
        self.writer_stop.store(true, Ordering::Release);
        self.writer.take();
        if let Some(w) = self.writer_thread.take() {
            let _ = w.join();
        }
    }

    /// Stops the reader (parked or not) and waits for it, so its copy of the fd is closed.
    fn end_reader(&mut self) {
        self.park.closing.store(true, Ordering::SeqCst);
        self.budget.close();
        self.poke();
        if let Some(r) = self.reader.take() {
            let _ = r.join();
        }
    }
}

impl Drop for Direct {
    /// Closes the app's copies of the fd: the reader's (joined), the writer's (its thread ends
    /// once its queue is done) and this one.
    fn drop(&mut self) {
        self.end_writer();
        self.end_reader();
    }
}

impl Drop for Pty {
    /// Returns at once. A pty child's group is hung up and the master closes (the reader does
    /// that), which hangs up the slave for every holder; a pipes child sees its stdin close. A
    /// shell that ignores the hangup is killed (its group, for a pty) after `CLOSE_WAIT`.
    fn drop(&mut self) {
        self.set_paused(false);
        self.budget.close();
        self.writer.take();
        let group = self.tty.is_some();
        if let Some(own) = self.tty.take() {
            // Only this pty's own entry: a reused pid may belong to a newer one by now.
            registry(|r| {
                if r.get(&self.pid).is_some_and(|e| Arc::ptr_eq(e, &own)) {
                    r.remove(&self.pid);
                }
            });
            self.exit.signal(self.pid, true, libc::SIGHUP);
        }
        // Wakes the reader (parked or not), which drops its master.
        self.park.closing.store(true, Ordering::SeqCst);
        self.poke();
        let (exit, pid) = (self.exit.clone(), self.pid);
        std::thread::spawn(move || {
            let g = exit.code.lock().unwrap();
            let (g, _) = exit.done.wait_timeout_while(g, CLOSE_WAIT, |c| c.is_none()).unwrap();
            let ended = g.is_some();
            drop(g);
            if !ended {
                exit.signal(pid, group, libc::SIGKILL);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::by_os;
    use std::os::unix::ffi::OsStringExt;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    // The spawns the tests below call: each hands its shell to the test thread's reaper, so no
    // shell outlives its test, even one that ignores the hangup or floods when the test panics.
    fn spawn(api: &PtyApi, cmdline: &str, cols: u16, rows: u16) -> Result<Pty, String> {
        let p = super::spawn(api, cmdline, cols, rows)?;
        crate::test_tmp::track(p.pid());
        Ok(p)
    }

    fn spawn_notify(api: &PtyApi, cmdline: &str, cwd: Option<&std::path::Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<Pty, String> {
        let p = super::spawn_notify(api, cmdline, cwd, env, cols, rows, notify)?;
        crate::test_tmp::track(p.pid());
        Ok(p)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_transport(api: &PtyApi, t: Transport, cmdline: &str, cwd: Option<&std::path::Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<Pty, String> {
        let p = super::spawn_transport(api, t, cmdline, cwd, env, cols, rows, notify)?;
        crate::test_tmp::track(p.pid());
        Ok(p)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_with_env(inherited: Vec<(OsString, OsString)>, t: Transport, cmdline: &str, cwd: Option<&std::path::Path>, env: &[String], cols: u16, rows: u16, notify: Notify) -> Result<Pty, String> {
        let p = super::spawn_with_env(inherited, t, cmdline, cwd, env, cols, rows, notify)?;
        crate::test_tmp::track(p.pid());
        Ok(p)
    }

    fn os(n: &str, v: &str) -> (OsString, OsString) {
        (OsString::from(n), OsString::from(v))
    }

    fn text(b: &[u8]) -> String {
        String::from_utf8_lossy(b).into_owned()
    }

    fn run(cmd: &str) -> (Pty, String) {
        let p = spawn(&PtyApi, cmd, 80, 24).unwrap();
        assert_eq!(p.wait_exit(secs(10)).is_some(), true, "{cmd} did not end");
        let mut out = Vec::new();
        while let Some(c) = p.read_timeout(Duration::from_millis(200)) {
            out.extend(c);
        }
        (p, text(&out))
    }

    #[test]
    fn a_shell_echoes_through_the_pty() {
        let p = spawn(&PtyApi, "/bin/sh -c 'echo pty-ok'", 80, 24).unwrap();
        p.read_until(b"pty-ok", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
        assert_eq!(p.wait_exit(secs(5)), Some(0));
    }

    #[test]
    fn exit_codes_and_signals_are_reported() {
        assert_eq!(run("/bin/sh -c 'exit 4'").0.exit_code(), Some(4));
        assert_eq!(run("/bin/sh -c 'kill -TERM $$'").0.exit_code(), Some(143));
    }

    #[test]
    fn the_size_reaches_the_child() {
        let (_p, out) = {
            let p = spawn(&PtyApi, "/bin/sh -c 'stty size'", 100, 30).unwrap();
            p.read_until(b"30 100", secs(5)).map(|o| (p, text(&o))).unwrap_or_else(|got| panic!("{:?}", text(&got)))
        };
        assert!(out.contains("30 100"), "{out}");
        let p = spawn(&PtyApi, "env PS1=> ENV= /bin/sh -i", 80, 24).unwrap();
        p.read_until(b">", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
        p.resize(120, 40).unwrap();
        p.write(b"stty size\n").unwrap();
        p.read_until(b"40 120", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
    }

    #[test]
    fn the_pty_is_utf8() {
        let (_p, out) = run("/bin/sh -c 'stty -a'");
        assert!(out.contains("iutf8") && !out.contains("-iutf8"), "{out}");
    }

    #[test]
    fn outer_terminal_variables_never_reach_the_shell() {
        let env = child_env(vec![os("TERM", "xterm-kitty"), os("TMUX", "/tmp/t,1,0"), os("PATH", "/bin")], &["TERM=xterm-256color".to_string()]);
        // Every terminal's helper variables go too.
        let helpers = ["GNOME_TERMINAL_SCREEN", "GNOME_TERMINAL_SERVICE", "KONSOLE_VERSION", "KONSOLE_DBUS_SESSION", "KONSOLE_DBUS_SERVICE", "WEZTERM_EXECUTABLE", "WEZTERM_UNIX_SOCKET", "KITTY_PUBLIC_KEY", "KITTY_INSTALLATION_DIR", "GHOSTTY_RESOURCES_DIR", "GHOSTTY_BIN_DIR", "TERMINATOR_UUID"];
        let left = child_env(helpers.iter().map(|h| os(h, "x")).collect(), &[]);
        assert!(left.is_empty(), "{left:?}");
        assert!(env.contains(&os("TERM", "xterm-256color")), "{env:?}");
        assert!(env.contains(&os("PATH", "/bin")), "{env:?}");
        assert!(!env.iter().any(|(n, _)| n == "TMUX"), "{env:?}");
        assert!(!inherits_term());
        // And live: the shell's own TERM is the profile's, not what this process was started under.
        let outer = ["TMUX", "KITTY_WINDOW_ID", "ITERM_SESSION_ID"];
        let line = format!("/bin/sh -c 'echo T=$TERM:$TMUX:$KITTY_WINDOW_ID:$ITERM_SESSION_ID'");
        let p = spawn_notify(&PtyApi, &line, None, &["TERM=xterm-256color".to_string()], 80, 24, Arc::new(|| {})).unwrap();
        let got = p.read_until(b"T=xterm-256color:::", secs(5));
        assert!(got.is_ok(), "{:?} {outer:?}", got.err().map(|g| text(&g)));
    }

    #[test]
    fn a_shell_inherits_no_other_pty() {
        let _alive = spawn(&PtyApi, "env PS1=> ENV= /bin/sh -i", 80, 24).unwrap();
        let (_p, out) = run("/bin/sh -c 'for f in 3 4 5 6 7 8 9 10 11 12; do [ -e /dev/fd/$f ] && echo OPEN$f; done; echo END'");
        assert!(out.contains("END") && !out.contains("OPEN"), "{out}");
    }

    /// Another thread's descriptor caught before its close-on-exec flag (std's pipes on macOS)
    /// still never reaches a shell, on either transport.
    #[test]
    fn a_descriptor_without_close_on_exec_never_reaches_a_shell() {
        let null = std::fs::File::open("/dev/null").unwrap();
        let fd = unsafe { libc::fcntl(null.as_raw_fd(), libc::F_DUPFD, 200) };
        assert!(fd >= 200, "{}", std::io::Error::last_os_error());
        let _close = unsafe { OwnedFd::from_raw_fd(fd) };
        let line = format!("/bin/sh -c '[ -e /dev/fd/{fd} ] && echo LEAK{fd}; echo END'");
        for t in [Transport::Conpty, Transport::Pipes] {
            let p = spawn_transport(&PtyApi, t, &line, None, &[], 80, 24, Arc::new(|| {})).unwrap();
            let out = text(&p.read_until(b"END", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got))));
            assert!(!out.contains("LEAK"), "{t:?}: {out}");
        }
    }

    #[test]
    fn drop_ends_a_shell_that_ignores_hangup() {
        let p = spawn(&PtyApi, "/bin/sh -c 'trap \"\" HUP; while :; do sleep 1; done'", 80, 24).unwrap();
        let pid = p.pid() as libc::pid_t;
        // Past the trap being set.
        std::thread::sleep(Duration::from_millis(300));
        let t = std::time::Instant::now();
        drop(p);
        assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
        let end = std::time::Instant::now() + secs(3);
        while std::time::Instant::now() < end && unsafe { libc::kill(pid, 0) } == 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "the shell is still there");
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    }

    /// A full budget, `p` never read: waits until the reader stops at it.
    fn wait_full(p: &Pty) {
        let end = std::time::Instant::now() + secs(5);
        while p.queued() < crate::pty_budget::PTY_BUDGET {
            assert!(std::time::Instant::now() < end, "the budget never filled: {}", p.queued());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_flood_waits_at_the_budget() {
        let p = spawn(&PtyApi, "/bin/sh -c yes", 80, 24).unwrap();
        std::thread::sleep(secs(1));
        let at_start = p.queued();
        assert!(at_start <= crate::pty_budget::PTY_BUDGET + 64 * 1024, "the reader read past the budget: {at_start}");
        // More than the queue it stopped at: the reader read again. Not timed, so a loaded
        // machine only makes it slower.
        let (want, end) = (crate::pty_budget::PTY_BUDGET + (1 << 20), std::time::Instant::now() + secs(5));
        let mut got = 0;
        while got <= want {
            assert!(std::time::Instant::now() < end, "reading again did not let the flood go on: {got} (queued {at_start} at the start)");
            if let Some(d) = p.read_timeout(Duration::from_millis(100)) {
                got += d.len();
            }
        }
    }

    #[test]
    fn a_dropped_pty_with_a_full_budget_hangs_up() {
        let p = spawn(&PtyApi, "/bin/sh -c yes", 80, 24).unwrap();
        let pid = p.pid() as libc::pid_t;
        wait_full(&p);
        // Drop takes the registry's copy and its own: the reader holds the last one.
        let master = Arc::downgrade(p.tty.as_ref().unwrap());
        drop(p);
        let end = std::time::Instant::now() + CLOSE_WAIT + secs(1);
        while std::time::Instant::now() < end && (unsafe { libc::kill(pid, 0) } == 0 || master.upgrade().is_some()) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "the flood outlived its pty");
        assert!(master.upgrade().is_none(), "the reader still waits and holds the master open");
    }

    #[test]
    fn ctrl_c_ends_a_flood_whose_output_waits() {
        let p = spawn(&PtyApi, "/bin/sh -c yes", 80, 24).unwrap();
        wait_full(&p);
        p.write(b"\x03").unwrap();
        // macOS delivers the signal at once, but the process's exit waits for its tty output to
        // drain (it sits in state E until then), so the output is taken as the app does. Linux
        // ends at once, so nothing is read until then: on a loaded machine the tty may take the
        // Ctrl+C late, and a reader let go meanwhile reads a flood that has not stopped yet.
        // Ctrl+C flushes the tty's queue: only what the reader already holds is left, so the
        // flood stopped at the Ctrl+C rather than at the drain.
        let (end, mut after) = (std::time::Instant::now() + secs(5), 0);
        let drains = cfg!(target_os = "macos");
        while p.exit_code().is_none() {
            assert!(std::time::Instant::now() < end, "Ctrl+C did not end a program blocked on its output");
            match drains {
                true => after += p.read_timeout(Duration::from_millis(10)).map_or(0, |d| d.len()),
                false => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        // What waited in the queue when the program ended was written before Ctrl+C, whatever
        // the machine's load did to when the tty took it: it is not the flood running on.
        let waiting = if drains { 0 } else { p.queued() };
        let end = std::time::Instant::now() + secs(5);
        while let Some(d) = p.read_timeout(Duration::from_millis(200)) {
            assert!(std::time::Instant::now() < end, "output still came 5 s after the end");
            after += d.len();
        }
        // macOS: the budget and what the tty held. Linux: past the queue, what the tty and the
        // reader held (a flood that went on would be megabytes).
        let most = if drains { crate::pty_budget::PTY_BUDGET + 128 * 1024 } else { waiting + 256 * 1024 + CHUNK };
        assert!(after <= most, "the flood ran on after Ctrl+C: {after} bytes, over {most}");
    }

    #[test]
    fn pause_and_budget_are_separate() {
        let p = spawn(&PtyApi, "/bin/sh -c yes", 80, 24).unwrap();
        assert!(p.read_timeout(secs(5)).is_some());
        p.set_paused(true);
        std::thread::sleep(Duration::from_millis(100));
        // Everything taken, so the budget has room: the pause alone holds the reader.
        while let Read::Data(_) = p.try_read() {}
        assert_eq!(p.queued(), 0);
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(p.try_read(), Read::Empty), "a paused reader queued more");
        assert_eq!(p.queued(), 0);
        p.set_paused(false);
        assert!(p.read_timeout(secs(2)).is_some(), "reading resumes after the pause");
    }

    #[test]
    fn pipes_transport_has_no_tty() {
        let p = spawn_transport(&PtyApi, Transport::Pipes, "/bin/sh -c 'test -t 0 || echo NO-TTY'", None, &[], 80, 24, Arc::new(|| {})).unwrap();
        p.read_until(b"NO-TTY", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
        assert_eq!(p.resize(90, 20), Ok(()));
        assert_eq!(p.clear(), Ok(()));
    }

    /// A `cat` on pipes with edge notify on, counting its notifies.
    fn edge_cat() -> (Pty, Arc<crate::platform::pty::tests::Bell>) {
        let bell = Arc::new(crate::platform::pty::tests::Bell::default());
        let b = bell.clone();
        let p = spawn_transport(&PtyApi, Transport::Pipes, "cat", None, &[], 80, 24, Arc::new(move || b.ring())).unwrap();
        p.set_edge_notify(true);
        (p, bell)
    }

    #[test]
    fn edge_notify_fires_once_per_drain() {
        let (p, bell) = edge_cat();
        let chunk = vec![b'x'; 4096];
        let echoed = |n: usize| {
            let end = std::time::Instant::now() + secs(5);
            while p.queued() < n {
                assert!(std::time::Instant::now() < end, "cat echoed {} of {n}", p.queued());
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        // One echo at a time, so each is a chunk of its own.
        for i in 1..=100 {
            p.write(&chunk).unwrap();
            echoed(i * chunk.len());
        }
        // The budget counts a chunk a moment before it is queued and rung (so a take never comes
        // before its add): wait for the ring and the chunks, not just the count.
        assert_eq!(bell.wait(0, secs(5)), 1, "100 chunks queued without a drain");
        for i in 0..100 {
            assert!(p.read_timeout(secs(5)).is_some(), "chunk {i} never came");
        }
        assert!(matches!(p.try_read(), Read::Empty), "more than one chunk per echo");
        p.rearm_notify();
        assert!(matches!(p.try_read(), Read::Empty));
        p.write(&chunk).unwrap();
        echoed(chunk.len());
        assert_eq!(bell.wait(1, secs(5)), 2, "a rearm and one more chunk");
    }

    /// The host's pump against a live reader: drain, rearm, read again, then wait for a wake.
    /// Bursts of writes, each waited out before the next, so every burst's last echo is a
    /// chance to be lost; the pump lingers before its rearm so the reader often lands there.
    #[test]
    fn no_chunk_is_left_unnotified() {
        const ROUNDS: usize = 10_000;
        let (p, bell) = edge_cat();
        let p = Arc::new(Mutex::new(p));
        let mut x = 1u32;
        let sizes: Vec<usize> = (0..ROUNDS)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                1 + (x >> 16) as usize % 3000
            })
            .collect();
        let want: Vec<u8> = sizes.iter().enumerate().flat_map(|(i, n)| std::iter::repeat_n(b'a' + (i % 26) as u8, *n)).collect();
        let taken = Arc::new(AtomicUsize::new(0));
        let (p2, t2) = (p.clone(), taken.clone());
        let writer = std::thread::spawn(move || {
            let mut sent = 0;
            for (i, n) in sizes.into_iter().enumerate() {
                p2.lock().unwrap().write(&vec![b'a' + (i % 26) as u8; n]).unwrap();
                sent += n;
                if i % 5 == 4 {
                    let at = std::time::Instant::now();
                    while t2.load(Ordering::Acquire) < sent && at.elapsed() < secs(3) {
                        std::thread::yield_now();
                    }
                }
            }
        });
        let (mut got, mut seen) = (Vec::with_capacity(want.len()), 0u64);
        let end = std::time::Instant::now() + secs(60);
        while got.len() < want.len() {
            assert!(std::time::Instant::now() < end, "read {} of {} bytes in 60 s", got.len(), want.len());
            let now = bell.wait(seen, secs(1));
            let p = p.lock().unwrap();
            if now == seen {
                assert_eq!(p.queued(), 0, "no wake for a second with output queued");
                continue;
            }
            seen = now;
            loop {
                match p.try_read() {
                    Read::Data(c) => got.extend(c),
                    Read::Empty => {
                        for _ in 0..got.len() % 2000 {
                            std::hint::spin_loop();
                        }
                        p.rearm_notify();
                        match p.try_read() {
                            Read::Data(c) => got.extend(c),
                            _ => break,
                        }
                    }
                    Read::Closed => panic!("cat ended"),
                }
                taken.store(got.len(), Ordering::Release);
            }
        }
        writer.join().unwrap();
        assert!(got == want, "every byte, in order");
        assert!(bell.count() < ROUNDS as u64, "fewer wakes than writes: {}", bell.count());
    }

    #[test]
    fn a_missing_program_reports_the_command() {
        let e = spawn(&PtyApi, "no-such-program-xyz --flag", 80, 24).err().unwrap();
        assert!(e.contains("no-such-program-xyz"), "{e}");
        let e = spawn(&PtyApi, "/bin/sh -c 'unclosed", 80, 24).err().unwrap();
        assert!(e.contains("unterminated"), "{e}");
        assert_eq!(e.matches("unclosed").count(), 1, "the line is named once: {e}");
        // A Windows command line is a plain command here, never a shell string.
        let e = spawn(&PtyApi, r#"pwsh.exe-not-here -NoLogo "C:\Program Files\x.exe""#, 80, 24).err().unwrap();
        assert!(e.contains("pwsh.exe-not-here"), "{e}");
    }

    #[test]
    fn console_mode_reads_the_echo_state() {
        let p = spawn(&PtyApi, "/bin/sh -c 'stty -echo; sleep 2'", 80, 24).unwrap();
        let no = AtomicBool::new(false);
        let end = std::time::Instant::now() + secs(2);
        let mut mode = console_mode_unless(p.pid(), &no);
        while !mode.as_ref().is_ok_and(|m| crate::pwm_prompt::at_prompt(*m)) && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
            mode = console_mode_unless(p.pid(), &no);
        }
        assert!(mode.as_ref().is_ok_and(|m| crate::pwm_prompt::at_prompt(*m)), "{mode:?}");
        assert_eq!(console_mode_unless(p.pid(), &AtomicBool::new(true)), Err("the console is paused".to_string()));
        assert!(console_mode_unless(1, &no).is_err());
    }

    #[test]
    fn a_wrapped_tcsh_is_a_login_shell() {
        let spawned = |line: &str| {
            let mut words = crate::posix_words::split(line).unwrap();
            (login_arg0(&mut words), words.join(" "))
        };
        assert_eq!(spawned(&in_login_shell("/bin/tcsh -l", "ls -l")), (Some("-tcsh".into()), "/bin/tcsh -i -c ls -l".into()));
        assert_eq!(spawned(&in_login_shell("/bin/csh -l", "ls")).0.as_deref(), Some("-csh"));
        assert_eq!(spawned(&in_login_shell("/bin/zsh -l", "ls")).0, None, "zsh takes -l");
        // A person's own command of that shape is started as written.
        assert_eq!(spawned("/bin/tcsh -i -c ls"), (None, "/bin/tcsh -i -c ls".into()));
    }

    #[test]
    fn login_shell_takes_the_first_usable_candidate() {
        assert_eq!(login_shell(Some("/bin/sh"), None), "/bin/sh -l");
        assert_eq!(login_shell(Some("zsh"), Some("/bin/sh")), "/bin/sh -l", "not absolute");
        assert_eq!(login_shell(Some("/no/such/shell"), Some("/bin/sh")), "/bin/sh -l", "not there");
        assert_eq!(login_shell(None, None), "/bin/sh -l");
        assert_eq!(by_os("", "x"), if cfg!(windows) { "" } else { "x" });
    }

    #[test]
    fn the_foreground_group_is_the_shells_own() {
        let p = spawn(&PtyApi, "env PS1=> ENV= /bin/sh -i", 80, 24).unwrap();
        p.read_until(b">", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
        assert_eq!(foreground_group(p.pid()), Some(p.pid() as i32));
        assert_eq!(foreground_group(1), None);
        let pid = p.pid();
        drop(p);
        assert_eq!(foreground_group(pid), None, "gone with the pty");
    }

    #[test]
    fn terminate_ends_the_shell_only() {
        let p = spawn(&PtyApi, "/bin/sh -c 'sleep 30'", 80, 24).unwrap();
        p.terminate();
        assert_eq!(p.wait_exit(secs(5)), Some(137));
    }

    #[test]
    fn a_profile_locale_beats_an_inherited_one() {
        let lang = ["LANG=en_US.UTF-8".to_string()];
        let env = child_env(vec![os("LC_ALL", "C"), os("LC_CTYPE", "C"), os("PATH", "/bin")], &lang);
        assert_eq!(env, vec![os("PATH", "/bin"), os("LANG", "en_US.UTF-8")], "a conflicting LC_ALL and LC_CTYPE are dropped");
        let env = child_env(vec![os("LC_ALL", "en_US.UTF-8")], &lang);
        assert!(env.contains(&os("LC_ALL", "en_US.UTF-8")), "one that agrees stays: {env:?}");
        let env = child_env(vec![os("LC_ALL", "C"), os("LANG", "C")], &["LC_CTYPE=UTF-8".to_string()]);
        assert_eq!(env, vec![os("LANG", "C"), os("LC_CTYPE", "UTF-8")], "the fallback LC_CTYPE also clears LC_ALL");
        let inherited = vec![os("LC_ALL", "C"), os("LC_CTYPE", "C"), os("LANG", "C")];
        assert_eq!(child_env(inherited.clone(), &[]), inherited, "no profile locale: the env is exactly as inherited");
        assert_eq!(child_env(inherited.clone(), &["FOO=1".to_string()])[..3], inherited[..], "an unrelated entry changes nothing");
    }

    #[test]
    fn names_are_case_sensitive_and_raw_values_survive() {
        let env = child_env(vec![os("HTTP_PROXY", "inherited"), os("PATH", "/bin")], &["http_proxy=x".to_string()]);
        assert!(env.contains(&os("HTTP_PROXY", "inherited")), "a lower case name is another variable: {env:?}");
        assert!(env.contains(&os("http_proxy", "x")), "{env:?}");
        let env = child_env(vec![os("PATH", "/bin"), os("Path", "/x")], &["-path".to_string(), "-Path".to_string()]);
        assert_eq!(env, vec![os("PATH", "/bin")], "-Path removes only Path");
        // A value that is not UTF-8 reaches the child as it is.
        let raw = (OsString::from("RAWV"), OsString::from_vec(vec![b'f', 0xff]));
        assert!(child_env(vec![raw.clone()], &[]).contains(&raw));
        let p = spawn_with_env(vec![os("PATH", "/bin:/usr/bin"), raw], Transport::Conpty, "/bin/sh -c 'printf %s \"$RAWV\" | od -An -tx1 | tr -d \" \"'", None, &[], 80, 24, Arc::new(|| {})).unwrap();
        let got = p.read_until(b"66ff", secs(5));
        assert!(got.is_ok(), "{:?}", got.err().map(|g| text(&g)));
    }

    #[test]
    fn a_drop_leaves_a_newer_ptys_registry_entry() {
        let p = spawn(&PtyApi, "/bin/sh -c 'sleep 5'", 80, 24).unwrap();
        let pid = p.pid();
        // As if the pid was reused by a newer pty whose entry replaced this one.
        let (_r, w) = make_pipe().unwrap();
        let newer = Arc::new(w);
        registry(|r| r.insert(pid, newer.clone()));
        drop(p);
        assert!(registry(|r| r.get(&pid).is_some_and(|e| Arc::ptr_eq(e, &newer))), "the newer entry was removed");
        registry(|r| r.remove(&pid));
    }

    #[test]
    fn reads_join_up_to_a_chunk() {
        let (mut g, t) = (Gather::default(), std::time::Instant::now());
        for _ in 0..CHUNK / 1024 - 1 {
            assert!(!g.got(1024, t), "sent before the chunk filled: {}", g.fill);
        }
        assert!(g.got(1024, t), "a full chunk goes out");
        assert_eq!(g.fill, CHUNK);
        g.sent();
        assert_eq!(g.fill, 0);
        assert!(!g.got(1, t), "the next chunk starts empty");
    }

    #[test]
    fn a_trickle_goes_out_within_the_cap() {
        // One byte every 50 us that never misses: the clock alone sends it.
        let (mut g, t0) = (Gather::default(), std::time::Instant::now());
        let mut at = t0;
        while !g.got(1, at) {
            at += Duration::from_micros(50);
            assert!(at - t0 <= TRICKLE, "held {:?}", at - t0);
        }
        g.sent();
        assert!(!g.got(1, at + Duration::from_micros(50)), "the cap starts again at the next byte");
    }

    #[test]
    fn misses_fall_back_to_poll_after_the_spin_time() {
        let (mut g, now) = (Gather::default(), std::time::Instant::now());
        g.got(1, now);
        assert!(matches!(g.missed(false, now), Miss::Spin), "the first miss starts the clock");
        assert!(matches!(g.missed(false, now + SPIN / 2), Miss::Spin), "polled before {SPIN:?}");
        assert!(matches!(g.missed(false, now + SPIN), Miss::Poll));
        g.got(1, now + SPIN);
        assert!(matches!(g.missed(false, now + SPIN * 2), Miss::Spin), "a read starts the time again");
        assert!(matches!(g.missed(false, now + SPIN * 2 + SPIN / 2), Miss::Spin));
    }

    /// A key echo after a sleep in `poll` goes out at the first read that finds nothing more,
    /// not after all the spins. Later in a burst, misses join on.
    #[test]
    fn a_burst_after_a_poll_goes_out_at_its_first_miss() {
        let (mut g, t) = (Gather::default(), std::time::Instant::now());
        g.woke();
        assert!(matches!(g.missed(false, t), Miss::Spin), "nothing read yet");
        g.got(1, t);
        assert!(matches!(g.missed(false, t), Miss::Send));
        g.sent();
        g.got(1024, t);
        assert!(matches!(g.missed(false, t), Miss::Spin), "a burst under way joins across misses");
    }

    #[test]
    fn an_ended_child_sends_at_the_first_miss() {
        let mut g = Gather::default();
        let t = std::time::Instant::now();
        assert!(matches!(g.missed(true, t), Miss::Spin), "nothing to send");
        g.got(1024, t);
        assert!(matches!(g.missed(true, t), Miss::Send), "its last bytes are not joined on");
    }

    /// A key the tty echoes comes back as its own chunk, without waiting for the trickle cap.
    #[test]
    fn a_typed_key_echoes_at_once() {
        let p = spawn(&PtyApi, "sleep 30", 80, 24).unwrap();
        let mut took = Vec::new();
        for _ in 0..50 {
            // Keys come apart, so the reader is back asleep in its poll as between real keys.
            std::thread::sleep(TRICKLE);
            let at = std::time::Instant::now();
            p.write(b"a").unwrap();
            assert_eq!(p.read_timeout(secs(5)).as_deref(), Some(&b"a"[..]));
            took.push(at.elapsed());
        }
        // The fastest: a loaded machine slows some echoes, but held ones would all wait.
        let fastest = took.iter().min().unwrap();
        assert!(*fastest < TRICKLE / 2, "the fastest echo took {fastest:?}");
    }

    /// A real pty flood never makes a chunk over CHUNK, and a flood that stays ahead of the
    /// reader is joined into full chunks. The joining is shown on prefilled 1 KiB datagrams, one
    /// per read: a macOS pty holds about 1 KiB, so on a loaded machine a descheduled `yes` lets it
    /// run dry and the reader rightly sends early, which says nothing about the joining.
    #[test]
    fn a_flood_arrives_in_joined_chunks() {
        let p = spawn(&PtyApi, "/bin/sh -c 'exec yes'", 80, 24).unwrap();
        let (mut got, mut most) = (0, 0);
        while got < 4 << 20 {
            let c = p.read_timeout(secs(5)).expect("the flood stalled");
            got += c.len();
            most = most.max(c.len());
        }
        assert!(most <= CHUNK, "a chunk of {most}");
        drop(p);

        const READ: usize = 1024;
        const READS: usize = 8 * CHUNK / READ;
        let mut fds = [0 as RawFd; 2];
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_DGRAM, 0, fds.as_mut_ptr()) }, 0);
        let (src, sink) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        // Room for every datagram at once (macOS counts the receiver's buffer, Linux the sender's).
        let room: libc::c_int = 4 << 20;
        for (fd, opt) in [(src.as_raw_fd(), libc::SO_RCVBUF), (sink.as_raw_fd(), libc::SO_SNDBUF)] {
            let len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            assert_eq!(unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, opt, (&room as *const libc::c_int).cast(), len) }, 0);
        }
        set_nonblocking(sink.as_raw_fd()).unwrap();
        for i in 0..READS {
            let n = unsafe { libc::write(sink.as_raw_fd(), [b'y'; READ].as_ptr().cast(), READ) };
            assert_eq!(n, READ as isize, "datagram {i}: {}", std::io::Error::last_os_error());
        }
        set_nonblocking(src.as_raw_fd()).unwrap();
        let (rx, reader, wake, _budget) = reader_on(src);
        let (mut got, mut sizes) = (0, Vec::new());
        while got < READS * READ {
            let c = rx.recv_timeout(secs(5)).expect("the datagram flood stalled");
            got += c.len();
            sizes.push(c.len());
        }
        wake.now();
        ends_within(&reader, secs(10));
        assert!(sizes.iter().all(|&n| n <= CHUNK && n % READ == 0), "{sizes:?}");
        // Sent per read, there would be no full chunk. Only a reader stopped for the trickle cap
        // (2 ms) mid chunk sends one early, so half the bytes in full chunks is a wide margin.
        let full = sizes.iter().filter(|&&n| n == CHUNK).count();
        assert!(full * CHUNK * 2 >= got, "{full} full chunks: {sizes:?}");
    }

    /// The writer shares the reader's non-blocking file: a paste the tty cannot hold at once
    /// waits for room and arrives whole and in order.
    #[test]
    fn a_paste_larger_than_the_tty_queue_arrives_whole() {
        let p = spawn(&PtyApi, "/bin/sh -c 'stty raw -echo; echo READY; exec cat'", 80, 24).unwrap();
        p.read_until(b"READY", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
        while p.read_timeout(Duration::from_millis(100)).is_some() {}
        let paste: Vec<u8> = (0..100_000u32).flat_map(|i| format!("{i:07}\n").into_bytes()).collect();
        p.write(&paste).unwrap();
        let mut got = Vec::new();
        let end = std::time::Instant::now() + secs(20);
        while got.len() < paste.len() {
            assert!(std::time::Instant::now() < end, "{} of {} bytes came back, write error {:?}", got.len(), paste.len(), p.write_error.lock().unwrap());
            if let Some(c) = p.read_timeout(Duration::from_millis(100)) {
                got.extend(c);
            }
        }
        assert!(got == paste, "every byte, in order");
        assert_eq!(p.pending(), 0);
    }

    #[test]
    fn a_close_during_a_flood_ends_the_reader() {
        // The flood ignores the hangup, so only the reader's own check can end it.
        let p = spawn(&PtyApi, "/bin/sh -c 'trap \"\" HUP; exec yes'", 80, 24).unwrap();
        let end = std::time::Instant::now() + Duration::from_millis(300);
        while std::time::Instant::now() < end {
            p.read_timeout(Duration::from_millis(10));
        }
        let master = Arc::downgrade(p.tty.as_ref().unwrap());
        let at = std::time::Instant::now();
        drop(p);
        while master.upgrade().is_some() {
            assert!(at.elapsed() < Duration::from_millis(500), "the reader still runs after the close");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_kill_during_a_flood_ends_the_reader() {
        let p = spawn(&PtyApi, "/bin/sh -c 'exec yes'", 80, 24).unwrap();
        assert!(p.read_timeout(secs(5)).is_some());
        p.terminate();
        let end = std::time::Instant::now() + secs(5);
        loop {
            assert!(std::time::Instant::now() < end, "the reader still runs after the kill");
            match p.try_read() {
                Read::Closed => break,
                Read::Data(_) => {}
                Read::Empty => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// Every byte of a flood that ends with the program comes out before the end.
    #[test]
    fn an_exit_during_a_flood_drains_every_byte() {
        // No output processing: a macOS tty sometimes doubles the "\r" it adds before a "\n"
        // when its queue fills between the two (the old reader saw it too).
        let p = spawn(&PtyApi, "/bin/sh -c 'stty -opost; yes | head -c 5000000'", 80, 24).unwrap();
        let (mut got, end) = (Vec::new(), std::time::Instant::now() + secs(30));
        loop {
            assert!(std::time::Instant::now() < end, "{} bytes in 30 s", got.len());
            match p.try_read() {
                Read::Closed => break,
                Read::Data(c) => got.extend(c),
                Read::Empty => std::thread::sleep(Duration::from_millis(1)),
            }
        }
        assert_eq!(got.len(), 5_000_000);
        assert!(got == b"y\n".repeat(2_500_000), "every byte, in order");
    }

    /// A reader on `fd` as `spawn` starts one, with the write end of its wake pipe.
    fn reader_on(fd: OwnedFd) -> (Receiver<Vec<u8>>, JoinHandle<()>, Hangup, Arc<Budget>) {
        reader_with(fd, Arc::default())
    }

    /// What ends a reader: the flag, then the wake byte, as Drop does.
    struct Hangup(Arc<Park>, OwnedFd);

    impl Hangup {
        fn now(&self) {
            self.0.closing.store(true, Ordering::SeqCst);
            unsafe { libc::write(self.1.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
        }
    }

    fn reader_with(fd: OwnedFd, pool: Arc<ChunkPool>) -> (Receiver<Vec<u8>>, JoinHandle<()>, Hangup, Arc<Budget>) {
        let (wake_r, wake_w) = make_pipe().unwrap();
        let budget = Budget::new();
        let park = Arc::new(Park::default());
        let sh = Shared { paused: Arc::new(AtomicBool::new(false)), budget: budget.clone(), edge: Arc::new(EdgeWake::default()), exit: Exit::new(), settled: Arc::new(AtomicU8::new(BUSY)), park: park.clone(), pool, room_wait: ROOM_WAIT };
        let (rx, reader) = start_reader(Arc::new(fd), wake_r, Arc::new(|| {}), sh);
        (rx, reader, Hangup(park, wake_w), budget)
    }

    /// The reader's thread ends within `most` of its wake. The one-second cases use 10 s: a loaded host
    /// can starve the thread that long, and a reader that never wakes never ends at all.
    fn ends_within(reader: &JoinHandle<()>, most: Duration) {
        let at = std::time::Instant::now();
        while !reader.is_finished() {
            assert!(at.elapsed() < most, "the reader still runs {most:?} after the wake");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Only the wake pipe can end this reader: its source never runs dry, so it never polls,
    /// and its receiver stays alive, so every send works.
    #[test]
    fn a_wake_ends_a_reader_whose_flood_never_stops() {
        let zero = OwnedFd::from(std::fs::File::open("/dev/zero").unwrap());
        set_nonblocking(zero.as_raw_fd()).unwrap();
        let (rx, reader, wake, budget) = reader_on(zero);
        let taker = std::thread::spawn(move || {
            while let Ok(c) = rx.recv() {
                budget.take(c.len());
            }
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!reader.is_finished());
        wake.now();
        ends_within(&reader, secs(10));
        taker.join().unwrap();
    }

    fn polls_of(reader: &JoinHandle<()>) -> usize {
        let mut by = POLLS_BY.lock().unwrap();
        let at = by.iter().position(|(id, _)| *id == reader.thread().id()).expect("the reader counted its polls");
        by.remove(at).1
    }

    /// A flood and a close: the flag ends the reader at its next read, and the flood made no
    /// `poll` call at all (it used to poll the wake pipe per chunk).
    #[test]
    fn a_stop_ends_a_flooding_reader() {
        let zero = OwnedFd::from(std::fs::File::open("/dev/zero").unwrap());
        set_nonblocking(zero.as_raw_fd()).unwrap();
        let (rx, reader, hangup, budget) = reader_on(zero);
        let taker = std::thread::spawn(move || {
            while let Ok(c) = rx.recv() {
                budget.take(c.len());
            }
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(!reader.is_finished());
        // The flag alone, no wake byte: nothing else tells the reader.
        hangup.0.closing.store(true, Ordering::SeqCst);
        ends_within(&reader, Duration::from_millis(100));
        assert_eq!(polls_of(&reader), 0, "a poll during the flood");
        taker.join().unwrap();
    }

    /// A trickle of one-byte writes and a consumer that never takes: each byte is a chunk of its
    /// own, and the queue holds what the budget counts (bytes), not a `CHUNK` for each.
    #[test]
    fn short_chunks_do_not_hold_chunk_buffers() {
        // One byte, a few KiB, just under and at half a buffer: the writes stay under the budget.
        for (size, writes) in [(1, 100_000), (4096, 200), (SHORT - 1, 100), (SHORT, 100)] {
            stalled_trickle(size, writes);
        }
    }

    fn stalled_trickle(size: usize, writes: usize) {
        let (r, w) = make_pipe().unwrap();
        set_nonblocking(r.as_raw_fd()).unwrap();
        let (rx, reader, hangup, budget) = reader_on(r);
        let data = vec![b'x'; size];
        for i in 0..writes {
            assert_eq!(unsafe { libc::write(w.as_raw_fd(), data.as_ptr().cast(), size) }, size as isize);
            // Each write goes out before the next is made, so none joins another.
            let end = std::time::Instant::now() + secs(5);
            while budget.queued() < (i + 1) * size {
                assert!(std::time::Instant::now() < end, "write {i} of {size} bytes never went out");
                std::thread::yield_now();
            }
        }
        hangup.now();
        ends_within(&reader, secs(10));
        let (mut bytes, mut held, mut n) = (0, 0, 0);
        while let Ok(c) = rx.try_recv() {
            bytes += c.len();
            held += c.capacity();
            n += 1;
        }
        assert_eq!(bytes, writes * size);
        assert!(n >= writes / 2, "only {n} chunks for {writes} writes: they joined, so nothing was tested");
        assert!(held <= 2 * bytes, "{n} chunks of {size} byte writes hold {held} bytes of buffer for {bytes}");
        assert!(held <= 2 * crate::pty_budget::PTY_BUDGET, "{held} bytes of buffer");
    }

    /// A flood reuses its chunks: with the consumer giving each back, 64 MB takes about as many
    /// buffers as can wait at once (the budget's 1 MiB is 64 chunks).
    #[test]
    fn chunks_are_reused() {
        let zero = OwnedFd::from(std::fs::File::open("/dev/zero").unwrap());
        set_nonblocking(zero.as_raw_fd()).unwrap();
        let pool = Arc::new(ChunkPool::default());
        let (rx, reader, hangup, budget) = reader_with(zero, pool.clone());
        let mut got = 0;
        while got < 64 << 20 {
            let c = rx.recv_timeout(secs(5)).expect("the flood stalled");
            got += c.len();
            budget.take(c.len());
            pool.give(c);
        }
        // As Drop does: nothing takes the chunks sent past 64 MB, so the reader may be waiting
        // for room, which only a closed budget ends.
        budget.close();
        hangup.now();
        ends_within(&reader, secs(10));
        // Without reuse 64 MB takes 4096 buffers; a consumer the host starves for a moment adds a few dozen.
        assert!(pool.made() <= 256, "{} chunk buffers for 64 MB", pool.made());
    }

    /// Without `O_NONBLOCK` the reader would hold joined bytes in a read that waits, so a
    /// failure to set it is the spawn's error.
    #[test]
    fn a_failed_nonblocking_flag_is_an_error() {
        let e = set_nonblocking(-1).unwrap_err();
        assert!(e.contains("O_NONBLOCK"), "{e}");
        let (r, _w) = make_pipe().unwrap();
        set_nonblocking(r.as_raw_fd()).unwrap();
        assert_ne!(unsafe { libc::fcntl(r.as_raw_fd(), libc::F_GETFL) } & libc::O_NONBLOCK, 0);
    }

    /// The host's order: the exit, then `output_settled`, then the queue. On Linux nothing reports
    /// the end (a background `sleep` keeps the tty open), so an empty queue alone must not count
    /// as all of the output.
    #[test]
    fn an_ended_childs_output_is_all_queued_once_settled() {
        // The sleep ignores the hangup the shell's exit sends its group.
        let line = "/bin/sh -c 'stty -opost -echo; trap \"\" HUP; sleep 5 & echo READY; read go; yes | head -c 200'";
        let p = spawn(&PtyApi, line, 80, 24).unwrap();
        p.read_until(b"READY\n", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
        p.set_paused(true);
        std::thread::sleep(Duration::from_millis(50));
        p.write(b"go\n").unwrap();
        if cfg!(target_os = "macos") {
            // macOS holds an exit until the tty's output is read, so the tail never waits there.
            std::thread::sleep(Duration::from_millis(200));
            assert_eq!(p.exit_code(), None, "the shell ended with its output unread");
        } else {
            // Linux ends the shell with its tail still in the tty, behind the paused reader.
            assert!(p.wait_exit(secs(5)).is_some(), "the shell did not end");
            assert!(!p.output_settled(), "the tail is still in the tty");
        }
        p.set_paused(false);
        let (mut got, end) = (Vec::new(), std::time::Instant::now() + secs(10));
        loop {
            assert!(std::time::Instant::now() < end, "never settled: {} bytes", got.len());
            let mut done = p.exit_code().is_some() && p.output_settled();
            loop {
                match p.try_read() {
                    Read::Data(c) => got.extend(c),
                    Read::Empty => break,
                    // macOS revokes the tty when its session leader ends; Linux leaves it open.
                    Read::Closed if cfg!(target_os = "macos") => {
                        done = true;
                        break;
                    }
                    Read::Closed => panic!("the tty closed under a background sleep"),
                }
            }
            if done {
                break;
            }
            std::thread::yield_now();
        }
        assert!(got == b"y\n".repeat(100), "{} bytes before the end", got.len());
    }

    /// Reads the handed over master until `done` says so or 10 s pass (the fd is non-blocking).
    fn read_fd_until(fd: &OwnedFd, mut done: impl FnMut(&[u8]) -> bool) -> Vec<u8> {
        let (mut got, end) = (Vec::new(), std::time::Instant::now() + secs(10));
        let mut buf = [0u8; 4096];
        while !done(&got) {
            assert!(std::time::Instant::now() < end, "the fd gave {} bytes in 10 s", got.len());
            let mut w = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            poll(&mut w, 100);
            let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                got.extend_from_slice(&buf[..n as usize]);
            }
        }
        got
    }

    /// Everything queued now.
    fn take_all(p: &Pty) -> Vec<u8> {
        let mut got = Vec::new();
        while let Read::Data(c) = p.try_read() {
            got.extend(c);
        }
        got
    }

    /// Ok when the whole lines of `bytes` are `1\n2\n...` from 1 on; else where the count
    /// breaks. A read ends anywhere, so the cut last line is not judged: a lost or doubled byte
    /// shows in the whole lines after it.
    fn counts_from_one(bytes: &[u8]) -> Result<(), String> {
        let text = String::from_utf8_lossy(bytes);
        let lines: Vec<&str> = text.split('\n').collect();
        let whole = &lines[..lines.len() - 1];
        if whole.len() < 1000 {
            return Err(format!("only {} whole lines", whole.len()));
        }
        let mut at = 0usize;
        for (i, l) in whole.iter().enumerate() {
            if *l != (i + 1).to_string() {
                let around = &text[at.saturating_sub(40)..(at + 40).min(text.len())];
                return Err(format!("line {} is {l:?} at byte {at} of {}: {around:?}", i + 1, text.len()));
            }
            at += l.len() + 1;
        }
        Ok(())
    }

    /// A read that stops mid line is no loss; a byte gone from the middle is.
    #[test]
    fn the_count_check_judges_whole_lines_only() {
        let lines: String = (1..=2000).map(|i| format!("{i}\n")).collect();
        let cut = format!("{lines}20");
        assert_eq!(counts_from_one(cut.as_bytes()), Ok(()));
        let lost = lines.replacen("1500\n", "150\n", 1);
        assert!(counts_from_one(lost.as_bytes()).unwrap_err().contains("line 1500"));
        let doubled = lines.replacen("1500\n", "1500\n1500\n", 1);
        assert!(counts_from_one(doubled.as_bytes()).is_err());
    }

    #[test]
    fn a_park_sends_what_was_joined_first() {
        // No output processing: under a writer blocked on a full pty the macOS tty's ONLCR
        // now and then sends `\r\r\n` (a plain pty reader sees it too), so the bytes would not
        // be seq's own.
        let p = spawn(&PtyApi, "/bin/sh -c 'stty -opost; exec seq 1 2000000'", 80, 24).unwrap();
        // Best a full budget (the reader then waits there with a chunk joined), waited for and
        // not slept on. A loaded VM's 1 KiB reads may not fill it in time: the park is the
        // same mid flood, so only an empty queue fails (60 s is only the failure exit).
        let end = std::time::Instant::now() + secs(60);
        while p.queued() < crate::pty_budget::PTY_BUDGET && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(p.queued() > 0, "seq wrote nothing in 60 s");
        let fd = p.park(secs(1)).expect("the reader parks");
        assert!(p.is_parked());
        let mut got = take_all(&p);
        assert!(!got.is_empty(), "the reader's chunks before the park");
        std::thread::sleep(Duration::from_millis(300));
        assert!(matches!(p.try_read(), Read::Empty), "the reader read while parked");
        let before = got.len();
        got.extend(read_fd_until(&fd, |b| b.len() > 64 * 1024));
        if let Err(e) = counts_from_one(&got) {
            panic!("a byte was lost or doubled at the park ({before} bytes before it): {e}");
        }
    }

    #[test]
    fn nothing_is_read_while_parked() {
        let p = spawn(&PtyApi, "cat", 80, 24).unwrap();
        let fd = p.park(secs(1)).expect("the reader parks");
        p.write(b"hello\n").unwrap();
        let got = read_fd_until(&fd, |b| b.windows(5).any(|w| w == b"hello"));
        assert!(String::from_utf8_lossy(&got).contains("hello"));
        std::thread::sleep(Duration::from_millis(200));
        assert!(matches!(p.try_read(), Read::Empty), "the reader took the echo too");
        assert!(p.output_settled(), "a parked reader holds nothing");
    }

    #[test]
    fn unpark_reads_again() {
        let p = spawn(&PtyApi, "cat", 80, 24).unwrap();
        let fd = p.park(secs(1)).expect("the reader parks");
        drop(fd);
        p.unpark();
        assert!(!p.is_parked());
        p.write(b"again\n").unwrap();
        p.read_until(b"again", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
        // And it parks a second time.
        let fd = p.park(secs(1)).expect("the reader parks again");
        p.write(b"twice\n").unwrap();
        read_fd_until(&fd, |b| b.windows(5).any(|w| w == b"twice"));
    }

    #[test]
    fn a_park_wakes_a_sleeping_reader() {
        let p = spawn(&PtyApi, "cat", 80, 24).unwrap();
        // Long enough that the reader sleeps in its poll.
        std::thread::sleep(Duration::from_millis(200));
        let at = std::time::Instant::now();
        p.park(secs(5)).expect("the reader parks");
        assert!(at.elapsed() < Duration::from_millis(500), "the park waited {:?}", at.elapsed());
    }

    /// A flood held at a full budget waits on the budget, not the wake pipe: the park's poke reaches
    /// it at once. The wait's own timeout is set to 2 s here, so a missed poke (a wake only at the
    /// timeout) shows as a park that fails or takes seconds, never as a few milliseconds.
    #[test]
    fn a_park_wakes_a_reader_at_a_full_budget() {
        TEST_ROOM_WAIT.with(|c| c.set(Some(secs(2))));
        let p = spawn(&PtyApi, "yes", 80, 24).unwrap();
        TEST_ROOM_WAIT.with(|c| c.set(None));
        let end = std::time::Instant::now() + secs(10);
        while p.queued() < crate::pty_budget::PTY_BUDGET {
            assert!(std::time::Instant::now() < end, "the budget never filled: {}", p.queued());
            std::thread::sleep(Duration::from_millis(5));
        }
        // Deep in the wait.
        std::thread::sleep(Duration::from_millis(30));
        let at = std::time::Instant::now();
        p.park(secs(1)).expect("the reader parks at once, not at the wait's timeout");
        assert!(at.elapsed() < Duration::from_millis(500), "the park waited {:?}", at.elapsed());
    }

    #[test]
    fn a_park_that_times_out_leaves_the_reader_running() {
        let p = spawn(&PtyApi, "cat", 80, 24).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        // No wait at all: the reader normally cannot have parked yet. On a loaded host this thread can
        // be descheduled long enough for it to park inside the zero wait; that attempt is undone and
        // tried again, and some attempt must time out.
        let mut timed_out = false;
        for _ in 0..20 {
            if p.park(Duration::ZERO).is_err() {
                timed_out = true;
                break;
            }
            p.unpark();
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(timed_out, "a zero wait never timed out");
        std::thread::sleep(Duration::from_millis(200));
        assert!(!p.is_parked(), "the reader parked after the park gave up");
        p.write(b"still\n").unwrap();
        p.read_until(b"still", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
    }

    #[test]
    fn a_pipes_child_has_no_master_to_hand_over() {
        let p = spawn_transport(&PtyApi, Transport::Pipes, "cat", None, &[], 80, 24, Arc::new(|| {})).unwrap();
        assert!(p.park(secs(1)).is_err());
        p.write(b"cat\n").unwrap();
        p.read_until(b"cat", secs(5)).unwrap_or_else(|got| panic!("{:?}", text(&got)));
    }

    #[test]
    fn a_parked_pty_still_drops() {
        let p = spawn(&PtyApi, "cat", 80, 24).unwrap();
        let fd = p.park(secs(1)).expect("the reader parks");
        let pid = p.pid();
        drop(p);
        drop(fd);
        let end = std::time::Instant::now() + secs(5);
        while unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
            assert!(std::time::Instant::now() < end, "the child outlived its pty");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
