//! Unix folder watchers for Dynamic Profiles and Scripts: OS-event-driven watchers
//! (`inotify` on Linux, `kqueue` on macOS) over judged local folders on a worker thread,
//! waking immediately via a wake pipe on commands or teardown (0 wakes/sec while idle).

use std::collections::HashMap;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::dynamic_profiles::{MAX_DEPTH as DP_MAX_DEPTH, MAX_ENTRIES as DP_MAX_ENTRIES};
use crate::localfs::{self, LocalPath};
use crate::platform::pty::Notify;
use crate::scripts::{self, RealFs, ScanResult};

/// A storm of changes never delays a Dynamic Profiles reload past this from the burst's first change.
const MAX_DEFER: Duration = Duration::from_secs(5);
/// How long the Scripts folder must stay quiet after a change before scanning again.
const SETTLE: Duration = Duration::from_millis(500);
/// Upper bound on Scripts directory entries tracked per snapshot.
const SCRIPTS_MAX_ENTRIES: usize = 2048;
/// Fallback poll interval only if OS watcher setup fails or on non-Linux/macOS Unix targets.
const FALLBACK_POLL: Duration = Duration::from_secs(2);
#[cfg(target_os = "linux")]
const LINUX_MAX_DIR_WATCHES: usize = 512;

/// Dynamic Profiles are supported natively on Unix via `dynamic_profiles_trust::open`.
pub fn dynamic_profiles() -> Result<(), crate::platform::Unsupported> {
    Ok(())
}

#[derive(Default)]
struct WakeInner {
    stop: bool,
    rescan: bool,
    hold: Option<bool>,
    answer: Option<bool>,
}

struct WakeState {
    inner: Mutex<WakeInner>,
    cv: Condvar,
    wake_tx: Option<OwnedFd>,
}

impl WakeState {
    fn new() -> (Arc<WakeState>, Option<OwnedFd>) {
        match make_wake_pipe() {
            Ok((rx, tx)) => (Arc::new(WakeState { inner: Mutex::new(WakeInner::default()), cv: Condvar::new(), wake_tx: Some(tx) }), Some(rx)),
            Err(_) => (WakeState::inactive(), None),
        }
    }

    fn inactive() -> Arc<WakeState> {
        Arc::new(WakeState { inner: Mutex::new(WakeInner::default()), cv: Condvar::new(), wake_tx: None })
    }

    fn poke(&self) {
        if let Some(tx) = &self.wake_tx {
            poke_pipe(tx);
        }
    }

    fn stop(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.stop = true;
            self.cv.notify_all();
        }
        self.poke();
    }

    fn request_rescan(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.rescan = true;
            self.cv.notify_all();
        }
        self.poke();
    }

    fn set_hold(&self, on: bool) {
        if let Ok(mut g) = self.inner.lock() {
            g.hold = Some(on);
            self.cv.notify_all();
        }
        self.poke();
    }

    fn stopped(&self) -> bool {
        self.inner.lock().map(|g| g.stop).unwrap_or(true)
    }
}

static RUNNING: Mutex<Vec<Arc<WakeState>>> = Mutex::new(Vec::new());

fn register(wake: &Arc<WakeState>) {
    if let Ok(mut r) = RUNNING.lock() {
        r.push(wake.clone());
    }
}

fn unregister(wake: &Arc<WakeState>) {
    if let Ok(mut r) = RUNNING.lock() {
        r.retain(|w| !Arc::ptr_eq(w, wake));
    }
}

/// Stops every active `DynamicScanner` and `ScriptsScanner` worker thread. Safe to call twice.
pub fn stop_all() {
    let gone = if let Ok(mut r) = RUNNING.lock() { std::mem::take(&mut *r) } else { Vec::new() };
    for w in gone {
        w.stop();
    }
}

fn make_wake_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    #[cfg(target_os = "linux")]
    {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: fds is a valid 2-element array for pipe2.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: pipe2 returned two valid owned file descriptors.
        return Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) });
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: fds is a valid 2-element array for pipe.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: pipe returned two valid owned file descriptors.
        let (rx, tx) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&rx, &tx] {
            // SAFETY: fd is a valid open pipe descriptor.
            unsafe {
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC);
                let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                if flags >= 0 {
                    libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }
        Ok((rx, tx))
    }
}

fn poke_pipe(fd: &OwnedFd) {
    let byte = [1u8];
    loop {
        // SAFETY: fd is a valid open pipe write end and byte points to 1 valid byte.
        let r = unsafe { libc::write(fd.as_raw_fd(), byte.as_ptr().cast(), 1) };
        if r < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break;
    }
}

fn drain_pipe(fd: &OwnedFd) {
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: fd is a non-blocking pipe read end and buf is valid writable memory.
        let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            continue;
        }
        if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        break;
    }
}

enum WatchPlan {
    Target {
        dirs: Vec<LocalPath>,
        top_files: Vec<LocalPath>,
    },
    Ancestor(LocalPath),
    None,
}

fn is_local_real_dir(folder: &Path) -> Option<LocalPath> {
    let judged = LocalPath::judge(folder)?;
    let st = localfs::stat(&judged).ok()?;
    (st.is_dir && !st.is_link && !st.is_reparse).then_some(judged)
}

fn collect_targets(folder: &Path, max_entries: usize, max_depth: usize, skip_hidden: bool, max_dirs: usize, max_top_files: usize) -> WatchPlan {
    let Some(root) = is_local_real_dir(folder) else {
        let mut cur = folder.parent();
        while let Some(anc) = cur {
            if let Some(judged) = is_local_real_dir(anc) {
                return WatchPlan::Ancestor(judged);
            }
            cur = anc.parent();
        }
        return WatchPlan::None;
    };

    let mut dirs = vec![root.clone()];
    let mut top_files = Vec::new();
    let mut seen = 0usize;
    let mut queue = std::collections::VecDeque::from([(root, 0usize)]);
    while let Some((dir, depth)) = queue.pop_front() {
        let left = max_entries.saturating_sub(seen).saturating_add(1);
        let Ok(read) = localfs::entries_upto(&dir, left) else {
            continue;
        };
        for entry in read {
            let name = entry.name.to_string_lossy();
            if skip_hidden && name.starts_with('.') {
                continue;
            }
            seen += 1;
            if seen > max_entries {
                break;
            }
            if entry.stat.is_dir && !entry.stat.is_link && !entry.stat.is_reparse && depth < max_depth {
                if dirs.len() < max_dirs
                    && let Some(sub) = entry.local()
                {
                    dirs.push(sub.clone());
                    queue.push_back((sub, depth + 1));
                }
            } else if depth == 0
                && max_top_files > 0
                && entry.stat.is_file
                && !entry.stat.is_link
                && !entry.stat.is_reparse
                && top_files.len() < max_top_files
                && let Some(f) = entry.local()
            {
                top_files.push(f);
            }
        }
        if seen > max_entries {
            break;
        }
    }
    WatchPlan::Target { dirs, top_files }
}

#[derive(Default)]
struct WaitOutcome {
    fs_event: bool,
}

struct SyncOutcome {
    target_exists: bool,
    appeared_during_sync: bool,
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;

    const DIR_MASK: u32 = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MODIFY
        | libc::IN_CLOSE_WRITE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_ATTRIB
        | libc::IN_DELETE_SELF
        | libc::IN_MOVE_SELF
        | libc::IN_DONT_FOLLOW
        | libc::IN_ONLYDIR;

    const ANCESTOR_MASK: u32 = libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_DONT_FOLLOW | libc::IN_ONLYDIR;

    pub(super) struct Backend {
        pub(super) inotify: OwnedFd,
        wake_rx: OwnedFd,
        pub(super) watches: HashMap<PathBuf, (i32, u32)>,
    }

    impl Backend {
        pub(super) fn new(wake_rx: OwnedFd) -> Result<Self, OwnedFd> {
            // SAFETY: inotify_init1 with valid flags returns fd or -1.
            let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
            if fd < 0 {
                return Err(wake_rx);
            }
            // SAFETY: fd was returned by inotify_init1 >= 0.
            let inotify = unsafe { OwnedFd::from_raw_fd(fd) };
            Ok(Backend { inotify, wake_rx, watches: HashMap::new() })
        }

        pub(super) fn sync(&mut self, folder: &Path, max_entries: usize, max_depth: usize, skip_hidden: bool, _watch_top_files: bool) -> SyncOutcome {
            let mut appeared_during_sync = false;
            for pass in 0..2 {
                let plan = collect_targets(folder, max_entries, max_depth, skip_hidden, LINUX_MAX_DIR_WATCHES, 0);
                let mut desired: HashMap<PathBuf, u32> = HashMap::new();
                let target_exists = match &plan {
                    WatchPlan::Target { dirs, .. } => {
                        for d in dirs {
                            desired.insert(d.path().to_path_buf(), DIR_MASK);
                        }
                        true
                    }
                    WatchPlan::Ancestor(anc) => {
                        desired.insert(anc.path().to_path_buf(), ANCESTOR_MASK);
                        false
                    }
                    WatchPlan::None => false,
                };

                self.watches.retain(|p, (wd, _)| {
                    if desired.contains_key(p) {
                        true
                    } else {
                        // SAFETY: inotify and wd are valid.
                        unsafe { libc::inotify_rm_watch(self.inotify.as_raw_fd(), *wd) };
                        false
                    }
                });

                for (p, mask) in desired {
                    if self.watches.get(&p).is_some_and(|(_, m)| *m == mask) {
                        continue;
                    }
                    let Ok(c) = CString::new(p.as_os_str().as_bytes()) else {
                        continue;
                    };
                    // SAFETY: inotify fd is valid and c is a null-terminated path judged by LocalPath.
                    let wd = unsafe { libc::inotify_add_watch(self.inotify.as_raw_fd(), c.as_ptr(), mask) };
                    if wd >= 0 {
                        self.watches.insert(p, (wd, mask));
                    }
                }

                if target_exists {
                    return SyncOutcome { target_exists: true, appeared_during_sync };
                }
                if pass == 0 && is_local_real_dir(folder).is_some() {
                    appeared_during_sync = true;
                    continue;
                }
                return SyncOutcome { target_exists: false, appeared_during_sync };
            }
            SyncOutcome { target_exists: false, appeared_during_sync }
        }

        pub(super) fn drain_events(&mut self) -> bool {
            #[repr(C, align(8))]
            struct AlignedBuf([u8; 4096]);
            let mut buf = AlignedBuf([0u8; 4096]);
            let mut got = false;
            let ev_size = std::mem::size_of::<libc::inotify_event>();
            loop {
                // SAFETY: inotify fd is non-blocking and buf is valid writable memory.
                let n = unsafe { libc::read(self.inotify.as_raw_fd(), buf.0.as_mut_ptr().cast(), buf.0.len()) };
                if n <= 0 {
                    if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                got = true;
                let n = n as usize;
                let mut offset = 0usize;
                while offset + ev_size <= n {
                    // SAFETY: offset + ev_size <= n, and read_unaligned handles any alignment.
                    let ev: libc::inotify_event = unsafe { std::ptr::read_unaligned(buf.0.as_ptr().add(offset).cast()) };
                    if (ev.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF)) != 0 {
                        if (ev.mask & libc::IN_MOVE_SELF) != 0 && (ev.mask & libc::IN_IGNORED) == 0 {
                            // IN_MOVE_SELF leaves the kernel watch active, so remove it explicitly.
                            // SAFETY: inotify fd and wd are valid.
                            unsafe { libc::inotify_rm_watch(self.inotify.as_raw_fd(), ev.wd) };
                        }
                        self.watches.retain(|_, (wd, _)| *wd != ev.wd);
                    }
                    let step = ev_size.saturating_add(ev.len as usize);
                    if step == 0 || offset + step > n {
                        break;
                    }
                    offset += step;
                }
            }
            got
        }

        pub(super) fn wait(&mut self, timeout: Option<Duration>) -> WaitOutcome {
            let deadline = timeout.map(|d| Instant::now() + d);
            loop {
                let ms = match deadline {
                    None => -1,
                    Some(dl) => {
                        let rem = dl.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            return WaitOutcome::default();
                        }
                        rem.as_millis().clamp(1, i32::MAX as u128) as i32
                    }
                };
                let mut pfds = [
                    libc::pollfd { fd: self.inotify.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: self.wake_rx.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                ];
                // SAFETY: pfds points to 2 valid pollfd structs.
                let r = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, ms) };
                if r < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return WaitOutcome::default();
                }
                if r == 0 {
                    return WaitOutcome::default();
                }
                if pfds[1].revents != 0 {
                    drain_pipe(&self.wake_rx);
                }
                let fs_event = if pfds[0].revents != 0 {
                    self.drain_events() || (pfds[0].revents & libc::POLLIN) != 0
                } else {
                    false
                };
                return WaitOutcome { fs_event };
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::*;

    const DIR_NOTES: u32 = libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_EXTEND | libc::NOTE_ATTRIB | libc::NOTE_REVOKE;
    const FILE_NOTES: u32 = libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_ATTRIB | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE;
    const ANCESTOR_NOTES: u32 = libc::NOTE_WRITE | libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE;

    struct WatchedFd {
        fd: OwnedFd,
        dev_ino: (u32, u64),
        notes: u32,
        revoked: bool,
    }

    pub(super) struct Backend {
        kq: OwnedFd,
        wake_rx: OwnedFd,
        watches: HashMap<PathBuf, WatchedFd>,
        max_dir_fds: usize,
        max_file_fds: usize,
    }

    fn open_evtonly(p: &LocalPath) -> Option<(OwnedFd, (u32, u64))> {
        let c = CString::new(p.path().as_os_str().as_bytes()).ok()?;
        // SAFETY: p was judged local by LocalPath::judge and O_NOFOLLOW refuses symlinks.
        let fd = unsafe { libc::open(c.as_ptr(), libc::O_EVTONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: fd >= 0 is a valid open descriptor.
        let owned = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: st is zero-initialized and populated by fstat on valid owned fd.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(owned.as_raw_fd(), &mut st) } != 0 {
            return None;
        }
        Some((owned, crate::platform::unix::files::stat_id(&st)))
    }

    fn lstat_dev_ino(p: &LocalPath) -> Option<(u32, u64)> {
        let c = CString::new(p.path().as_os_str().as_bytes()).ok()?;
        // SAFETY: st is zero-initialized and c is a null-terminated judged path.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::lstat(c.as_ptr(), &mut st) } != 0 {
            return None;
        }
        if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK {
            return None;
        }
        Some(crate::platform::unix::files::stat_id(&st))
    }

    impl Backend {
        pub(super) fn new(wake_rx: OwnedFd) -> Result<Self, OwnedFd> {
            // SAFETY: kqueue() takes no arguments and returns fd or -1.
            let kq_raw = unsafe { libc::kqueue() };
            if kq_raw < 0 {
                return Err(wake_rx);
            }
            // SAFETY: kq_raw >= 0 is a valid kqueue descriptor.
            let kq = unsafe { OwnedFd::from_raw_fd(kq_raw) };
            // SAFETY: kq is valid.
            unsafe { libc::fcntl(kq.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };

            let kev = libc::kevent {
                ident: wake_rx.as_raw_fd() as libc::uintptr_t,
                filter: libc::EVFILT_READ,
                flags: libc::EV_ADD,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            // SAFETY: kq is valid and kev points to 1 valid kevent.
            if unsafe { libc::kevent(kq.as_raw_fd(), &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) } < 0 {
                return Err(wake_rx);
            }

            // SAFETY: rlimit is zero-initialized and populated by getrlimit.
            let mut rl: libc::rlimit = unsafe { std::mem::zeroed() };
            let soft = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } == 0 { rl.rlim_cur as usize } else { 256 };
            let max_dir_fds = (soft / 4).clamp(16, 256);
            let max_file_fds = (soft / 8).clamp(8, 64);

            Ok(Backend { kq, wake_rx, watches: HashMap::new(), max_dir_fds, max_file_fds })
        }

        pub(super) fn sync(&mut self, folder: &Path, max_entries: usize, max_depth: usize, skip_hidden: bool, watch_top_files: bool) -> SyncOutcome {
            let mut appeared_during_sync = false;
            let file_cap = if watch_top_files { self.max_file_fds } else { 0 };
            for pass in 0..2 {
                let plan = collect_targets(folder, max_entries, max_depth, skip_hidden, self.max_dir_fds, file_cap);
                let mut desired: HashMap<PathBuf, (LocalPath, u32)> = HashMap::new();
                let target_exists = match plan {
                    WatchPlan::Target { dirs, top_files } => {
                        for d in dirs {
                            desired.insert(d.path().to_path_buf(), (d, DIR_NOTES));
                        }
                        for f in top_files {
                            desired.insert(f.path().to_path_buf(), (f, FILE_NOTES));
                        }
                        true
                    }
                    WatchPlan::Ancestor(anc) => {
                        desired.insert(anc.path().to_path_buf(), (anc, ANCESTOR_NOTES));
                        false
                    }
                    WatchPlan::None => false,
                };

                self.watches.retain(|p, _| desired.contains_key(p));

                for (p, (judged, notes)) in desired {
                    let keep = self.watches.get(&p).is_some_and(|w| !w.revoked && w.notes == notes && lstat_dev_ino(&judged) == Some(w.dev_ino));
                    if keep {
                        continue;
                    }
                    self.watches.remove(&p);
                    let Some((fd, dev_ino)) = open_evtonly(&judged) else {
                        continue;
                    };
                    let kev = libc::kevent {
                        ident: fd.as_raw_fd() as libc::uintptr_t,
                        filter: libc::EVFILT_VNODE,
                        flags: libc::EV_ADD | libc::EV_CLEAR,
                        fflags: notes,
                        data: 0,
                        udata: std::ptr::null_mut(),
                    };
                    // SAFETY: kq is valid and kev points to 1 valid kevent.
                    if unsafe { libc::kevent(self.kq.as_raw_fd(), &kev, 1, std::ptr::null_mut(), 0, std::ptr::null()) } == 0 {
                        self.watches.insert(p, WatchedFd { fd, dev_ino, notes, revoked: false });
                    }
                }

                if target_exists {
                    return SyncOutcome { target_exists: true, appeared_during_sync };
                }
                if pass == 0 && is_local_real_dir(folder).is_some() {
                    appeared_during_sync = true;
                    continue;
                }
                return SyncOutcome { target_exists: false, appeared_during_sync };
            }
            SyncOutcome { target_exists: false, appeared_during_sync }
        }

        fn process_events(&mut self, events: &[libc::kevent]) -> bool {
            let mut fs_event = false;
            for ev in events {
                if ev.filter == libc::EVFILT_READ && ev.ident == self.wake_rx.as_raw_fd() as libc::uintptr_t {
                    drain_pipe(&self.wake_rx);
                } else if ev.filter == libc::EVFILT_VNODE {
                    fs_event = true;
                    if (ev.fflags & (libc::NOTE_DELETE | libc::NOTE_RENAME | libc::NOTE_REVOKE)) != 0 || (ev.flags & libc::EV_EOF) != 0 {
                        let ident_fd = ev.ident as i32;
                        for w in self.watches.values_mut() {
                            if w.fd.as_raw_fd() == ident_fd {
                                w.revoked = true;
                            }
                        }
                    }
                }
            }
            fs_event
        }

        pub(super) fn drain_events(&mut self) -> bool {
            let mut events: [libc::kevent; 32] = unsafe { std::mem::zeroed() };
            let zero = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            let mut fs_event = false;
            loop {
                // SAFETY: kq is valid, events is valid writable array, zero points to a valid timespec.
                let n = unsafe { libc::kevent(self.kq.as_raw_fd(), std::ptr::null(), 0, events.as_mut_ptr(), events.len() as libc::c_int, &zero) };
                if n <= 0 {
                    if n < 0 && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                fs_event |= self.process_events(&events[..n as usize]);
                if (n as usize) < events.len() {
                    break;
                }
            }
            fs_event
        }

        pub(super) fn wait(&mut self, timeout: Option<Duration>) -> WaitOutcome {
            let deadline = timeout.map(|d| Instant::now() + d);
            let mut events: [libc::kevent; 32] = unsafe { std::mem::zeroed() };
            loop {
                let ts = deadline.map(|dl| {
                    let rem = dl.saturating_duration_since(Instant::now());
                    libc::timespec {
                        tv_sec: rem.as_secs().min(i64::MAX as u64) as libc::time_t,
                        tv_nsec: rem.subsec_nanos() as libc::c_long,
                    }
                });
                if deadline.is_some_and(|dl| Instant::now() >= dl) {
                    return WaitOutcome::default();
                }
                let ts_ptr = ts.as_ref().map_or(std::ptr::null(), |t| t as *const libc::timespec);
                // SAFETY: kq is valid, events is writable, ts_ptr is null or valid timespec.
                let n = unsafe { libc::kevent(self.kq.as_raw_fd(), std::ptr::null(), 0, events.as_mut_ptr(), events.len() as libc::c_int, ts_ptr) };
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return WaitOutcome::default();
                }
                if n == 0 {
                    return WaitOutcome::default();
                }
                let mut fs_event = self.process_events(&events[..n as usize]);
                if n as usize == events.len() {
                    fs_event |= self.drain_events();
                }
                return WaitOutcome { fs_event };
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    use super::*;

    pub(super) struct Backend {
        wake_rx: OwnedFd,
    }

    impl Backend {
        pub(super) fn new(wake_rx: OwnedFd) -> Result<Self, OwnedFd> {
            Ok(Backend { wake_rx })
        }

        pub(super) fn sync(&mut self, folder: &Path, _max_entries: usize, _max_depth: usize, _skip_hidden: bool, _watch_top_files: bool) -> SyncOutcome {
            SyncOutcome { target_exists: is_local_real_dir(folder).is_some(), appeared_during_sync: false }
        }

        pub(super) fn drain_events(&mut self) -> bool {
            false
        }

        pub(super) fn wait(&mut self, timeout: Option<Duration>) -> WaitOutcome {
            let ms = timeout.unwrap_or(FALLBACK_POLL).as_millis().clamp(1, i32::MAX as u128) as i32;
            let mut pfd = [libc::pollfd { fd: self.wake_rx.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
            // SAFETY: pfd points to 1 valid pollfd struct.
            let r = unsafe { libc::poll(pfd.as_mut_ptr(), 1, ms) };
            if r > 0 && pfd[0].revents != 0 {
                drain_pipe(&self.wake_rx);
                return WaitOutcome { fs_event: false };
            }
            WaitOutcome { fs_event: true }
        }
    }
}

enum OsWatch {
    Native(imp::Backend),
    Fallback { wake_rx: Option<OwnedFd>, wake: Arc<WakeState> },
}

impl OsWatch {
    fn new(wake_rx: Option<OwnedFd>, wake: Arc<WakeState>) -> OsWatch {
        match wake_rx {
            Some(rx) => match imp::Backend::new(rx) {
                Ok(b) => OsWatch::Native(b),
                Err(rx) => OsWatch::Fallback { wake_rx: Some(rx), wake },
            },
            None => OsWatch::Fallback { wake_rx: None, wake },
        }
    }

    fn sync(&mut self, folder: &Path, max_entries: usize, max_depth: usize, skip_hidden: bool, watch_top_files: bool) -> SyncOutcome {
        match self {
            OsWatch::Native(b) => b.sync(folder, max_entries, max_depth, skip_hidden, watch_top_files),
            OsWatch::Fallback { .. } => SyncOutcome { target_exists: is_local_real_dir(folder).is_some(), appeared_during_sync: false },
        }
    }

    fn drain_events(&mut self) -> bool {
        match self {
            OsWatch::Native(b) => b.drain_events(),
            OsWatch::Fallback { .. } => false,
        }
    }

    fn wait(&mut self, timeout: Option<Duration>) -> WaitOutcome {
        match self {
            OsWatch::Native(b) => b.wait(timeout),
            OsWatch::Fallback { wake_rx, wake } => {
                let d = timeout.unwrap_or(FALLBACK_POLL);
                if let Some(rx) = wake_rx {
                    let ms = d.as_millis().clamp(1, i32::MAX as u128) as i32;
                    let mut pfd = [libc::pollfd { fd: rx.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
                    // SAFETY: pfd points to 1 valid pollfd struct.
                    let r = unsafe { libc::poll(pfd.as_mut_ptr(), 1, ms) };
                    if r > 0 && pfd[0].revents != 0 {
                        drain_pipe(rx);
                        return WaitOutcome { fs_event: false };
                    }
                } else if let Ok(g) = wake.inner.lock()
                    && !g.stop
                {
                    let _ = wake.cv.wait_timeout(g, d);
                }
                WaitOutcome { fs_event: true }
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct DirSnapshot {
    root_mtime: Option<SystemTime>,
    entries: Vec<EntrySnap>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EntrySnap {
    rel: String,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
}

/// Bounded BFS tree snapshot through `localfs` (never follows links, never probes network paths).
/// When `skip_hidden` is true (Scripts folder), dot-prefixed entries such as `.venv` are skipped.
fn snapshot(folder: &Path, max_entries: usize, max_depth: usize, skip_hidden: bool) -> Option<DirSnapshot> {
    let judged = LocalPath::judge(folder)?;
    let root_stat = localfs::stat(&judged).ok()?;
    if !root_stat.is_dir {
        return None;
    }
    let mut entries = Vec::new();
    let mut queue = std::collections::VecDeque::from([(judged, String::new(), 0usize)]);
    while let Some((dir, prefix, depth)) = queue.pop_front() {
        let left = max_entries.saturating_sub(entries.len()).saturating_add(1);
        let Ok(read) = localfs::entries_upto(&dir, left) else {
            continue;
        };
        for entry in read {
            let name = entry.name.to_string_lossy().into_owned();
            if skip_hidden && name.starts_with('.') {
                continue;
            }
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            entries.push(EntrySnap { rel: rel.clone(), is_dir: entry.stat.is_dir, len: entry.stat.len, modified: entry.stat.modified });
            if entries.len() > max_entries {
                break;
            }
            if entry.stat.is_dir && !entry.stat.is_link && !entry.stat.is_reparse && depth < max_depth
                && let Some(sub) = entry.local()
            {
                queue.push_back((sub, rel, depth + 1));
            }
        }
        if entries.len() > max_entries {
            break;
        }
    }
    entries.sort();
    Some(DirSnapshot { root_mtime: root_stat.modified, entries })
}

pub struct DynamicScanner {
    folder: PathBuf,
    reload: Arc<AtomicBool>,
    wake: Arc<WakeState>,
    #[cfg(test)]
    snapshots: Arc<AtomicUsize>,
    #[cfg(test)]
    waits: Arc<AtomicUsize>,
    #[cfg_attr(not(test), allow(dead_code))]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DynamicScanner {
    /// Watches `folder`, asking for a reload at start and `latency` after the last change.
    /// A folder refused by `system_local` asks once and starts no worker thread.
    pub fn start(folder: PathBuf, latency: Duration, notify: Notify) -> DynamicScanner {
        let reload = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let (snapshots, waits) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        if !crate::dynamic_profiles::system_local(&folder) {
            reload.store(true, Ordering::SeqCst);
            notify();
            return DynamicScanner {
                folder,
                reload,
                wake: WakeState::inactive(),
                #[cfg(test)]
                snapshots,
                #[cfg(test)]
                waits,
                worker: None,
            };
        }
        let (wake, wake_rx) = WakeState::new();
        register(&wake);
        let (f, r, w) = (folder.clone(), reload.clone(), wake.clone());
        #[cfg(test)]
        let (snaps_c, waits_c) = (snapshots.clone(), waits.clone());
        let worker = std::thread::spawn(move || {
            run_dynamic(
                f,
                latency,
                notify,
                r,
                w,
                wake_rx,
                #[cfg(test)]
                snaps_c,
                #[cfg(test)]
                waits_c,
            );
        });
        DynamicScanner {
            folder,
            reload,
            wake,
            #[cfg(test)]
            snapshots,
            #[cfg(test)]
            waits,
            worker: Some(worker),
        }
    }

    pub fn take_reload(&self) -> bool {
        self.reload.swap(false, Ordering::SeqCst)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Drop for DynamicScanner {
    fn drop(&mut self) {
        self.wake.stop();
        unregister(&self.wake);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_dynamic(
    folder: PathBuf,
    latency: Duration,
    notify: Notify,
    reload: Arc<AtomicBool>,
    wake: Arc<WakeState>,
    wake_rx: Option<OwnedFd>,
    #[cfg(test)] snapshots: Arc<AtomicUsize>,
    #[cfg(test)] waits: Arc<AtomicUsize>,
) {
    let mut os_watch = OsWatch::new(wake_rx, wake.clone());
    let _ = os_watch.sync(&folder, DP_MAX_ENTRIES, DP_MAX_DEPTH, false, true);
    let mut last = snapshot(&folder, DP_MAX_ENTRIES, DP_MAX_DEPTH, false);
    #[cfg(test)]
    snapshots.fetch_add(1, Ordering::SeqCst);
    let mut due = Some(Instant::now());
    let mut initial = true;
    let mut first: Option<Instant> = None;

    loop {
        if wake.stopped() {
            break;
        }
        if due.is_some_and(|t| Instant::now() >= t) {
            due = None;
            first = None;
            if initial {
                initial = false;
                reload.store(true, Ordering::SeqCst);
                notify();
            } else {
                let _ = os_watch.drain_events();
                let next = snapshot(&folder, DP_MAX_ENTRIES, DP_MAX_DEPTH, false);
                #[cfg(test)]
                snapshots.fetch_add(1, Ordering::SeqCst);
                let _ = os_watch.sync(&folder, DP_MAX_ENTRIES, DP_MAX_DEPTH, false, true);
                if next != last {
                    last = next;
                    reload.store(true, Ordering::SeqCst);
                    notify();
                }
            }
        }
        if wake.stopped() {
            break;
        }
        let wait = due.map(|t| t.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)));
        let outcome = os_watch.wait(wait);
        #[cfg(test)]
        waits.fetch_add(1, Ordering::SeqCst);
        if wake.stopped() {
            break;
        }
        if outcome.fs_event {
            let sync = os_watch.sync(&folder, DP_MAX_ENTRIES, DP_MAX_DEPTH, false, true);
            let edge = sync.target_exists != last.is_some();
            if edge {
                due = Some(Instant::now());
            } else if sync.target_exists {
                let now = Instant::now();
                let began = *first.get_or_insert(now);
                due = Some((now + latency).min(began + MAX_DEFER));
            }
        }
    }
}

#[derive(Debug)]
pub enum ScanEvent {
    /// The scan passed its time limit: `answer_slow` says whether it goes on.
    Slow,
    Done(ScanResult),
}

pub struct ScriptsScanner {
    folder: PathBuf,
    events: Receiver<ScanEvent>,
    wake: Arc<WakeState>,
    held: bool,
    active: bool,
    #[cfg(test)]
    force_slow: Arc<AtomicBool>,
    #[cfg(test)]
    snapshots: Arc<AtomicUsize>,
    #[cfg(test)]
    waits: Arc<AtomicUsize>,
    #[cfg_attr(not(test), allow(dead_code))]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ScriptsScanner {
    /// Creates `folder` if missing and local, scans it at start, and watches for changes.
    pub fn start(folder: PathBuf, notify: Notify) -> ScriptsScanner {
        ScriptsScanner::start_with(folder, notify, &crate::netpath::read_reparse)
    }

    fn start_with(folder: PathBuf, notify: Notify, read_link: &dyn Fn(&Path) -> Option<PathBuf>) -> ScriptsScanner {
        let (event_tx, events) = mpsc::channel();
        #[cfg(test)]
        let (force_slow, snapshots, waits) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        if !scripts::ancestors_stay_local(&folder, read_link) {
            let _ = event_tx.send(ScanEvent::Done(ScanResult::default()));
            notify();
            return ScriptsScanner {
                folder,
                events,
                wake: WakeState::inactive(),
                held: false,
                active: false,
                #[cfg(test)]
                force_slow,
                #[cfg(test)]
                snapshots,
                #[cfg(test)]
                waits,
                worker: None,
            };
        }
        let (wake, wake_rx) = WakeState::new();
        if let Some(judged) = LocalPath::judge(&folder) {
            let _ = localfs::create_dir_all(&judged);
        }
        register(&wake);
        let worker = ScriptWorker {
            folder: folder.clone(),
            events: event_tx,
            notify,
            wake: wake.clone(),
            disabled: false,
            held: false,
            #[cfg(test)]
            force_slow: force_slow.clone(),
            #[cfg(test)]
            snapshots: snapshots.clone(),
            #[cfg(test)]
            waits: waits.clone(),
        };
        let handle = std::thread::spawn(move || worker.run(wake_rx));
        ScriptsScanner {
            folder,
            events,
            wake,
            held: false,
            active: true,
            #[cfg(test)]
            force_slow,
            #[cfg(test)]
            snapshots,
            #[cfg(test)]
            waits,
            worker: Some(handle),
        }
    }

    pub fn try_event(&self) -> Option<ScanEvent> {
        self.events.try_recv().ok()
    }

    pub fn answer_slow(&self, go_on: bool) {
        if self.active
            && let Ok(mut g) = self.wake.inner.lock()
        {
            g.answer = Some(go_on);
            self.wake.cv.notify_all();
        }
    }

    pub fn hold(&mut self, on: bool) {
        if self.held != on {
            self.held = on;
            if self.active {
                self.wake.set_hold(on);
            }
        }
    }

    pub fn rescan(&self) {
        if self.active {
            self.wake.request_rescan();
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Drop for ScriptsScanner {
    fn drop(&mut self) {
        self.wake.stop();
        unregister(&self.wake);
    }
}

struct ScriptWorker {
    folder: PathBuf,
    events: Sender<ScanEvent>,
    notify: Notify,
    wake: Arc<WakeState>,
    disabled: bool,
    held: bool,
    #[cfg(test)]
    force_slow: Arc<AtomicBool>,
    #[cfg(test)]
    snapshots: Arc<AtomicUsize>,
    #[cfg(test)]
    waits: Arc<AtomicUsize>,
}

impl ScriptWorker {
    fn drain_commands(&mut self, due: &mut Option<Instant>, force_scan: &mut bool) -> bool {
        let Ok(mut g) = self.wake.inner.lock() else {
            return true;
        };
        if g.stop {
            return true;
        }
        if std::mem::take(&mut g.rescan) {
            *due = Some(Instant::now());
            *force_scan = true;
        }
        if let Some(on) = g.hold.take() {
            self.held = on;
            if !on {
                *due = Some(Instant::now());
                *force_scan = true;
            }
        }
        // Discard any stray or late answer when no slow-scan prompt is open.
        g.answer = None;
        false
    }

    fn run(mut self, wake_rx: Option<OwnedFd>) {
        let mut os_watch = OsWatch::new(wake_rx, self.wake.clone());
        let init_sync = os_watch.sync(&self.folder, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true, false);
        let mut last = snapshot(&self.folder, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true);
        #[cfg(test)]
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        let mut last_existed = init_sync.target_exists || last.is_some();
        let mut due = Some(Instant::now());
        let mut force_scan = true;

        loop {
            if self.drain_commands(&mut due, &mut force_scan) {
                break;
            }
            if self.held && due.is_some() {
                due = None;
            }
            if due.is_some_and(|t| Instant::now() >= t) {
                due = None;
                let forced = std::mem::take(&mut force_scan);
                let _ = os_watch.drain_events();
                let next = snapshot(&self.folder, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true);
                #[cfg(test)]
                self.snapshots.fetch_add(1, Ordering::SeqCst);
                let sync = os_watch.sync(&self.folder, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true, false);
                let changed = next != last;
                last = next;
                last_existed = sync.target_exists || last.is_some();
                if forced || changed {
                    match self.scan_once() {
                        None => break,
                        Some(true) => {
                            due = Some(Instant::now());
                            force_scan = true;
                            continue;
                        }
                        Some(false) => {}
                    }
                }
            }
            if self.drain_commands(&mut due, &mut force_scan) {
                break;
            }
            let wait = if self.held { None } else { due.map(|t| t.saturating_duration_since(Instant::now()).max(Duration::from_millis(1))) };
            let outcome = os_watch.wait(wait);
            #[cfg(test)]
            self.waits.fetch_add(1, Ordering::SeqCst);
            if self.drain_commands(&mut due, &mut force_scan) {
                break;
            }
            if outcome.fs_event {
                let sync = os_watch.sync(&self.folder, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true, false);
                let vanished = last_existed && !sync.target_exists;
                if !self.held && (sync.target_exists || vanished || sync.appeared_during_sync) {
                    let next_due = if vanished { Instant::now() } else { Instant::now() + SETTLE };
                    due = Some(due.map_or(next_due, |d| d.min(next_due)));
                }
            }
        }
    }

    fn scan_once(&mut self) -> Option<bool> {
        if self.disabled {
            self.send(ScanEvent::Done(ScanResult::default()));
            return Some(false);
        }
        let start = Instant::now();
        let (mut gone, mut again, mut held) = (false, false, self.held);
        let result = {
            let (events, notify, wake) = (&self.events, &self.notify, &self.wake);
            #[cfg(test)]
            let force_slow = &self.force_slow;
            let mut elapsed = || {
                #[cfg(test)]
                if force_slow.swap(false, Ordering::SeqCst) {
                    return scripts::SCAN_LIMIT;
                }
                start.elapsed()
            };
            scripts::scan(&self.folder, &RealFs, &mut elapsed, &mut || {
                if let Ok(mut g) = wake.inner.lock() {
                    g.answer = None;
                }
                let _ = events.send(ScanEvent::Slow);
                notify();
                let Ok(mut g) = wake.inner.lock() else {
                    gone = true;
                    return false;
                };
                loop {
                    if g.stop {
                        gone = true;
                        return false;
                    }
                    if std::mem::take(&mut g.rescan) {
                        again = true;
                    }
                    if let Some(on) = g.hold.take() {
                        held = on;
                        again |= !on;
                    }
                    if let Some(go_on) = g.answer.take() {
                        return go_on;
                    }
                    g = wake.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
            })
        };
        self.held = held;
        if gone {
            return None;
        }
        if result.stopped {
            self.disabled = true;
        }
        self.send(ScanEvent::Done(result));
        Some(again)
    }

    fn send(&self, event: ScanEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scripts;
    use crate::test_tmp::TempDir;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, RwLock};
    use std::time::Instant;

    static WATCH_TEST_GATE: RwLock<()> = RwLock::new(());

    fn wait_for_reload(s: &DynamicScanner, within: Duration) -> bool {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if s.take_reload() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn wait_for_done(s: &ScriptsScanner, want: &[&str]) -> Vec<String> {
        let until = Instant::now() + Duration::from_secs(6);
        let mut last = Vec::new();
        while Instant::now() < until {
            match s.try_event() {
                Some(ScanEvent::Done(r)) => {
                    last = scripts::all_scripts(&r.tree);
                    if last == want {
                        return last;
                    }
                }
                Some(ScanEvent::Slow) => s.answer_slow(true),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        last
    }

    fn worker_finished(handle: std::thread::JoinHandle<()>) -> bool {
        let until = Instant::now() + Duration::from_secs(3);
        while !handle.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        handle.is_finished()
    }

    #[test]
    fn dynamic_profile_watch_sees_changes_and_bursts() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        assert!(dynamic_profiles().is_ok());
        let tmp = TempDir::new("unix-dp-see");
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let mut s = DynamicScanner::start(
            tmp.0.clone(),
            Duration::from_millis(100),
            Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert_eq!(s.folder(), tmp.0);
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "no reload at start");
        let after_start = wakes.load(Ordering::SeqCst);
        assert!(!wait_for_reload(&s, Duration::from_millis(450)), "a reload with nothing changed");
        assert_eq!(wakes.load(Ordering::SeqCst), after_start, "an idle watch woke the app");

        std::fs::write(tmp.0.join("a.json"), "{}").unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "a new file was not seen");

        std::fs::write(tmp.0.join("a.json"), "{\"Profiles\": []}").unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "a modified file was not seen");

        std::fs::create_dir(tmp.0.join("sub")).unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "a new folder was not seen");

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker), "DynamicScanner worker did not stop on drop");

        let burst = TempDir::new("unix-dp-burst");
        let bs = DynamicScanner::start(burst.0.clone(), Duration::from_millis(800), Arc::new(|| {}));
        assert!(wait_for_reload(&bs, Duration::from_secs(2)));
        for i in 0..20 {
            std::fs::write(burst.0.join(format!("f{i}.json")), "{}").unwrap();
        }
        assert!(wait_for_reload(&bs, Duration::from_secs(4)), "the burst was not seen");
        assert!(!wait_for_reload(&bs, Duration::from_millis(1500)), "the burst asked for a second reload");
    }

    #[test]
    fn dynamic_profile_watch_stop_all_stops_every_watch() {
        let _guard = WATCH_TEST_GATE.write().unwrap();
        let dp_dir = TempDir::new("unix-stop-dp");
        let sc_dir = TempDir::new("unix-stop-sc");
        let mut dp = DynamicScanner::start(dp_dir.0.clone(), Duration::from_millis(50), Arc::new(|| {}));
        let mut sc = ScriptsScanner::start(sc_dir.0.clone(), Arc::new(|| {}));
        assert!(wait_for_reload(&dp, Duration::from_secs(2)));
        assert!(wait_for_done(&sc, &[]).is_empty());

        let dp_worker = dp.worker.take().unwrap();
        let sc_worker = sc.worker.take().unwrap();
        stop_all();
        assert!(worker_finished(dp_worker), "stop_all did not stop DynamicScanner");
        assert!(worker_finished(sc_worker), "stop_all did not stop ScriptsScanner");
    }

    #[test]
    fn scripts_scan_watch_sees_changes_holds_and_survives_removal() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-see");
        let dir = tmp.0.clone();
        std::fs::write(dir.join("a.py"), "").unwrap();
        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(s.folder(), dir);
        assert_eq!(wait_for_done(&s, &["a.py"]), ["a.py"]);

        s.hold(true);
        std::fs::write(dir.join("b.py"), "").unwrap();
        std::thread::sleep(Duration::from_millis(1200));
        assert!(s.try_event().is_none(), "a scan came while held");
        s.hold(false);
        assert_eq!(wait_for_done(&s, &["a.py", "b.py"]), ["a.py", "b.py"]);

        std::fs::remove_dir_all(&dir).unwrap();
        assert!(wait_for_done(&s, &[]).is_empty());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("c.py"), "").unwrap();
        assert_eq!(wait_for_done(&s, &["c.py"]), ["c.py"]);

        s.rescan();
        assert_eq!(wait_for_done(&s, &["c.py"]), ["c.py"]);

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker), "ScriptsScanner worker did not stop on drop");

        let net_tmp = TempDir::new("unix-sc-unc");
        let net_dir = net_tmp.0.join("Scripts");
        let above = net_tmp.0.clone();
        let read_link = move |p: &Path| (p == above).then(|| PathBuf::from("//h/share"));
        let mut net = ScriptsScanner::start_with(net_dir.clone(), Arc::new(|| {}), &read_link);
        assert!(net.worker.take().is_none());
        assert!(!net_dir.exists());
        assert!(matches!(net.try_event(), Some(ScanEvent::Done(r)) if r == ScanResult::default()));
    }

    #[test]
    fn scripts_scan_watch_skips_hidden_venv_and_does_not_starve_siblings() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-venv");
        let dir = tmp.0.clone();
        let venv = dir.join(".venv").join("lib").join("site-packages");
        std::fs::create_dir_all(&venv).unwrap();
        for i in 0..2150 {
            std::fs::write(venv.join(format!("m{i}.py")), "").unwrap();
        }
        let auto = dir.join("AutoLaunch");
        std::fs::create_dir_all(&auto).unwrap();
        std::fs::write(auto.join("a.py"), "").unwrap();

        let snap = snapshot(&dir, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true).unwrap();
        assert!(!snap.entries.iter().any(|e| e.rel.contains(".venv")), "hidden .venv must be skipped");
        assert!(snap.entries.iter().any(|e| e.rel == "AutoLaunch/a.py"));

        // BFS check: a deep folder cannot starve shallow siblings when the entry cap is tight.
        let bfs_tmp = TempDir::new("unix-sc-bfs");
        let bfs_dir = bfs_tmp.0.clone();
        std::fs::create_dir_all(bfs_dir.join("deep").join("l1").join("l2").join("l3")).unwrap();
        std::fs::write(bfs_dir.join("deep").join("l1").join("l2").join("l3").join("leaf.py"), "").unwrap();
        std::fs::create_dir_all(bfs_dir.join("sibling")).unwrap();
        std::fs::write(bfs_dir.join("sibling").join("s.py"), "").unwrap();
        let bfs_snap = snapshot(&bfs_dir, 4, scripts::MAX_DEPTH, true).unwrap();
        assert!(bfs_snap.entries.iter().any(|e| e.rel == "sibling"), "BFS must visit shallow sibling before deep subtrees: {:?}", bfs_snap.entries.iter().map(|e| &e.rel).collect::<Vec<_>>());

        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(wait_for_done(&s, &["AutoLaunch/a.py"]), ["AutoLaunch/a.py"]);
        std::fs::write(auto.join("b.py"), "").unwrap();
        assert_eq!(wait_for_done(&s, &["AutoLaunch/a.py", "AutoLaunch/b.py"]), ["AutoLaunch/a.py", "AutoLaunch/b.py"]);
        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker));
    }

    #[test]
    fn scripts_scan_watch_stray_answer_slow_is_ignored() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-stray");
        let dir = tmp.0.clone();
        std::fs::write(dir.join("a.py"), "").unwrap();
        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(wait_for_done(&s, &["a.py"]), ["a.py"]);

        // Stray answer while no slow prompt is open, followed by a rescan that hits Slow.
        s.answer_slow(false);
        std::thread::sleep(Duration::from_millis(250));
        s.answer_slow(false);
        s.force_slow.store(true, Ordering::SeqCst);
        s.rescan();

        let until = Instant::now() + Duration::from_secs(3);
        let mut saw_slow = false;
        while Instant::now() < until {
            match s.try_event() {
                Some(ScanEvent::Slow) => {
                    saw_slow = true;
                    break;
                }
                Some(ScanEvent::Done(r)) => panic!("stray answer_slow took effect prematurely: stopped={}", r.stopped),
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(saw_slow, "expected ScanEvent::Slow");
        std::thread::sleep(Duration::from_millis(80));
        assert!(s.try_event().is_none(), "stray answer_slow answered the new prompt");
        s.answer_slow(true);

        let until = Instant::now() + Duration::from_secs(3);
        let mut got_done = None;
        while Instant::now() < until {
            if let Some(ScanEvent::Done(r)) = s.try_event() {
                got_done = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let r = got_done.expect("Done after answer_slow(true)");
        assert!(!r.stopped);
        assert_eq!(scripts::all_scripts(&r.tree), ["a.py"]);
        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker));
    }

    #[test]
    fn scripts_scan_watch_rescan_and_unhold_are_not_delayed_by_settle() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-fast");
        let dir = tmp.0.clone();
        std::fs::write(dir.join("a.py"), "").unwrap();
        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(wait_for_done(&s, &["a.py"]), ["a.py"]);

        std::fs::write(dir.join("b.py"), "").unwrap();
        let start = Instant::now();
        s.rescan();
        assert_eq!(wait_for_done(&s, &["a.py", "b.py"]), ["a.py", "b.py"]);
        assert!(start.elapsed() < Duration::from_millis(350), "rescan was delayed by SETTLE: {:?}", start.elapsed());

        s.hold(true);
        std::fs::write(dir.join("c.py"), "").unwrap();
        std::thread::sleep(Duration::from_millis(250));
        let start = Instant::now();
        s.hold(false);
        assert_eq!(wait_for_done(&s, &["a.py", "b.py", "c.py"]), ["a.py", "b.py", "c.py"]);
        assert!(start.elapsed() < Duration::from_millis(350), "hold(false) was delayed by SETTLE: {:?}", start.elapsed());

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker));
    }

    fn worker_finished_within(handle: std::thread::JoinHandle<()>, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while !handle.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        handle.is_finished()
    }

    #[test]
    fn dynamic_profile_watch_idle_has_zero_wakeups_and_sees_missing_folder() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-dp-idle");
        let mut s = DynamicScanner::start(tmp.0.clone(), Duration::from_millis(80), Arc::new(|| {}));
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "initial reload");
        std::thread::sleep(Duration::from_millis(100));

        let snaps0 = s.snapshots.load(Ordering::SeqCst);
        let waits0 = s.waits.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(650));
        assert_eq!(s.snapshots.load(Ordering::SeqCst), snaps0, "idle DynamicScanner ran snapshot()");
        assert_eq!(s.waits.load(Ordering::SeqCst), waits0, "idle DynamicScanner woke up while idle");

        let file = tmp.0.join("idle_test.json");
        std::fs::write(&file, "{}").unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "create not seen");
        std::fs::write(&file, "{\"Profiles\":[]}").unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "modify not seen");
        std::fs::remove_file(&file).unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "delete not seen");

        std::thread::sleep(Duration::from_millis(150));
        let snaps1 = s.snapshots.load(Ordering::SeqCst);
        let waits1 = s.waits.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(650));
        assert_eq!(s.snapshots.load(Ordering::SeqCst), snaps1, "idle DynamicScanner ran snapshot() after changes");
        assert_eq!(s.waits.load(Ordering::SeqCst), waits1, "idle DynamicScanner woke up after changes");

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished_within(worker, Duration::from_millis(500)), "DynamicScanner did not stop promptly on drop");

        let missing = tmp.0.join("nested").join("DynamicProfiles");
        let mut ms = DynamicScanner::start(missing.clone(), Duration::from_millis(80), Arc::new(|| {}));
        assert!(wait_for_reload(&ms, Duration::from_secs(2)), "initial reload for missing folder");
        std::thread::sleep(Duration::from_millis(150));
        std::fs::create_dir_all(&missing).unwrap();
        assert!(wait_for_reload(&ms, Duration::from_secs(2)), "creation of missing DynamicProfiles folder not seen");
        std::fs::write(missing.join("m.json"), "{}").unwrap();
        assert!(wait_for_reload(&ms, Duration::from_secs(2)), "file in newly created DynamicProfiles folder not seen");
        let m_worker = ms.worker.take().unwrap();
        drop(ms);
        assert!(worker_finished_within(m_worker, Duration::from_millis(500)), "missing-folder DynamicScanner did not stop promptly");
    }

    #[test]
    fn scripts_scan_watch_idle_has_zero_wakeups_and_drops_promptly() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-idle");
        let dir = tmp.0.clone();
        std::fs::write(dir.join("a.py"), "").unwrap();
        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(wait_for_done(&s, &["a.py"]), ["a.py"]);
        std::thread::sleep(Duration::from_millis(100));

        let snaps0 = s.snapshots.load(Ordering::SeqCst);
        let waits0 = s.waits.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(650));
        assert_eq!(s.snapshots.load(Ordering::SeqCst), snaps0, "idle ScriptsScanner ran snapshot()");
        assert_eq!(s.waits.load(Ordering::SeqCst), waits0, "idle ScriptsScanner woke up while idle");

        std::fs::write(dir.join("b.py"), "").unwrap();
        assert_eq!(wait_for_done(&s, &["a.py", "b.py"]), ["a.py", "b.py"]);

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished_within(worker, Duration::from_millis(500)), "ScriptsScanner did not stop promptly on drop");
    }

    #[test]
    fn non_local_folder_opens_no_wake_pipe() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let mut dp = DynamicScanner::start(PathBuf::from("//host/share/dp"), Duration::from_millis(50), Arc::new(|| {}));
        assert!(dp.worker.take().is_none());
        assert!(dp.wake.wake_tx.is_none());

        let net_tmp = TempDir::new("unix-sc-nopipe");
        let net_dir = net_tmp.0.join("Scripts");
        let above = net_tmp.0.clone();
        let read_link = move |p: &Path| (p == above).then(|| PathBuf::from("//h/share"));
        let mut sc = ScriptsScanner::start_with(net_dir, Arc::new(|| {}), &read_link);
        assert!(sc.worker.take().is_none());
        assert!(sc.wake.wake_tx.is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn move_self_removes_kernel_inotify_watch() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-inotify-move-self");
        let watched = tmp.0.join("watched");
        let moved = tmp.0.join("moved");
        std::fs::create_dir(&watched).unwrap();
        let (rx, _tx) = make_wake_pipe().unwrap();
        let mut backend = imp::Backend::new(rx).unwrap();
        let out = backend.sync(&watched, 64, 2, false, false);
        assert!(out.target_exists);
        let old_wd = backend.watches.get(&watched).expect("watch registered").0;

        std::fs::rename(&watched, &moved).unwrap();
        assert!(backend.drain_events());
        assert!(!backend.watches.values().any(|(wd, _)| *wd == old_wd));
        // SAFETY: inotify fd is valid; verifying the kernel already removed old_wd (EINVAL).
        assert_eq!(unsafe { libc::inotify_rm_watch(backend.inotify.as_raw_fd(), old_wd) }, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EINVAL));
        std::fs::write(moved.join("leak.txt"), "x").unwrap();
        assert!(!backend.drain_events());
    }
}
