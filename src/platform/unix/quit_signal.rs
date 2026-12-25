//! SIGTERM, SIGINT and SIGHUP end the app after the host has been told. The handler only writes
//! the signal to a socket; a thread does the rest.

use std::io::Read;
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI32, Ordering};

#[cfg(target_os = "linux")]
use libc::__errno_location as errno_at;
#[cfg(not(target_os = "linux"))]
use libc::__error as errno_at;

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// The socket the handler writes to, and the process that set it up.
static WAKE: AtomicI32 = AtomicI32::new(-1);
static OWNER: AtomicI32 = AtomicI32::new(0);

/// Only async-signal-safe calls here.
extern "C" fn on_signal(sig: libc::c_int) {
    // The interrupted code's `errno` is put back.
    // SAFETY: the pointer is this thread's own `errno`.
    let errno = unsafe { *errno_at() };
    // SAFETY: `getpid`, `signal`, `raise` and `write` are async-signal-safe.
    unsafe {
        // A forked child not yet at its exec shares this handler: it just takes the signal.
        if libc::getpid() != OWNER.load(Ordering::SeqCst) {
            libc::signal(sig, libc::SIG_DFL);
            libc::raise(sig);
            return;
        }
        let byte = sig as u8;
        libc::write(WAKE.load(Ordering::SeqCst), (&byte as *const u8).cast(), 1);
        *errno_at() = errno;
    }
}

pub fn watch(on_quit: Box<dyn FnOnce() + Send>) {
    let Ok((mut read, write)) = UnixStream::pair() else { return };
    // The handler never waits, however many signals arrive.
    if write.set_nonblocking(true).is_err() {
        return;
    }
    let started = std::thread::Builder::new().name("quit-signal".into()).spawn(move || {
        let mut byte = [0u8; 1];
        if read.read_exact(&mut byte).is_err() {
            return;
        }
        let sig = libc::c_int::from(byte[0]);
        crate::host_base::log(&format!("quit: signal {sig}"));
        on_quit();
        // SAFETY: the default action again, then the signal to the whole process.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
            libc::kill(libc::getpid(), sig);
        }
    });
    if started.is_err() {
        return;
    }
    WAKE.store(write.into_raw_fd(), Ordering::SeqCst);
    // SAFETY: plain sigaction calls with a zeroed, then filled, struct.
    unsafe {
        OWNER.store(libc::getpid(), Ordering::SeqCst);
        for sig in SIGNALS {
            let mut old: libc::sigaction = std::mem::zeroed();
            // One the starter ignores (nohup, a background job) stays ignored.
            if libc::sigaction(sig, std::ptr::null(), &mut old) != 0 || old.sa_sigaction == libc::SIG_IGN {
                continue;
            }
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            libc::sigaction(sig, &sa, std::ptr::null_mut());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use crate::host_client::{Client, QuitProgress, SIGNAL_ACK_LIMIT, SIGNAL_WRITE_LIMIT, after_goodbye, signal_quit};
    use crate::host_watch::{Action, Event, Watch};

    const CHILD: &str = "TERMURION_TEST_QUIT_SIGNAL_HOST";
    /// The child's app thread and its jobs setting, as `<how>-keep` or `<how>-end`: `quick`; `slow`
    /// (starts, then writes for 7 s); `stuck` (never starts); `hung` (starts, never finishes).
    const MODE: &str = "TERMURION_TEST_QUIT_SIGNAL_MODE";
    const MARKER: &str = "TERMURION_TEST_QUIT_SIGNAL_MARKER";

    /// The child half of the tests below: a client of the host with one session, and a main thread
    /// that stands for the app's, waiting to be asked to quit.
    #[test]
    fn quit_signal_child() {
        let Ok(name) = std::env::var(CHILD) else { return };
        let mode = std::env::var(MODE).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        let (client, _) = loop {
            if let Some(c) = Client::connect(&name, Duration::from_secs(1)).unwrap() {
                break c;
            }
            assert!(Instant::now() < end, "no host");
            std::thread::sleep(Duration::from_millis(20));
        };
        let mut pty = client.launch("cat", None, &[], 80, 24, Arc::new(|| {})).unwrap();
        let (how, jobs) = mode.split_once('-').unwrap();
        let keep = jobs == "keep";
        let (post, asked) = std::sync::mpsc::channel::<QuitProgress>();
        let host = client.clone();
        super::watch(Box::new(move || {
            signal_quit(|progress| drop(post.send(progress)), SIGNAL_ACK_LIMIT, SIGNAL_WRITE_LIMIT, Some(&host), &AtomicBool::new(keep));
        }));
        println!("quit-signal-child-ready");
        if how != "stuck" {
            let progress = asked.recv_timeout(Duration::from_secs(60)).expect("asked to quit");
            progress.started.store(true, Ordering::Release);
            match how {
                "slow" => std::thread::sleep(Duration::from_secs(7)),
                "hung" => std::thread::sleep(Duration::from_secs(60)),
                _ => {}
            }
            after_goodbye(Some(client.clone()), || std::fs::write(std::env::var(MARKER).unwrap(), "saved").unwrap());
            if keep {
                pty.detach();
            } else {
                client.kill_all();
            }
            drop(pty);
            client.close();
            progress.done.store(true, Ordering::Release);
        }
        std::thread::sleep(Duration::from_secs(60));
        drop(asked);
    }

    /// Whether the host reopens the app after a client left this way with a session running.
    fn reopens(clean: bool) -> bool {
        let (mut watch, now) = (Watch::default(), Instant::now());
        watch.on(now, Event::ClientGone { clean, live: 1 });
        watch.on(now + Duration::from_secs(3), Event::Tick { live: 1 }).contains(&Action::Reopen)
    }

    /// Starts the child, signals it, and returns the host's name, whether the write-out ran, and
    /// how long the child took to end.
    fn signalled(mode: &str, sig: libc::c_int) -> (String, bool, Duration) {
        let (name, _host) = crate::host::tests::start_host(Duration::from_secs(30));
        let dir = crate::test_tmp::TempDir::new("quit-signal");
        let marker = dir.join("saved");
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "platform::unix::quit_signal::tests::quit_signal_child", "--nocapture"])
            .env(CHILD, &name)
            .env(MODE, mode)
            .env(MARKER, &marker)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped());
        // A test run in the background ignores SIGINT, and the child would inherit that.
        // SAFETY: `signal` is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                for s in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                    libc::signal(s, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let mut child = crate::platform::pty::spawn_gated(|| cmd.spawn()).expect("the child starts");
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().contains("quit-signal-child-ready")), "the child never became ready");
        let asked = Instant::now();
        // SAFETY: a signal to our own child.
        assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, sig) }, 0);
        let status = child.wait().unwrap();
        assert_eq!(status.signal(), Some(sig), "the process still ends by the signal");
        // The child sleeps a minute: only the quit (or a time limit) ends it sooner.
        let took = asked.elapsed();
        assert!(took < Duration::from_secs(45), "{mode}: ended after {took:?}");
        (name, marker.exists(), took)
    }

    #[test]
    fn a_signalled_quit_is_not_reopened_and_a_kill_is() {
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGKILL] {
            let (name, saved, _) = signalled("quick-keep", sig);
            let clean = crate::host::tests::client_left_clean(&name);
            assert_eq!(clean, sig != libc::SIGKILL, "signal {sig}");
            assert_eq!(reopens(clean), sig == libc::SIGKILL, "signal {sig}");
            assert_eq!(saved, sig != libc::SIGKILL, "signal {sig}");
        }
    }

    /// The host saw a clean leave and runs `left` sessions.
    fn left_the_host(name: &str, left: usize, mode: &str) {
        assert!(crate::host::tests::client_left_clean(name), "{mode}");
        assert_eq!(crate::host::tests::running_sessions(name, left), left, "{mode}");
    }

    #[test]
    fn a_signalled_quit_writes_out_and_keeps_or_ends_the_jobs_as_set() {
        for (mode, left) in [("quick-keep", 1), ("quick-end", 0)] {
            let (name, saved, _) = signalled(mode, libc::SIGTERM);
            assert!(saved, "{mode}: the write-out ran");
            left_the_host(&name, left, mode);
        }
    }

    #[test]
    fn an_app_that_never_starts_still_ends_and_follows_the_setting() {
        for (mode, left) in [("stuck-keep", 1), ("stuck-end", 0)] {
            let (name, saved, took) = signalled(mode, libc::SIGTERM);
            assert!(!saved);
            assert!(took >= SIGNAL_ACK_LIMIT && took < SIGNAL_WRITE_LIMIT, "{mode}: {took:?}");
            left_the_host(&name, left, mode);
        }
    }

    #[test]
    fn a_started_write_out_longer_than_the_ack_limit_completes() {
        let (name, saved, took) = signalled("slow-end", libc::SIGTERM);
        assert!(saved, "cut off after {took:?}");
        assert!(took >= Duration::from_secs(7), "{took:?}");
        left_the_host(&name, 0, "slow-end");
    }

    #[test]
    fn a_started_write_out_that_hangs_still_ends() {
        let (name, saved, took) = signalled("hung-end", libc::SIGTERM);
        assert!(!saved);
        assert!(took >= SIGNAL_WRITE_LIMIT, "{took:?}");
        left_the_host(&name, 0, "hung-end");
    }
}
