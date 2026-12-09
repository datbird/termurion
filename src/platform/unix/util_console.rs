//! Unix console backend for `termurion-utils`: `/dev/tty`, `termios` raw/cbreak modes,
//! `poll` timed reads, and signal/panic/Drop restoration.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::ffi::CString;
use std::mem::MaybeUninit;
use std::os::fd::RawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use crate::util_cli::{Mode, Tty};

struct TermiosSlot(UnsafeCell<MaybeUninit<libc::termios>>);
unsafe impl Sync for TermiosSlot {}

static SAVED_TERMIOS: TermiosSlot = TermiosSlot(UnsafeCell::new(MaybeUninit::uninit()));
static SAVED_FD: AtomicI32 = AtomicI32::new(-1);
static HAS_SAVED_TERMIOS: AtomicBool = AtomicBool::new(false);
static CHILD_OWNS_CTRL_C: AtomicBool = AtomicBool::new(false);
static PENDING_ST_KIND: AtomicU8 = AtomicU8::new(0);
static HANDLERS_INSTALLED: Once = Once::new();

/// Writes a print-and-exit flag's text to whoever started Termurion, never to a window. False when
/// no caller can read it: the descriptor is closed or `/dev/null` (a start from the desktop).
pub fn write_to_caller(text: &str, err: bool) -> bool {
    use std::io::Write;
    let fd = if err { libc::STDERR_FILENO } else { libc::STDOUT_FILENO };
    let mut st = MaybeUninit::<libc::stat>::uninit();
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return false;
    }
    let mode = unsafe { st.assume_init() }.st_mode & libc::S_IFMT;
    // A character device that is not a terminal is /dev/null or the like: nobody reads it.
    if mode == libc::S_IFCHR && unsafe { libc::isatty(fd) } != 1 {
        return false;
    }
    let wrote = if err { std::io::stderr().lock().write_all(text.as_bytes()) } else { std::io::stdout().lock().write_all(text.as_bytes()) };
    wrote.is_ok() && if err { std::io::stderr().flush() } else { std::io::stdout().flush() }.is_ok()
}

pub fn vt_stdout_if_tty(_stdout_tty: bool) {}

pub fn set_pending_st(s: Option<&'static str>) {
    let kind = match s {
        None => 0,
        Some("\x07") => 1,
        Some(crate::util_osc::TMUX_ST) => 2,
        Some(_) => 1,
    };
    PENDING_ST_KIND.store(kind, Ordering::Release);
}

pub fn set_child_owns_ctrl_c(owned: bool) {
    CHILD_OWNS_CTRL_C.store(owned, Ordering::SeqCst);
}

/// Restores saved termios if active. Async-signal-safe.
pub fn restore_all() {
    if HAS_SAVED_TERMIOS.swap(false, Ordering::AcqRel) {
        let fd = SAVED_FD.swap(-1, Ordering::AcqRel);
        if fd >= 0 {
            let orig = unsafe { (*SAVED_TERMIOS.0.get()).assume_init_read() };
            unsafe { libc::tcsetattr(fd, libc::TCSANOW, &orig) };
        }
    }
}

extern "C" fn signal_handler(sig: libc::c_int) {
    if CHILD_OWNS_CTRL_C.load(Ordering::SeqCst) && sig == libc::SIGINT {
        return;
    }
    let st: &[u8] = match PENDING_ST_KIND.load(Ordering::Acquire) {
        1 => b"\x07",
        2 => crate::util_osc::TMUX_ST.as_bytes(),
        _ => b"",
    };
    if !st.is_empty() {
        unsafe { libc::write(libc::STDOUT_FILENO, st.as_ptr().cast(), st.len()) };
    }
    restore_all();
    let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
    sa.sa_sigaction = libc::SIG_DFL;
    unsafe {
        libc::sigemptyset(&mut sa.sa_mask);
        libc::sigaction(sig, &sa, std::ptr::null_mut());
        libc::raise(sig);
    }
}

pub fn install_restore() {
    HANDLERS_INSTALLED.call_once(|| {
        let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
        sa.sa_sigaction = signal_handler as *const () as libc::sighandler_t;
        unsafe {
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
            libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        }
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_all();
            previous(info);
        }));
    });
}

pub fn pathext_default() -> &'static str {
    ""
}

pub fn is_executable(p: &Path) -> bool {
    let Some(lp) = crate::localfs::LocalPath::judge(p) else {
        return false;
    };
    if !crate::localfs::is_file(&lp) {
        return false;
    }
    let Ok(c) = CString::new(lp.path().as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

#[cfg(test)]
pub fn test_symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

/// `/dev/tty` handle with saved termios guard and `poll`-backed timed reads.
pub struct Console {
    fd: RawFd,
    owns_fd: bool,
    saved: Option<libc::termios>,
    queue: VecDeque<u8>,
}

impl Console {
    pub fn open() -> Console {
        let fd = unsafe { libc::open(c"/dev/tty".as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
        Console { fd, owns_fd: fd >= 0, saved: None, queue: VecDeque::new() }
    }

    /// Queries the terminal window size via `TIOCGWINSZ`, if `fd` is a tty.
    pub fn window_size(&self) -> Option<(u16, u16)> {
        if self.fd < 0 {
            return None;
        }
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        if unsafe { libc::ioctl(self.fd, libc::TIOCGWINSZ, &mut ws) } == 0 && ws.ws_col > 0 && ws.ws_row > 0 {
            Some((ws.ws_col, ws.ws_row))
        } else {
            None
        }
    }
}

impl Tty for Console {
    fn write(&mut self, bytes: &[u8]) {
        if self.fd < 0 {
            return;
        }
        let mut rest = bytes;
        while !rest.is_empty() {
            let n = unsafe { libc::write(self.fd, rest.as_ptr().cast(), rest.len()) };
            if n < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return;
            }
            if n == 0 {
                return;
            }
            rest = &rest[n as usize..];
        }
    }

    fn read(&mut self, wait: Option<Duration>) -> Option<u8> {
        if let Some(b) = self.queue.pop_front() {
            return Some(b);
        }
        if self.fd < 0 {
            return None;
        }
        let end = wait.map(|w| Instant::now() + w);
        loop {
            let timeout_ms = match end {
                None => -1,
                Some(e) => {
                    let rem = e.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        0
                    } else {
                        rem.as_millis().min(i32::MAX as u128) as libc::c_int
                    }
                }
            };
            let mut pfd = libc::pollfd { fd: self.fd, events: libc::POLLIN, revents: 0 };
            let r = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if r < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    if end.is_some_and(|e| Instant::now() >= e) {
                        return None;
                    }
                    continue;
                }
                return None;
            }
            if r == 0 {
                return None;
            }
            if pfd.revents & libc::POLLIN == 0 && pfd.revents & (libc::POLLERR | libc::POLLNVAL) != 0 {
                return None;
            }
            let mut buf = [0u8; 64];
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                self.queue.extend(&buf[..n as usize]);
                return self.queue.pop_front();
            }
            if n == 0 {
                return None;
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
                return None;
            }
        }
    }

    fn set_mode(&mut self, m: Mode) {
        if self.fd < 0 {
            return;
        }
        let orig = match self.saved {
            Some(s) => s,
            None => {
                let mut t: libc::termios = unsafe { std::mem::zeroed() };
                if unsafe { libc::tcgetattr(self.fd, &mut t) } != 0 {
                    return;
                }
                self.saved = Some(t);
                // Publish before raising HAS_SAVED_TERMIOS so restore_all/signal handler see valid data.
                HAS_SAVED_TERMIOS.store(false, Ordering::Release);
                unsafe { (*SAVED_TERMIOS.0.get()).write(t) };
                SAVED_FD.store(self.fd, Ordering::Release);
                HAS_SAVED_TERMIOS.store(true, Ordering::Release);
                t
            }
        };
        let mut next = orig;
        match m {
            Mode::Raw => {
                unsafe { libc::cfmakeraw(&mut next) };
                next.c_cc[libc::VMIN] = 1;
                next.c_cc[libc::VTIME] = 0;
            }
            Mode::Cbreak => {
                next.c_lflag &= !(libc::ICANON | libc::ECHO);
                next.c_cc[libc::VMIN] = 1;
                next.c_cc[libc::VTIME] = 0;
            }
        }
        unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &next) };
    }

    fn discard_input(&mut self) {
        self.queue.clear();
        if self.fd >= 0 {
            unsafe { libc::tcflush(self.fd, libc::TCIFLUSH) };
        }
    }

    fn restore(&mut self) {
        if let Some(orig) = self.saved.take() {
            unsafe { libc::tcsetattr(self.fd, libc::TCSANOW, &orig) };
            HAS_SAVED_TERMIOS.store(false, Ordering::Release);
            SAVED_FD.store(-1, Ordering::Release);
        }
    }

    fn is_console(&self) -> bool {
        self.fd >= 0 && unsafe { libc::isatty(self.fd) } == 1
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.restore();
        if self.owns_fd && self.fd >= 0 {
            unsafe { libc::close(self.fd) };
            self.fd = -1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::{FromRawFd, OwnedFd};

    static PTY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn open_pty_pair() -> (OwnedFd, OwnedFd) {
        let (mut master, mut slave): (RawFd, RawFd) = (-1, -1);
        let mut ws = libc::winsize { ws_row: 24, ws_col: 80, ws_xpixel: 0, ws_ypixel: 0 };
        let rc = unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut ws) };
        assert_eq!(rc, 0, "openpty failed: {}", std::io::Error::last_os_error());
        unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
    }

    fn termios_of(fd: RawFd) -> libc::termios {
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::tcgetattr(fd, &mut t) }, 0);
        t
    }

    #[test]
    fn unix_console_modes_read_timeout_and_drop_restore() {
        use std::os::fd::AsRawFd;
        let _guard = PTY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (master, slave) = open_pty_pair();
        let orig = termios_of(slave.as_raw_fd());

        {
            let mut c = Console { fd: slave.as_raw_fd(), owns_fd: false, saved: None, queue: VecDeque::new() };
            assert!(c.is_console());
            assert_eq!(c.window_size(), Some((80, 24)));

            c.set_mode(Mode::Cbreak);
            let cb = termios_of(slave.as_raw_fd());
            assert_eq!(cb.c_lflag & (libc::ICANON | libc::ECHO), 0);
            assert_ne!(cb.c_lflag & libc::ISIG, 0, "cbreak keeps signals");

            c.set_mode(Mode::Raw);
            let raw = termios_of(slave.as_raw_fd());
            assert_eq!(raw.c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG), 0);

            // Timed read with no input returns None cleanly.
            assert_eq!(c.read(Some(Duration::from_millis(30))), None);

            // Writing from master reaches Console::read, and Console::write reaches master.
            assert_eq!(unsafe { libc::write(master.as_raw_fd(), b"ok".as_ptr().cast(), 2) }, 2);
            assert_eq!(c.read(Some(Duration::from_secs(1))), Some(b'o'));
            assert_eq!(c.read(Some(Duration::from_secs(1))), Some(b'k'));

            c.write(b"hi");
            let mut buf = [0u8; 8];
            let n = unsafe { libc::read(master.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            assert_eq!(&buf[..n as usize], b"hi");

            // Drop restores original termios without calling restore() explicitly.
        }

        let after = termios_of(slave.as_raw_fd());
        let lflags = libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN;
        assert_eq!(after.c_lflag & lflags, orig.c_lflag & lflags);
        assert_eq!(after.c_iflag, orig.c_iflag);
        assert_eq!(after.c_oflag, orig.c_oflag);
    }

    #[test]
    fn unix_console_restore_all_restores_pty_termios() {
        use std::os::fd::AsRawFd;
        let _guard = PTY_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_master, slave) = open_pty_pair();
        let orig = termios_of(slave.as_raw_fd());

        let mut c = Console { fd: slave.as_raw_fd(), owns_fd: false, saved: None, queue: VecDeque::new() };
        c.set_mode(Mode::Raw);
        let raw = termios_of(slave.as_raw_fd());
        assert_eq!(raw.c_lflag & (libc::ICANON | libc::ECHO | libc::ISIG), 0);

        // Simulate signal/panic handler calling restore_all() before Console::restore/Drop.
        restore_all();
        assert!(!HAS_SAVED_TERMIOS.load(Ordering::Acquire));
        assert_eq!(SAVED_FD.load(Ordering::Acquire), -1);

        let after = termios_of(slave.as_raw_fd());
        let lflags = libc::ICANON | libc::ECHO | libc::ISIG | libc::IEXTEN;
        assert_eq!(after.c_lflag & lflags, orig.c_lflag & lflags);
        assert_eq!(after.c_iflag, orig.c_iflag);
        assert_eq!(after.c_oflag, orig.c_oflag);
    }
}
