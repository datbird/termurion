//! Process facts on Unix, from the kernel's process table (`proc_table`): the foreground job, the
//! tree under a shell, and signals.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use super::proc_table::{open, rows, rows_under};
use crate::jobwatch::{snapshot, Cache};
use crate::platform::Unsupported;
use crate::proctree::{self, Job, Proc};
use crate::toolbelt_tools::SignalWay;

pub use crate::jobwatch::JobWatch;

/// The job a shell shows: the deepest foreground program under it. None when the shell is gone.
pub fn foreground_job(pid: u32) -> Option<Job> {
    let procs = snapshot(&[pid], &mut Cache::default()).ok()?;
    proctree::display_job(&procs, pid)
}

/// The full path of the program `pid` runs.
pub fn process_image(pid: u32) -> Option<String> {
    open(pid).and_then(|o| o.image())
}

/// The ids of the processes started by `pid`.
pub fn children(pid: u32) -> Vec<u32> {
    rows_under(&[pid]).map(|all| all.into_iter().filter(|r| r.pid != r.ppid && r.ppid == pid).map(|r| r.pid).collect()).unwrap_or_default()
}

/// What a shell left running after it exited: every process still in its session, found by the
/// session id (a shell is its session's leader, so nothing it left reparents out of it).
pub fn orphans_of(dead: u32) -> Result<Vec<Proc>, String> {
    let sid = libc::pid_t::try_from(dead).map_err(|_| format!("process {dead} is not a valid id"))?;
    let mut out = Vec::new();
    for r in rows()? {
        if r.pid == dead {
            continue;
        }
        // SAFETY: getsid only reads the process table.
        if unsafe { libc::getsid(r.pid as libc::pid_t) } != sid {
            continue;
        }
        let Some(o) = open(r.pid) else { continue };
        out.push(Proc { pid: r.pid, ppid: r.ppid, name: r.name, created: o.created(), gui: false, cmdline: None, background: r.background });
    }
    Ok(out)
}

/// The names of those of `set` ((pid, start time)) that still run: a reused pid has another
/// start time and is not counted.
pub fn still_running(set: &[(u32, u64)]) -> Vec<String> {
    let Ok(all) = rows() else { return Vec::new() };
    set.iter()
        .filter_map(|(pid, made)| {
            let name = &all.iter().find(|r| r.pid == *pid)?.name;
            (open(*pid)?.created() == *made).then(|| name.clone())
        })
        .collect()
}

/// A pid as the kernel's signed one; 0 and the out-of-range are refused (kill(0) would signal our
/// own group).
fn kernel_pid(pid: u32) -> Result<libc::pid_t, String> {
    libc::pid_t::try_from(pid).ok().filter(|p| *p > 0).ok_or_else(|| format!("process {pid} is not a valid id"))
}

fn os_err(what: &str) -> String {
    format!("{what} failed: {}", std::io::Error::last_os_error())
}

/// Ctrl+C (SIGINT) or Ctrl+Break (SIGQUIT) to the foreground group of the pty `pid` runs on,
/// from its own thread. Only for a pty this process holds (a local pane): a hosted pane's goes
/// through termurion-host. Not at all once `stop` is set (a pane paused for Undo Close).
pub fn console_event(pid: u32, ctrl_break: bool, stop: Arc<AtomicBool>) -> JoinHandle<Result<(), String>> {
    std::thread::spawn(move || {
        if stop.load(Ordering::Acquire) {
            return Err("the console is paused".to_string());
        }
        let group = super::pty::foreground_group(pid).ok_or_else(|| format!("no pty for process {pid}"))?;
        let sig = if ctrl_break { libc::SIGQUIT } else { libc::SIGINT };
        // SAFETY: killpg with a group the pty reported.
        if unsafe { libc::killpg(group, sig) } < 0 { Err(os_err("killpg")) } else { Ok(()) }
    })
}

/// The Jobs tool's signal, sent or on its way (Windows' shape).
pub enum Sent {
    Done,
    /// A console event sent from its own thread; its result.
    Later(JoinHandle<Result<(), String>>),
}

/// Every process under a shell now (the close prompt's list).
pub fn descendants_now(shell: u32) -> Result<Vec<Proc>, String> {
    let procs = snapshot(&[shell], &mut Cache::default())?;
    Ok(proctree::descendants(&procs, shell).into_iter().cloned().collect())
}

/// Whether a live `ssh` or `it2ssh` client runs at or under `pid`.
pub fn has_ssh_client(pid: u32) -> bool {
    crate::jobwatch::has_ssh_client(pid)
}

/// Whether the process `pid` still runs and is the one started at `created` (a reused pid is
/// another process).
pub fn process_alive(pid: u32, created: u64) -> bool {
    open(pid).is_some_and(|o| o.created() == created)
}

fn ended(pid: u32) -> String {
    format!("process {pid} has already ended")
}

/// The start-time check, then a plain kill (macOS has no handle to a process; the gap is one syscall).
fn check_then_kill(pid: u32, target: libc::pid_t, created: Option<u64>, sig: libc::c_int) -> Result<(), String> {
    let o = open(pid).ok_or_else(|| ended(pid))?;
    if created.is_some_and(|c| o.created() != c) {
        return Err(ended(pid));
    }
    // SAFETY: a plain kill of a checked pid.
    if unsafe { libc::kill(target, sig) } < 0 { Err(os_err("kill")) } else { Ok(()) }
}

/// Linux: a pidfd pins the process, so a pid reused after the check can never get the signal.
/// Kernels before 5.3 have no pidfd, and some container seccomp profiles answer EPERM (pidfd_open
/// itself never checks permission); both take the plain path.
#[cfg(target_os = "linux")]
fn send_checked(pid: u32, target: libc::pid_t, created: Option<u64>, sig: libc::c_int) -> Result<(), String> {
    // SAFETY: pidfd_open takes a pid and flags and returns a descriptor we own.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, target, 0) };
    if fd < 0 {
        return match std::io::Error::last_os_error().raw_os_error() {
            Some(libc::ENOSYS | libc::EPERM) => check_then_kill(pid, target, created, sig),
            Some(libc::ESRCH) => Err(ended(pid)),
            _ => Err(os_err("pidfd_open")),
        };
    }
    let fd = fd as libc::c_int;
    let checked = open(pid).ok_or_else(|| ended(pid)).and_then(|o| if created.is_some_and(|c| o.created() != c) { Err(ended(pid)) } else { Ok(()) });
    let sent = checked.and_then(|()| {
        // SAFETY: the fd is ours; no siginfo, no flags.
        if unsafe { libc::syscall(libc::SYS_pidfd_send_signal, fd, sig, std::ptr::null::<libc::c_void>(), 0) } < 0 { Err(os_err("pidfd_send_signal")) } else { Ok(()) }
    });
    // SAFETY: closing the descriptor opened above.
    unsafe { libc::close(fd) };
    sent
}

#[cfg(not(target_os = "linux"))]
fn send_checked(pid: u32, target: libc::pid_t, created: Option<u64>, sig: libc::c_int) -> Result<(), String> {
    check_then_kill(pid, target, created, sig)
}

/// Sends one of the Jobs tool's signals to `pid`, only to the process started at `created` when
/// given (a pid the tree showed may have been reused since). `CtrlC` is SIGINT and `CtrlBreak`
/// SIGQUIT to the process itself; `Terminate(code)` is signal `code - 128`. `stop` matters only to
/// `console_event`.
pub fn signal_process(pid: u32, created: Option<u64>, way: SignalWay, _stop: Arc<AtomicBool>) -> Result<Sent, String> {
    let target = kernel_pid(pid)?;
    let sig = match way {
        SignalWay::CtrlC => libc::SIGINT,
        SignalWay::CtrlBreak => libc::SIGQUIT,
        SignalWay::Terminate(code) => code.checked_sub(128).filter(|n| (1..=64).contains(n)).map(|n| n as libc::c_int).ok_or_else(|| format!("{code} is not a signal exit code"))?,
    };
    send_checked(pid, target, created, sig)?;
    Ok(Sent::Done)
}

/// Starts a program detached from this process: no stdio, a session of its own (so a closed
/// terminal or a killed Termurion does not take it along). Only the session host needs it. A thread
/// waits on the child so it never lingers as a zombie while Termurion runs.
pub fn start_detached(exe: &std::path::Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(suite) = crate::suite::active() {
        cmd.env(crate::suite::ENV_VAR, suite);
    }
    // It lives on after Termurion: never keep the folder Termurion started in (a removable mount) busy.
    cmd.current_dir("/");
    // SAFETY: setsid is async-signal-safe and touches nothing of ours.
    unsafe {
        cmd.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    // Under the spawn gate, so a descriptor another thread has just made is never inherited.
    let child = {
        let _gate = super::pty::spawn_gate();
        cmd.spawn()
    };
    let mut child = child.map_err(|e| format!("{}: {e}", exe.display()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Waits up to 30 seconds for the process `pid` to end; at once when it is not there.
pub fn wait_for_pid(pid: u32) {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return };
    let end = std::time::Instant::now() + std::time::Duration::from_secs(30);
    // Signal 0 only asks whether the process exists (ESRCH: gone; EPERM: there, not ours).
    while unsafe { libc::kill(pid, 0) } == 0 && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The debug output of a Unix program is its stderr.
pub fn debug_line(text: &str) {
    // Some callers end the line themselves.
    eprintln!("{}", text.trim_end_matches('\n'));
}

/// The exit code a stopped script reports (`STATUS_CONTROL_C_EXIT`, matching `script_launch::exit_text`).
pub const KILLED_CODE: u32 = 0xC000_013A;

const SCRIPT_LOST: u32 = u32::MAX;
const SCRIPT_QUEUED_CHUNKS: usize = 16;
const SCRIPT_CHUNK: usize = 8192;
const KILL_GRACE: std::time::Duration = std::time::Duration::from_millis(100);
const KILL_POLL: std::time::Duration = std::time::Duration::from_millis(25);

enum ScriptMsg {
    Output(Vec<u8>),
    Exit(u32),
}

enum LeaderWait {
    Running,
    Exited(u32),
    Lost,
}

/// Checks or waits on `pid` with `WNOWAIT` so the zombie stays unreaped and its PGID cannot be
/// reused before `kill(-pgid, ...)`.
fn wait_leader_nowait(pid: libc::pid_t, flags: libc::c_int) -> LeaderWait {
    loop {
        // SAFETY: `siginfo_t` is zero-initialized and populated by `waitid` on success.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        let r = unsafe { libc::waitid(libc::P_PID, pid as libc::id_t, &mut info, flags) };
        if r == 0 {
            if info.si_signo == 0 {
                return LeaderWait::Running;
            }
            let code = if info.si_code == libc::CLD_EXITED {
                // SAFETY: `si_status()` is valid when `si_code == CLD_EXITED`.
                unsafe { info.si_status() as u32 }
            } else {
                KILLED_CODE
            };
            return LeaderWait::Exited(code);
        }
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return LeaderWait::Lost;
    }
}

struct KillJobInner {
    pgid: libc::pid_t,
    /// Unreaped leader `Child`; kept alive until `wait_reap` / `Drop` so `pgid` stays pinned.
    child: std::sync::Mutex<Option<std::process::Child>>,
}

/// Process group owned by a launched script or provisioning step; tears down the group on
/// `terminate` or `Drop` and always reaps its leader process.
pub(crate) struct KillJob {
    inner: Arc<KillJobInner>,
}

impl KillJob {
    pub(crate) fn from_child(pgid: libc::pid_t, child: std::process::Child) -> KillJob {
        KillJob { inner: Arc::new(KillJobInner { pgid, child: std::sync::Mutex::new(Some(child)) }) }
    }

    /// Checks whether the leader exited without reaping it (keeps PGID pinned).
    pub(crate) fn try_wait_leader(&self) -> Option<u32> {
        let guard = self.inner.child.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            return Some(SCRIPT_LOST);
        }
        match wait_leader_nowait(self.inner.pgid, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) {
            LeaderWait::Running => None,
            LeaderWait::Exited(code) => Some(code),
            LeaderWait::Lost => Some(SCRIPT_LOST),
        }
    }

    /// Reaps the leader process once it is done (after `terminate`).
    pub(crate) fn wait_reap(&mut self) -> Option<std::process::ExitStatus> {
        let child = self.inner.child.lock().unwrap_or_else(|e| e.into_inner()).take()?;
        let mut child = child;
        child.wait().ok()
    }

    /// Checks whether any process in the job's PGID is still alive while holding `guard`.
    /// When `scan_on_running` is false and the leader itself is running, returns 1 immediately
    /// without scanning the full process table.
    fn group_active_locked(&self, guard: &Option<std::process::Child>, scan_on_running: bool) -> u32 {
        if guard.is_none() {
            return 0;
        }
        let pg = self.inner.pgid;
        let leader_running = matches!(wait_leader_nowait(pg, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT), LeaderWait::Running);
        if leader_running && !scan_on_running {
            return 1;
        }
        let Ok(all) = rows() else { return u32::MAX };
        let mut count = 0u32;
        for r in all {
            if !leader_running && r.pid == pg as u32 {
                continue;
            }
            let Ok(pid) = libc::pid_t::try_from(r.pid) else { continue };
            // SAFETY: `guard` holds the unreaped leader `Child`, so `pg` cannot be reused;
            // `getpgid` only reads process group metadata for `pid`.
            if unsafe { libc::getpgid(pid) } == pg {
                count = count.saturating_add(1);
            }
        }
        count
    }

    /// Ends every process in the job's process group (`SIGTERM`, brief grace, then `SIGKILL`).
    pub(crate) fn terminate(&self) {
        self.terminate_with(KILLED_CODE);
    }

    /// Ends every process in the job's process group (`SIGTERM`, brief grace, then `SIGKILL`).
    pub(crate) fn terminate_with(&self, _code: u32) {
        let pg = self.inner.pgid;
        {
            let guard = self.inner.child.lock().unwrap_or_else(|e| e.into_inner());
            if self.group_active_locked(&guard, false) == 0 {
                return;
            }
            // SAFETY: `guard` holds the unreaped leader `Child`, so `pg` cannot be reused.
            unsafe { libc::kill(-pg, libc::SIGTERM) };
        }
        let deadline = std::time::Instant::now() + KILL_GRACE;
        while std::time::Instant::now() < deadline {
            {
                let guard = self.inner.child.lock().unwrap_or_else(|e| e.into_inner());
                if self.group_active_locked(&guard, false) == 0 {
                    return;
                }
            }
            std::thread::sleep(KILL_POLL);
        }
        {
            let guard = self.inner.child.lock().unwrap_or_else(|e| e.into_inner());
            if self.group_active_locked(&guard, false) == 0 {
                return;
            }
            // SAFETY: `guard` holds the unreaped leader `Child`, so `pg` cannot be reused.
            unsafe { libc::kill(-pg, libc::SIGKILL) };
        }
        let post = std::time::Instant::now() + std::time::Duration::from_millis(50);
        while std::time::Instant::now() < post {
            {
                let guard = self.inner.child.lock().unwrap_or_else(|e| e.into_inner());
                if self.group_active_locked(&guard, false) == 0 {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// How many live processes belong to this process group; `u32::MAX` if the process table
    /// cannot be read.
    pub(crate) fn active_processes(&self) -> u32 {
        let guard = self.inner.child.lock().unwrap_or_else(|e| e.into_inner());
        self.group_active_locked(&guard, true)
    }
}

impl Drop for KillJob {
    fn drop(&mut self) {
        self.terminate();
        let _ = self.wait_reap();
    }
}

/// A launched script's process: stdin null, combined stdout+stderr pipe, bounded output queue,
/// and process-group teardown via `KillJob`.
pub struct ScriptProcess {
    pid: u32,
    job: Option<KillJob>,
    rx: std::sync::mpsc::Receiver<ScriptMsg>,
    stash: std::collections::VecDeque<Vec<u8>>,
    exit: Option<u32>,
    woken: Arc<AtomicBool>,
    stopped: Arc<AtomicBool>,
    reader: Option<JoinHandle<()>>,
    notify: crate::platform::pty::Notify,
    pub decoder: crate::script_launch::Decoder,
    pub cookie: String,
}

impl ScriptProcess {
    pub fn start(program: &std::path::Path, args: &[String], env: &[(String, String)], cwd: Option<&std::path::Path>, notify: crate::platform::pty::Notify) -> Result<ScriptProcess, String> {
        use std::io::Read;
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let (mut reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
        let err_writer = writer.try_clone().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(program);
        cmd.args(args)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(err_writer)
            .process_group(0);
        if let Some(dir) = cwd {
            let dir = crate::localfs::LocalPath::judge(dir).ok_or_else(|| crate::localfs::refused().to_string())?;
            crate::localfs::set_cwd(&mut cmd, &dir);
        }
        let spawned = super::pty::spawn_gated(|| cmd.spawn());
        drop(cmd);
        let mut child = spawned.map_err(|e| e.to_string())?;
        let pid = child.id();
        let pgid = match kernel_pid(pid) {
            Ok(p) => p,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let job = KillJob::from_child(pgid, child);
        let (tx, rx) = std::sync::mpsc::sync_channel(SCRIPT_QUEUED_CHUNKS);
        let woken = Arc::new(AtomicBool::new(false));
        let stopped = Arc::new(AtomicBool::new(false));
        let (reader_woken, reader_stopped, reader_notify) = (woken.clone(), stopped.clone(), notify.clone());
        let reader_handle = std::thread::spawn(move || {
            let mut buf = vec![0u8; SCRIPT_CHUNK];
            let mut send_err = false;
            loop {
                if reader_stopped.load(Ordering::Acquire) {
                    break;
                }
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if tx.send(ScriptMsg::Output(buf[..n].to_vec())).is_err() {
                            send_err = true;
                            break;
                        }
                        if !reader_woken.swap(true, Ordering::AcqRel) {
                            reader_notify();
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let code = if send_err || reader_stopped.load(Ordering::Acquire) {
                SCRIPT_LOST
            } else {
                match wait_leader_nowait(pgid, libc::WEXITED | libc::WNOWAIT) {
                    LeaderWait::Exited(c) => c,
                    LeaderWait::Running | LeaderWait::Lost => SCRIPT_LOST,
                }
            };
            let _ = tx.send(ScriptMsg::Exit(code));
            reader_notify();
        });
        Ok(ScriptProcess {
            pid,
            job: Some(job),
            rx,
            stash: std::collections::VecDeque::new(),
            exit: None,
            woken,
            stopped,
            reader: Some(reader_handle),
            notify,
            decoder: Default::default(),
            cookie: String::new(),
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    fn receive(&mut self) -> Option<Vec<u8>> {
        if self.exit.is_some() {
            return None;
        }
        match self.rx.try_recv() {
            Ok(ScriptMsg::Output(b)) => Some(b),
            Ok(ScriptMsg::Exit(code)) => {
                self.exit = Some(code);
                None
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.exit = Some(SCRIPT_LOST);
                None
            }
        }
    }

    pub fn take_output(&mut self, cap: usize) -> Vec<u8> {
        self.woken.store(false, Ordering::Release);
        let mut out = Vec::new();
        while out.len() < cap {
            match self.stash.pop_front().or_else(|| self.receive()) {
                Some(b) => out.extend(b),
                None => return out,
            }
        }
        (self.notify)();
        out
    }

    pub fn exit_code(&mut self) -> Option<u32> {
        if self.stash.is_empty()
            && let Some(b) = self.receive()
        {
            self.stash.push_back(b);
        }
        if self.stash.is_empty() { self.exit } else { None }
    }

    pub fn terminate(&mut self) {
        if let Some(job) = &self.job {
            job.terminate_with(KILLED_CODE);
        }
    }

    pub fn active_processes(&self) -> u32 {
        self.job.as_ref().map_or(0, KillJob::active_processes)
    }

    pub(crate) fn into_job(mut self) -> KillJob {
        self.stopped.store(true, Ordering::Release);
        let (_, dummy_rx) = std::sync::mpsc::sync_channel(0);
        drop(std::mem::replace(&mut self.rx, dummy_rx));
        if self.exit.is_some()
            && let Some(h) = self.reader.take()
        {
            let _ = h.join();
        }
        self.job.take().expect("KillJob present until into_job or drop")
    }
}

impl Drop for ScriptProcess {
    fn drop(&mut self) {
        let Some(job) = self.job.take() else { return };
        self.stopped.store(true, Ordering::Release);
        let (_, dummy_rx) = std::sync::mpsc::sync_channel(0);
        drop(std::mem::replace(&mut self.rx, dummy_rx));
        job.terminate();
        if let Some(h) = self.reader.take() {
            let _ = h.join();
        }
        drop(job);
    }
}

/// Standard Unix bin directories searched after `PATH` when resolving a bare password manager CLI name.
const STANDARD_BIN_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"];

fn is_executable(p: &crate::localfs::LocalPath) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.path().as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is NUL-terminated and `p` passed the local path judge.
    unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
}

/// Resolves `program` to an absolute local path: an explicit path must already be absolute and
/// pass `localfs`; a bare name searches absolute local entries in `path` then `extra_dirs` for an
/// executable regular file (skipping empty, relative, UNC, and network entries).
pub(crate) fn resolve_in(program: &str, path: &std::ffi::OsStr, extra_dirs: &[&str]) -> Result<String, String> {
    let not_found = || format!("{program} was not found");
    if program.is_empty() {
        return Err(not_found());
    }
    if program.contains('/') {
        let p = std::path::Path::new(program);
        return if p.is_absolute() && crate::localfs::LocalPath::judge(p).is_some() {
            Ok(program.to_string())
        } else {
            Err(not_found())
        };
    }
    for dir in std::env::split_paths(path).chain(extra_dirs.iter().map(std::path::PathBuf::from)) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() || crate::remote_prefs::is_unc(&dir.to_string_lossy()) {
            continue;
        }
        let candidate = dir.join(program);
        let Some(judged) = crate::localfs::LocalPath::judge(&candidate) else {
            continue;
        };
        if crate::localfs::is_file(&judged) && is_executable(&judged) {
            return Ok(judged.path().to_string_lossy().into_owned());
        }
    }
    Err(not_found())
}

/// Runs a password manager CLI (`op`, `lpass`, `bw`, `keepassxc-cli`, `keeper`) in its own
/// process group with piped stdio, interactive stderr monitoring, and process-group termination on
/// timeout or cancel.
#[derive(Default)]
pub struct ProcessRunner;

impl ProcessRunner {
    pub fn new() -> ProcessRunner {
        ProcessRunner
    }
}

impl crate::pwm_run::Runner for ProcessRunner {
    fn run(&mut self, r: crate::pwm_run::Request) -> Result<crate::pwm_run::Output, String> {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let start = std::time::Instant::now();
        let path_from_req = r.env.iter().rev().find(|(k, _)| k == "PATH").map(|(_, v)| std::ffi::OsString::from(v.expose()));
        let path = path_from_req.unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default());
        let program = resolve_in(&r.program, &path, STANDARD_BIN_DIRS)?;

        let mut cmd = Command::new(program);
        cmd.args(&r.args);
        cmd.stdin(if r.stdin.is_some() || r.interactive.is_some() { Stdio::piped() } else { Stdio::null() });
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        for (k, v) in &r.env {
            cmd.env(k, v.expose());
        }
        cmd.process_group(0);

        let child = super::pty::spawn_gated(|| cmd.spawn()).map_err(|e| format!("{} could not start: {e}", r.program))?;
        crate::pwm_run::run_spawned(
            child,
            r.stdin,
            r.timeout,
            r.interactive,
            start,
            |c| libc::pid_t::try_from(c.id()).ok().filter(|p| *p > 0),
            |pgid, c| {
                if let Some(pgid) = pgid {
                    // SAFETY: `pgid` is the child's own process group (`process_group(0)`), and
                    // the child has not been reaped yet so its pid/pgid cannot be reused.
                    unsafe { libc::kill(-*pgid, libc::SIGKILL) };
                }
                let _ = c.kill();
                let _ = c.wait();
            },
        )
    }
}

/// `/bin/sh -c <line>` with the login shell's PATH, as iTerm2 runs a command
/// (`iTermBackgroundCommandRunner.m`): an app started from the Dock or a launcher has a short one.
/// The values in a line were quoted by `semantic::build_cmd_line`.
pub fn command_for_line(line: &str) -> Result<std::process::Command, Unsupported> {
    let env = crate::pwm_shell_env::ShellEnvironment::shared();
    let path = env.cached();
    env.prefetch();
    Ok(sh_command(line, path))
}

/// `path` None (not read yet, or the shell could not be run) keeps the app's own PATH.
fn sh_command(line: &str, path: Option<String>) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg(line).stdin(std::process::Stdio::null()).process_group(0);
    if let Some(path) = path {
        cmd.env("PATH", path);
    }
    cmd
}

/// Reads the login shell's PATH ahead of the first command. Never waits.
pub fn prefetch_command_path() {
    crate::pwm_shell_env::ShellEnvironment::shared().prefetch();
}

/// Whether a command started now gets the login shell's PATH: it was read, or given up on.
/// iTerm2 holds a command until then. Never waits.
pub fn command_path_settled() -> bool {
    let env = crate::pwm_shell_env::ShellEnvironment::shared();
    env.prefetch();
    env.settled()
}

/// Waits (off the main thread) until `command_path_settled`, at most the shell timeout.
pub fn wait_for_command_path() {
    crate::pwm_shell_env::ShellEnvironment::shared().path();
}

/// The command line a new window runs `line` with.
pub fn window_command_line(line: &str) -> String {
    format!("/bin/sh -c {}", crate::codecierge::sh_quote(line))
}

/// Waits for a started command on its own thread, so it leaves no zombie.
pub fn reap(mut child: std::process::Child) {
    std::thread::spawn(move || {
        let _ = child.wait();
    });
}

pub const COMMAND_REFUSED: &str = "Termurion did not run this command: a value in it holds a control character, or it sits in a part of the command where it cannot be quoted safely.";

/// A child never opens a console window on Unix.
pub fn hide_console(_cmd: &mut std::process::Command) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::pty::{spawn, PtyApi};
    use std::time::{Duration, Instant};

    #[test]
    fn command_for_line_uses_the_login_shell_path() {
        let mut c = sh_command("printf '%s' \"$PATH\"", Some("/opt/x/bin:/usr/bin".into()));
        assert_eq!(c.get_program().to_str(), Some("/bin/sh"));
        assert_eq!(c.get_args().collect::<Vec<_>>(), ["-c", "printf '%s' \"$PATH\""]);
        assert_eq!(c.stdout(std::process::Stdio::piped()).output().unwrap().stdout, b"/opt/x/bin:/usr/bin");
        assert!(sh_command("true", None).get_envs().next().is_none(), "the app's own PATH");
        assert_eq!(crate::posix_words::split(&window_command_line("echo 'a b'")).unwrap(), ["/bin/sh", "-c", "echo 'a b'"]);
    }
    const SH_I: &str = "env PS1=> ENV= /bin/sh -i";

    fn running() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    /// Polls `f` for up to 3 seconds.
    fn within_3s(mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        f()
    }

    /// The job's title is argv0, so a shell reads "sh" even where the kernel's name is "bash".
    fn job_is(pid: u32, name: &str) -> bool {
        foreground_job(pid).is_some_and(|j| j.title == name)
    }

    #[test]
    fn the_foreground_job_follows_the_pty() {
        let p = spawn(&PtyApi, SH_I, 80, 24).unwrap();
        p.read_until(b">", Duration::from_secs(5)).unwrap_or_else(|got| panic!("{:?}", String::from_utf8_lossy(&got)));
        let pid = p.pid();
        assert!(job_is(pid, "sh"), "an idle shell is its own job");
        p.write(b"sleep 5\n").unwrap();
        assert!(within_3s(|| job_is(pid, "sleep")), "{:?}", foreground_job(pid));
        let job = foreground_job(pid).unwrap();
        assert_eq!(job.cmdline, "sleep 5");
        console_event(pid, false, running()).join().unwrap().unwrap();
        assert!(within_3s(|| job_is(pid, "sh")), "Ctrl+C ended the sleep: {:?}", foreground_job(pid));
        // A background job is in the process list but never the job.
        p.write(b"sleep 30 &\n").unwrap();
        let seen = || rows().unwrap().into_iter().any(|r| r.name == "sleep" && r.ppid == pid && r.background);
        assert!(within_3s(seen), "the background sleep is listed as background");
        assert!(job_is(pid, "sh"), "{:?}", foreground_job(pid));
        assert_eq!(descendants_now(pid).unwrap().len(), 1, "the close prompt still sees it");
        for c in descendants_now(pid).unwrap() {
            let _ = signal_process(c.pid, Some(c.created), SignalWay::Terminate(137), running());
        }
    }

    #[test]
    fn a_console_event_needs_a_pty_we_hold() {
        let e = console_event(1, false, running()).join().unwrap().unwrap_err();
        assert!(e.contains("no pty"), "{e}");
        let p = spawn(&PtyApi, SH_I, 80, 24).unwrap();
        p.read_until(b">", Duration::from_secs(5)).unwrap();
        let paused = Arc::new(AtomicBool::new(true));
        assert_eq!(console_event(p.pid(), false, paused).join().unwrap(), Err("the console is paused".to_string()));
    }

    #[test]
    fn signal_process_checks_the_creation_time() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let pid = child.id();
        let made = open(pid).unwrap().created();
        assert!(process_alive(pid, made));
        assert!(signal_process(pid, Some(made.wrapping_add(1)), SignalWay::Terminate(137), running()).is_err());
        assert!(child.try_wait().unwrap().is_none(), "the child lives");
        assert!(signal_process(0, None, SignalWay::CtrlC, running()).is_err(), "pid 0 would signal our own group");
        assert!(signal_process(pid, None, SignalWay::Terminate(5), running()).is_err(), "not a signal exit code");
        assert!(matches!(signal_process(pid, Some(made), SignalWay::Terminate(137), running()), Ok(Sent::Done)));
        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(9), "KILL is 128 + 9");
        assert!(!process_alive(pid, made));
        assert!(signal_process(pid, Some(made), SignalWay::CtrlC, running()).is_err(), "an ended process");
    }

    #[test]
    fn ctrl_c_and_break_are_int_and_quit() {
        use std::os::unix::process::ExitStatusExt;
        for (way, sig) in [(SignalWay::CtrlC, libc::SIGINT), (SignalWay::CtrlBreak, libc::SIGQUIT)] {
            let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
            assert!(matches!(signal_process(child.id(), None, way, running()), Ok(Sent::Done)));
            assert_eq!(child.wait().unwrap().signal(), Some(sig));
        }
    }

    #[test]
    fn our_own_tree_is_listed() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let me = std::process::id();
        assert!(children(me).contains(&child.id()));
        assert!(process_image(child.id()).is_some_and(|i| i.ends_with("sleep")));
        assert_eq!(crate::platform::proc::process_name(child.id()).as_deref(), Some("sleep"));
        let made = open(child.id()).unwrap().created();
        assert_eq!(still_running(&[(child.id(), made), (child.id(), made + 1)]), vec!["sleep".to_string()]);
        let _ = child.kill();
        let _ = child.wait();
        assert!(still_running(&[(child.id(), made)]).is_empty());
        assert!(orphans_of(4_000_000).unwrap().is_empty());
    }

    #[test]
    fn a_job_watch_reports_a_change() {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let w = JobWatch::start(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        }));
        let p = spawn(&PtyApi, SH_I, 80, 24).unwrap();
        p.read_until(b">", Duration::from_secs(5)).unwrap();
        let pid = p.pid();
        w.watch(pid);
        let named = |n: &str| w.job(pid).job.is_some_and(|j| j.title == n);
        assert!(within_3s(|| named("sh")), "{:?}", w.job(pid));
        let before = hits.load(Ordering::Relaxed);
        p.write(b"sleep 5\n").unwrap();
        assert!(within_3s(|| named("sleep")), "{:?}", w.job(pid));
        assert!(hits.load(Ordering::Relaxed) > before, "the window was told");
        assert_eq!(w.job(pid).ancestors, vec!["sleep"]);
        assert_eq!(w.error(), None);
        w.forget(pid);
        console_event(pid, false, running()).join().unwrap().unwrap();
    }

    #[test]
    fn pwm_run_resolve_skips_relative_non_exec_and_network_paths() {
        use std::os::unix::fs::PermissionsExt;
        let td = crate::test_tmp::TempDir::new("unix-pwm-resolve");
        let dir = td.to_path_buf();
        let noexec_dir = dir.join("noexec");
        let exec_dir = dir.join("exec");
        std::fs::create_dir_all(&noexec_dir).unwrap();
        std::fs::create_dir_all(&exec_dir).unwrap();
        let tool = format!("termurion-pwm-test-{}", std::process::id());
        let non_exec = noexec_dir.join(&tool);
        let exec = exec_dir.join(&tool);
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        std::fs::write(&exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();

        let path = format!(":.:rel://host/share:{}:{}", noexec_dir.display(), exec_dir.display());
        let found = resolve_in(&tool, std::ffi::OsStr::new(&path), &[]).unwrap();
        assert_eq!(found, exec.to_string_lossy());

        assert!(resolve_in("", std::ffi::OsStr::new(&path), &[]).is_err());
        assert!(resolve_in("rel/tool", std::ffi::OsStr::new(""), &[]).is_err());
        assert!(resolve_in("//host/share/op", std::ffi::OsStr::new(""), &[]).is_err());
        if cfg!(target_os = "macos") {
            assert!(resolve_in("/net/evil.example/op", std::ffi::OsStr::new(""), &[]).is_err());
        }
        let sh = resolve_in("sh", std::ffi::OsStr::new(""), STANDARD_BIN_DIRS).unwrap();
        assert!(sh.ends_with("/sh"), "{sh}");
    }

    fn run_script_out(p: &mut ScriptProcess, limit: Duration) -> (String, Option<u32>) {
        let deadline = Instant::now() + limit;
        let mut out = Vec::new();
        loop {
            out.extend(p.take_output(usize::MAX));
            if let Some(code) = p.exit_code() {
                return (String::from_utf8_lossy(&out).into_owned(), Some(code));
            }
            if Instant::now() > deadline {
                return (String::from_utf8_lossy(&out).into_owned(), None);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn script_process_runs_and_ends_process_group() {
        let quiet: crate::platform::pty::Notify = Arc::new(|| {});
        let mut p = ScriptProcess::start(std::path::Path::new("/bin/sh"), &["-c".into(), "echo out; echo err 1>&2; exit 3".into()], &[], None, quiet.clone()).unwrap();
        assert_ne!(p.pid(), 0);
        let (out, code) = run_script_out(&mut p, Duration::from_secs(10));
        assert!(out.contains("out") && out.contains("err"), "{out:?}");
        assert_eq!(code, Some(3));

        // Terminate kills leader and background grandchild in the same process group.
        let mut p = ScriptProcess::start(std::path::Path::new("/bin/sh"), &["-c".into(), "sleep 30 & sleep 30".into()], &[], None, quiet.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while p.active_processes() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(p.active_processes() >= 2, "sh and children: {}", p.active_processes());
        p.terminate();
        let (_, code) = run_script_out(&mut p, Duration::from_secs(5));
        assert_eq!(code, Some(KILLED_CODE));
        assert_eq!(crate::script_launch::exit_text(KILLED_CODE).as_deref(), Some(crate::script_launch::KILLED));
        assert_eq!(p.active_processes(), 0);

        // Piece-by-piece output with cap triggers extra wakeups.
        let woke = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = woke.clone();
        let mut p = ScriptProcess::start(
            std::path::Path::new("/bin/sh"),
            &["-c".into(), "i=0; while [ $i -lt 400 ]; do printf '0123456789012345678901234567890123456789\\n'; i=$((i+1)); done".into()],
            &[],
            None,
            Arc::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut total = 0;
        let mut pieces = 0;
        while p.exit_code().is_none() && Instant::now() < deadline {
            let piece = p.take_output(100);
            assert!(piece.len() < 100 + SCRIPT_CHUNK, "{}", piece.len());
            total += piece.len();
            pieces += usize::from(!piece.is_empty());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(p.exit_code(), Some(0));
        assert!(total >= 400 * 40 && pieces > 1, "{total} bytes in {pieces} pieces");
        assert!(woke.load(Ordering::SeqCst) >= 1);

        // env_clear passes only explicit env.
        let mut p = ScriptProcess::start(
            std::path::Path::new("/bin/sh"),
            &["-c".into(), "printf '%s' \"$TERMURION_T\"".into()],
            &[("TERMURION_T".into(), "yes".into())],
            None,
            quiet.clone(),
        )
        .unwrap();
        let (out, code) = run_script_out(&mut p, Duration::from_secs(10));
        assert_eq!((out.as_str(), code), ("yes", Some(0)));

        // Hostile network cwd is refused by localfs judge.
        let err = ScriptProcess::start(std::path::Path::new("/bin/sh"), &["-c".into(), "pwd".into()], &[], Some(std::path::Path::new("//attacker/share")), quiet.clone()).err().unwrap();
        assert!(err.contains("network"), "{err}");

        // Dropping ScriptProcess mid-stream with a full queue terminates the process group, joins
        // the reader without deadlocking, and reaps the leader.
        let flood = ScriptProcess::start(
            std::path::Path::new("/bin/sh"),
            &["-c".into(), "while true; do printf '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\\n'; done".into()],
            &[],
            None,
            quiet.clone(),
        )
        .unwrap();
        let flood_pid = flood.pid() as libc::pid_t;
        std::thread::sleep(Duration::from_millis(80));
        let drop_started = Instant::now();
        drop(flood);
        assert!(drop_started.elapsed() < Duration::from_secs(2));
        // Leader was reaped so kill(pid, 0) fails with ESRCH.
        let alive = unsafe { libc::kill(flood_pid, 0) };
        assert_eq!(alive, -1);

        // into_job keeps a detached child alive after leader exit and ends it when KillJob drops.
        let mut p = ScriptProcess::start(
            std::path::Path::new("/bin/sh"),
            &["-c".into(), "sleep 30 >/dev/null 2>&1 &".into()],
            &[],
            None,
            quiet,
        )
        .unwrap();
        let (_, code) = run_script_out(&mut p, Duration::from_secs(5));
        assert_eq!(code, Some(0));
        let job = p.into_job();
        assert!(job.active_processes() >= 1);
        drop(job);
    }
}
