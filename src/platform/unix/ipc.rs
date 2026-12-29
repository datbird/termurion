//! The session host's local IPC on Unix: a stream socket in a private per-user folder.
//!
//! The folder is the security boundary. It is made 0700 by `mkdir` itself (never a chmod after
//! the fact on a path someone could have planted), then checked with `lstat` (a real folder, ours,
//! no group or other bits). A socket path is never followed through a link, every fd is
//! close-on-exec from birth, and the peer's uid is read before a byte is.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::api_auth::{FileKind, NoauthFile, noauth_contents};
use crate::api_peer::Peer;
use crate::platform::Unsupported;

const FEATURE: &str = "Session host";

fn no<T>() -> Result<T, String> {
    Err(Unsupported { feature: FEATURE, plural: false }.into())
}

fn euid() -> u32 {
    unsafe { libc::geteuid() }
}

/// The one decision on a peer: the same user as `own`, or refused.
fn same_user(peer_uid: u32, own: u32) -> Result<(), String> {
    if peer_uid == own { Ok(()) } else { Err(format!("the peer runs as user {peer_uid}, not this user")) }
}

fn errno_is(e: &std::io::Error, codes: &[i32]) -> bool {
    e.raw_os_error().is_some_and(|c| codes.contains(&c))
}

/// Where the socket files live for this user: `$XDG_RUNTIME_DIR/termurion` when that folder is
/// absolute and ours, else `<tmp>/termurion-<euid>`. Pure but for the one ownership look.
pub fn runtime_dir_from(xdg: Option<&Path>, tmp: &Path, euid: u32) -> PathBuf {
    if let Some(x) = xdg
        && x.is_absolute()
        && std::fs::symlink_metadata(x).is_ok_and(|m| m.file_type().is_dir() && m.uid() == euid && m.mode() & 0o022 == 0)
    {
        return x.join("termurion");
    }
    tmp.join(format!("termurion-{euid}"))
}

/// A folder only this user can enter, as it is now: a real folder (never a link), ours, with
/// no group or other permission.
pub fn check_private(dir: &Path) -> Result<(), String> {
    let refused = || format!("{} is not a private folder of this user", dir.display());
    let m = std::fs::symlink_metadata(dir).map_err(|_| refused())?;
    if !m.file_type().is_dir() || m.uid() != euid() || m.mode() & 0o077 != 0 {
        return Err(refused());
    }
    Ok(())
}

/// The folder that will hold the runtime folder must not let another user rename ours away: not
/// group or other writable, unless it is sticky (/tmp). A link to such a folder (macOS /tmp) is followed.
pub fn check_parent(parent: &Path) -> Result<(), String> {
    let m = std::fs::metadata(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    if !m.is_dir() || (m.mode() & 0o022 != 0 && m.mode() & 0o1000 == 0) {
        return Err(format!("{} lets other users rename folders in it", parent.display()));
    }
    Ok(())
}

/// Where the runtime folder is now, made or not.
fn runtime_dir_path() -> PathBuf {
    let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let tmp = std::env::var_os("TMPDIR").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from("/tmp"));
    runtime_dir_from(xdg.as_deref(), &tmp, euid())
}

/// The runtime folder, made 0700 when missing and checked either way.
pub fn runtime_dir() -> Result<PathBuf, String> {
    let dir = runtime_dir_path();
    if let Some(parent) = dir.parent() {
        check_parent(parent)?;
    }
    // The mode goes to mkdir itself, so there is no moment the folder is more open than 0700.
    match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    check_private(&dir)?;
    Ok(dir)
}

/// A bare name lives in the runtime folder; a name with a `/` is the socket path itself (its
/// folder must be private too).
fn resolve(name: &str) -> Result<PathBuf, String> {
    if name.contains('/') {
        let path = PathBuf::from(name);
        if let Some(parent) = path.parent() {
            // A missing folder is made 0700 by mkdir itself (one level), then checked as any.
            let _ = std::fs::DirBuilder::new().mode(0o700).create(parent);
            check_private(parent)?;
        }
        Ok(path)
    } else {
        Ok(runtime_dir()?.join(name))
    }
}

fn addr_for(path: &Path) -> Result<(libc::sockaddr_un, libc::socklen_t), String> {
    let bytes = path.as_os_str().as_bytes();
    let mut sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    // The limit is the struct's own: 104 on macOS, 108 on Linux, and room for the NUL.
    if bytes.len() >= sa.sun_path.len() {
        return Err(format!("the socket path {} is too long", path.display()));
    }
    if bytes.contains(&0) {
        return Err(format!("the socket path {} holds a NUL", path.display()));
    }
    sa.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (d, s) in sa.sun_path.iter_mut().zip(bytes) {
        *d = *s as libc::c_char;
    }
    #[cfg(target_os = "macos")]
    {
        sa.sun_len = std::mem::size_of::<libc::sockaddr_un>() as u8;
    }
    Ok((sa, std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t))
}

fn set_nonblocking(fd: RawFd, on: bool) -> std::io::Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let want = if on { flags | libc::O_NONBLOCK } else { flags & !libc::O_NONBLOCK };
    if unsafe { libc::fcntl(fd, libc::F_SETFL, want) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// What each end of a connection asks for its send and receive buffers. macOS gives a local
/// stream socket 8 KiB by default, so a 64 KiB output frame took eight sends and as many reads.
/// Linux caps the ask at `net.core.wmem_max` and `rmem_max` (and reports twice what it keeps).
pub const SOCKET_BUFFER: usize = 1 << 20;

/// Asks for `SOCKET_BUFFER` both ways. A refusal only costs speed: logged and ignored.
fn raise_buffers(fd: RawFd) {
    let size = SOCKET_BUFFER as libc::c_int;
    for (opt, name) in [(libc::SO_SNDBUF, "SO_SNDBUF"), (libc::SO_RCVBUF, "SO_RCVBUF")] {
        let r = unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, opt, (&size as *const libc::c_int).cast(), std::mem::size_of::<libc::c_int>() as libc::socklen_t) };
        if r < 0 {
            crate::host_base::log(&format!("ipc: {name} refused: {}", std::io::Error::last_os_error()));
        }
    }
}

/// Linux makes the fd close-on-exec in the same call that creates it.
#[cfg(target_os = "linux")]
fn new_socket() -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    raise_buffers(fd);
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// macOS has no `SOCK_CLOEXEC`: the flag is set at once, under `SPAWN_LOCK` so none of our own
/// spawns forks in between.
#[cfg(not(target_os = "linux"))]
fn new_socket() -> std::io::Result<OwnedFd> {
    let _gate = super::pty::spawn_gate();
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let fd = finish_fd(unsafe { OwnedFd::from_raw_fd(fd) })?;
    raise_buffers(fd.as_raw_fd());
    Ok(fd)
}

/// macOS: close-on-exec, and no SIGPIPE from a write to a gone peer.
#[cfg(not(target_os = "linux"))]
fn finish_fd(fd: OwnedFd) -> std::io::Result<OwnedFd> {
    if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let on: libc::c_int = 1;
    let r = unsafe { libc::setsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NOSIGPIPE, (&on as *const libc::c_int).cast(), std::mem::size_of::<libc::c_int>() as libc::socklen_t) };
    if r < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(fd)
}

/// One connection attempt that never blocks: a full backlog is EAGAIN, not a hang.
fn try_connect(sa: &libc::sockaddr_un, len: libc::socklen_t) -> std::io::Result<OwnedFd> {
    let fd = new_socket()?;
    set_nonblocking(fd.as_raw_fd(), true)?;
    if unsafe { libc::connect(fd.as_raw_fd(), (sa as *const libc::sockaddr_un).cast(), len) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    set_nonblocking(fd.as_raw_fd(), false)?;
    Ok(fd)
}

/// Waits up to `wait` for `fd` to be readable (or hung up). False when the time ran out.
fn poll_in(fd: RawFd, wait: Duration) -> Result<bool, String> {
    let end = Instant::now() + wait;
    loop {
        let left = end.saturating_duration_since(Instant::now());
        // Round up, so a short wait is not a busy loop.
        let ms = left.as_millis().saturating_add(u128::from(left.subsec_nanos() % 1_000_000 != 0)).min(i32::MAX as u128) as libc::c_int;
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let n = unsafe { libc::poll(&mut p, 1, ms) };
        if n > 0 {
            return Ok(true);
        }
        if n < 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EINTR) {
                return Err(format!("poll failed: {e}"));
            }
        }
        if Instant::now() >= end {
            return Ok(false);
        }
    }
}

/// A connected socket end.
pub struct Pipe {
    fd: OwnedFd,
}

/// The listening side: a bound socket and the file it made.
pub struct Listener {
    fd: OwnedFd,
    path: PathBuf,
    /// The file it bound, so drop only removes its own.
    id: (u64, u64),
    /// The held `<name>.lock`: one host per name, whatever the probe below sees.
    lock: HostLock,
    /// When the socket and lock file times were last refreshed.
    touched: Instant,
    /// The name it was bound under, to bind again when its file is gone.
    name: String,
    /// When `keep_reachable` last looked.
    checked: Instant,
}

/// How often a host looks that its socket is still where a client would look for it.
const CHECK_EVERY: Duration = Duration::from_secs(2);

/// Tmp cleaners (macOS, systemd-tmpfiles) remove files nobody touched for days; a live host
/// touches its two files this often.
const TOUCH_EVERY: Duration = Duration::from_secs(3600);

/// An exclusive flock on `<socket>.lock`, held from before the stale probe until drop. With it,
/// probe, unlink and bind cannot interleave with another host of this user.
struct HostLock {
    _fd: OwnedFd,
    path: PathBuf,
    /// The locked file, so drop only removes its own.
    id: (u64, u64),
}

impl HostLock {
    fn take(socket: &Path) -> Result<HostLock, String> {
        let mut lock_path = socket.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock_path = PathBuf::from(lock_path);
        let c = std::ffi::CString::new(lock_path.as_os_str().as_bytes()).map_err(|_| format!("{} holds a NUL", lock_path.display()))?;
        // A holder that unlinks its file at drop may leave us a file nobody else sees: retry on that.
        for _ in 0..8 {
            let raw = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC | libc::O_NOFOLLOW, 0o600 as libc::c_uint) };
            if raw < 0 {
                return Err(format!("could not open {}: {}", lock_path.display(), std::io::Error::last_os_error()));
            }
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            if unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } < 0 {
                let e = std::io::Error::last_os_error();
                if errno_is(&e, &[libc::EWOULDBLOCK, libc::EAGAIN]) {
                    return Err(format!("another session host is already listening at {}", socket.display()));
                }
                return Err(format!("could not lock {}: {e}", lock_path.display()));
            }
            // Still the file at the path (not unlinked by the last holder while we waited)?
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } < 0 {
                return Err(format!("{}: {}", lock_path.display(), std::io::Error::last_os_error()));
            }
            let mine = (st.st_dev as u64, st.st_ino as u64);
            match std::fs::symlink_metadata(&lock_path) {
                Ok(m) if (m.dev(), m.ino()) == mine => return Ok(HostLock { _fd: fd, path: lock_path, id: mine }),
                _ => continue,
            }
        }
        Err(format!("could not lock {}", lock_path.display()))
    }
}

impl HostLock {
    /// Whether the file at the path is still the one this lock holds.
    fn still_ours(&self) -> bool {
        std::fs::symlink_metadata(&self.path).is_ok_and(|m| (m.dev(), m.ino()) == self.id)
    }
}

impl Drop for HostLock {
    fn drop(&mut self) {
        // Removed while still locked, so the next host makes a fresh file; a newer host's file stays.
        if self.still_ours() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Why `connect_owned` failed.
#[derive(Debug)]
pub enum ConnectError {
    /// The server belongs to another user.
    Denied(String),
    Other(String),
}

fn file_id(path: &Path) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(path).ok().filter(|m| m.file_type().is_socket()).map(|m| (m.dev(), m.ino()))
}

impl Listener {
    /// Binds `name`. Fails when a live host already listens there; a file left by a dead one
    /// is replaced.
    pub fn bind(name: &str) -> Result<Listener, String> {
        let path = resolve(name)?;
        let lock = HostLock::take(&path)?;
        let (fd, id) = bind_socket(&path)?;
        Ok(Listener { fd, path, id, lock, touched: Instant::now(), name: name.to_string(), checked: Instant::now() })
    }

    /// Logind removes the runtime folder at the last logout, and a tmp cleaner may take the
    /// socket; the host lives on with its shells, so it binds again where a client looks now
    /// (making the 0700 folder and the lock again). A newer host already there is left alone:
    /// this one keeps its shells and tries again later.
    fn keep_reachable(&mut self) {
        self.checked = Instant::now();
        let want = where_now(&self.name);
        let socket_ok = file_id(&self.path) == Some(self.id);
        if want == self.path && socket_ok && self.lock.still_ours() {
            return;
        }
        // Same place, the socket still ours: only the lock file went, so only the lock is taken again
        // (a full bind would probe this host's own socket and fail).
        let rebound = if want == self.path && socket_ok {
            HostLock::take(&self.path).map(|lock| self.lock = lock)
        // Same place and the lock is still ours: only the socket file went.
        } else if want == self.path && self.lock.still_ours() {
            bind_socket(&self.path).map(|(fd, id)| {
                self.fd = fd;
                self.id = id;
            })
        } else {
            Listener::bind(&self.name).map(|l| *self = l)
        };
        match rebound {
            Ok(()) => crate::dlog!("The session host listens again after its socket was gone"),
            Err(_) => crate::dlog!("The session host socket is gone and could not be made again"),
        }
    }
}

/// Where `name`'s socket would be now, without making anything.
fn where_now(name: &str) -> PathBuf {
    if name.contains('/') { PathBuf::from(name) } else { runtime_dir_path().join(name) }
}

/// Binds and listens at `path` (the lock already held); a file left by a dead host is replaced.
fn bind_socket(path: &Path) -> Result<(OwnedFd, (u64, u64)), String> {
    let (sa, len) = addr_for(path)?;
    let fd = new_socket().map_err(|e| format!("socket failed: {e}"))?;
    let mut replaced = false;
    loop {
        if unsafe { libc::bind(fd.as_raw_fd(), (&sa as *const libc::sockaddr_un).cast(), len) } == 0 {
            break;
        }
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EADDRINUSE) || replaced {
            return Err(format!("could not bind {}: {e}", path.display()));
        }
        replaced = true;
        match try_connect(&sa, len) {
            Ok(_) => return Err(format!("another session host is already listening at {}", path.display())),
            // A full backlog is EAGAIN on Linux; macOS answers ECONNREFUSED instead, which is why
            // the held lock above, not this probe, is what keeps a live host's socket safe.
            Err(c) if errno_is(&c, &[libc::EAGAIN]) => return Err(format!("another session host is already listening at {}", path.display())),
            Err(c) if errno_is(&c, &[libc::ECONNREFUSED, libc::ENOENT]) => {}
            Err(c) => return Err(format!("could not look at {}: {c}", path.display())),
        }
        // Stale: only a socket of ours is removed, never a file someone put there.
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_socket() && m.uid() == euid() => {
                if let Err(e) = std::fs::remove_file(&path)
                    && e.kind() != std::io::ErrorKind::NotFound {
                        return Err(format!("could not remove {}: {e}", path.display()));
                    }
            }
            Ok(_) => return Err(format!("{} exists and is not a socket of this user", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    let id = file_id(path).ok_or_else(|| format!("{} is not the socket just bound", path.display()))?;
    // 0600 whatever the umask, before anyone can connect; the private folder means nobody swapped it.
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| format!("{} holds a NUL", path.display()))?;
    if unsafe { libc::chmod(c.as_ptr(), 0o600) } < 0 {
        return Err(format!("could not set the mode of {}: {}", path.display(), std::io::Error::last_os_error()));
    }
    if unsafe { libc::listen(fd.as_raw_fd(), libc::SOMAXCONN) } < 0 {
        return Err(format!("listen failed: {}", std::io::Error::last_os_error()));
    }
    // accept must never block while it holds the macOS spawn gate.
    set_nonblocking(fd.as_raw_fd(), true).map_err(|e| format!("fcntl failed: {e}"))?;
    Ok((fd, id))
}

impl Listener {
    /// A socket that listens serves any number of clients one after another, so there is no
    /// instance to replace (the Windows pipe needs a fresh one per client).
    pub fn renew(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// Sets the access and modify times of the socket and the lock file to now, so a tmp cleaner
    /// never takes them from under a live host. A file already gone is logged here;
    /// `keep_reachable` makes it again.
    pub fn refresh(&mut self) {
        self.touched = Instant::now();
        let now = [libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW }; 2];
        if file_id(&self.path) == Some(self.id) {
            if let Ok(c) = std::ffi::CString::new(self.path.as_os_str().as_bytes()) {
                unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), now.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
            }
        } else {
            crate::dlog!("The session host socket file is gone");
        }
        if std::fs::symlink_metadata(&self.lock.path).is_ok() {
            unsafe { libc::futimens(self.lock._fd.as_raw_fd(), now.as_ptr()) };
        } else {
            crate::dlog!("The session host lock file is gone");
        }
    }

    /// Waits up to `wait` for a client of this user. None when none came; a peer of another user
    /// is dropped unread and counts as none.
    pub fn accept(&mut self, wait: Duration) -> Result<Option<Pipe>, String> {
        if self.checked.elapsed() >= CHECK_EVERY {
            self.keep_reachable();
        }
        if self.touched.elapsed() >= TOUCH_EVERY {
            self.refresh();
        }
        if !poll_in(self.fd.as_raw_fd(), wait)? {
            return Ok(None);
        }
        let fd = match accept_cloexec(self.fd.as_raw_fd()) {
            Ok(fd) => fd,
            Err(e) if errno_is(&e, &[libc::EAGAIN, libc::EWOULDBLOCK, libc::EINTR, libc::ECONNABORTED]) => return Ok(None),
            Err(e) => return Err(format!("accept failed: {e}")),
        };
        // Sockets accepted from a non-blocking listener may inherit that (BSD).
        set_nonblocking(fd.as_raw_fd(), false).map_err(|e| format!("fcntl failed: {e}"))?;
        raise_buffers(fd.as_raw_fd());
        let pipe = Pipe { fd };
        match pipe.peer_ids().and_then(|(uid, _)| same_user(uid, euid())) {
            Ok(()) => Ok(Some(pipe)),
            Err(e) => {
                crate::host_base::log(&format!("host: dropped a connection, {e}"));
                Ok(None)
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn accept_cloexec(listener: RawFd) -> std::io::Result<OwnedFd> {
    let fd = unsafe { libc::accept4(listener, std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(not(target_os = "linux"))]
fn accept_cloexec(listener: RawFd) -> std::io::Result<OwnedFd> {
    let _gate = super::pty::spawn_gate();
    let fd = unsafe { libc::accept(listener, std::ptr::null_mut(), std::ptr::null_mut()) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    finish_fd(unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Drop for Listener {
    fn drop(&mut self) {
        // Only the file this listener bound: a newer host's socket at the same path stays.
        if file_id(&self.path) == Some(self.id) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(target_os = "linux")]
fn peer_ids_fd(fd: RawFd) -> Result<(u32, u32), String> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) };
    if r < 0 {
        return Err(format!("SO_PEERCRED failed: {}", std::io::Error::last_os_error()));
    }
    Ok((cred.uid, cred.pid as u32))
}

#[cfg(not(target_os = "linux"))]
fn peer_ids_fd(fd: RawFd) -> Result<(u32, u32), String> {
    let (mut uid, mut gid) = (0 as libc::uid_t, 0 as libc::gid_t);
    if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } < 0 {
        return Err(format!("getpeereid failed: {}", std::io::Error::last_os_error()));
    }
    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    let r = unsafe { libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERPID, (&mut pid as *mut libc::pid_t).cast(), &mut len) };
    if r < 0 {
        return Err(format!("LOCAL_PEERPID failed: {}", std::io::Error::last_os_error()));
    }
    Ok((uid, pid as u32))
}

/// The descriptors one read can take in. XNU installs every descriptor a message passes before it cuts
/// the control data to the buffer, and the ones cut stay open unseen, so the buffer is far larger than
/// any message of ours (one fd) needs and a cut should never happen.
const MAX_FDS_PER_READ: usize = 16;

impl Pipe {
    /// The peer's (uid, pid), as the kernel recorded them.
    fn peer_ids(&self) -> Result<(u32, u32), String> {
        peer_ids_fd(self.fd.as_raw_fd())
    }

    /// Reads what is there (blocking). 0 means the other end closed or reset.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, String> {
        loop {
            let n = unsafe { libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let e = std::io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::EINTR) => continue,
                // A gone peer reads as closed, as on Windows.
                Some(libc::ECONNRESET | libc::EPIPE | libc::ENOTCONN) => return Ok(0),
                _ => return Err(format!("read failed: {e}")),
            }
        }
    }

    /// Reads what is there, waiting at most `wait`. None when nothing came; Some(0) when the
    /// other end closed.
    pub fn read_timeout(&self, buf: &mut [u8], wait: Duration) -> Result<Option<usize>, String> {
        if !poll_in(self.fd.as_raw_fd(), wait)? {
            return Ok(None);
        }
        self.read(buf).map(Some)
    }

    pub fn write_all(&self, bytes: &[u8]) -> Result<(), String> {
        let mut left = bytes;
        while !left.is_empty() {
            #[cfg(target_os = "linux")]
            let flags = libc::MSG_NOSIGNAL;
            // macOS sets SO_NOSIGPIPE on the socket instead.
            #[cfg(not(target_os = "linux"))]
            let flags = 0;
            let n = unsafe { libc::send(self.fd.as_raw_fd(), left.as_ptr().cast(), left.len(), flags) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(format!("write failed: {e}"));
            }
            left = &left[n as usize..];
        }
        Ok(())
    }

    /// Sends `bytes`, the first byte carrying `fd` as SCM_RIGHTS, then the rest as a plain write.
    pub fn write_all_with_fd(&self, bytes: &[u8], fd: BorrowedFd<'_>) -> Result<(), String> {
        if bytes.is_empty() {
            return Err("nothing to carry the fd".into());
        }
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_NOSIGNAL;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;
        let space = unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) } as usize;
        // u64 words keep the control buffer aligned for cmsghdr.
        let mut ctl = vec![0u64; space.div_ceil(8)];
        loop {
            let mut iov = libc::iovec { iov_base: bytes.as_ptr() as *mut _, iov_len: 1 };
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = ctl.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            unsafe {
                let c = libc::CMSG_FIRSTHDR(&msg);
                (*c).cmsg_level = libc::SOL_SOCKET;
                (*c).cmsg_type = libc::SCM_RIGHTS;
                (*c).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
                std::ptr::write_unaligned(libc::CMSG_DATA(c).cast::<RawFd>(), fd.as_raw_fd());
            }
            let n = unsafe { libc::sendmsg(self.fd.as_raw_fd(), &msg, flags) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(format!("write with fd failed: {e}"));
            }
            if n == 0 {
                continue;
            }
            break;
        }
        self.write_all(&bytes[1..])
    }

    /// Like `read`, and any fds that arrived with the bytes go on `fds`, in order. The buffer holds
    /// `MAX_FDS_PER_READ`; no message of ours carries more than one, so a longer one is a peer gone wrong.
    pub fn read_with_fds(&self, buf: &mut [u8], fds: &mut VecDeque<OwnedFd>) -> Result<usize, String> {
        let space = unsafe { libc::CMSG_SPACE((MAX_FDS_PER_READ * std::mem::size_of::<RawFd>()) as u32) } as usize;
        let mut ctl = vec![0u64; space.div_ceil(8)];
        #[cfg(target_os = "linux")]
        let flags = libc::MSG_CMSG_CLOEXEC;
        #[cfg(not(target_os = "linux"))]
        let flags = 0;
        loop {
            let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = ctl.as_mut_ptr().cast();
            msg.msg_controllen = space as _;
            let n = unsafe { libc::recvmsg(self.fd.as_raw_fd(), &mut msg, flags) };
            if n < 0 {
                let e = std::io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::ECONNRESET | libc::EPIPE | libc::ENOTCONN) => return Ok(0),
                    _ => return Err(format!("read failed: {e}")),
                }
            }
            // Take ownership of every fd first, so an error below leaks none.
            let mut got = Vec::new();
            unsafe {
                let mut c = libc::CMSG_FIRSTHDR(&msg);
                while !c.is_null() {
                    if (*c).cmsg_level == libc::SOL_SOCKET && (*c).cmsg_type == libc::SCM_RIGHTS {
                        // A truncated message (MSG_CTRUNC) can still name more fds than the buffer holds
                        // (macOS): only what lies inside the control bytes received is an fd, the rest
                        // reads as zeros and would close fd 0 when dropped.
                        let data = libc::CMSG_DATA(c).cast::<RawFd>();
                        let held = (msg.msg_control as usize + msg.msg_controllen as usize).saturating_sub(data as usize);
                        let bytes = ((*c).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize).min(held);
                        for i in 0..bytes / std::mem::size_of::<RawFd>() {
                            got.push(OwnedFd::from_raw_fd(std::ptr::read_unaligned(data.add(i))));
                        }
                    }
                    c = libc::CMSG_NXTHDR(&msg, c);
                }
            }
            // macOS has no MSG_CMSG_CLOEXEC. An fd that could not be flagged would reach every
            // child we start: all of them close here instead.
            #[cfg(not(target_os = "linux"))]
            for fd in &got {
                if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
                    return Err(format!("read failed: fcntl(FD_CLOEXEC) on a received fd: {}", std::io::Error::last_os_error()));
                }
            }
            fds.extend(got);
            if msg.msg_flags & libc::MSG_CTRUNC != 0 {
                return Err("read failed: MSG_CTRUNC, more fds arrived than fit".into());
            }
            return Ok(n as usize);
        }
    }

    /// Ends every read and write in progress, so a blocked reader returns 0 and the other end
    /// sees the socket close.
    pub fn shutdown(&self) {
        unsafe { libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_RDWR) };
    }

    /// The pid of the process at the other end.
    pub fn server_pid(&self) -> Result<u32, String> {
        self.peer_ids().map(|(_, pid)| pid)
    }

    /// Ok when the other end runs as this user.
    pub fn server_is_this_user(&self) -> Result<(), String> {
        let (uid, _) = self.peer_ids()?;
        same_user(uid, euid()).map_err(|_| "the session host belongs to another user".to_string())
    }
}

/// Connects to `name`. None when nothing listens there.
pub fn connect(name: &str, wait: Duration) -> Result<Option<Pipe>, String> {
    let path = resolve(name)?;
    let (sa, len) = addr_for(&path)?;
    let end = Instant::now() + wait;
    loop {
        // Never through a link, never onto something that is not a socket.
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{}: {e}", path.display())),
            Ok(m) if !m.file_type().is_socket() => return Err(format!("{} is not a socket", path.display())),
            Ok(_) => {}
        }
        let busy = match try_connect(&sa, len) {
            Ok(fd) => return Ok(Some(Pipe { fd })),
            Err(e) if errno_is(&e, &[libc::ENOENT]) => return Ok(None),
            Err(e) if errno_is(&e, &[libc::ECONNREFUSED]) => false,
            Err(e) if errno_is(&e, &[libc::EAGAIN]) => true,
            Err(e) => return Err(format!("could not connect to {}: {e}", path.display())),
        };
        if Instant::now() >= end {
            return if busy { Err(format!("the session host at {} is busy", path.display())) } else { Ok(None) };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `connect`, refusing a server that runs as another user.
pub fn connect_owned(name: &str, wait: Duration) -> Result<Option<Pipe>, ConnectError> {
    let Some(pipe) = connect(name, wait).map_err(ConnectError::Other)? else { return Ok(None) };
    match pipe.peer_ids() {
        Ok((uid, _)) => match same_user(uid, euid()) {
            Ok(()) => Ok(Some(pipe)),
            Err(_) => Err(ConnectError::Denied("the session host belongs to another user".to_string())),
        },
        Err(e) => Err(ConnectError::Other(e)),
    }
}

/// The length every socket's suite tag allows for. It never grows: the names a running host
/// and its clients use would change. A longer stem counts its own length (`suite_socket_path`).
const MAX_SUITE_SOCKET_STEM: usize = "ssh-secret".len();

fn sun_path_max() -> usize {
    // SAFETY: zeroed sockaddr_un read solely for sun_path capacity.
    let sa: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    sa.sun_path.len()
}

/// Deterministic suite socket suffix for `dir`: `-suite-<name>` when `<dir>/ssh-secret-suite-<name>.sock`
/// fits strictly inside `sun_path_limit`, else `-s-<16hex>` from SHA-256(`name`).
pub fn suite_socket_tag(dir: &Path, name: &str, sun_path_limit: usize) -> String {
    tag_for_stem(MAX_SUITE_SOCKET_STEM, dir, name, sun_path_limit)
}

fn tag_for_stem(stem_len: usize, dir: &Path, name: &str, sun_path_limit: usize) -> String {
    use sha2::Digest;
    let needed = dir.as_os_str().as_bytes().len() + 1 + stem_len + 7 + name.len() + 5;
    if needed < sun_path_limit {
        format!("-suite-{name}")
    } else {
        let hash = sha2::Sha256::digest(name.as_bytes());
        let hex: String = hash.iter().take(8).map(|b| format!("{b:02x}")).collect();
        format!("-s-{hex}")
    }
}

fn suite_socket_path(dir: &Path, stem: &str) -> PathBuf {
    let filename = match crate::suite::active() {
        Some(name) => format!("{stem}{}.sock", tag_for_stem(stem.len().max(MAX_SUITE_SOCKET_STEM), dir, &name, sun_path_max())),
        None => format!("{stem}.sock"),
    };
    dir.join(filename)
}

/// The host's socket: `host.sock` (or suite-suffixed) in the runtime folder.
pub fn host_pipe_name() -> Result<String, String> {
    let path = suite_socket_path(&runtime_dir()?, "host");
    path.to_str().map(str::to_string).ok_or_else(|| format!("{} is not text", path.display()))
}

/// The SSH origin secret socket: `ssh-secret.sock` (or suite-suffixed) in the runtime folder.
pub fn secret_pipe_name() -> Result<String, String> {
    let path = suite_socket_path(&runtime_dir()?, "ssh-secret");
    path.to_str().map(str::to_string).ok_or_else(|| format!("{} is not text", path.display()))
}

/// The bind key socket beside it: `ssh-bindkeys.sock` (or suite-suffixed). it2ssh never sends
/// what this one gives.
pub fn bind_key_pipe_name() -> Result<String, String> {
    let path = suite_socket_path(&runtime_dir()?, "ssh-bindkeys");
    path.to_str().map(str::to_string).ok_or_else(|| format!("{} is not text", path.display()))
}

/// The launch socket a second start hands its request to (Linux; macOS has the reopen event).
pub fn url_pipe_name() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    {
        let path = suite_socket_path(&runtime_dir()?, "launch");
        path.to_str().map(str::to_string).ok_or_else(|| format!("{} is not text", path.display()))
    }
    #[cfg(not(target_os = "linux"))]
    no()
}

/// Denies: the peer facts cannot be read, so a caller cannot judge a peer.
pub fn own_peer() -> Result<Peer, String> {
    no()
}

/// Denies: as `own_peer`.
pub fn thread_peer() -> Result<Peer, String> {
    no()
}

/// Denies: whether this process is elevated cannot be read, and a caller treats Err as "not elevated, not trusted".
pub fn elevated() -> Result<bool, String> {
    no()
}

/// Denies: no user identity text exists here.
pub fn user_sid() -> Result<String, String> {
    no()
}

pub fn available() -> Result<(), Unsupported> {
    Ok(())
}

/// Sets mode 0600 on `file` and verifies its owner is the current effective user.
pub fn set_file_owner_to_user(file: &std::fs::File) -> Result<(), String> {
    let fd = file.as_raw_fd();
    if unsafe { libc::fchmod(fd, 0o600) } < 0 {
        return Err(format!("fchmod failed: {}", std::io::Error::last_os_error()));
    }
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } < 0 {
        return Err(format!("fstat failed: {}", std::io::Error::last_os_error()));
    }
    same_user(st.st_uid, euid()).map_err(|_| format!("file is owned by user {}, not this user", st.st_uid))
}

/// Creates a new file at `path` for writing without following symlinks (`O_CREAT | O_EXCL | O_NOFOLLOW | O_WRONLY`).
pub fn create_new_for_write(path: &str, set_owner: bool) -> Result<std::fs::File, String> {
    let judged = crate::localfs::judge(path).ok_or_else(|| crate::localfs::refused().to_string())?;
    let c = std::ffi::CString::new(judged.path().as_os_str().as_bytes()).map_err(|_| format!("{path} holds a NUL"))?;
    let mode: libc::mode_t = if set_owner { 0o600 } else { 0o644 };
    let flags = libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_WRONLY | libc::O_CLOEXEC;
    // SAFETY: `c` is NUL-terminated and `mode` is passed for O_CREAT.
    let raw = unsafe { libc::open(c.as_ptr(), flags, mode as libc::c_uint) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: `raw` is a fresh descriptor owned by us.
    let file = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(raw) });
    if set_owner {
        set_file_owner_to_user(&file)?;
    }
    Ok(file)
}

/// Checks the peer of a loopback TCP connection (`peer` -> `local`), returning the peer PID.
pub fn check_peer(peer: std::net::SocketAddr, local: std::net::SocketAddr) -> Result<u32, String> {
    super::tcp_owner::check(peer, local)
}

/// Reads the allow-all file without following symlinks (`O_RDONLY | O_NOFOLLOW`). Rejects symlinks,
/// wrong owners, and group-or-world writable files.
pub fn read_noauth_file(path: &str) -> Option<NoauthFile> {
    let judged = crate::localfs::judge(path)?;
    let c = std::ffi::CString::new(judged.path().as_os_str().as_bytes()).ok()?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `c` is NUL-terminated.
    let raw = unsafe { libc::open(c.as_ptr(), flags) };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw` is a fresh descriptor owned by us.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } < 0 {
        return None;
    }
    let kind = match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => FileKind::Regular,
        libc::S_IFDIR => FileKind::Directory,
        _ => return None,
    };
    if st.st_uid != euid() || st.st_mode & 0o022 != 0 {
        return None;
    }
    let size = u64::try_from(st.st_size).ok()?;
    let expected = noauth_contents(path).len() as u64;
    let contents = if kind == FileKind::Regular && size == expected {
        let mut file = std::fs::File::from(fd);
        let mut bytes = Vec::new();
        match (&mut file).take(expected + 1).read_to_end(&mut bytes) {
            Ok(_) => String::from_utf8(bytes).ok(),
            Err(_) => None,
        }
    } else {
        None
    };
    Some(NoauthFile { kind, size, owner_is_user: true, contents })
}

/// Resolves the private Unix domain socket path that the API server binds (always ignores
/// `ITERM2_SOCKET_PATH`).
pub fn api_server_socket_path() -> Option<PathBuf> {
    if crate::suite::active().is_some() {
        let dir = runtime_dir().ok().unwrap_or_else(|| {
            let tmp = std::env::var_os("TMPDIR").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from("/tmp"));
            tmp.join(format!("termurion-{}", euid()))
        });
        return Some(suite_socket_path(&dir, "api"));
    }
    let xdg_runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let xdg_data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let home = super::paths::home_dir();
    let tmp = std::env::var_os("TMPDIR").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| PathBuf::from("/tmp"));
    Some(api_socket_path_from(
        None,
        xdg_runtime.as_deref(),
        xdg_data.as_deref(),
        home.as_deref(),
        &tmp,
        euid(),
    ))
}

/// Resolves the private Unix domain socket path for Python API clients (honors `ITERM2_SOCKET_PATH`).
pub fn api_socket_path() -> Option<PathBuf> {
    let override_path = std::env::var_os("ITERM2_SOCKET_PATH").filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = override_path.as_deref()
        && p.is_absolute()
    {
        return Some(p.to_path_buf());
    }
    api_server_socket_path()
}

/// Environment variables injected into child shells and scripts when a suite is active on Unix.
pub fn suite_api_env(_api_port: Option<u16>) -> Vec<(&'static str, String)> {
    if crate::suite::active().is_none() {
        return Vec::new();
    }
    match api_server_socket_path() {
        Some(p) => vec![("ITERM2_SOCKET_PATH", p.to_string_lossy().into_owned())],
        None => Vec::new(),
    }
}

/// Pure path selection for `api_socket_path`.
pub fn api_socket_path_from(
    override_path: Option<&Path>,
    xdg_runtime: Option<&Path>,
    xdg_data: Option<&Path>,
    home: Option<&Path>,
    tmp: &Path,
    uid: u32,
) -> PathBuf {
    if let Some(p) = override_path
        && p.is_absolute()
    {
        return p.to_path_buf();
    }
    if cfg!(target_os = "macos") {
        if let Some(h) = home.filter(|p| p.is_absolute()) {
            return h.join("Library").join("Application Support").join("Termurion").join("private").join("socket");
        }
        return tmp.join(format!("termurion-{uid}")).join("api.sock");
    }
    if let Some(x) = xdg_runtime
        && x.is_absolute()
        && crate::localfs::judge(x).is_some_and(|_| check_private(x).is_ok())
    {
        return x.join("termurion").join("api.sock");
    }
    if let Some(d) = xdg_data.filter(|p| p.is_absolute()) {
        return d.join("termurion").join("private").join("socket");
    }
    if let Some(h) = home.filter(|p| p.is_absolute()) {
        return h.join(".local").join("share").join("termurion").join("private").join("socket");
    }
    tmp.join(format!("termurion-{uid}")).join("api.sock")
}

/// A connected Python API stream (either loopback TCP or private Unix domain socket).
pub enum ApiStream {
    Tcp(std::net::TcpStream),
    Unix(std::os::unix::net::UnixStream),
}

impl From<std::net::TcpStream> for ApiStream {
    fn from(s: std::net::TcpStream) -> Self {
        Self::Tcp(s)
    }
}

impl AsRawFd for ApiStream {
    fn as_raw_fd(&self) -> RawFd {
        match self {
            Self::Tcp(s) => s.as_raw_fd(),
            Self::Unix(s) => s.as_raw_fd(),
        }
    }
}

impl ApiStream {
    pub fn try_clone(&self) -> std::io::Result<Self> {
        match self {
            Self::Tcp(s) => s.try_clone().map(Self::Tcp),
            Self::Unix(s) => s.try_clone().map(Self::Unix),
        }
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_nonblocking(nonblocking),
            Self::Unix(s) => s.set_nonblocking(nonblocking),
        }
    }

    pub fn set_nodelay(&self, nodelay: bool) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_nodelay(nodelay),
            Self::Unix(_) => Ok(()),
        }
    }

    pub fn set_read_timeout(&self, dur: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_read_timeout(dur),
            Self::Unix(s) => s.set_read_timeout(dur),
        }
    }

    pub fn set_write_timeout(&self, dur: Option<Duration>) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.set_write_timeout(dur),
            Self::Unix(s) => s.set_write_timeout(dur),
        }
    }

    pub fn shutdown(&self, how: std::net::Shutdown) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.shutdown(how),
            Self::Unix(s) => s.shutdown(how),
        }
    }

    pub fn ready(&self, write: bool, wait_ms: i32) -> std::io::Result<(bool, bool)> {
        let events = if write { libc::POLLIN | libc::POLLOUT } else { libc::POLLIN };
        let mut fd = libc::pollfd { fd: self.as_raw_fd(), events, revents: 0 };
        // SAFETY: one valid pollfd, and the count says so.
        match unsafe { libc::poll(&mut fd, 1, wait_ms) } {
            n if n < 0 => {
                let e = std::io::Error::last_os_error();
                if e.kind() == std::io::ErrorKind::Interrupted { Ok((false, false)) } else { Err(e) }
            }
            0 => Ok((false, false)),
            _ => Ok((fd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0, fd.revents & libc::POLLOUT != 0)),
        }
    }
}

impl Read for ApiStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.read(buf),
            Self::Unix(s) => s.read(buf),
        }
    }
}

impl Write for ApiStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tcp(s) => s.write(buf),
            Self::Unix(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tcp(s) => s.flush(),
            Self::Unix(s) => s.flush(),
        }
    }
}

impl Write for &ApiStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match *self {
            ApiStream::Tcp(s) => {
                let mut s = s;
                s.write(buf)
            }
            ApiStream::Unix(s) => {
                let mut s = s;
                s.write(buf)
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match *self {
            ApiStream::Tcp(s) => {
                let mut s = s;
                s.flush()
            }
            ApiStream::Unix(s) => {
                let mut s = s;
                s.flush()
            }
        }
    }
}

/// Private Unix domain socket listener for the Python API.
pub struct ApiUnixListener {
    listener: Listener,
}

impl ApiUnixListener {
    /// Binds a private Unix domain socket at `path` (`0700` parent directory, `0600` socket),
    /// replacing a stale socket only on `ECONNREFUSED`.
    pub fn bind(path: &Path) -> Result<Self, String> {
        if !path.is_absolute() {
            return Err(format!("{} is not an absolute path", path.display()));
        }
        let parent = path.parent().ok_or_else(|| format!("{} has no parent folder", path.display()))?;
        if let Some(grandparent) = parent.parent() {
            if let Some(great) = grandparent.parent() {
                let judged = crate::localfs::judge(great).ok_or_else(|| crate::localfs::refused().to_string())?;
                crate::localfs::create_dir_all(&judged).map_err(|e| format!("{}: {e}", great.display()))?;
            }
            match std::fs::DirBuilder::new().mode(0o700).create(grandparent) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("{}: {e}", grandparent.display())),
            }
            check_parent(grandparent)?;
        }
        match std::fs::DirBuilder::new().mode(0o700).create(parent) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", parent.display())),
        }
        check_private(parent)?;
        let lock = HostLock::take(path)?;
        let (fd, id) = bind_socket(path)?;
        Ok(Self {
            listener: Listener {
                fd,
                path: path.to_path_buf(),
                id,
                lock,
                touched: Instant::now(),
                name: path.to_string_lossy().into_owned(),
                checked: Instant::now(),
            },
        })
    }

    /// Non-blocking accept returning `(stream, peer_pid_result)`. Keeps the accepted socket
    /// non-blocking so immediate refusals (`refuse_now`) never block; `admit` switches it to
    /// blocking once accepted.
    pub fn accept(&mut self) -> std::io::Result<(ApiStream, Result<u32, String>)> {
        let fd = accept_cloexec(self.listener.fd.as_raw_fd())?;
        set_nonblocking(fd.as_raw_fd(), true)?;
        raise_buffers(fd.as_raw_fd());
        let peer_res = peer_ids_fd(fd.as_raw_fd()).and_then(|(uid, pid)| same_user(uid, euid()).map(|()| pid));
        let stream = ApiStream::Unix(std::os::unix::net::UnixStream::from(fd));
        Ok((stream, peer_res))
    }

    pub fn path(&self) -> &Path {
        &self.listener.path
    }
}

/// Connects to the private Unix domain socket at `path`, verifying it is a real socket owned by
/// this user and that the peer server runs as this user. Classifies missing/`ECONNREFUSED` sockets
/// as `Absent` (allowing TCP fallback) and all other failures as `Failed`.
pub fn connect_api_unix(path: &Path, timeout: Duration) -> Result<ApiStream, super::super::ipc::UnixConnectError> {
    use super::super::ipc::UnixConnectError;
    if !path.is_absolute() {
        return Err(UnixConnectError::Failed(format!("{} is not an absolute path", path.display())));
    }
    let judged = crate::localfs::judge(path).ok_or_else(|| UnixConnectError::Failed(crate::localfs::refused().to_string()))?;
    let c = std::ffi::CString::new(judged.path().as_os_str().as_bytes()).map_err(|_| UnixConnectError::Failed(format!("{} holds a NUL", path.display())))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(c.as_ptr(), &mut st) } < 0 {
        let e = std::io::Error::last_os_error();
        let msg = format!("could not connect to {}: {e}", path.display());
        return Err(if errno_is(&e, &[libc::ENOENT, libc::ENOTDIR]) {
            UnixConnectError::Absent(msg)
        } else {
            UnixConnectError::Failed(msg)
        });
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFSOCK {
        return Err(UnixConnectError::Failed(format!("{} is not a socket", path.display())));
    }
    if st.st_uid != euid() {
        return Err(UnixConnectError::Failed("the API socket belongs to another user".to_string()));
    }
    let (sa, len) = addr_for(path).map_err(UnixConnectError::Failed)?;
    let end = Instant::now() + timeout;
    let fd = loop {
        let fd = new_socket().map_err(|e| UnixConnectError::Failed(format!("socket failed: {e}")))?;
        set_nonblocking(fd.as_raw_fd(), true).map_err(|e| UnixConnectError::Failed(format!("fcntl failed: {e}")))?;
        let rc = unsafe { libc::connect(fd.as_raw_fd(), (&sa as *const libc::sockaddr_un).cast(), len) };
        if rc == 0 {
            break fd;
        }
        let e = std::io::Error::last_os_error();
        if errno_is(&e, &[libc::ENOENT, libc::ECONNREFUSED]) {
            return Err(UnixConnectError::Absent(format!("could not connect to {}: {e}", path.display())));
        }
        if errno_is(&e, &[libc::EAGAIN]) {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(UnixConnectError::Failed(format!("timed out connecting to {}", path.display())));
            }
            std::thread::sleep(left.min(Duration::from_millis(10)));
            continue;
        }
        if errno_is(&e, &[libc::EINPROGRESS]) {
            loop {
                let left = end.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(UnixConnectError::Failed(format!("timed out connecting to {}", path.display())));
                }
                let ms = left.as_millis().clamp(1, i32::MAX as u128) as libc::c_int;
                let mut p = libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
                let n = unsafe { libc::poll(&mut p, 1, ms) };
                if n > 0 {
                    let mut err: libc::c_int = 0;
                    let mut err_len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
                    if unsafe { libc::getsockopt(fd.as_raw_fd(), libc::SOL_SOCKET, libc::SO_ERROR, (&mut err as *mut libc::c_int).cast(), &mut err_len) } < 0 {
                        return Err(UnixConnectError::Failed(format!("could not connect to {}: {}", path.display(), std::io::Error::last_os_error())));
                    }
                    if err != 0 {
                        let se = std::io::Error::from_raw_os_error(err);
                        let msg = format!("could not connect to {}: {se}", path.display());
                        return Err(if errno_is(&se, &[libc::ENOENT, libc::ECONNREFUSED]) {
                            UnixConnectError::Absent(msg)
                        } else {
                            UnixConnectError::Failed(msg)
                        });
                    }
                    break;
                }
                if n < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                    return Err(UnixConnectError::Failed(format!("poll failed: {}", std::io::Error::last_os_error())));
                }
            }
            break fd;
        }
        return Err(UnixConnectError::Failed(format!("could not connect to {}: {e}", path.display())));
    };
    set_nonblocking(fd.as_raw_fd(), false).map_err(|e| UnixConnectError::Failed(format!("fcntl failed: {e}")))?;
    let (uid, _) = peer_ids_fd(fd.as_raw_fd()).map_err(UnixConnectError::Failed)?;
    same_user(uid, euid()).map_err(|_| UnixConnectError::Failed("the API server belongs to another user".to_string()))?;
    let stream = std::os::unix::net::UnixStream::from(fd);
    let left = end.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    stream.set_read_timeout(Some(left)).map_err(|e| UnixConnectError::Failed(e.to_string()))?;
    stream.set_write_timeout(Some(left)).map_err(|e| UnixConnectError::Failed(e.to_string()))?;
    Ok(ApiStream::Unix(stream))
}

/// Socket names handed to tests, removed (with their lock files) when the test run exits.
#[cfg(test)]
static TEST_NAMES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn test_name(what: &str) -> String {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static SWEEP: std::sync::Once = std::sync::Once::new();
    // A host a test starts runs on a thread that never ends, so its socket outlives the test.
    extern "C" fn sweep() {
        let (Ok(dir), Ok(names)) = (runtime_dir(), TEST_NAMES.try_lock()) else { return };
        for n in names.iter() {
            let _ = std::fs::remove_file(dir.join(n));
            let _ = std::fs::remove_file(dir.join(format!("{n}.lock")));
        }
    }
    SWEEP.call_once(|| unsafe {
        libc::atexit(sweep);
    });
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // The socket path must fit sun_path (104 bytes on macOS, where the temp folder alone is about 50):
    // the tag gives way, the pid and counter keep the name unique.
    let sun_max = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }.sun_path.len() - 1;
    let fixed = format!("termurion-test--{}-{n}", std::process::id()).len();
    let room = sun_max.saturating_sub(runtime_dir().map_or(0, |d| d.as_os_str().len() + 1) + fixed);
    let what: String = what.chars().take(room).collect();
    let name = format!("termurion-test-{what}-{}-{n}", std::process::id());
    TEST_NAMES.lock().unwrap_or_else(|e| e.into_inner()).push(name.clone());
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// A scratch path removed when it goes out of scope, even after a failed assert.
    struct Scratch(PathBuf);

    impl std::ops::Deref for Scratch {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            if std::fs::symlink_metadata(&self.0).is_ok_and(|m| m.is_dir()) {
                let _ = std::fs::remove_dir_all(&self.0);
            } else {
                let _ = std::fs::remove_file(&self.0);
            }
        }
    }

    /// A fresh scratch folder with the given mode.
    fn scratch(mode: u32) -> Scratch {
        let d = std::env::temp_dir().join(test_name("dir"));
        std::fs::DirBuilder::new().mode(mode).create(&d).unwrap();
        std::fs::set_permissions(&d, std::os::unix::fs::PermissionsExt::from_mode(mode)).unwrap();
        Scratch(d)
    }

    /// Two connected ends, no listener needed.
    fn pair() -> (Pipe, Pipe) {
        let mut sv = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, sv.as_mut_ptr()) }, 0);
        unsafe { (Pipe { fd: OwnedFd::from_raw_fd(sv[0]) }, Pipe { fd: OwnedFd::from_raw_fd(sv[1]) }) }
    }

    fn os_pipe() -> (OwnedFd, OwnedFd) {
        let mut p = [0 as libc::c_int; 2];
        assert_eq!(unsafe { libc::pipe(p.as_mut_ptr()) }, 0);
        unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) }
    }

    fn read_n(fd: &OwnedFd, n: usize) -> Vec<u8> {
        let mut b = vec![0u8; n];
        let got = unsafe { libc::read(fd.as_raw_fd(), b.as_mut_ptr().cast(), n) };
        assert_eq!(got, n as isize);
        b
    }

    fn read_all_frame(p: &Pipe, fds: &mut VecDeque<OwnedFd>, n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        while out.len() < n {
            let mut b = [0u8; 64];
            let k = p.read_with_fds(&mut b, fds).unwrap();
            assert!(k > 0);
            out.extend_from_slice(&b[..k]);
        }
        out
    }

    #[test]
    fn an_fd_crosses_the_socket() {
        let (a, b) = pair();
        let (r, w) = os_pipe();
        a.write_all_with_fd(b"frame-bytes", unsafe { BorrowedFd::borrow_raw(w.as_raw_fd()) }).unwrap();
        let mut fds = VecDeque::new();
        assert_eq!(read_all_frame(&b, &mut fds, 11), b"frame-bytes");
        assert_eq!(fds.len(), 1);
        let got = fds.pop_front().unwrap();
        let n = unsafe { libc::write(got.as_raw_fd(), b"hi".as_ptr().cast(), 2) };
        assert_eq!(n, 2);
        assert_eq!(read_n(&r, 2), b"hi");
        // The received copy is close-on-exec.
        assert_ne!(unsafe { libc::fcntl(got.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
    }

    /// Sends `bytes` with every fd in `fds` on one SCM_RIGHTS header.
    fn send_fds(p: &Pipe, bytes: &[u8], fds: &[RawFd]) {
        let size = std::mem::size_of_val(fds) as u32;
        let space = unsafe { libc::CMSG_SPACE(size) } as usize;
        let mut ctl = vec![0u64; space.div_ceil(8)];
        let mut iov = libc::iovec { iov_base: bytes.as_ptr() as *mut _, iov_len: bytes.len() };
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut iov;
        msg.msg_iovlen = 1;
        msg.msg_control = ctl.as_mut_ptr().cast();
        msg.msg_controllen = space as _;
        unsafe {
            let c = libc::CMSG_FIRSTHDR(&msg);
            (*c).cmsg_level = libc::SOL_SOCKET;
            (*c).cmsg_type = libc::SCM_RIGHTS;
            (*c).cmsg_len = libc::CMSG_LEN(size) as _;
            std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(c).cast::<RawFd>(), fds.len());
            assert_eq!(libc::sendmsg(p.fd.as_raw_fd(), &msg, 0), bytes.len() as isize);
        }
    }

    #[test]
    fn more_fds_than_fit_name_the_truncation() {
        let (a, b) = pair();
        let pipes: Vec<(OwnedFd, OwnedFd)> = (0..MAX_FDS_PER_READ + 4).map(|_| os_pipe()).collect();
        let raw: Vec<RawFd> = pipes.iter().map(|(_, w)| w.as_raw_fd()).collect();
        send_fds(&a, b"x", &raw);
        let mut fds = VecDeque::new();
        let e = b.read_with_fds(&mut [0u8; 8], &mut fds).unwrap_err();
        assert!(e.contains("MSG_CTRUNC"), "{e}");
        // The ones that did fit are owned (they close with the queue), none leaks. How many fit
        // depends on the control buffer's rounding: macOS fits a fifth.
        assert!((1..=pipes.len()).contains(&fds.len()), "{} fds", fds.len());
        // Every fd named beyond the buffer used to arrive as 0, and dropping it closed this process's stdin.
        assert!(fds.iter().all(|f| f.as_raw_fd() > 2), "a received fd is a standard stream: {:?}", fds.iter().map(|f| f.as_raw_fd()).collect::<Vec<_>>());
        for fd in &fds {
            assert!(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) } >= 0, "a received fd is not open");
        }
        // The kernel may install every passed fd before it cuts the control data, which would leave the
        // ones that did not fit open here, unseen. With every copy this test owns closed, each pipe's read
        // end must see end of file; a write end still open anywhere (a leak) reads as "would block".
        let reads: Vec<OwnedFd> = pipes
            .into_iter()
            .map(|(r, w)| {
                drop(w);
                r
            })
            .collect();
        drop(fds);
        drop((a, b));
        // Linux closes what it cuts; macOS keeps it open where this code cannot see it (hence the roomy buffer).
        for r in reads.iter().filter(|_| cfg!(target_os = "linux")) {
            unsafe { libc::fcntl(r.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
            let mut byte = 0u8;
            let n = unsafe { libc::read(r.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) };
            assert_eq!(n, 0, "a passed fd was left open unseen (read gave {n})");
        }
    }

    /// The most one read takes in arrives whole, and with every copy closed nothing is left open.
    #[test]
    fn a_full_read_of_fds_arrives_whole_and_leaks_none() {
        let (a, b) = pair();
        let pipes: Vec<(OwnedFd, OwnedFd)> = (0..MAX_FDS_PER_READ).map(|_| os_pipe()).collect();
        let raw: Vec<RawFd> = pipes.iter().map(|(_, w)| w.as_raw_fd()).collect();
        send_fds(&a, b"x", &raw);
        let mut fds = VecDeque::new();
        b.read_with_fds(&mut [0u8; 8], &mut fds).unwrap();
        assert_eq!(fds.len(), MAX_FDS_PER_READ);
        let reads: Vec<OwnedFd> = pipes.into_iter().map(|(r, w)| { drop(w); r }).collect();
        drop(fds);
        drop((a, b));
        for r in &reads {
            unsafe { libc::fcntl(r.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
            let mut byte = 0u8;
            let n = unsafe { libc::read(r.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) };
            assert_eq!(n, 0, "a passed fd was left open (read gave {n})");
        }
    }

    #[test]
    fn an_fd_stays_with_its_frame_across_split_reads() {
        let (a, b) = pair();
        let (r, w) = os_pipe();
        a.write_all(b"before").unwrap();
        a.write_all_with_fd(b"with-fd-frame", unsafe { BorrowedFd::borrow_raw(w.as_raw_fd()) }).unwrap();
        a.write_all(b"after").unwrap();
        let want = b"beforewith-fd-frameafter";
        let (mut got, mut fds) = (Vec::new(), VecDeque::new());
        while got.len() < want.len() {
            let mut buf = [0u8; 3];
            let start = got.len();
            let n = b.read_with_fds(&mut buf, &mut fds).unwrap();
            assert!(n > 0);
            got.extend_from_slice(&buf[..n]);
            // The fd rides the frame's first byte (offset 6): never before it, always with it.
            let has_fd_byte = start <= 6 && 6 < got.len();
            if got.len() <= 6 {
                assert!(fds.is_empty(), "the fd came before its frame");
            } else if has_fd_byte {
                assert_eq!(fds.len(), 1, "the fd did not come with its frame's first byte");
            }
        }
        assert_eq!(got, want);
        assert_eq!(fds.len(), 1);
        unsafe { libc::write(fds[0].as_raw_fd(), b"k".as_ptr().cast(), 1) };
        assert_eq!(read_n(&r, 1), b"k");
    }

    #[test]
    fn two_fds_arrive_in_order() {
        let (a, b) = pair();
        let (r1, w1) = os_pipe();
        let (r2, w2) = os_pipe();
        a.write_all_with_fd(b"one", unsafe { BorrowedFd::borrow_raw(w1.as_raw_fd()) }).unwrap();
        a.write_all_with_fd(b"two", unsafe { BorrowedFd::borrow_raw(w2.as_raw_fd()) }).unwrap();
        let mut fds = VecDeque::new();
        assert_eq!(read_all_frame(&b, &mut fds, 6), b"onetwo");
        assert_eq!(fds.len(), 2);
        for (fd, word) in fds.iter().zip([b"1", b"2"]) {
            unsafe { libc::write(fd.as_raw_fd(), word.as_ptr().cast(), 1) };
        }
        assert_eq!(read_n(&r1, 1), b"1");
        assert_eq!(read_n(&r2, 1), b"2");
    }

    #[test]
    fn a_plain_read_still_works_beside_fds() {
        let (a, b) = pair();
        let (_r, w) = os_pipe();
        a.write_all(b"plain").unwrap();
        let mut buf = [0u8; 16];
        assert_eq!(b.read(&mut buf).unwrap(), 5);
        a.write_all_with_fd(b"xyz", unsafe { BorrowedFd::borrow_raw(w.as_raw_fd()) }).unwrap();
        let mut fds = VecDeque::new();
        assert_eq!(read_all_frame(&b, &mut fds, 3), b"xyz");
        assert_eq!(fds.len(), 1);
        a.write_all(b"after").unwrap();
        assert_eq!(b.read_with_fds(&mut buf, &mut fds).unwrap(), 5);
        assert_eq!(fds.len(), 1);
    }

    #[test]
    fn refresh_brings_old_file_times_to_now() {
        let name = test_name("touch");
        let mut l = Listener::bind(&name).unwrap();
        let path = runtime_dir().unwrap().join(&name);
        let lock = runtime_dir().unwrap().join(format!("{name}.lock"));
        let old = [libc::timespec { tv_sec: 1000, tv_nsec: 0 }; 2];
        for f in [&path, &lock] {
            let c = std::ffi::CString::new(f.as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, c.as_ptr(), old.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) }, 0);
            assert_eq!(std::fs::symlink_metadata(f).unwrap().mtime(), 1000, "the test set an old time");
        }
        l.refresh();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        for f in [&path, &lock] {
            let m = std::fs::symlink_metadata(f).unwrap();
            assert!((now - m.mtime()).abs() < 60 && (now - m.atime()).abs() < 60, "{} was touched", f.display());
        }
        // A file that is gone is logged, not an error or a panic.
        std::fs::remove_file(&path).unwrap();
        l.refresh();
    }

    #[test]
    fn only_the_same_user_is_admitted() {
        assert!(same_user(1000, 1000).is_ok());
        assert!(same_user(0, 0).is_ok());
        assert!(same_user(1001, 1000).is_err(), "a different uid is refused");
        assert!(same_user(0, 1000).is_err(), "even root is not this user");
        assert!(same_user(1000, 0).is_err());
    }

    #[test]
    fn two_binders_leave_exactly_one_winner() {
        for round in 0..20 {
            let name = test_name(&format!("race{round}"));
            let path = runtime_dir().unwrap().join(&name);
            let gate = Arc::new(std::sync::Barrier::new(2));
            let run = |gate: Arc<std::sync::Barrier>, name: String| {
                std::thread::spawn(move || {
                    gate.wait();
                    Listener::bind(&name)
                })
            };
            let (a, b) = (run(gate.clone(), name.clone()), run(gate, name.clone()));
            let (a, b) = (a.join().unwrap(), b.join().unwrap());
            let winners: Vec<&Listener> = [&a, &b].into_iter().filter_map(|r| r.as_ref().ok()).collect();
            assert_eq!(winners.len(), 1, "exactly one host wins ({:?} / {:?})", a.as_ref().err(), b.as_ref().err());
            assert_eq!(file_id(&path), Some(winners[0].id), "the path keeps the winner's socket");
            let loser = if a.is_err() { a.err() } else { b.err() }.unwrap();
            assert!(loser.contains("already listening"), "{loser}");
        }
    }

    #[test]
    fn a_world_writable_parent_is_refused() {
        let open = scratch(0o777);
        assert!(check_parent(&open).unwrap_err().contains("rename"));
        let sticky = scratch(0o700);
        std::fs::set_permissions(&*sticky, std::os::unix::fs::PermissionsExt::from_mode(0o1777)).unwrap();
        check_parent(&sticky).unwrap();
        let private = scratch(0o700);
        check_parent(&private).unwrap();
        // An XDG folder others can write into is not trusted either.
        assert_ne!(runtime_dir_from(Some(&open), Path::new("/tmp"), euid()), open.join("termurion"));
    }

    #[test]
    fn a_socket_round_trips_between_threads() {
        let name = test_name("trip");
        let mut l = Listener::bind(&name).unwrap();
        let server = std::thread::spawn(move || {
            let p = l.accept(Duration::from_secs(5)).unwrap().expect("a client");
            let mut buf = [0u8; 16];
            let n = p.read(&mut buf).unwrap();
            p.write_all(&buf[..n]).unwrap();
            p
        });
        let c = connect(&name, Duration::from_secs(5)).unwrap().expect("connects");
        assert_eq!(c.server_pid().unwrap(), std::process::id());
        c.server_is_this_user().unwrap();
        c.write_all(b"ping").unwrap();
        let mut buf = [0u8; 16];
        let n = c.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"ping");
        let p = server.join().unwrap();
        p.shutdown();
        assert_eq!(c.read(&mut buf).unwrap(), 0, "a closed peer reads as 0");
        assert_eq!(c.read_timeout(&mut buf, Duration::from_millis(50)).unwrap(), Some(0));
    }

    fn buffer(fd: RawFd, opt: libc::c_int) -> usize {
        let mut v: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        assert_eq!(unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, opt, (&mut v as *mut libc::c_int).cast(), &mut len) }, 0);
        v as usize
    }

    #[test]
    fn the_socket_buffers_are_raised() {
        // Linux keeps at most its sysctl cap and reports double what it keeps.
        #[cfg(target_os = "linux")]
        let want = |cap: &str| {
            let path = format!("/proc/sys/net/core/{cap}");
            let max: usize = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok()).unwrap_or_else(|| panic!("cannot read the kernel's socket buffer cap {path}"));
            2 * SOCKET_BUFFER.min(max)
        };
        #[cfg(not(target_os = "linux"))]
        let want = |_: &str| SOCKET_BUFFER;
        let name = test_name("buffers");
        let mut l = Listener::bind(&name).unwrap();
        let c = connect_owned(&name, Duration::from_secs(1)).unwrap().expect("connects");
        let p = l.accept(Duration::from_secs(1)).unwrap().expect("accepted");
        for (end, fd) in [("client", c.fd.as_raw_fd()), ("host", p.fd.as_raw_fd())] {
            assert!(buffer(fd, libc::SO_SNDBUF) >= want("wmem_max"), "{end} send buffer {}", buffer(fd, libc::SO_SNDBUF));
            assert!(buffer(fd, libc::SO_RCVBUF) >= want("rmem_max"), "{end} receive buffer {}", buffer(fd, libc::SO_RCVBUF));
        }
    }

    #[test]
    fn a_quiet_peer_times_out() {
        let name = test_name("quiet");
        let mut l = Listener::bind(&name).unwrap();
        let c = connect_owned(&name, Duration::from_secs(1)).unwrap().expect("connects");
        let _p = l.accept(Duration::from_secs(1)).unwrap().expect("accepted");
        let mut buf = [0u8; 4];
        assert_eq!(c.read_timeout(&mut buf, Duration::from_millis(30)).unwrap(), None);
        assert!(l.accept(Duration::from_millis(30)).unwrap().is_none());
    }

    #[test]
    fn connect_finds_nothing_where_nothing_listens() {
        assert!(connect(&test_name("none"), Duration::ZERO).unwrap().is_none());
    }

    /// A runtime folder removed under a live host (logind at the last logout): the host makes the
    /// 0700 folder, lock and socket again, and a client reaches it there.
    #[test]
    fn a_host_whose_folder_is_gone_listens_again() {
        let dir = scratch(0o700);
        let path = dir.join("h");
        let name = path.to_string_lossy().into_owned();
        let mut l = Listener::bind(&name).unwrap();
        std::fs::remove_dir_all(&*dir).unwrap();
        assert!(std::os::unix::net::UnixStream::connect(&path).is_err(), "nothing to reach");
        l.checked = Instant::now() - CHECK_EVERY;
        assert!(l.accept(Duration::from_millis(10)).unwrap().is_none());
        check_private(&dir).expect("the folder is back, private");
        assert!(file_id(&path).is_some() && dir.join("h.lock").exists(), "socket and lock are back");
        let c = connect_owned(&name, Duration::from_secs(1)).unwrap().expect("reachable again");
        assert!(l.accept(Duration::from_secs(1)).unwrap().is_some());
        drop(c);
        // Only the socket file gone (the lock still ours): the socket alone comes back.
        std::fs::remove_file(&path).unwrap();
        l.checked = Instant::now() - CHECK_EVERY;
        assert!(l.accept(Duration::from_millis(10)).unwrap().is_none());
        let c = connect_owned(&name, Duration::from_secs(1)).unwrap().expect("reachable again");
        assert!(l.accept(Duration::from_secs(1)).unwrap().is_some());
        drop(c);
        // A newer host took the path meanwhile: it is left alone, and this one keeps going.
        std::fs::remove_dir_all(&*dir).unwrap();
        let newer = Listener::bind(&name).unwrap();
        l.checked = Instant::now() - CHECK_EVERY;
        assert!(l.accept(Duration::from_millis(10)).unwrap().is_none());
        assert_eq!(file_id(&path), Some(newer.id), "the newer host's socket stays");
        drop(l);
        assert_eq!(file_id(&path), Some(newer.id));
        assert!(dir.join("h.lock").exists(), "and so does its lock file");
    }

    /// Only the lock file removed (a tmp cleaner): the lock alone is taken again, and the host
    /// never probes its own socket.
    #[test]
    fn a_host_whose_lock_file_is_gone_takes_it_again() {
        let dir = scratch(0o700);
        let path = dir.join("h");
        let lock = dir.join("h.lock");
        let name = path.to_string_lossy().into_owned();
        let mut l = Listener::bind(&name).unwrap();
        let id = l.id;
        std::fs::remove_file(&lock).unwrap();
        l.checked = Instant::now() - CHECK_EVERY;
        assert!(l.accept(Duration::from_millis(10)).unwrap().is_none(), "no phantom client");
        assert!(lock.exists(), "the lock file is back");
        assert!(l.lock.still_ours(), "and held");
        assert_eq!((l.id, file_id(&path)), (id, Some(id)), "the socket was never touched");
        l.checked = Instant::now() - CHECK_EVERY;
        assert!(l.accept(Duration::from_millis(50)).unwrap().is_none(), "still no phantom client");
        assert!(Listener::bind(&name).err().unwrap().contains("already listening"), "the lock keeps a second host out");
    }

    /// The spec's 0600 on the socket file, whatever the umask (the 0700 folder is the boundary).
    #[test]
    fn the_socket_file_is_owner_only() {
        let name = test_name("mode");
        let l = Listener::bind(&name).unwrap();
        assert_eq!(std::fs::symlink_metadata(&l.path).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn a_stale_socket_is_replaced() {
        let name = test_name("stale");
        let path = runtime_dir().unwrap().join(&name);
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        assert!(path.exists(), "a dead host leaves its file");
        let first = Listener::bind(&name).expect("the stale file is replaced");
        let again = Listener::bind(&name).err().expect("a live host is not replaced");
        assert!(again.contains("already listening"), "{again}");
        drop(first);
        assert!(!path.exists(), "a listener removes its own file");
    }

    #[test]
    fn a_dropped_listener_leaves_a_newer_socket() {
        let name = test_name("newer");
        let path = runtime_dir().unwrap().join(&name);
        let old = Listener::bind(&name).unwrap();
        std::fs::remove_file(&path).unwrap();
        let _newer = std::os::unix::net::UnixListener::bind(&path).unwrap();
        drop(old);
        assert!(path.exists(), "the newer host's socket stays");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn a_shared_runtime_folder_is_refused() {
        let open = scratch(0o777);
        let e = check_private(&open).unwrap_err();
        assert!(e.contains("is not a private folder of this user") && e.contains(&open.display().to_string()), "{e}");
        let private = scratch(0o700);
        check_private(&private).unwrap();
        let link = Scratch(std::env::temp_dir().join(test_name("link")));
        std::os::unix::fs::symlink(&*private, &*link).unwrap();
        assert!(check_private(&link).is_err(), "a link to a private folder is refused");
        let file = private.join("f");
        std::fs::write(&file, b"").unwrap();
        assert!(check_private(&file).is_err(), "a file is not a folder");
    }

    #[test]
    fn the_runtime_folder_is_private_and_a_planted_link_is_not_followed() {
        let dir = runtime_dir().unwrap();
        assert_eq!(std::fs::symlink_metadata(&dir).unwrap().mode() & 0o077, 0);
        // A link where a socket should be is refused, whatever it points to.
        let name = test_name("plant");
        let target = Scratch(std::env::temp_dir().join(test_name("target")));
        let _real = std::os::unix::net::UnixListener::bind(&*target).unwrap();
        let link = Scratch(dir.join(&name));
        std::os::unix::fs::symlink(&*target, &*link).unwrap();
        assert!(connect(&name, Duration::ZERO).is_err(), "connect does not follow a link");
        assert!(Listener::bind(&name).is_err(), "bind does not replace a link");
        assert!(std::fs::symlink_metadata(&*link).is_ok());
    }

    #[test]
    fn runtime_dir_follows_xdg_then_tmp() {
        let tmp = Path::new("/tmp");
        let mine = scratch(0o700);
        let uid = euid();
        let fallback = PathBuf::from(format!("/tmp/termurion-{uid}"));
        assert_eq!(runtime_dir_from(Some(&mine), tmp, uid), mine.join("termurion"));
        assert_eq!(runtime_dir_from(None, tmp, uid), fallback);
        assert_eq!(runtime_dir_from(Some(Path::new("run/user/1")), tmp, uid), fallback, "a relative folder is not trusted");
        assert_eq!(runtime_dir_from(Some(&mine.join("missing")), tmp, uid), fallback, "a missing folder is not trusted");
        let other = uid.wrapping_add(1);
        assert_eq!(runtime_dir_from(Some(&mine), Path::new("/var/t"), other), PathBuf::from(format!("/var/t/termurion-{other}")), "a folder of someone else is not trusted");
    }

    #[test]
    fn a_long_socket_path_is_refused() {
        let name = "x".repeat(120);
        let e = Listener::bind(&name).err().unwrap();
        assert!(e.contains("too long") && e.contains(&name), "{e}");
        assert!(connect(&name, Duration::ZERO).err().unwrap().contains("too long"));
    }

    #[test]
    fn shutdown_unblocks_a_reader() {
        let name = test_name("wake");
        let mut l = Listener::bind(&name).unwrap();
        let c = Arc::new(connect(&name, Duration::from_secs(1)).unwrap().unwrap());
        let _server = l.accept(Duration::from_secs(1)).unwrap().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let c2 = c.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 4];
            tx.send(c2.read(&mut buf)).unwrap();
        });
        std::thread::sleep(Duration::from_millis(100));
        c.shutdown();
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).expect("the reader woke").unwrap(), 0);
    }

    #[test]
    fn the_unbuilt_servers_stay_unsupported() {
        let _g = crate::suite::SuiteGuard::new(None);
        assert!(elevated().is_err());
        assert!(user_sid().is_err());
        assert!(own_peer().is_err());
        assert!(thread_peer().is_err());
        // The ssh secret socket is built now: a path under the runtime folder, or the folder's own error.
        match secret_pipe_name() {
            Ok(p) => assert!(p.ends_with("ssh-secret.sock"), "{p}"),
            // No runtime folder here: its own error, never the "not available" text of an unbuilt server.
            Err(e) => assert!(!e.contains("not available"), "{e}"),
        }
        assert_eq!(url_pipe_name().is_err(), cfg!(target_os = "macos"), "Linux has its launch socket");
    }

    #[test]
    fn noauth_file_operations_follow_unix_security_rules() {
        use crate::api_auth::{noauth_contents, noauth_status, AllowAll, FileKind};
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;

        assert!(available().is_ok());

        let dir = scratch(0o700);
        let at = |name: &str| dir.join(name).to_string_lossy().into_owned();

        assert!(read_noauth_file(&at("missing")).is_none());

        // create_new_for_write creates new files with expected permissions, refuses existing and relative.
        assert!(create_new_for_write("relative-noauth", true).is_err());
        let owned = at("owned");
        {
            let mut f = create_new_for_write(&owned, true).unwrap();
            f.write_all(noauth_contents(&owned).as_bytes()).unwrap();
        }
        assert_eq!(std::fs::symlink_metadata(&owned).unwrap().mode() & 0o777, 0o600);
        assert!(create_new_for_write(&owned, true).is_err(), "O_EXCL refuses existing");

        let f = read_noauth_file(&owned).unwrap();
        assert_eq!(f.kind, FileKind::Regular);
        assert!(f.owner_is_user);
        assert_eq!(noauth_status(&owned, Some(&f)), AllowAll::Valid);

        // set_file_owner_to_user enforces 0600 and verifies uid.
        let unowned_mode = at("mode");
        {
            let f = create_new_for_write(&unowned_mode, false).unwrap();
            let mode = f.metadata().unwrap().mode() & 0o777;
            assert_eq!(mode & 0o022, 0, "mode {mode:o} must not be group or world writable");
            assert_eq!(mode & 0o600, 0o600, "mode {mode:o} must have owner read/write");
            set_file_owner_to_user(&f).unwrap();
            assert_eq!(f.metadata().unwrap().mode() & 0o777, 0o600);
        }

        // World-writable and group-writable files are rejected.
        for bad_mode in [0o666, 0o620, 0o602] {
            let writable = at(&format!("writable-{bad_mode:o}"));
            std::fs::write(&writable, noauth_contents(&writable)).unwrap();
            std::fs::set_permissions(&writable, PermissionsExt::from_mode(bad_mode)).unwrap();
            assert!(read_noauth_file(&writable).is_none(), "mode {bad_mode:o} must be rejected");
        }

        // Symlinks are rejected (O_NOFOLLOW).
        let link = at("link");
        std::os::unix::fs::symlink(&owned, &link).unwrap();
        assert!(read_noauth_file(&link).is_none(), "symlink must be rejected");
        assert!(create_new_for_write(&link, true).is_err());

        // Corrupt contents on a 0600 file read as Corrupt.
        let corrupt = at("corrupt");
        std::fs::write(&corrupt, b"wrong").unwrap();
        std::fs::set_permissions(&corrupt, PermissionsExt::from_mode(0o600)).unwrap();
        let fc = read_noauth_file(&corrupt).unwrap();
        assert_eq!(noauth_status(&corrupt, Some(&fc)), AllowAll::Corrupt);

        // Directory reads as Directory (not Valid).
        let sub = at("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::set_permissions(&sub, PermissionsExt::from_mode(0o700)).unwrap();
        let fd = read_noauth_file(&sub).unwrap();
        assert_eq!(fd.kind, FileKind::Directory);
        assert_eq!(noauth_status(&sub, Some(&fd)), AllowAll::None);
    }

    #[test]
    fn the_host_socket_lives_in_the_runtime_folder() {
        let _g = crate::suite::SuiteGuard::new(None);
        let name = host_pipe_name().unwrap();
        assert_eq!(Path::new(&name), runtime_dir().unwrap().join("host.sock"));
    }

    #[test]
    fn api_socket_path_follows_os_conventions() {
        let tmp = Path::new("/tmp");
        let home = Path::new("/home/alice");
        let uid = euid();
        // Explicit override takes precedence when absolute.
        assert_eq!(
            api_socket_path_from(Some(Path::new("/var/run/custom.sock")), None, None, Some(home), tmp, uid),
            PathBuf::from("/var/run/custom.sock")
        );
        // Relative override is ignored.
        let non_override = api_socket_path_from(Some(Path::new("rel.sock")), None, None, Some(home), tmp, uid);
        if cfg!(target_os = "macos") {
            assert_eq!(non_override, PathBuf::from("/home/alice/Library/Application Support/Termurion/private/socket"));
            assert_eq!(
                api_socket_path_from(None, None, None, None, tmp, uid),
                PathBuf::from(format!("/tmp/termurion-{uid}/api.sock"))
            );
        } else {
            let xdg = scratch(0o700);
            assert_eq!(
                api_socket_path_from(None, Some(&xdg), None, Some(home), tmp, uid),
                xdg.join("termurion").join("api.sock")
            );
            assert_eq!(
                api_socket_path_from(None, None, Some(Path::new("/data")), Some(home), tmp, uid),
                PathBuf::from("/data/termurion/private/socket")
            );
            assert_eq!(non_override, PathBuf::from("/home/alice/.local/share/termurion/private/socket"));
            assert_eq!(
                api_socket_path_from(None, None, None, None, tmp, uid),
                PathBuf::from(format!("/tmp/termurion-{uid}/api.sock"))
            );
        }
    }

    #[test]
    fn api_unix_listener_stale_active_and_cleanup() {
        let base = scratch(0o700);
        let sock = base.join("private").join("socket");

        // Stale socket left by a dead listener is replaced.
        std::fs::create_dir_all(sock.parent().unwrap()).unwrap();
        std::fs::set_permissions(sock.parent().unwrap(), std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        drop(std::os::unix::net::UnixListener::bind(&sock).unwrap());
        assert!(sock.exists());

        let mut l = ApiUnixListener::bind(&sock).unwrap();
        assert_eq!(std::fs::symlink_metadata(sock.parent().unwrap()).unwrap().mode() & 0o777, 0o700);
        assert_eq!(std::fs::symlink_metadata(&sock).unwrap().mode() & 0o777, 0o600);

        // Active listener is never deleted or replaced.
        assert!(ApiUnixListener::bind(&sock).is_err());
        assert!(sock.exists());

        let sock_c = sock.clone();
        let client_t = std::thread::spawn(move || connect_api_unix(&sock_c, Duration::from_secs(2)));
        let deadline = Instant::now() + Duration::from_secs(2);
        let (_server_stream, peer_res) = loop {
            match l.accept() {
                Ok(pair) => break pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        assert_eq!(peer_res.unwrap(), std::process::id());
        client_t.join().unwrap().unwrap();

        // Symlink to socket is refused by connect_api_unix.
        let link = base.join("link.sock");
        std::os::unix::fs::symlink(&sock, &link).unwrap();
        assert!(connect_api_unix(&link, Duration::from_secs(1)).is_err());

        drop(l);
        assert!(!sock.exists(), "clean shutdown removes socket");
    }

    #[test]
    fn secret_pipe_name_lives_in_private_runtime_dir() {
        let _g = crate::suite::SuiteGuard::new(None);
        let name = secret_pipe_name().expect("secret_pipe_name");
        let p = Path::new(&name);
        assert_eq!(p.file_name().and_then(|s| s.to_str()), Some("ssh-secret.sock"));
        let parent = p.parent().unwrap();
        assert_eq!(parent, runtime_dir().unwrap());
        let mode = std::fs::symlink_metadata(parent).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn suite_sockets_are_isolated_in_runtime_dir() {
        let _g = crate::suite::SuiteGuard::new(Some("alpha"));
        let dir = runtime_dir().unwrap();
        assert_eq!(Path::new(&host_pipe_name().unwrap()), dir.join("host-suite-alpha.sock"));
        assert_eq!(Path::new(&secret_pipe_name().unwrap()), dir.join("ssh-secret-suite-alpha.sock"));
        if cfg!(target_os = "linux") {
            assert_eq!(Path::new(&url_pipe_name().unwrap()), dir.join("launch-suite-alpha.sock"));
        }
        assert_eq!(api_socket_path(), Some(dir.join("api-suite-alpha.sock")));
        assert_eq!(api_server_socket_path(), Some(dir.join("api-suite-alpha.sock")));
        let env = suite_api_env(Some(12345));
        assert_eq!(env, vec![("ITERM2_SOCKET_PATH", dir.join("api-suite-alpha.sock").to_string_lossy().into_owned())]);
    }

    /// A new socket never renames the old ones: an upgraded app must find the `host` socket
    /// that holds the running shells.
    #[test]
    fn suite_socket_names_change_length_only_for_the_bind_key_socket() {
        let mac_dir = Path::new("/var/folders/xx/0123456789abcdef0123456789abcdef0/T/termurion-501");
        // The longest suite name the old sockets keep whole on this OS.
        let longest = sun_path_max() - (mac_dir.as_os_str().len() + 1 + "ssh-secret".len() + 7 + 5) - 1;
        for (len, whole) in [(longest, true), (longest + 1, false)] {
            let name = "a".repeat(len);
            let _g = crate::suite::SuiteGuard::new(Some(&name));
            assert_eq!(suite_socket_tag(mac_dir, &name, sun_path_max()) == format!("-suite-{name}"), whole, "the api socket's tag at {len}");
            for stem in ["host", "ssh-secret", "launch", "api"] {
                assert_eq!(suite_socket_path(mac_dir, stem) == mac_dir.join(format!("{stem}-suite-{name}.sock")), whole, "{stem} at {len}");
            }
            assert!(suite_socket_path(mac_dir, "ssh-bindkeys").as_os_str().len() < sun_path_max(), "{len}");
        }
        for (len, whole) in [(longest - 2, true), (longest - 1, false)] {
            let name = "a".repeat(len);
            let _g = crate::suite::SuiteGuard::new(Some(&name));
            assert_eq!(suite_socket_path(mac_dir, "ssh-bindkeys") == mac_dir.join(format!("ssh-bindkeys-suite-{name}.sock")), whole, "ssh-bindkeys at {len}");
        }
    }

    #[test]
    fn long_suite_name_stays_within_macos_sun_path_and_is_deterministic() {
        // 65-byte typical macOS $TMPDIR/termurion-501 directory + 64-char suite name.
        let mac_dir = Path::new("/var/folders/xx/0123456789abcdef0123456789abcdef0/T/termurion-501");
        assert_eq!(mac_dir.as_os_str().as_bytes().len(), 65);
        let long_suite = "a".repeat(crate::suite::MAX_NAME);
        let tag1 = suite_socket_tag(mac_dir, &long_suite, 104);
        let tag2 = suite_socket_tag(mac_dir, &long_suite, 104);
        assert_eq!(tag1, tag2);
        assert!(tag1.starts_with("-s-") && tag1.len() == 19, "{tag1}");
        for stem in ["ssh-secret", "ssh-bindkeys", "host", "launch", "api"] {
            let path = mac_dir.join(format!("{stem}{tag1}.sock"));
            assert!(path.as_os_str().as_bytes().len() < 104, "{}: len {}", path.display(), path.as_os_str().as_bytes().len());
        }
        // Server path helper ignore override while client helper accepts override.
        assert_eq!(
            api_socket_path_from(Some(Path::new("/tmp/custom.sock")), Some(mac_dir), None, None, mac_dir, 501),
            PathBuf::from("/tmp/custom.sock")
        );
        assert_ne!(
            api_socket_path_from(None, Some(mac_dir), None, None, mac_dir, 501),
            PathBuf::from("/tmp/custom.sock")
        );
    }
}
