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

#[test]
fn no_windows_path_reaches_a_path_sink_ungated_in_tests() {
    use crate::test_windows_scan::{scan_in, test_mod_files, NEUTRAL, TEXT_ONLY};
    for n in NEUTRAL {
        assert!(n.splitn(3, ':').nth(2).is_some_and(|why| !why.trim().is_empty()), "{n} needs its reason");
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&src, &mut files);
    let texts: Vec<(String, String)> = files.iter().filter_map(|f| Some((f.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read_to_string(f).ok()?))).collect();
    // Files a `#[cfg(test)] mod x;` declares are test code from their first line.
    let whole: std::collections::BTreeSet<String> = texts.iter().flat_map(|(rel, text)| test_mod_files(rel, text)).collect();
    assert!(whole.contains("fast_parse_tests.rs") && whole.contains("app/menu_hold_tests.rs"), "declared test files are found: {whole:?}");
    let mut bad = Vec::new();
    let mut raw = std::collections::BTreeSet::new();
    for (rel, text) in &texts {
        if rel == "test_tmp.rs" || rel == "test_windows_scan.rs" || rel.ends_with("_win.rs") || rel.starts_with("platform/windows/") || rel.starts_with("bin/") {
            continue;
        }
        let w = whole.contains(rel);
        bad.extend(scan_in(rel, text, w, NEUTRAL, TEXT_ONLY).into_iter().map(|(n, c)| format!("{rel}:{n} ({c} statements)")));
        raw.extend(scan_in(rel, text, w, &[], &[]).into_iter().map(|(n, _)| format!("{rel}:{n}")));
    }
    assert!(bad.is_empty(), "these functions hand a Windows path or PowerShell to a path sink with no OS gate; wrap the text in crate::platform::w(..) or by_os(..), put the statement in an `if crate::platform::IS_WINDOWS {{ .. }}` block, start the test with `if !crate::platform::windows_only(..)`, or list it in test_windows_scan with the reason:\n{}", bad.join("\n"));
    // A listed function the scan no longer flags is a stale entry: the lists only hold what they must.
    let listed = NEUTRAL.iter().filter_map(|n| n.split_once(':').and_then(|(f, r)| r.split_once(':').map(|(t, _)| format!("{f}:{t}")))).chain(TEXT_ONLY.iter().map(|(f, n, _)| format!("{f}:{n}")));
    let stale: Vec<String> = listed.filter(|l| !raw.contains(l)).collect();
    assert!(stale.is_empty(), "these are listed in test_windows_scan but the scan no longer flags them (or they are gone); remove them:\n{}", stale.join("\n"));
}

/// The scan itself is proven: planted code it must report, and code it must leave alone.
#[test]
fn the_windows_gate_scan_catches_planted_tests() {
    use crate::test_windows_scan::scan;
    let wrap = |vis: &str, body: &str| format!("#[cfg(test)]\n{vis}mod tests {{\n    #[test]\n    fn t() {{\n{body}\n    }}\n}}\n");
    let bad = [
        // sinks
        "        std::fs::create_dir_all(r\"C:\\x\").unwrap();",
        "        let p = std::fs::read(\"D:\\\\a\\\\b\");",
        "        let _ = std::fs::metadata(\"pwsh.exe\");",
        "        assert_eq!(prefs_file(Path::new(r\"D:\\s\"), &none), 1);",
        "        let home = PathBuf::from(r\"C:\\Users\\u\");",
        "        let cwd = r\"C:\\w\";",
        "        let p = base.join(\"C:\\\\w\\\\x\");",
        // (i) a literal on its own line, away from its sink
        "        let p = Path::new(\n            r\"C:\\x\",\n        );",
        "        run(\n            1,\n            PathBuf::from(\n                \"D:\\\\y\",\n            ),\n        );",
        // (ii) a struct field and a conversion
        "        let r = Request { cwd: r\"C:\\x\".into(), n: 1 };",
        "        let r = Request { cwd: \"C:\\\\x\".to_string() };",
        // (iii) forward-slash drives and backslash UNC at a sink
        "        let p = Path::new(\"C:/x/y\");",
        "        let p = PathBuf::from(r\"\\\\srv\\share\\f\");",
        // (iv) a spelled argument does not cover another literal in the same statement
        "        let p = Path::new(w(r\"C:\\a\")).join(r\"D:\\b\");",
        "        assert_eq!(f(by_os(r\"C:\\a\", \"/a\")), PathBuf::from(r\"C:\\b\"));",
        // after an IS_WINDOWS block
        "        if crate::platform::IS_WINDOWS {\n            let ok = 1;\n        }\n        let p = Path::new(r\"C:\\w\");",
        // (v) windows_only is not the first statement
        "        let first = 1;\n        if !crate::platform::windows_only(\"x\") { return; }\n        let p = Path::new(r\"C:\\w\");",
        // (a) the else arm of an IS_WINDOWS block is the other OS
        "        if crate::platform::IS_WINDOWS {\n            let ok = 1;\n        } else {\n            let p = Path::new(r\"C:\\w\");\n        }",
        "        if IS_WINDOWS {\n            if a {\n                b();\n            }\n        } else {\n            std::fs::read(r\"D:\\x\").ok();\n        }",
    ];
    for vis in ["", "pub(crate) ", "pub(super) ", "pub "] {
        for b in bad {
            assert_eq!(scan("x.rs", &wrap(vis, b), true).len(), 1, "{vis}{b}");
        }
    }
    // (vi) a fixture function, and a whole external tests file
    let fixture = "#[cfg(test)]\nmod tests {\n    fn fixture() -> PathBuf {\n        PathBuf::from(r\"C:\\x\")\n    }\n}\n";
    assert_eq!(scan("x.rs", fixture, true).len(), 1, "a fixture function");
    // (c) more attributes or comments between the cfg and the mod, and a cfg(all(test, ..)) that holds on Unix
    for head in ["#[cfg(test)]\n#[allow(dead_code)]\n", "#[cfg(test)]\n/// Docs.\n#[path = \"t.rs\"]\n", "#[cfg(all(test, unix))]\n", "#[cfg(all(test, not(target_os = \"macos\")))]\n"] {
        let text = format!("{head}mod tests {{\n    #[test]\n    fn t() {{\n        let p = Path::new(r\"C:\\x\");\n    }}\n}}\n");
        assert_eq!(scan("x.rs", &text, true).len(), 1, "{head}");
    }
    let windows_mod = "#[cfg(all(test, wind\u{6f}ws))]\nmod tests {\n    #[test]\n    fn t() {\n        let p = Path::new(r\"C:\\x\");\n    }\n}\n";
    assert!(scan("x.rs", windows_mod, true).is_empty(), "a Windows-only test module");
    // (d) a function on one line, its statements counted one by one, and a gate on one line
    for one in ["    fn t() { let p = Path::new(r\"C:\\x\"); }", "    fn t() -> PathBuf { PathBuf::from(r\"C:\\x\") }", "    fn t() { let a = 1; std::fs::read(\"D:\\\\y;z\").ok(); }"] {
        let text = format!("#[cfg(test)]\nmod tests {{\n{one}\n    #[test]\n    fn u() {{\n        let a = 1;\n    }}\n}}\n");
        assert_eq!(scan("x.rs", &text, true), vec![("t".to_string(), 1)], "{one}");
    }
    let gated_one = "#[cfg(test)]\nmod tests {\n    fn t() { if !windows_only(\"x\") { return; } let p = Path::new(r\"C:\\x\"); }\n}\n";
    assert!(scan("x.rs", gated_one, true).is_empty(), "a one-line function that opens with the gate");
    // A file a `#[cfg(test)] mod x;` declares is test code from its first line.
    let decl = "pub mod a;\n#[cfg(test)]\nmod b_tests;\n#[cfg(test)]\n#[path = \"c_tests.rs\"]\nmod c;\n#[cfg(all(test, wind\u{6f}ws))]\nmod d_live;\n";
    assert_eq!(crate::test_windows_scan::test_mod_files("lib.rs", decl), ["b_tests.rs", "b_tests/mod.rs", "c_tests.rs"]);
    assert_eq!(crate::test_windows_scan::test_mod_files("app/ui.rs", decl), ["app/ui/b_tests.rs", "app/ui/b_tests/mod.rs", "app/c_tests.rs"]);
    let external = "fn helper() -> PathBuf {\n    PathBuf::from(r\"C:\\x\")\n}\n";
    assert_eq!(scan("app/tests.rs", external, true).len(), 1, "an external tests file");
    assert!(scan("app/other.rs", external, true).is_empty(), "code outside tests is not the scan's business");
    assert_eq!(crate::test_windows_scan::scan_in("b_tests.rs", external, true, &[], &[]).len(), 1, "a declared test file");
    let fine = [
        "        assert!(is_unc(r\"C:\\x\"));",
        "        if !crate::platform::windows_only(\"x\") { return; }\n        std::fs::create_dir_all(r\"C:\\x\").unwrap();",
        "        let p = Path::new(crate::platform::w(r\"C:\\x\"));",
        "        let p = by_os(r\"C:\\x\", \"/x\"); std::fs::read(p).ok();",
        "        let p = Path::new(\n            w(r\"C:\\x\"),\n        );",
        "        if crate::platform::IS_WINDOWS {\n            let p = Path::new(r\"C:\\x\");\n        }",
        "        std::fs::read(\"/tmp/a:b\").ok();",
        "        let u = \"https://host/x\";",
        "        if crate::platform::IS_WINDOWS {\n            let p = Path::new(r\"C:\\x\");\n        } else {\n            let p = Path::new(\"/x\");\n        }",
    ];
    for g in fine {
        assert!(scan("x.rs", &wrap("", g), true).is_empty(), "{g}");
    }
    // A listed function is exempt only for the statements it was listed with: one more is flagged again.
    let two = wrap("", "        let a = Path::new(r\"C:\\x\");\n        let b = Path::new(r\"C:\\y\");");
    assert!(crate::test_windows_scan::scan_with("x.rs", &two, &[], &[("x.rs", "t", 2)]).is_empty());
    assert_eq!(crate::test_windows_scan::scan_with("x.rs", &two, &[], &[("x.rs", "t", 1)]).len(), 1);
    assert!(crate::test_windows_scan::scan_with("x.rs", &two, &["x.rs:t:a planted reason"], &[]).is_empty());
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
