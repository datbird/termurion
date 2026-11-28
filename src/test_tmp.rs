//! Temp folders for tests. Every test that needs scratch space uses `TempDir`, which deletes
//! itself on drop (also while a failed test unwinds), so a test run leaves nothing behind.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A fresh, empty folder under the temp folder for one test, removed when dropped.
pub(crate) struct TempDir(pub PathBuf);

impl TempDir {
    /// `name` is a short tag; a leading "termurion-" is not repeated. Keep it short (socket paths).
    pub fn new(name: &str) -> TempDir {
        TempDir::new_in(&std::env::temp_dir(), name)
    }

    /// Like `new`, under another base folder (one the code under test accepts).
    pub fn new_in(base: &Path, name: &str) -> TempDir {
        let name = name.strip_prefix("termurion-").unwrap_or(name);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("termurion-{name}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// A path inside the folder (not created).
    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every shell a test starts is killed when the test thread ends, whether the test passed,
/// failed or panicked (thread locals drop during the unwind). Each start is recorded with
/// `track`; the whole process tree below it dies, so a flood loop and its subshells go too.
#[derive(Default)]
pub(crate) struct Reaper(Vec<(u32, String)>);

impl Reaper {
    /// Remembers `pid` with its start time, so a reused pid is never killed by mistake.
    pub(crate) fn track(&mut self, pid: u32) {
        self.0.push((pid, started(pid)));
    }

    /// Kills what is still running of what was tracked, and forgets it.
    pub(crate) fn reap(&mut self) {
        let list = std::mem::take(&mut self.0);
        reap_all(&list);
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        self.reap();
    }
}

thread_local! {
    static REAPER: std::cell::RefCell<Reaper> = std::cell::RefCell::new(Reaper::default());
}

/// Hands a shell the test just started (its pid) to this test thread's `Reaper`.
pub(crate) fn track(pid: u32) {
    let _ = REAPER.try_with(|r| r.borrow_mut().track(pid));
}

#[cfg(unix)]
fn ps(args: &[&str]) -> String {
    let out = std::process::Command::new("ps").args(args).output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
}

#[cfg(unix)]
fn started(pid: u32) -> String {
    ps(&["-o", "lstart=", "-p", &pid.to_string()])
}

/// True when `pid` is the runner `me` or one of its ancestors: its subtree holds the runner, so
/// killing it would kill the test run.
#[cfg(unix)]
fn holds_runner(table: &[(u32, u32)], me: u32, pid: u32) -> bool {
    let mut at = me;
    for _ in 0..=table.len() {
        if at == pid {
            return true;
        }
        match table.iter().find(|(c, _)| *c == at) {
            Some((_, p)) if *p > 0 => at = *p,
            _ => return false,
        }
    }
    false
}

#[cfg(unix)]
fn reap_all(list: &[(u32, String)]) {
    // Parent of every process, read once: the children below a tracked pid die with it.
    let table: Vec<(u32, u32)> = ps(&["-A", "-o", "pid=,ppid="])
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect();
    for (pid, born) in list {
        // A fake host reports pid 1 or 0 for a session: never signal those, or a whole group.
        if *pid <= 1 || born.is_empty() || started(*pid) != *born || holds_runner(&table, std::process::id(), *pid) {
            continue;
        }
        let mut below = vec![*pid];
        let mut i = 0;
        while i < below.len() {
            let at = below[i];
            let kids: Vec<u32> = table.iter().filter(|(c, p)| *p == at && !below.contains(c)).map(|(c, _)| *c).collect();
            below.extend(kids);
            i += 1;
        }
        let (me, mine) = (std::process::id(), unsafe { libc::getpgrp() } as u32);
        for c in below.iter().rev().filter(|c| **c > 1 && **c != me && **c != mine) {
            unsafe {
                libc::kill(-(*c as i32), libc::SIGKILL);
                libc::kill(*c as i32, libc::SIGKILL);
            }
        }
    }
}

#[cfg(not(unix))]
fn started(_pid: u32) -> String {
    String::new()
}

#[cfg(not(unix))]
fn reap_all(_list: &[(u32, String)]) {}

/// Files in these (file:reason) may keep a raw temp_dir() in their test code.
const ALLOW: &[&str] = &[
    "localfs.rs:checks the temp folder itself, creates nothing",
    "platform/paths.rs:the fallback base must equal the temp folder, creates nothing",
    "tmux_live.rs:ignored live tests share one empty psmux config file, reused every run",
    "platform/unix/ipc.rs:own Scratch wrapper removes its folders, links and sockets on drop",
];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

#[test]
fn no_raw_temp_dir_in_tests() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let mut bad = Vec::new();
    for f in files {
        let rel = f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
        if rel == "test_tmp.rs" || ALLOW.iter().any(|a| a.split(':').next() == Some(rel.as_str())) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&f) else { continue };
        let lines: Vec<&str> = text.lines().collect();
        // The test module is the first `#[cfg(test)]` that is followed by a `mod` line.
        let start = (0..lines.len()).find(|&i| {
            lines[i].trim() == "#[cfg(test)]"
                && lines.get(i + 1).is_some_and(|n| { let n = n.trim_start(); n.starts_with("mod ") || (n.starts_with("pub") && n.contains(" mod ")) })
        });
        let Some(start) = start else { continue };
        for (i, l) in lines.iter().enumerate().skip(start) {
            if l.contains("temp_dir()") || l.contains("env::temp_dir") {
                bad.push(format!("src/{rel}:{}", i + 1));
            }
        }
    }
    assert!(bad.is_empty(), "use test_tmp::TempDir, not temp_dir(), in tests:\n{}", bad.join("\n"));
}

#[cfg(unix)]
#[test]
fn the_reaper_refuses_the_runner_and_its_ancestors() {
    // runner 30 <- 20 <- 10 <- 1, and an unrelated 40.
    let table = [(30, 20), (20, 10), (10, 1), (40, 1)];
    assert!(holds_runner(&table, 30, 30));
    assert!(holds_runner(&table, 30, 20));
    assert!(holds_runner(&table, 30, 10));
    assert!(!holds_runner(&table, 30, 40));
    assert!(!holds_runner(&table, 30, 31));
    // The real parent of this test process is refused too.
    let me = std::process::id();
    let parent = unsafe { libc::getppid() } as u32;
    let live: Vec<(u32, u32)> = ps(&["-A", "-o", "pid=,ppid="])
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            Some((w.next()?.parse().ok()?, w.next()?.parse().ok()?))
        })
        .collect();
    assert!(holds_runner(&live, me, parent), "the parent {parent} was not refused");
}
