//! The search path password manager adapters run with (`AdapterShellEnvironment.swift`,
//! `iTermShellArguments.m`, ba0042135, 5c7a35dd4). An adapter used to inherit whatever the app was
//! started with, which broke command-line tools that are scripts rather than native programs:
//! Homebrew's `bw` is a Node script whose `#!/usr/bin/env node` line needs `node` on PATH. So the
//! PATH is read from the user's login, interactive shell (the environment a terminal session
//! sees: Homebrew from `.zprofile`, version managers from `.zshrc`) and cached in memory. Only the
//! first adapter command waits for the shell; later ones use the cached value at once. The cache is
//! refreshed only from `prefetch`, which the manager calls when it opens, at most once per refresh
//! interval, so a change to the shell's startup files is picked up eventually without a shell
//! launch per command. The usual install folders are appended as a safety net for a shell that
//! cannot be run.
//!
//! Pure over an injected fetcher, so the waiting, the timeout and the caching are tested without
//! a shell; the real fetcher is `platform::shell_path`.

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Appended to the shell's PATH when missing: Homebrew on Apple silicon and Intel, MacPorts, then
/// the system folders.
pub const FALLBACK_DIRECTORIES: [&str; 7] = ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// How the user's shell is started to read its environment (`iTermShellRunMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    /// `-c`: sources almost nothing. Fast; right when the exported environment suffices.
    Bare,
    /// `-i -c`: the interactive startup files run (`.zshrc`, `.bashrc`, `config.fish`).
    Interactive,
    /// `-l -i -c` where the shell accepts it: the profile files run as well, so the result matches a
    /// terminal session. Right for PATH, which is usually set in the profile files.
    LoginInteractive,
}

/// Shells verified to accept `-l` together with `-i` and `-c`. tcsh and csh reject it with a usage
/// error and elvish has no `-l`, so those get the interactive shape instead.
const LOGIN_CAPABLE: [&str; 7] = ["zsh", "bash", "sh", "dash", "fish", "ksh", "nu"];

/// The arguments to run `script` with `shell` in `mode`.
pub fn shell_arguments(shell: &str, mode: RunMode, script: &str) -> Vec<String> {
    let name = shell.rsplit('/').next().unwrap_or(shell);
    let flags: &[&str] = match mode {
        RunMode::Bare => &["-c"],
        RunMode::Interactive => &["-i", "-c"],
        RunMode::LoginInteractive if LOGIN_CAPABLE.contains(&name) => &["-l", "-i", "-c"],
        RunMode::LoginInteractive => &["-i", "-c"],
    };
    flags.iter().map(|s| s.to_string()).chain([script.to_string()]).collect()
}

/// The script the shell runs. `/bin/sh` expands the exported PATH, so the result does not depend on
/// the user's shell syntax (fish's own `echo $PATH` separates entries with spaces). The value sits
/// between two unguessable markers, because an interactive shell's startup files may print
/// anything of their own. The name is in braces: a marker of hex digits straight after `$PATH`
/// would read as one longer, unset variable name.
pub fn fetch_script(marker: &str) -> String {
    format!(r#"/bin/sh -c 'printf "%s" "{marker}${{PATH}}{marker}"'"#)
}

/// The PATH between the two markers in the shell's output; `None` when they are not both there or
/// nothing is between them.
pub fn parse_output(output: &str, marker: &str) -> Option<String> {
    let start = output.find(marker)? + marker.len();
    let len = output[start..].find(marker)?;
    Some(output[start..start + len].to_string()).filter(|p| !p.is_empty())
}

/// The shell's PATH entries in order, then any fallback folder it lacks.
pub fn merged_path(shell_path: Option<&str>) -> String {
    let mut dirs: Vec<&str> = shell_path.unwrap_or("").split(':').filter(|d| !d.is_empty()).collect();
    for d in FALLBACK_DIRECTORIES {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    dirs.join(":")
}

/// The first executable `name` in `search_path`, in order, as found: a symlink keeps its own path,
/// so a package manager upgrade that repoints it is followed. Empty entries, relative entries,
/// folders and files that are not executable are skipped.
pub fn find_executable(name: &str, search_path: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() || name.contains(['/', '\\']) {
        return None;
    }
    let exts: Vec<&str> = crate::platform::util_console::pathext_default().split(';').filter(|e| !e.is_empty()).collect();
    let names: Vec<String> = if exts.is_empty() { vec![name.to_string()] } else { exts.iter().map(|e| format!("{name}{e}")).collect() };
    for dir in std::env::split_paths(search_path) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() || crate::remote_prefs::is_unc(&dir.to_string_lossy()) {
            continue;
        }
        for n in &names {
            let candidate = dir.join(n);
            if crate::platform::util_console::is_executable(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

/// Reads the shell's PATH: the shell's output, or `None` when it could not be run.
pub type Fetcher = Arc<dyn Fn() -> Option<String> + Send + Sync>;

struct State {
    cached: Option<String>,
    /// The cache holds the fallback, so a late reply may still replace it.
    is_fallback: bool,
    fetching: bool,
    last_start: Option<Instant>,
    /// Tells a reply of an earlier fetch from the current one.
    generation: u64,
}

pub struct ShellEnvironment {
    fetcher: Fetcher,
    /// How long a caller waits for the shell; then it gets the fallback, but the fetch continues so
    /// the real PATH replaces the cache when it arrives.
    timeout: Duration,
    /// After this with no reply the fetch is treated as lost.
    drop_deadline: Duration,
    /// The least time between refreshes `prefetch` starts once a value is cached.
    refresh_interval: Duration,
    state: Mutex<State>,
    changed: Condvar,
}

impl ShellEnvironment {
    pub fn new(fetcher: Fetcher, timeout: Duration, drop_deadline: Duration, refresh_interval: Duration) -> Arc<ShellEnvironment> {
        Arc::new(ShellEnvironment {
            fetcher,
            timeout,
            drop_deadline,
            refresh_interval,
            state: Mutex::new(State { cached: None, is_fallback: false, fetching: false, last_start: None, generation: 0 }),
            changed: Condvar::new(),
        })
    }

    /// The app's one: the real shell, 5 seconds of waiting, a 60 second drop, a refresh every 10 minutes.
    pub fn shared() -> Arc<ShellEnvironment> {
        static SHARED: std::sync::OnceLock<Arc<ShellEnvironment>> = std::sync::OnceLock::new();
        SHARED.get_or_init(|| ShellEnvironment::new(Arc::new(crate::platform::shell_path::fetch), Duration::from_secs(5), Duration::from_secs(60), Duration::from_secs(600))).clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts reading PATH so it is cached before the first adapter command needs it, or refreshes a
    /// value older than the refresh interval. The only way a refresh starts. Never waits.
    pub fn prefetch(self: &Arc<Self>) {
        let mut st = self.lock();
        if st.fetching {
            return;
        }
        if st.cached.is_some() && st.last_start.is_some_and(|t| t.elapsed() < self.refresh_interval) {
            return;
        }
        self.start(&mut st);
    }

    fn start(self: &Arc<Self>, st: &mut State) {
        st.fetching = true;
        st.last_start = Some(Instant::now());
        st.generation += 1;
        let (this, generation) = (self.clone(), st.generation);
        std::thread::spawn(move || {
            let output = (this.fetcher)();
            this.replied(generation, output);
        });
    }

    fn replied(&self, generation: u64, output: Option<String>) {
        let mut st = self.lock();
        let current = st.generation == generation;
        if current {
            st.fetching = false;
        }
        let path = output.map(|o| o.trim_end_matches(['\n', '\r']).to_string()).filter(|p| !p.is_empty());
        match path {
            None => {
                // Nothing better is coming; a failed refresh must not replace a good value.
                if st.cached.is_none() {
                    st.cached = Some(merged_path(None));
                    st.is_fallback = true;
                }
            }
            Some(p) => {
                // A reply of a fetch given up on, after a newer one succeeded, is ignored.
                if current || st.is_fallback {
                    st.cached = Some(merged_path(Some(&p)));
                    st.is_fallback = false;
                }
            }
        }
        self.changed.notify_all();
    }

    /// Whether a command may start now: the PATH was read or given up on (no reply, or none
    /// within the timeout). iTerm2 holds a command until then; before any fetch it is false.
    pub fn settled(&self) -> bool {
        let st = self.lock();
        let given_up = st.last_start.is_some_and(|t| t.elapsed() >= self.timeout);
        st.cached.is_some() || (st.last_start.is_some() && !st.fetching) || given_up
    }

    /// The shell's PATH once read, without waiting; None before then, or when it could not be.
    pub fn cached(&self) -> Option<String> {
        let st = self.lock();
        st.cached.clone().filter(|_| !st.is_fallback)
    }

    /// The PATH to give an adapter. Once cached this is immediate and never starts a shell; before
    /// that it waits for the shell or the timeout, whichever comes first.
    pub fn path(self: &Arc<Self>) -> String {
        let mut st = self.lock();
        if let Some(p) = &st.cached {
            return p.clone();
        }
        if !st.fetching {
            self.start(&mut st);
        }
        let deadline = Instant::now() + self.timeout;
        while st.cached.is_none() {
            let now = Instant::now();
            if st.fetching && st.last_start.is_some_and(|t| t.elapsed() >= self.drop_deadline) {
                // The reply is lost: cache the fallback so callers stop waiting.
                st.fetching = false;
                st.cached = Some(merged_path(None));
                st.is_fallback = true;
                break;
            }
            if now >= deadline {
                // Stop making callers wait, but the fetch stays: its reply still lands in the cache.
                return merged_path(None);
            }
            st = self.changed.wait_timeout(st, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        st.cached.clone().unwrap_or_else(|| merged_path(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counting(output: Option<&'static str>, delay: Duration) -> (Fetcher, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let c = n.clone();
        (
            Arc::new(move || {
                c.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(delay);
                output.map(str::to_string)
            }),
            n,
        )
    }

    const SECOND: Duration = Duration::from_secs(1);

    #[test]
    fn cached_gives_only_a_path_the_shell_gave() {
        for (output, want) in [(Some("/a"), Some(merged_path(Some("/a")))), (None, None)] {
            let env = ShellEnvironment::new(counting(output, Duration::ZERO).0, SECOND, SECOND, SECOND);
            assert_eq!(env.cached(), None, "nothing read yet, and nothing started");
            env.path();
            assert_eq!(env.cached(), want);
        }
    }

    #[test]
    fn adapters_find_tools_on_the_shell_path() {
        // The shell's entries come first, in order, then the install folders it lacks.
        assert_eq!(merged_path(Some("/a:/usr/bin::/b")), "/a:/usr/bin:/b:/opt/homebrew/bin:/usr/local/bin:/opt/local/bin:/bin:/usr/sbin:/sbin");
        assert_eq!(merged_path(None), "/opt/homebrew/bin:/usr/local/bin:/opt/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
        assert_eq!(merged_path(Some("")), merged_path(None));
        // Whatever the startup files print around the value is ignored.
        let script = fetch_script("MK1");
        assert!(script.starts_with("/bin/sh -c ") && script.contains("MK1${PATH}MK1"), "{script}");
        assert_eq!(parse_output("noise MK1/a:/b:/usr/binMK1 more", "MK1"), Some("/a:/b:/usr/bin".to_string()));
        assert_eq!(parse_output("MK1MK1", "MK1"), None);
        assert_eq!(parse_output("no markers", "MK1"), None);
        assert_eq!(parse_output("MK1/unterminated", "MK1"), None);

        // The first command waits for the shell, and every later one reads the cache.
        let (fetcher, runs) = counting(Some("/home/u/.nvm/bin:/usr/bin\n"), Duration::from_millis(30));
        let env = ShellEnvironment::new(fetcher, SECOND * 5, SECOND * 30, SECOND * 600);
        let first = env.path();
        assert!(first.starts_with("/home/u/.nvm/bin:/usr/bin:/opt/homebrew/bin"), "{first}");
        assert_eq!((env.path(), env.path()), (first.clone(), first.clone()));
        assert_eq!(runs.load(Ordering::SeqCst), 1, "one shell launch, not one per command");
        // A prefetch inside the refresh interval starts nothing.
        env.prefetch();
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(runs.load(Ordering::SeqCst), 1);

        // A shell that cannot be run caches the fallback, so callers stop waiting.
        let (fetcher, runs) = counting(None, Duration::ZERO);
        let env = ShellEnvironment::new(fetcher, SECOND * 5, SECOND * 30, SECOND * 600);
        assert_eq!(env.path(), merged_path(None));
        assert_eq!((env.path(), runs.load(Ordering::SeqCst)), (merged_path(None), 1));
    }

    #[test]
    fn a_command_waits_until_the_path_is_read_or_given_up_on() {
        let wait_until = |env: &Arc<ShellEnvironment>| {
            let deadline = Instant::now() + SECOND * 5;
            while !env.settled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            env.settled()
        };
        // Read: settled once the reply is in.
        let env = ShellEnvironment::new(counting(Some("/a"), Duration::from_millis(100)).0, SECOND * 5, SECOND * 30, SECOND * 600);
        assert!(!env.settled(), "nothing fetched yet");
        env.prefetch();
        assert!(!env.settled(), "the shell has not answered");
        assert!(wait_until(&env));
        assert_eq!(env.cached(), Some(merged_path(Some("/a"))));
        // A shell that cannot be run: settled on its failed reply, with the app's own PATH.
        let env = ShellEnvironment::new(counting(None, Duration::ZERO).0, SECOND * 5, SECOND * 30, SECOND * 600);
        env.prefetch();
        assert!(wait_until(&env));
        assert_eq!(env.cached(), None);
        // A shell slower than the timeout: given up on, so commands go on with the app's PATH.
        let env = ShellEnvironment::new(counting(Some("/slow"), SECOND * 2).0, Duration::from_millis(50), SECOND * 30, SECOND * 600);
        env.prefetch();
        std::thread::sleep(Duration::from_millis(80));
        assert!(env.settled(), "past the timeout");
        assert_eq!(env.cached(), None);
    }

    #[test]
    fn a_slow_shell_gives_the_fallback_then_the_real_path() {
        let (fetcher, runs) = counting(Some("/slow/bin"), Duration::from_millis(400));
        let env = ShellEnvironment::new(fetcher, Duration::from_millis(50), SECOND * 30, SECOND * 600);
        assert_eq!(env.path(), merged_path(None), "the waiter gets the fallback after the timeout");
        // The fetch stayed: its reply replaces the cache, and nobody started a second shell.
        let deadline = Instant::now() + SECOND * 5;
        while !env.path().starts_with("/slow/bin") && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(env.path().starts_with("/slow/bin:"), "{}", env.path());
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_refresh_starts_only_from_prefetch_and_a_failed_one_keeps_the_good_value() {
        let outputs = Arc::new(Mutex::new(vec![None, Some("/new/bin".to_string()), Some("/old/bin".to_string())]));
        let o = outputs.clone();
        let fetcher: Fetcher = Arc::new(move || o.lock().unwrap().pop().flatten());
        let env = ShellEnvironment::new(fetcher, SECOND * 5, SECOND * 30, Duration::ZERO);
        assert!(env.path().starts_with("/old/bin:"));
        // path() never refreshes, however old the value is.
        assert!(env.path().starts_with("/old/bin:"));
        env.prefetch();
        let wait = |want: &str| {
            let deadline = Instant::now() + SECOND * 5;
            while !env.path().starts_with(want) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            env.path()
        };
        assert!(wait("/new/bin:").starts_with("/new/bin:"));
        env.prefetch();
        std::thread::sleep(Duration::from_millis(100));
        assert!(env.path().starts_with("/new/bin:"), "a refresh that failed does not replace a good value");
    }

    #[test]
    fn the_login_flag_is_added_only_for_shells_that_accept_it() {
        let script = "/tmp/script";
        for shell in ["/bin/zsh", "/bin/bash", "/bin/sh", "/bin/dash", "/bin/ksh", "/opt/homebrew/bin/fish", "/opt/homebrew/bin/nu"] {
            assert_eq!(shell_arguments(shell, RunMode::LoginInteractive, script), ["-l", "-i", "-c", script], "{shell}");
        }
        for shell in ["/bin/tcsh", "/bin/csh", "/opt/local/bin/tcsh", "/opt/homebrew/bin/elvish", "/usr/local/bin/xonsh"] {
            assert_eq!(shell_arguments(shell, RunMode::LoginInteractive, script), ["-i", "-c", script], "{shell}");
        }
        for shell in ["/bin/zsh", "/bin/tcsh"] {
            assert_eq!(shell_arguments(shell, RunMode::Interactive, script), ["-i", "-c", script]);
            assert_eq!(shell_arguments(shell, RunMode::Bare, script), ["-c", script]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_first_executable_on_the_path_wins_and_a_symlink_keeps_its_own_path() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = crate::test_tmp::TempDir::new("pwm-find");
        let dir = |n: &str| {
            let d = root.join(n);
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        let make = |p: &std::path::Path, mode: u32| {
            std::fs::write(p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let (first, second, plain, has_dir, good, bin, cellar, empty) = (dir("first"), dir("second"), dir("plain"), dir("dir"), dir("good"), dir("bin"), dir("Cellar/bw/1/bin"), dir("empty"));
        let search = |dirs: &[&std::path::Path]| std::env::join_paths(dirs).unwrap().to_string_lossy().into_owned();
        make(&first.join("bw"), 0o755);
        make(&second.join("bw"), 0o755);
        assert_eq!(find_executable("bw", &search(&[&first, &second])), Some(first.join("bw")));
        assert_eq!(find_executable("bw", &search(&[&second, &first])), Some(second.join("bw")));
        // Files that are not executable and folders named like the tool are skipped.
        make(&plain.join("bw"), 0o644);
        std::fs::create_dir_all(has_dir.join("bw")).unwrap();
        make(&good.join("bw"), 0o755);
        assert_eq!(find_executable("bw", &search(&[&plain, &has_dir, &good])), Some(good.join("bw")));
        // A symlink keeps its own path, so an upgrade that repoints it is followed.
        make(&cellar.join("bw"), 0o755);
        symlink(cellar.join("bw"), bin.join("bw")).unwrap();
        assert_eq!(find_executable("bw", &search(&[&bin])), Some(bin.join("bw")));
        // Nothing, an empty path, empty entries and relative entries find nothing.
        assert_eq!(find_executable("bw", &search(&[&empty])), None);
        assert_eq!(find_executable("bw", ""), None);
        assert_eq!(find_executable("bw", "::"), None);
        assert_eq!(find_executable("bw", "relative/dir"), None);
        assert_eq!(find_executable("../bw", &search(&[&first])), None, "a name with a folder in it is not a lookup");
    }
}
