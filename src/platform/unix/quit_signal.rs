//! SIGTERM, SIGINT and SIGHUP end the app after the host has been told. The handler only writes
//! the signal to a socket; a thread does the rest.

use std::io::Read;
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI32, Ordering};

const SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// The socket the handler writes to, and the process that set it up.
static WAKE: AtomicI32 = AtomicI32::new(-1);
static OWNER: AtomicI32 = AtomicI32::new(0);

/// Only async-signal-safe calls here.
extern "C" fn on_signal(sig: libc::c_int) {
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
    use std::time::{Duration, Instant};

    use crate::host_client::Client;
    use crate::host_watch::{Action, Event, Watch};

    const CHILD: &str = "TERMURION_TEST_QUIT_SIGNAL_HOST";

    /// The child half of the test below: a client of the host that waits to be signalled.
    #[test]
    fn quit_signal_child() {
        let Ok(name) = std::env::var(CHILD) else { return };
        let end = Instant::now() + Duration::from_secs(10);
        let (client, _) = loop {
            if let Some(c) = Client::connect(&name, Duration::from_secs(1)).unwrap() {
                break c;
            }
            assert!(Instant::now() < end, "no host");
            std::thread::sleep(Duration::from_millis(20));
        };
        let told = client.clone();
        super::watch(Box::new(move || told.farewell(Duration::from_secs(1))));
        println!("quit-signal-child-ready");
        std::thread::sleep(Duration::from_secs(60));
    }

    /// Whether the host reopens the app after a client left this way with a session running.
    fn reopens(clean: bool) -> bool {
        let (mut watch, now) = (Watch::default(), Instant::now());
        watch.on(now, Event::ClientGone { clean, live: 1 });
        watch.on(now + Duration::from_secs(3), Event::Tick { live: 1 }).contains(&Action::Reopen)
    }

    #[test]
    fn a_signalled_quit_is_not_reopened_and_a_kill_is() {
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGKILL] {
            let (name, _host) = crate::host::tests::start_host(Duration::from_secs(30));
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", "platform::unix::quit_signal::tests::quit_signal_child", "--nocapture"])
                .env(CHILD, &name)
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
            // SAFETY: a signal to our own child.
            assert_eq!(unsafe { libc::kill(child.id() as libc::pid_t, sig) }, 0);
            let status = child.wait().unwrap();
            assert_eq!(status.signal(), Some(sig), "the process still ends by the signal");
            let clean = crate::host::tests::client_left_clean(&name);
            assert_eq!(clean, sig != libc::SIGKILL, "signal {sig}");
            assert_eq!(reopens(clean), sig == libc::SIGKILL, "signal {sig}");
        }
    }
}
