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

#[cfg(unix)]
pub fn fetch() -> Option<String> {
    use crate::pwm_shell_env::{fetch_script, parse_output, shell_arguments, RunMode};
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let shell = std::env::var("SHELL").ok().filter(|s| std::path::Path::new(s).is_absolute() && crate::platform::util_console::is_executable(std::path::Path::new(s))).unwrap_or_else(|| "/bin/sh".to_string());
    let mut bytes = [0u8; 12];
    getrandom::fill(&mut bytes).ok()?;
    let marker: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut cmd = Command::new(&shell);
    cmd.args(shell_arguments(&shell, RunMode::LoginInteractive, &fetch_script(&marker)));
    // No terminal: stdin is empty and the startup files' own output and complaints go nowhere.
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    cmd.process_group(0);
    let mut child = super::unix::pty::spawn_gated(|| cmd.spawn()).ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = (&mut out).take(MAX_OUTPUT).read_to_end(&mut text);
        text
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
        // SAFETY: `pid` is the child's own process group (`process_group(0)`), and it has not been
        // reaped, so the id cannot belong to another process.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        let _ = child.kill();
        let _ = child.wait();
    }
    let text = reader.join().ok()?;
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
}
