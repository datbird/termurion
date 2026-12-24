//! Linux: the `.desktop` files in the XDG data folders that handle `x-scheme-handler/https`.

use std::collections::HashSet;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::browser_list::{Browser, Launch};
use crate::platform::Unsupported;

/// Entries looked at in one folder, and the most of one entry read.
const MAX_ENTRIES: usize = 4000;
const MAX_ENTRY: u64 = 256 * 1024;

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
            if let Some(b) = crate::localfs::read_to_string(&file).ok().and_then(|t| crate::browser_list::desktop_entry(&t)) {
                out.push(b);
            }
        }
    }
    out
}

pub fn open_with(b: &Browser, url: &str) -> Result<(), String> {
    let Launch::Command(argv) = &b.launch else { return Err("not a command".to_string()) };
    let argv = crate::browser_list::fill(argv, url);
    let Some((program, args)) = argv.split_first() else { return Err("no command".to_string()) };
    let mut cmd = Command::new(program);
    // Its own process group, so it outlives Termurion.
    cmd.args(args).process_group(0).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = crate::platform::unix::pty::spawn_gated(|| cmd.spawn()).map_err(|e| format!("{program}: {e}"))?;
    std::thread::spawn(move || {
        if !child.wait().is_ok_and(|s| s.success()) {
            crate::dlog!("The chosen browser reported a failure");
        }
    });
    Ok(())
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
    fn open_with_a_program_that_is_gone_is_an_error() {
        let b = Browser { name: "Gone".into(), launch: Launch::Command(vec!["/no/such/browser".into(), crate::browser_list::URL_SLOT.into()]) };
        assert!(open_with(&b, "https://a.test/").unwrap_err().starts_with("/no/such/browser: "));
    }
}
