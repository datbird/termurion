//! Linux: the `.desktop` files in the XDG data folders that handle `x-scheme-handler/https`.

use std::collections::HashSet;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::browser_list::{Browser, Launch};
use crate::platform::Unsupported;

/// Entries looked at in one folder, and the most of one entry read.
const MAX_ENTRIES: usize = 4000;
const MAX_ENTRY: u64 = 256 * 1024;
/// How long a started browser is watched for a failure. A wrapper that cannot start its browser
/// ends well within it.
const SETTLE: Duration = Duration::from_secs(5);

pub fn installed() -> Result<Vec<Browser>, Unsupported> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let Some((user, system)) = super::app_entry::data_folders(var("HOME"), var("XDG_DATA_HOME"), var("XDG_DATA_DIRS")) else { return Ok(Vec::new()) };
    Ok(scan(std::iter::once(user).chain(system)))
}

/// The browsers under each folder's `applications`; the first entry of a name hides later ones,
/// whatever it says (a user's `Hidden=true` removes the system's).
fn scan(folders: impl Iterator<Item = PathBuf>) -> Vec<Browser> {
    let (mut seen, mut out) = (HashSet::new(), Vec::new());
    for folder in folders {
        let Some(dir) = crate::localfs::judge(folder.join("applications")) else { continue };
        let Ok(names) = crate::localfs::list_dir(&dir, MAX_ENTRIES) else { continue };
        for (name, is_dir) in names {
            if is_dir || !name.ends_with(".desktop") || !seen.insert(name.clone()) {
                continue;
            }
            let Some(file) = dir.child(&name) else { continue };
            // A regular file of a sane size only: reading a pipe would never end.
            if !crate::localfs::stat(&file).is_ok_and(|s| s.is_file && s.len <= MAX_ENTRY) {
                continue;
            }
            if let Some(b) = crate::localfs::read_to_string(&file).ok().and_then(|t| crate::browser_list::desktop_entry(&t, &runs)) {
                out.push(b);
            }
        }
    }
    out
}

/// Whether a `TryExec` program is there to run: an executable file, by path or on the PATH.
fn runs(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    // `resolve_in` takes a path as given, so a path is looked for by name in its own folder.
    let (name, folders) = match program.rsplit_once('/') {
        Some((folder, name)) => (name, std::ffi::OsString::from(if folder.is_empty() { "/" } else { folder })),
        None => (program, path),
    };
    crate::platform::unix::proc::resolve_in(name, &folders, &[]).is_ok()
}

/// Waits `within` for `child` to fail. One still running has opened; it is reaped later.
fn settle(mut child: Child, within: Duration) -> Result<(), String> {
    let until = Instant::now() + within;
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) if status.success() => return Ok(()),
            Some(status) => return Err(format!("it ended at once ({status})")),
            None if Instant::now() < until => std::thread::sleep(Duration::from_millis(50)),
            None => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
        }
    }
}

pub fn open_with(b: &Browser, url: &str) -> Result<(), String> {
    let Launch::Command(argv) = &b.launch else { return Err("not a command".to_string()) };
    let argv = crate::browser_list::fill(argv, url);
    let Some((program, args)) = argv.split_first() else { return Err("no command".to_string()) };
    let mut cmd = Command::new(program);
    // Its own process group, so it outlives Termurion.
    cmd.args(args).process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let child = crate::platform::unix::pty::spawn_gated(|| cmd.spawn()).map_err(|e| format!("{program}: {e}"))?;
    settle(child, SETTLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_with_scans_the_data_folders() {
        let dir = crate::test_tmp::TempDir::new("browsers");
        let entry = |folder: &str, file: &str, name: &str, extra: &str| {
            let apps = dir.path().join(folder).join("applications");
            std::fs::create_dir_all(&apps).unwrap();
            std::fs::write(apps.join(file), format!("[Desktop Entry]\nType=Application\nName={name}\nExec={name} %u\nMimeType=x-scheme-handler/https;\n{extra}")).unwrap();
        };
        entry("user", "a.desktop", "Mine", "");
        entry("system", "a.desktop", "Theirs", "");
        entry("user", "b.desktop", "Removed", "Hidden=true\n");
        entry("system", "b.desktop", "StillRemoved", "");
        entry("system", "c.desktop", "Other", "");
        entry("system", "d.txt", "NotAnEntry", "");
        let got: Vec<String> = scan(["user", "system", "missing"].iter().map(|f| dir.path().join(f))).into_iter().map(|b| b.name).collect();
        let mut got = got;
        got.sort();
        assert_eq!(got, ["Mine", "Other"]);
    }

    #[test]
    fn open_with_a_launch_that_fails_at_once_is_an_error() {
        let run = |argv: &[&str]| open_with(&Browser { name: "B".into(), launch: Launch::Command(argv.iter().map(|a| a.to_string()).collect()) }, "https://a.test/");
        // A wrapper (flatpak run, env) starts and then says it cannot.
        assert!(run(&["/bin/false"]).unwrap_err().contains("exit status: 1"));
        assert_eq!(run(&["/bin/true"]), Ok(()));
        // One still running is a browser that opened; it is not waited for.
        let started = std::time::Instant::now();
        assert_eq!(run(&["sleep", "30"]), Ok(()));
        assert!(started.elapsed() < std::time::Duration::from_secs(20));
    }

    #[test]
    fn open_with_honors_try_exec() {
        assert!(runs("sh") && runs("/bin/sh"));
        assert!(!runs("no-such-browser-anywhere") && !runs("/no/such/browser") && !runs("/etc/hostname"));
    }

    #[test]
    fn open_with_a_program_that_is_gone_is_an_error() {
        let b = Browser { name: "Gone".into(), launch: Launch::Command(vec!["/no/such/browser".into(), crate::browser_list::URL_SLOT.into()]) };
        assert!(open_with(&b, "https://a.test/").unwrap_err().starts_with("/no/such/browser: "));
    }
}
