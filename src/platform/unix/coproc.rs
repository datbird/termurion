//! Unix coprocesses: `sh -c <command>` in its own process group, with piped stdin, stdout,
//! and stderr, bounded input backlog, and process-group teardown on stop or drop.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::coprocess::{Backlog, Stderr};

/// Chunks of coprocess output that may wait for the window; past this the reader waits,
/// so a coprocess that floods is held back by its own pipe.
const QUEUED_CHUNKS: usize = 16;
const READ_SIZE: usize = 1024;
const TERM_GRACE: Duration = Duration::from_millis(100);
const TERM_POLL: Duration = Duration::from_millis(5);
const STDERR_FLUSH_WAIT: Duration = Duration::from_millis(10);

/// A running coprocess.
pub struct Coprocess {
    pub command: String,
    /// Run Silent Coprocess: the session's output is not drawn while it runs.
    pub mute: bool,
    child: Option<Child>,
    pgid: Option<libc::pid_t>,
    pid: u32,
    input: Option<mpsc::Sender<Vec<u8>>>,
    consumed: Arc<AtomicUsize>,
    backlog: Backlog,
    output: Option<Receiver<Vec<u8>>>,
    /// A piece `finished` took while looking; `try_output` gives it first.
    held: Option<Vec<u8>>,
    stdout_done: Arc<AtomicBool>,
    stderr: Arc<Mutex<Stderr>>,
    stderr_done: Arc<(Mutex<bool>, Condvar)>,
    threads: Vec<JoinHandle<()>>,
}

fn spawn(command: &str, cwd: &std::path::Path) -> Result<Child, String> {
    let cwd = crate::localfs::LocalPath::judge(cwd).ok_or_else(|| crate::localfs::refused().to_string())?;
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    crate::localfs::set_cwd(&mut cmd, &cwd);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.process_group(0);
    super::pty::spawn_gated(|| cmd.spawn()).map_err(|e| format!("Failed to start coprocess: {e}"))
}

fn read_pipe<R: Read>(mut reader: R, mut each: impl FnMut(&[u8]) -> bool) {
    let mut buf = [0u8; READ_SIZE];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if !each(&buf[..n]) {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

fn write_all_eintr<W: Write>(writer: &mut W, mut buf: &[u8]) -> std::io::Result<()> {
    while !buf.is_empty() {
        match writer.write(buf) {
            Ok(0) => return Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

enum ExitCheck {
    Running,
    Exited,
    Lost,
}

/// Checks child exit with WNOWAIT so the child remains a zombie and its PGID cannot be reused before killpg.
fn child_exited(pid: libc::pid_t) -> ExitCheck {
    loop {
        // SAFETY: siginfo_t is zero-initialized and waitid writes to it on exit.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) };
        if r == 0 {
            return if info.si_signo != 0 { ExitCheck::Exited } else { ExitCheck::Running };
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return ExitCheck::Lost;
    }
}

impl Coprocess {
    /// Starts `command` in `cwd`. `notify` wakes the window when output comes or it ends.
    pub fn start(command: &str, mute: bool, cwd: &std::path::Path, notify: Arc<dyn Fn() + Send + Sync>) -> Result<Coprocess, String> {
        let mut child = spawn(command, cwd)?;
        let pid = child.id();
        let pgid = libc::pid_t::try_from(pid).ok().filter(|p| *p > 0);
        let Some(mut child_in) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Failed to open coprocess stdin".into());
        };
        let Some(child_out) = child.stdout.take() else {
            drop(child_in);
            let _ = child.kill();
            let _ = child.wait();
            return Err("Failed to open coprocess stdout".into());
        };
        let Some(child_err) = child.stderr.take() else {
            drop(child_in);
            drop(child_out);
            let _ = child.kill();
            let _ = child.wait();
            return Err("Failed to open coprocess stderr".into());
        };

        // stdin: a writer thread, so a coprocess that does not read never blocks the window.
        let consumed = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let taken = consumed.clone();
        let writer = std::thread::spawn(move || {
            for chunk in rx {
                if write_all_eintr(&mut child_in, &chunk).is_err() {
                    // The coprocess closed its stdin: later writes are dropped.
                    break;
                }
                taken.fetch_add(chunk.len(), Ordering::Relaxed);
            }
        });

        let (otx, orx): (SyncSender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::sync_channel(QUEUED_CHUNKS);
        let stdout_done = Arc::new(AtomicBool::new(false));
        let (n1, n2, flag) = (notify.clone(), notify, stdout_done.clone());
        let out_thread = std::thread::spawn(move || {
            read_pipe(child_out, |b| {
                let ok = otx.send(b.to_vec()).is_ok();
                n1();
                ok
            });
            // Drop sender before marking done so finished() sees Disconnected immediately.
            drop(otx);
            flag.store(true, Ordering::Release);
            n2();
        });

        let stderr = Arc::new(Mutex::new(Stderr::default()));
        let stderr_done = Arc::new((Mutex::new(false), Condvar::new()));
        let (keep, err_flag) = (stderr.clone(), stderr_done.clone());
        let err_thread = std::thread::spawn(move || {
            read_pipe(child_err, |b| {
                keep.lock().unwrap_or_else(|e| e.into_inner()).push(&String::from_utf8_lossy(b));
                true
            });
            let (lock, cv) = &*err_flag;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        });

        Ok(Coprocess {
            command: command.to_string(),
            mute,
            child: Some(child),
            pgid,
            pid,
            input: Some(tx),
            consumed,
            backlog: Backlog::default(),
            output: Some(orx),
            held: None,
            stdout_done,
            stderr,
            stderr_done,
            threads: vec![writer, out_thread, err_thread],
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Terminal output for the coprocess (raw, before parsing). Past the backlog cap it is
    /// dropped and counted in `dropped()`.
    pub fn write(&mut self, bytes: &[u8]) {
        self.backlog.sent(self.consumed.swap(0, Ordering::Relaxed));
        let Some(tx) = &self.input else { return };
        if self.backlog.admit(bytes.len()) && tx.send(bytes.to_vec()).is_err() {
            self.input = None;
        }
    }

    /// Bytes dropped because the coprocess did not read them.
    pub fn dropped(&self) -> usize {
        self.backlog.dropped
    }

    /// The next piece of coprocess output, if any.
    pub fn try_output(&mut self) -> Option<Vec<u8>> {
        if let Some(h) = self.held.take() {
            return Some(h);
        }
        self.output.as_ref()?.try_recv().ok()
    }

    /// Its stdout closed (it exited) and every piece was taken.
    pub fn finished(&mut self) -> bool {
        if self.held.is_some() || !self.stdout_done.load(Ordering::Acquire) {
            return false;
        }
        let Some(rx) = &self.output else {
            return true;
        };
        match rx.try_recv() {
            Ok(c) => {
                self.held = Some(c);
                false
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                // Keep self.child unreaped until stop()/Drop so the PGID stays pinned if a grandchild
                // still holds stderr open or outlives the shell leader.
                let (lock, cv) = &*self.stderr_done;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if !*guard {
                    let _ = cv.wait_timeout_while(guard, STDERR_FLUSH_WAIT, |done| !*done);
                }
                true
            }
        }
    }

    pub fn stderr(&self) -> String {
        self.stderr.lock().unwrap_or_else(|e| e.into_inner()).text().to_string()
    }

    /// Closes its input (end of file for the coprocess).
    pub fn close_input(&mut self) {
        self.input = None;
    }

    fn pipes_closed(&self) -> bool {
        self.stdout_done.load(Ordering::Acquire) && *self.stderr_done.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends the coprocess and every program in its process group, and reaps cleanly.
    pub fn stop(&mut self) {
        self.input = None;
        self.output = None;
        self.held = None;
        if let Some(mut child) = self.child.take() {
            let pid = self.pgid.unwrap_or_else(|| child.id() as libc::pid_t);
            let done = || !matches!(child_exited(pid), ExitCheck::Running) && self.pipes_closed();
            if let Some(pg) = self.pgid {
                // SAFETY: `child` has not been reaped yet, so `pg` is still its process group.
                unsafe { libc::kill(-pg, libc::SIGTERM) };
            } else {
                let _ = child.kill();
            }
            let deadline = Instant::now() + TERM_GRACE;
            while Instant::now() < deadline {
                if done() {
                    break;
                }
                std::thread::sleep(TERM_POLL);
            }
            if !done() {
                if let Some(pg) = self.pgid {
                    // SAFETY: `child` has still not been reaped, so `pg` is pinned.
                    unsafe { libc::kill(-pg, libc::SIGKILL) };
                } else {
                    let _ = child.kill();
                }
            }
            let _ = child.wait();
        }
        for handle in self.threads.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for Coprocess {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tmp::TempDir;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn wait_for(co: &mut Coprocess, secs: u64) -> Vec<u8> {
        let mut got = Vec::new();
        let end = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < end && !co.finished() {
            while let Some(c) = co.try_output() {
                got.extend(c);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        while let Some(c) = co.try_output() {
            got.extend(c);
        }
        got
    }

    fn pid_alive(pid: u32) -> bool {
        let Ok(p) = libc::pid_t::try_from(pid) else { return false };
        if p <= 0 {
            return false;
        }
        // SAFETY: kill(pid, 0) only probes whether the pid exists.
        unsafe { libc::kill(p, 0) == 0 }
    }

    fn pg_alive(pgid: u32) -> bool {
        let Ok(p) = libc::pid_t::try_from(pgid) else { return false };
        if p <= 0 {
            return false;
        }
        // SAFETY: kill(-pgid, 0) only probes whether any process remains in the group.
        unsafe { libc::kill(-p, 0) == 0 }
    }

    /// R-F9a: a killed grandchild is a zombie until whoever adopted it reaps it, and a zombie still
    /// answers `kill(-pgid, 0)`; under load that reaping lags. Waits for the group to empty.
    fn pg_gone(pgid: u32) -> bool {
        // Only the failure exit: a loaded host reaps late.
        let end = Instant::now() + Duration::from_secs(60);
        while pg_alive(pgid) {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// Kills what a failed test left in a process group: the children outlive every wait here.
    /// Only while the test is failing and the group is still there: after a pass the group is
    /// gone, and its number may by then name another test's (N3).
    struct GroupGuard(u32);

    impl Drop for GroupGuard {
        fn drop(&mut self) {
            if !std::thread::panicking() || !pg_alive(self.0) {
                return;
            }
            if let Ok(p) = libc::pid_t::try_from(self.0)
                && p > 0
            {
                // SAFETY: SIGKILL to the test's own coprocess group.
                unsafe { libc::kill(-p, libc::SIGKILL) };
            }
        }
    }

    /// I2: a grandchild that holds no pipe does not hold `stop` up, so only the group kill ends it.
    /// It sleeps far past `pg_gone`'s failure exit, so a missed kill fails the check.
    #[test]
    fn unix_coprocess_stop_kills_a_detached_grandchild() {
        let td = TempDir::new("coproc-detached");
        let mut co = Coprocess::start("(sleep 300 >/dev/null 2>&1 &)", false, td.path(), Arc::new(|| {})).unwrap();
        let pg = co.pid();
        let _guard = GroupGuard(pg);
        // The shell has exited once stdout closes; the grandchild is in the group by then.
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end && !co.finished() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(co.finished(), "stdout should finish once the shell exits");
        assert!(pg_alive(pg), "the grandchild should be running in group {pg}");
        co.stop();
        assert!(pg_gone(pg), "grandchild in process group {pg} still alive");
    }

    /// N3: a guard dropped by a test that passed kills nothing, so a group number reused by then
    /// (another test's coprocess) is left alone.
    #[test]
    fn a_guard_kills_nothing_after_a_pass() {
        use std::os::unix::process::CommandExt;
        let mut other = std::process::Command::new("sleep").arg("300").process_group(0).spawn().unwrap();
        let pg = other.id();
        drop(GroupGuard(pg));
        // A killed group shows within moments; this is long enough to see the kill.
        std::thread::sleep(Duration::from_millis(200));
        let alive = other.try_wait().unwrap().is_none();
        let _ = other.kill();
        let _ = other.wait();
        assert!(alive, "the guard killed group {pg} after a passing test");
    }

    #[test]
    fn unix_coprocess_stop_kills_grandchild_holding_pipes() {
        let td = TempDir::new("coproc-grandchild");

        // Case 1: shell exits immediately while grandchild holds stdout and stderr open. The
        // grandchild sleeps far past every wait below, so a missed kill fails them.
        let mut co = Coprocess::start("(sleep 300 &)", false, td.path(), Arc::new(|| {})).unwrap();
        let pg = co.pid();
        let _guard = GroupGuard(pg);
        std::thread::sleep(Duration::from_millis(150));
        let start = Instant::now();
        co.stop();
        // A stop that waited for the grandchild would take its 300 s.
        assert!(start.elapsed() < Duration::from_secs(20), "stop hung on grandchild: {:?}", start.elapsed());
        assert!(pg_gone(pg), "grandchild in process group {pg} still alive");

        // Case 2: shell closes stdout so finished() becomes true while grandchild still holds stderr.
        let mut co = Coprocess::start("(sleep 300 >/dev/null &)", false, td.path(), Arc::new(|| {})).unwrap();
        let pg = co.pid();
        let _guard2 = GroupGuard(pg);
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end && !co.finished() {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(co.finished(), "stdout should finish once shell closes it");
        let start = Instant::now();
        drop(co);
        assert!(start.elapsed() < Duration::from_secs(20), "drop hung on stderr-holding grandchild: {:?}", start.elapsed());
        assert!(pg_gone(pg), "stderr-holding grandchild in process group {pg} still alive");
    }

    #[test]
    fn unix_coprocess_round_trip() {
        let td = TempDir::new("coproc-rt");
        let notified = Arc::new(AtomicBool::new(false));
        let flag = notified.clone();
        let mut co = Coprocess::start("cat", false, td.path(), Arc::new(move || flag.store(true, Ordering::Release))).unwrap();
        assert!(co.pid() > 0);
        co.write(b"hello\n");
        std::thread::sleep(Duration::from_millis(100));
        co.close_input();
        let out = wait_for(&mut co, 10);
        assert_eq!(String::from_utf8_lossy(&out), "hello\n", "err: {:?}", co.stderr());
        assert!(co.finished());
        assert!(notified.load(Ordering::Acquire));
        assert_eq!(co.dropped(), 0);

        let mut e = Coprocess::start("echo oops 1>&2", false, td.path(), Arc::new(|| {})).unwrap();
        wait_for(&mut e, 10);
        assert!(e.finished());
        assert!(e.stderr().contains("oops"), "{:?}", e.stderr());
    }

    #[test]
    fn unix_coprocess_stop_kills_process_group() {
        let td = TempDir::new("coproc-stop");
        let mut co = Coprocess::start("sleep 300", false, td.path(), Arc::new(|| {})).unwrap();
        let root_pid = co.pid();
        let _guard = GroupGuard(root_pid);
        std::thread::sleep(Duration::from_millis(150));
        let desc_pids: Vec<u32> = crate::platform::proc::descendants_now(root_pid).unwrap_or_default().into_iter().map(|p| p.pid).collect();
        let start = Instant::now();
        co.stop();
        // A stop that waited for the sleep would take its 300 s.
        assert!(start.elapsed() < Duration::from_secs(30), "stop should finish promptly");
        let gone = |pid: u32| {
            let end = Instant::now() + Duration::from_secs(60);
            while pid_alive(pid) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            !pid_alive(pid)
        };
        assert!(gone(root_pid), "root process {root_pid} still alive");
        for p in desc_pids {
            assert!(gone(p), "descendant {p} still alive");
        }
    }

    #[test]
    fn unix_coprocess_refuses_non_local_cwd() {
        let err = Coprocess::start("cat", false, std::path::Path::new("//server/share/dir"), Arc::new(|| {})).err().unwrap();
        assert!(!err.is_empty());
    }
}
