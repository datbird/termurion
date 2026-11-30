//! Windows utilities folder beside termurion.exe: one hard link (or copy) of `termurion-utils.exe`
//! per utility name, brought up to date at every start.

use std::path::{Path, PathBuf};

use crate::utilities::{stale, Ensured, Stamp, API_SCRIPT, FOLDER};

pub const EXE: &str = "termurion-utils.exe";
pub const PATH_SEP: char = ';';

pub fn default_folder(exe_dir: &Path) -> PathBuf {
    exe_dir.join(FOLDER)
}

pub fn std_path(system_root: &str) -> String {
    format!("{system_root}\\system32;{system_root};{system_root}\\System32\\Wbem;{system_root}\\System32\\WindowsPowerShell\\v1.0\\;{system_root}\\System32\\OpenSSH\\")
}

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    let modified = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    Some(Stamp { len: m.len(), modified })
}

/// Makes `exe_dir\utilities` and brings one `<name>.exe` per `util_cli::NAMES` entry up to
/// date with `exe_dir\termurion-utils.exe`: a stale one is removed (or, when it is running,
/// renamed aside to `<name>.exe.old`, which the next start removes) and hard linked again, or
/// copied when a link cannot be made (another volume, a file system without links).
/// `it2api.py` is written when its bytes are not `util_api::script()`'s. Every file that
/// cannot be brought up to date is reported in `failed`. Files Termurion does not make are never
/// touched. Err, with nothing probed, when Termurion's folder is a network path (in any
/// spelling) or not a local drive path; Err when a link on the way leads to a network path,
/// when `termurion-utils.exe` is missing (no folder is made) or the folder cannot be made.
pub fn ensure(exe_dir: &Path) -> Result<Ensured, String> {
    let text = exe_dir.to_string_lossy();
    let local = crate::util_cli::local_form(&text);
    if crate::prompted::network_path(local) {
        return Err(format!("Termurion runs from a network folder ({text}), so the utilities are not put on PATH"));
    }
    if !crate::prompted::local_path_ok(local) {
        return Err(format!("Termurion's folder ({text}) is not a local folder, so the utilities are not put on PATH"));
    }
    let exe_dir = Path::new(local);
    let folder = exe_dir.join(FOLDER);
    if !crate::util_cli::may_open(&folder) {
        return Err(format!("{} leads to a network folder, so the utilities are not put on PATH", folder.display()));
    }
    let src = exe_dir.join(EXE);
    let Some(src_stamp) = stamp(&src) else { return Err(format!("{} is missing", src.display())) };
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let mut failed = Vec::new();
    for name in crate::util_cli::NAMES {
        let file = format!("{name}.exe");
        let dst = folder.join(&file);
        let old = folder.join(format!("{file}.old"));
        // Set aside by an earlier start; still running when it cannot be removed.
        if old.exists() {
            let _ = std::fs::remove_file(&old);
        }
        if !stale(src_stamp, stamp(&dst)) {
            continue;
        }
        if let Err(e) = refresh(&src, &dst, &old) {
            failed.push(format!("{file}: {e}"));
        }
    }
    let api = folder.join(API_SCRIPT);
    let script = crate::util_api::script();
    if std::fs::read(&api).ok().as_deref() != Some(script.as_bytes())
        && let Err(e) = std::fs::write(&api, script) {
            failed.push(format!("{API_SCRIPT}: {e}"));
        }
    Ok(Ensured { folder, failed })
}

/// Replaces `dst` with a link to (or a copy of) `src`. A `dst` that cannot be removed (a
/// running utility on older systems) can still be renamed, so it is moved to `old` first. A
/// folder of that name is never touched.
fn refresh(src: &Path, dst: &Path, old: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(dst) {
        // Not a file Termurion made: left alone.
        Ok(m) if m.is_dir() => return Err(std::io::Error::other("a folder has this name")),
        Ok(_) if std::fs::remove_file(dst).is_err() => std::fs::rename(dst, old)?,
        _ => {}
    }
    if std::fs::hard_link(src, dst).is_err() {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::Path;

    use crate::utilities::{API_SCRIPT, EXE, FOLDER, ensure, session_path};

    #[test]
    fn utilities_folder_follows_the_exe() {
        let _td = crate::test_tmp::TempDir::new("utilities");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let folder = dir.join(FOLDER);

        assert!(ensure(&dir).is_err());
        assert!(!folder.exists(), "no folder without the program");

        let small = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32").join("where.exe");
        let src = dir.join(EXE);
        std::fs::copy(&small, &src).unwrap();
        let len = std::fs::metadata(&src).unwrap().len();
        assert_eq!(ensure(&dir).unwrap(), crate::utilities::Ensured { folder: folder.clone(), failed: Vec::new() });
        let mut names: Vec<String> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        let want: Vec<String> = crate::util_cli::NAMES.iter().map(|n| format!("{n}.exe")).collect();
        let api = folder.join(API_SCRIPT);
        assert_eq!(std::fs::read_to_string(&api).unwrap(), crate::util_api::script(), "it2api.py is the script");
        names.retain(|n| n != API_SCRIPT);
        assert_eq!(names, want, "one file per name");
        assert_eq!(want.first().map(String::as_str), Some("imgcat.exe"));
        assert_eq!(want.last().map(String::as_str), Some("it2universion.exe"));
        let times = |f: &Path| -> Vec<(u64, std::time::SystemTime)> {
            crate::util_cli::NAMES.iter().map(|n| {
                let m = std::fs::metadata(f.join(format!("{n}.exe"))).unwrap();
                (m.len(), m.modified().unwrap())
            }).collect()
        };
        let first = times(&folder);
        assert!(first.iter().all(|(l, _)| *l == len), "each as long as termurion-utils.exe");

        std::fs::write(folder.join("notes.txt"), "mine").unwrap();
        let api_time = std::fs::metadata(&api).unwrap().modified().unwrap();
        ensure(&dir).unwrap();
        assert_eq!(times(&folder), first, "nothing refreshed");
        assert_eq!(std::fs::metadata(&api).unwrap().modified().unwrap(), api_time, "it2api.py not rewritten");

        std::fs::write(&api, "print('changed')\n").unwrap();
        ensure(&dir).unwrap();
        assert_eq!(std::fs::read_to_string(&api).unwrap(), crate::util_api::script(), "rewritten");

        std::fs::remove_file(&src).unwrap();
        let mut longer = std::fs::read(&small).unwrap();
        longer.extend_from_slice(&[0u8; 4096]);
        std::fs::write(&src, &longer).unwrap();
        assert_eq!(std::fs::metadata(folder.join("imgcat.exe")).unwrap().len(), len, "the old link keeps its length");
        ensure(&dir).unwrap();
        assert!(times(&folder).iter().all(|(l, _)| *l == longer.len() as u64), "every name refreshed");
        assert_eq!(std::fs::read(folder.join("it2check.exe")).unwrap(), longer);
        assert_eq!(std::fs::read_to_string(folder.join("notes.txt")).unwrap(), "mine", "never touched");
    }

    #[test]
    fn non_unicode_session_path_returns_none() {
        use std::os::windows::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_wide(&[0x43, 0xD800, 0x3B, 0x44]);
        assert_eq!(session_path(Some(&bad), "C:\\Windows", "C:\\T\\utilities"), None);
        assert_eq!(session_path(Some(OsStr::new("C:\\W")), "C:\\Windows", "C:\\T\\utilities").as_deref(), Some("C:\\W;C:\\T\\utilities"));
    }

    fn with_program(name: &str, exe: &str) -> (crate::test_tmp::TempDir, std::path::PathBuf) {
        let dir = crate::test_tmp::TempDir::new(name);
        let system = std::path::PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32");
        std::fs::copy(system.join(exe), dir.join(EXE)).unwrap();
        let src = system.join(exe);
        (dir, src)
    }

    fn grow(dir: &Path, from: &Path) -> Vec<u8> {
        let mut longer = std::fs::read(from).unwrap();
        longer.extend_from_slice(&[0u8; 4096]);
        std::fs::remove_file(dir.join(EXE)).unwrap();
        std::fs::write(dir.join(EXE), &longer).unwrap();
        longer
    }

    #[test]
    fn network_and_relative_folders_are_refused() {
        for p in ["\\\\nohost.invalid\\share\\Termurion", "//nohost.invalid/share/Termurion", "\\\\?\\UNC\\nohost.invalid\\share\\Termurion", "\\\\?\\GLOBALROOT\\Device\\Mup\\nohost.invalid\\s"] {
            let t = std::time::Instant::now();
            let e = ensure(Path::new(p)).unwrap_err();
            assert!(e.contains("network folder"), "{p}: {e}");
            assert!(t.elapsed() < std::time::Duration::from_millis(500), "{p}: nothing probed");
        }
        for p in ["", "rel-termurion", "\\rooted-termurion", "C:rel-termurion"] {
            let e = ensure(Path::new(p)).unwrap_err();
            assert!(e.contains("not a local folder"), "{p}: {e}");
        }
        assert!(!Path::new("rel-termurion").exists() && !Path::new("utilities").exists(), "nothing made in the working folder");

        let (dir, _) = with_program("termurion-utilities-verbatim", "where.exe");
        let verbatim = std::path::PathBuf::from(format!("\\\\?\\{}", dir.display()));
        let done = ensure(&verbatim).unwrap();
        assert_eq!(done.folder, dir.join(FOLDER));
        assert!(done.failed.is_empty());

        let (dir, _) = with_program("termurion-utilities-file", "where.exe");
        std::fs::write(dir.join(FOLDER), "mine").unwrap();
        assert!(ensure(&dir).is_err());
        assert_eq!(std::fs::read_to_string(dir.join(FOLDER)).unwrap(), "mine");
    }

    #[test]
    fn refresh_failures_are_reported() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, from) = with_program("termurion-utilities-held", "PING.EXE");
        let folder = ensure(&dir).unwrap().folder;

        let mut running = std::process::Command::new(folder.join("imgls.exe"))
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(folder.join("imgcat.exe")).unwrap();
        let longer = grow(&dir, &from);
        let done = ensure(&dir).unwrap();
        assert_eq!(done.failed.len(), 1, "{:?}", done.failed);
        assert!(done.failed[0].starts_with("imgcat.exe: "), "{:?}", done.failed);
        for name in crate::util_cli::NAMES.iter().filter(|n| **n != "imgcat") {
            assert_eq!(std::fs::metadata(folder.join(format!("{name}.exe"))).unwrap().len(), longer.len() as u64, "{name}");
        }
        eprintln!("MEASURED: running imgls.exe set aside as .old: {}", folder.join("imgls.exe.old").exists());
        assert!(running.try_wait().unwrap().is_none(), "the utility was running throughout");
        let _ = running.kill();
        let _ = running.wait();
        drop(held);
        std::fs::write(folder.join("imgls.exe.old"), "set aside").unwrap();
        let done = ensure(&dir).unwrap();
        assert!(done.failed.is_empty(), "{:?}", done.failed);
        assert_eq!(std::fs::read(folder.join("imgcat.exe")).unwrap(), longer);
        assert!(!folder.join("imgls.exe.old").exists(), "set-aside files go at the next start");

        std::fs::remove_file(folder.join("it2ul.exe")).unwrap();
        std::fs::create_dir(folder.join("it2ul.exe")).unwrap();
        std::fs::write(folder.join("it2ul.exe").join("mine.txt"), "mine").unwrap();
        let done = ensure(&dir).unwrap();
        assert_eq!(done.failed, vec!["it2ul.exe: a folder has this name".to_string()]);
        assert_eq!(std::fs::read_to_string(folder.join("it2ul.exe").join("mine.txt")).unwrap(), "mine");
        std::fs::remove_dir_all(folder.join("it2ul.exe")).unwrap();

        let privs = std::process::Command::new("whoami").arg("/priv").output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        if privs.lines().any(|l| l.starts_with("SeRestorePrivilege") && l.trim_end().ends_with("Enabled")) {
            eprintln!("MEASURED: SeRestorePrivilege is enabled for this token; the read-only folder case is not observable here");
            return;
        }
        struct Deny<'a>(&'a Path);
        impl Drop for Deny<'_> {
            fn drop(&mut self) {
                let _ = std::process::Command::new("icacls").arg(self.0).args(["/remove:d", "*S-1-1-0"]).output();
            }
        }
        let deny = Deny(&folder);
        let denied = std::process::Command::new("icacls").arg(&folder).args(["/deny", "*S-1-1-0:(WD,AD)"]).output().unwrap();
        assert!(denied.status.success(), "{}", String::from_utf8_lossy(&denied.stdout));
        grow(&dir, &from);
        let done = ensure(&dir).unwrap();
        assert_eq!(done.failed.len(), crate::util_cli::NAMES.len(), "{:?}", done.failed);
        for (f, name) in done.failed.iter().zip(crate::util_cli::NAMES) {
            assert!(f.starts_with(&format!("{name}.exe: ")), "{f}");
        }
        drop(deny);
    }
}
