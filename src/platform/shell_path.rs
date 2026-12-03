//! Reads PATH from the user's login, interactive shell, for the password manager adapters
//! (`pidinfo`'s shell runner in iTerm2). Windows has no shell startup files to read: the app's own
//! environment already is the user's, so adapters keep it.

/// Whether adapters get the shell's PATH (Unix) rather than the app's own environment (Windows).
#[cfg(unix)]
pub const USES_SHELL_PATH: bool = true;
#[cfg(windows)]
pub const USES_SHELL_PATH: bool = false;

/// The shell's output for the PATH script: the PATH, or `None` when the shell could not be run.
#[cfg(windows)]
pub fn fetch() -> Option<String> {
    None
}

/// The longest the shell may take, and the most it may print: a wedged or noisy startup file ends
/// here, with the shell and what it started killed.
#[cfg(unix)]
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(15);
#[cfg(unix)]
const MAX_OUTPUT: u64 = 1 << 20;
/// How long after the shell exits the last of its output is waited for.
#[cfg(unix)]
const DRAIN: std::time::Duration = std::time::Duration::from_millis(500);

#[cfg(unix)]
pub fn fetch() -> Option<String> {
    let shell = std::env::var("SHELL").ok().filter(|s| std::path::Path::new(s).is_absolute() && crate::platform::util_console::is_executable(std::path::Path::new(s))).unwrap_or_else(|| "/bin/sh".to_string());
    fetch_with_shell(&shell)
}

#[cfg(unix)]
fn fetch_with_shell(shell: &str) -> Option<String> {
    use crate::pwm_shell_env::{fetch_script, parse_output, shell_arguments, RunMode};
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).ok()?;
    let marker: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut cmd = Command::new(shell);
    cmd.args(shell_arguments(shell, RunMode::LoginInteractive, &fetch_script(&marker)));
    // No terminal: stdin is empty and the startup files' own output and complaints go nowhere.
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe, creates a new session and process group (`pgid == pid`),
    // and detaches the interactive shell from the parent's controlling terminal.
    unsafe {
        cmd.pre_exec(|| if libc::setsid() == -1 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = super::unix::pty::spawn_gated(|| cmd.spawn()).ok()?;
    let mut out = child.stdout.take()?;
    // The output is read into a shared buffer as it arrives. A background program the startup
    // files leave running may hold the pipe open for ever, so nothing waits for its end: once the
    // shell has exited the buffer is read as it stands, after a short wait for the last bytes.
    let text = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (sink, done) = (text.clone(), ended.clone());
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = out.read(&mut chunk) {
            let mut buf = sink.lock().unwrap_or_else(|e| e.into_inner());
            if n == 0 || buf.len() as u64 >= MAX_OUTPUT {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        done.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    let pid = libc::pid_t::try_from(child.id()).ok().filter(|p| *p > 0)?;
    let start = std::time::Instant::now();
    let finished = loop {
        match child.try_wait() {
            Ok(Some(_)) => break true,
            Ok(None) if start.elapsed() < DEADLINE => std::thread::sleep(std::time::Duration::from_millis(20)),
            _ => break false,
        }
    };
    if !finished {
        // SAFETY: `pid` is the child's own process group (`setsid()`), and it has not been
        // reaped, so the id cannot belong to another process.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
    }
    let wait = std::time::Instant::now();
    while !ended.load(std::sync::atomic::Ordering::SeqCst) && wait.elapsed() < DRAIN {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let text = text.lock().unwrap_or_else(|e| e.into_inner()).clone();
    parse_output(&String::from_utf8_lossy(&text), &marker)
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn the_real_shell_reports_a_path() {
        // The test machine's own shell: whatever it prints, the result is a PATH with /bin in it.
        let path = super::fetch().expect("a shell is installed");
        assert!(path.split(':').any(|d| d == "/bin" || d == "/usr/bin"), "{path}");
    }

    /// A program a startup file leaves running keeps the output pipe open: the fetch still returns
    /// the PATH, after the shell exits and a short drain, not when the program ends.
    #[test]
    fn a_daemon_holding_the_pipe_does_not_stick_the_fetch() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_tmp::TempDir::new("shell-path-daemon");
        let shell = dir.join("fakeshell");
        // Starts a sleeper that inherits stdout, then prints the script's own output.
        std::fs::write(&shell, "#!/bin/sh\n(sleep 30 &)\nexec /bin/sh \"$@\" 2>/dev/null\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let start = std::time::Instant::now();
        let path = super::fetch_with_shell(shell.to_str().unwrap());
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "returned in {:?}", start.elapsed());
        assert!(path.is_some_and(|p| p.contains('/')));
    }
}
