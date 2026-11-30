//! Unix git runner: spawns git in its own process group with hardened environment,
//! null stdin/stderr, capped stdout, and process-group kill on timeout or cap overflow.

use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::git_state::{GIT_ENV, GIT_ENV_REMOVED, GitRun, RunResult, find_git};
use crate::localfs::{self, LocalPath};

/// Git executable name on Unix.
pub const GIT_BINARY: &str = "git";

/// Standard trusted directories checked on Unix when PATH does not yield git.
pub const TRUSTED_DIRS: &[&str] = &["/usr/bin", "/opt/homebrew/bin", "/usr/local/bin"];

const POLL: Duration = Duration::from_millis(10);
const READ_SIZE: usize = 64 * 1024;
const DRAIN: Duration = Duration::from_millis(100);

/// Whether `path` is a local absolute Unix path suitable for git operations.
pub fn local_path_ok(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains('\0')
        && !crate::prompted::network_path(path)
        && !crate::platform::files::is_auto_mount(path)
        && !crate::scripts::is_device_name(Path::new(path))
}

/// Process-group git runner for Linux and macOS.
pub struct SystemGitRun;

impl GitRun for SystemGitRun {
    fn run(&self, git: &Path, dir: &Path, args: &[String], timeout: Duration, cap: Option<usize>) -> RunResult {
        run_impl(git, dir, args, timeout, cap)
    }
}

fn program(git: &Path) -> Option<PathBuf> {
    if git == Path::new("git") {
        let path = std::env::var("PATH").unwrap_or_default();
        return find_git(&path, &localfs::is_file);
    }
    let text = git.to_str()?;
    if !local_path_ok(text) {
        return None;
    }
    LocalPath::judge(git).map(LocalPath::into_path_buf)
}

fn hardened_env(vars: impl IntoIterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let removed = |k: &OsStr| GIT_ENV_REMOVED.iter().any(|r| k == OsStr::new(r));
    let overridden = |k: &OsStr| GIT_ENV.iter().any(|(s, _)| k == OsStr::new(s));
    let mut out: Vec<(OsString, OsString)> = vars.into_iter().filter(|(k, _)| !removed(k) && !overridden(k)).collect();
    out.extend(GIT_ENV.iter().map(|(k, v)| (OsString::from(k), OsString::from(v))));
    out
}

type Output = (Vec<u8>, bool);

fn read_stdout(mut r: ChildStdout, cap: Option<usize>) -> (mpsc::Receiver<Output>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut buf = vec![0u8; READ_SIZE];
        let mut got = Vec::new();
        let mut capped = false;
        loop {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    got.extend_from_slice(&buf[..n]);
                    if let Some(c) = cap.filter(|&c| got.len() > c) {
                        got.truncate(c);
                        capped = true;
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        drop(r);
        let _ = tx.send((got, capped));
    });
    (rx, reader)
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

enum Waited {
    Exited(Option<Output>),
    Capped(Vec<u8>),
    TimedOut,
    Lost,
}

fn wait_for(pid: libc::pid_t, rx: &mpsc::Receiver<Output>, deadline: Instant) -> Waited {
    let mut early = None;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Waited::TimedOut;
        }
        match child_exited(pid) {
            ExitCheck::Exited => return Waited::Exited(early),
            ExitCheck::Lost => return Waited::Lost,
            ExitCheck::Running => {}
        }
        if early.is_none() {
            match rx.recv_timeout(left.min(POLL)) {
                Ok((stdout, true)) => return Waited::Capped(stdout),
                Ok(out) => early = Some(out),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => early = Some((Vec::new(), false)),
            }
        } else {
            std::thread::sleep(left.min(POLL));
        }
    }
}

/// Kills the child's process group before reaping so PGID cannot be reused before the signal lands.
fn kill_pg_and_reap(pid: libc::pid_t, child: &mut Child) -> i32 {
    // SAFETY: pid is the process group leader created by process_group(0) and is still unreaped.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
    match child.wait() {
        Ok(status) => status.code().unwrap_or_else(|| status.signal().map_or(-1, |s| 128 + s)),
        Err(_) => -1,
    }
}

fn run_impl(git: &Path, dir: &Path, args: &[String], timeout: Duration, cap: Option<usize>) -> RunResult {
    let deadline = Instant::now() + timeout;
    let Some(exe) = program(git) else {
        return RunResult::Failed(format!("{} was not found", git.display()));
    };
    if !dir.to_str().is_some_and(local_path_ok) {
        return RunResult::Failed(format!("{} is not a local folder", dir.display()));
    }
    let Some(local_dir) = LocalPath::judge(dir) else {
        return RunResult::Failed(format!("{} is not a local folder", dir.display()));
    };

    let mut cmd = Command::new(&exe);
    cmd.args(args);
    localfs::set_cwd(&mut cmd, &local_dir);
    cmd.env_clear();
    cmd.envs(hardened_env(std::env::vars_os()));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    cmd.process_group(0);

    let mut child = match super::pty::spawn_gated(|| cmd.spawn()) {
        Ok(c) => c,
        Err(e) => return RunResult::Failed(format!("{} failed to start: {e}", exe.display())),
    };
    let Ok(pid) = libc::pid_t::try_from(child.id()) else {
        let _ = child.kill();
        let _ = child.wait();
        return RunResult::Failed("git process id is out of range".into());
    };
    let Some(stdout) = child.stdout.take() else {
        kill_pg_and_reap(pid, &mut child);
        return RunResult::Failed("git stdout pipe missing".into());
    };
    let (rx, reader) = read_stdout(stdout, cap);

    let early = match wait_for(pid, &rx, deadline) {
        Waited::TimedOut => {
            kill_pg_and_reap(pid, &mut child);
            let _ = rx.recv_timeout(DRAIN);
            return RunResult::TimedOut;
        }
        Waited::Capped(stdout) => {
            kill_pg_and_reap(pid, &mut child);
            let _ = reader.join();
            return RunResult::Exit { code: -1, stdout, capped: true };
        }
        Waited::Lost => {
            return RunResult::Failed("git process was lost".into());
        }
        Waited::Exited(early) => early,
    };

    let code = kill_pg_and_reap(pid, &mut child);
    let out = match early {
        Some(o) => Some(o),
        None => rx.recv_timeout(deadline.saturating_duration_since(Instant::now()).max(DRAIN)).ok(),
    };
    match out {
        Some((stdout, capped)) => {
            let _ = reader.join();
            RunResult::Exit { code, stdout, capped }
        }
        None => RunResult::TimedOut,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tmp::TempDir;
    use std::path::PathBuf;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn git_runs_in_repo_and_respects_flags() {
        let td = TempDir::new("gitrun-repo");
        let dir = td.to_path_buf();
        let init = SystemGitRun.run(Path::new("git"), &dir, &strings(&["init", "-q"]), Duration::from_secs(10), Some(64 * 1024));
        assert_eq!(init, RunResult::Exit { code: 0, stdout: Vec::new(), capped: false });

        let top = SystemGitRun.run(Path::new("git"), &dir, &strings(&["rev-parse", "--show-toplevel"]), Duration::from_secs(10), Some(64 * 1024));
        match top {
            RunResult::Exit { code: 0, stdout, capped: false } => {
                let got = PathBuf::from(String::from_utf8_lossy(&stdout).trim());
                assert_eq!(std::fs::canonicalize(&got).unwrap(), std::fs::canonicalize(&dir).unwrap());
            }
            other => panic!("unexpected rev-parse result: {other:?}"),
        }

        std::fs::write(dir.join("a.txt"), "hello\n").unwrap();
        let st = SystemGitRun.run(Path::new("git"), &dir, &strings(&["status", "--porcelain"]), Duration::from_secs(10), Some(64 * 1024));
        match st {
            RunResult::Exit { code: 0, stdout, capped: false } => {
                let text = String::from_utf8_lossy(&stdout);
                assert!(text.contains("?? a.txt"), "{text:?}");
            }
            other => panic!("unexpected status result: {other:?}"),
        }
    }

    #[test]
    fn output_cap_stops_child_and_reports_capped() {
        let td = TempDir::new("gitrun-cap");
        let dir = td.to_path_buf();
        let ver = SystemGitRun.run(Path::new("git"), &dir, &strings(&["--version"]), Duration::from_secs(10), Some(4));
        match ver {
            RunResult::Exit { stdout, capped: true, .. } => assert_eq!(stdout, b"git "),
            other => panic!("unexpected capped git version result: {other:?}"),
        }

        let start = std::time::Instant::now();
        let flood = SystemGitRun.run(
            Path::new("/bin/sh"),
            &dir,
            &strings(&["-c", "while true; do printf xxxxxxxx; done"]),
            Duration::from_secs(5),
            Some(16),
        );
        assert!(start.elapsed() < Duration::from_secs(3), "cap should stop flood before timeout");
        match flood {
            RunResult::Exit { stdout, capped: true, .. } => assert_eq!(stdout.len(), 16),
            other => panic!("unexpected capped flood result: {other:?}"),
        }
    }

    #[test]
    fn timeout_kills_process_group_without_leaking_children() {
        let td = TempDir::new("gitrun-timeout");
        let dir = td.to_path_buf();
        let pid_file = dir.join("child.pid");
        let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let start = std::time::Instant::now();
        let res = SystemGitRun.run(Path::new("/bin/sh"), &dir, &strings(&["-c", &script]), Duration::from_millis(800), None);
        assert_eq!(res, RunResult::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(3), "timeout took {:?}", start.elapsed());

        let child_pid: libc::pid_t = std::fs::read_to_string(&pid_file).expect("child.pid written").trim().parse().expect("valid pid");
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while unsafe { libc::kill(child_pid, 0) } == 0 && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(unsafe { libc::kill(child_pid, 0) } < 0, "grandchild sleep {child_pid} should be dead");
    }

    #[test]
    fn environment_is_hardened() {
        let vars = vec![
            (OsString::from("PATH"), OsString::from("/usr/bin")),
            (OsString::from("GIT_DIR"), OsString::from("/evil/.git")),
            (OsString::from("GIT_WORK_TREE"), OsString::from("/evil")),
            (OsString::from("GIT_INDEX_FILE"), OsString::from("/evil/idx")),
            (OsString::from("GIT_COMMON_DIR"), OsString::from("/evil/common")),
            (OsString::from("GIT_OBJECT_DIRECTORY"), OsString::from("/evil/obj")),
            (OsString::from("GIT_ALTERNATE_OBJECT_DIRECTORIES"), OsString::from("/evil/alt")),
            (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("1")),
        ];
        let out = hardened_env(vars);
        assert!(out.contains(&(OsString::from("PATH"), OsString::from("/usr/bin"))));
        for (k, v) in GIT_ENV {
            assert!(out.contains(&(OsString::from(k), OsString::from(v))), "missing {k}={v}");
        }
        for k in GIT_ENV_REMOVED {
            assert!(!out.iter().any(|(ok, _)| ok == OsStr::new(k)), "removed var {k} kept");
        }

        let td = TempDir::new("gitrun-env");
        let dir = td.to_path_buf();
        let res = SystemGitRun.run(
            Path::new("/bin/sh"),
            &dir,
            &strings(&["-c", "printf '%s:%s:%s' \"$GIT_TERMINAL_PROMPT\" \"$GIT_OPTIONAL_LOCKS\" \"$GIT_NO_LAZY_FETCH\""]),
            Duration::from_secs(5),
            Some(1024),
        );
        assert_eq!(res, RunResult::Exit { code: 0, stdout: b"0:0:1".to_vec(), capped: false });
    }

    #[test]
    fn non_local_and_invalid_paths_are_refused() {
        let td = TempDir::new("gitrun-nonlocal");
        let dir = td.to_path_buf();
        assert!(matches!(SystemGitRun.run(Path::new("git"), Path::new("relative/dir"), &strings(&["--version"]), Duration::from_secs(2), None), RunResult::Failed(_)));
        assert!(matches!(SystemGitRun.run(Path::new("git"), Path::new("//server/share"), &strings(&["--version"]), Duration::from_secs(2), None), RunResult::Failed(_)));
        assert!(matches!(SystemGitRun.run(Path::new("//server/share/git"), &dir, &strings(&["--version"]), Duration::from_secs(2), None), RunResult::Failed(_)));

        let link_git = dir.join("net-git");
        std::os::unix::fs::symlink("//server/share/git", &link_git).unwrap();
        assert!(matches!(SystemGitRun.run(&link_git, &dir, &strings(&["--version"]), Duration::from_secs(2), None), RunResult::Failed(_)));

        let link_dir = dir.join("net-dir");
        std::os::unix::fs::symlink("//server/share/repo", &link_dir).unwrap();
        assert!(matches!(SystemGitRun.run(Path::new("git"), &link_dir, &strings(&["--version"]), Duration::from_secs(2), None), RunResult::Failed(_)));
    }
}
