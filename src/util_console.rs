//! The utilities' real console (milestone 11e): platform `Console` (`/dev/tty` on Unix,
//! `CONIN$` / `CONOUT$` on Windows), the program runner, and `termurion-utils`' `real_main`.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

pub use crate::platform::util_console::Console;
use crate::util_cli::{self, Cmd, Io, Output};

/// Sets (or clears) what the Ctrl+C / signal handler writes before the process ends.
pub fn set_pending_st(s: Option<&'static str>) {
    crate::platform::util_console::set_pending_st(s);
}

/// Runs `c` and waits for it: its output captured (standard error shared, or joined to the
/// captured output with `merge_stderr`) unless it inherits the utility's streams; with no
/// `stdin` bytes it reads nothing; `env` applied to the utility's own environment.
pub fn run_command(c: &Cmd) -> Result<Output, String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(&c.program);
    cmd.args(&c.args);
    if let Some(dir) = &c.cwd {
        let dir = crate::localfs::judge_io(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        crate::localfs::set_cwd(&mut cmd, &dir);
    }
    for (name, value) in &c.env {
        match value {
            Some(v) => cmd.env(name, v),
            None => cmd.env_remove(name),
        };
    }
    if c.inherit {
        crate::platform::util_console::set_child_owns_ctrl_c(true);
        let status = cmd.status();
        crate::platform::util_console::set_child_owns_ctrl_c(false);
        let status = status.map_err(|e| e.to_string())?;
        return Ok(Output { code: status.code().unwrap_or(1), stdout: Vec::new() });
    }
    // `2>&1`: standard error gets a clone of the standard output pipe's writer.
    let merged = if c.merge_stderr {
        let (reader, writer) = std::io::pipe().map_err(|e| e.to_string())?;
        let clone = writer.try_clone().map_err(|e| e.to_string())?;
        cmd.stdout(writer).stderr(clone);
        Some(reader)
    } else {
        cmd.stdout(Stdio::piped()).stderr(if c.quiet { Stdio::null() } else { Stdio::inherit() });
        None
    };
    cmd.stdin(if c.stdin.is_some() { Stdio::piped() } else { Stdio::null() });
    let spawned = cmd.spawn();
    // The writers held by `cmd` must close, or the merged pipe never ends.
    drop(cmd);
    let mut child = spawned.map_err(|e| e.to_string())?;
    let feeder = match (c.stdin.clone(), child.stdin.take()) {
        (Some(bytes), Some(mut pipe)) => Some(std::thread::spawn(move || {
            let _ = pipe.write_all(&bytes);
        })),
        _ => None,
    };
    let (status, stdout) = match merged {
        Some(mut reader) => {
            let mut stdout = Vec::new();
            let read = std::io::Read::read_to_end(&mut reader, &mut stdout);
            let status = child.wait().map_err(|e| e.to_string())?;
            read.map_err(|e| e.to_string())?;
            (status, stdout)
        }
        None => {
            let out = child.wait_with_output().map_err(|e| e.to_string())?;
            (out.status, out.stdout)
        }
    };
    if let Some(f) = feeder {
        let _ = f.join();
    }
    Ok(Output { code: status.code().unwrap_or(1), stdout })
}

/// `builtin command -V <program>` (`util_cli::found_on_path`) over the process's PATH,
/// PATHEXT (on Windows) and working folder.
pub fn on_path(program: &str) -> bool {
    let default_exts = crate::platform::util_console::pathext_default();
    let exts = if default_exts.is_empty() {
        String::new()
    } else {
        std::env::var("PATHEXT").unwrap_or_else(|_| default_exts.to_string())
    };
    let path = std::env::var("PATH").unwrap_or_default();
    let cwd = std::env::current_dir().unwrap_or_default();
    util_cli::found_on_path(program, &path, &exts, &cwd, &|p: &Path| crate::platform::util_console::is_executable(p))
}

/// `$RANDOM`: 0 to 32767, from the standard library's per-process random hash keys.
fn random_15() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    static STATE: std::sync::OnceLock<std::collections::hash_map::RandomState> = std::sync::OnceLock::new();
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut h = STATE.get_or_init(Default::default).build_hasher();
    h.write_u64(COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    (h.finish() & 0x7FFF) as u32
}

/// Runs `f` over the real streams and console: VT output on for a console stdout, every
/// changed console mode put back on Ctrl+C / signal, on a panic and when `f` returns.
pub(crate) fn with_console_io(f: &mut dyn FnMut(&mut Io) -> i32) -> i32 {
    crate::platform::util_console::install_restore();
    let stdout_tty = std::io::stdout().is_terminal();
    crate::platform::util_console::vt_stdout_if_tty(stdout_tty);
    let code = {
        let mut out = std::io::stdout();
        let mut err = std::io::stderr();
        let mut input = std::io::stdin();
        let mut tty = Console::open();
        let env = |k: &str| std::env::var(k).ok();
        let mut random = random_15;
        let mut run = run_command;
        let mut secret = || crate::platform::ssh_secret::fetch(Duration::from_millis(500));
        let mut bind_key = || crate::platform::ssh_secret::fetch_bind_key(Duration::from_millis(500));
        let env_all = || std::env::vars_os().map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())).collect();
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            stdin_tty: std::io::stdin().is_terminal(),
            stdout_tty,
            tty: &mut tty,
            env: &env,
            cwd: std::env::current_dir().unwrap_or_default(),
            random: &mut random,
            run: &mut run,
            have: &on_path,
            secret: &mut secret,
            bind_key: &mut bind_key,
            env_all: &env_all,
        };
        let code = f(&mut io);
        let _ = io.out.flush();
        let _ = io.err.flush();
        code
    };
    crate::platform::util_console::restore_all();
    code
}

/// `termurion-utils`: picks the utility from the program's name or first argument, runs
/// it over the real console, and returns its exit code.
pub fn real_main() -> i32 {
    let args: Vec<String> = std::env::args_os().map(|a| a.to_string_lossy().into_owned()).collect();
    match util_cli::pick(&args) {
        Ok((name, rest)) => with_console_io(&mut |io| util_cli::run(name, &rest, io)),
        Err(usage) => {
            let mut err = std::io::stderr();
            let _ = err.write_all(usage.as_bytes());
            let _ = err.flush();
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_stderr_joins_the_output() {
        let c = |merge_stderr: bool| {
            if crate::platform::IS_WINDOWS {
                Cmd {
                    program: "cmd.exe".into(),
                    args: vec!["/d".into(), "/c".into(), "echo out& echo err 1>&2& exit 3".into()],
                    cwd: None,
                    stdin: None,
                    inherit: false,
                    quiet: true,
                    env: Vec::new(),
                    merge_stderr,
                }
            } else {
                Cmd {
                    program: "/bin/sh".into(),
                    args: vec!["-c".into(), "printf 'out\\n'; printf 'err\\n' >&2; exit 3".into()],
                    cwd: None,
                    stdin: None,
                    inherit: false,
                    quiet: true,
                    env: Vec::new(),
                    merge_stderr,
                }
            }
        };
        let merged = run_command(&c(true)).unwrap();
        assert_eq!(merged.code, 3);
        let merged_text = String::from_utf8_lossy(&merged.stdout);
        assert!(merged_text.contains("out") && merged_text.contains("err"), "{merged_text:?}");
        let alone = run_command(&c(false)).unwrap();
        assert_eq!(alone.code, 3);
        let alone_text = String::from_utf8_lossy(&alone.stdout);
        assert!(alone_text.contains("out") && !alone_text.contains("err"), "{alone_text:?}");
    }
}
