//! Unix Trash (`NSFileManager::trashItemAtURL` on macOS, `gio trash` / XDG Trash on Linux)
//! and home folders (`Desktop`, `Downloads`).

use std::path::{Path, PathBuf};

use super::super::Unsupported;
use crate::script_archive::Stat;

/// The home folder's Desktop, when there is one.
pub fn desktop() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME")?).join("Desktop");
    dir.is_dir().then_some(dir)
}

/// Moves `path` to the Trash (ignoring errors as iTerm2 ignores `trashItemAtURL:` errors).
/// Refuses unjudged paths (e.g. network/auto-mount paths).
pub fn recycle(path: &Path) -> Result<(), Unsupported> {
    let Some(local) = crate::localfs::LocalPath::judge(path) else {
        return Ok(());
    };
    let _ = recycle_local(&local);
    Ok(())
}

#[cfg(target_os = "macos")]
fn recycle_local(local: &crate::localfs::LocalPath) -> Option<PathBuf> {
    use objc2::rc::Retained;
    use objc2_foundation::{NSFileManager, NSString, NSURL};

    let abs = if local.path().is_absolute() {
        local.path().to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(local.path())
    };
    let p_str = abs.to_str()?;
    let url = NSURL::fileURLWithPath(&NSString::from_str(p_str));
    let fm = NSFileManager::defaultManager();
    let mut resulting: Option<Retained<NSURL>> = None;
    let _ = fm.trashItemAtURL_resultingItemURL_error(&url, Some(&mut resulting));
    resulting.and_then(|u| u.path()).map(|s| PathBuf::from(s.to_string()))
}

#[cfg(not(target_os = "macos"))]
fn gio_trash(local: &crate::localfs::LocalPath) -> bool {
    use std::process::{Command, Stdio};
    let Some(gio) = crate::localfs::LocalPath::judge("/usr/bin/gio") else {
        return false;
    };
    if !crate::localfs::is_file(&gio) {
        return false;
    }
    Command::new(gio.path())
        .arg("trash")
        .arg("--")
        .arg(local.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(target_os = "macos"))]
fn xdg_trash_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            return Some(p.join("Trash"));
        }
    }
    let home = std::env::var_os("HOME").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(home).join(".local/share/Trash"))
}

#[cfg(any(test, not(target_os = "macos")))]
fn percent_encode_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt;
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(any(test, not(target_os = "macos")))]
fn deletion_date() -> String {
    // SAFETY: `time` and `localtime_r` write scalar/struct values into local stack storage.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return "1970-01-01T00:00:00".to_string();
        }
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

#[cfg(any(test, not(target_os = "macos")))]
fn unique_trash_name(base: &str, n: usize) -> String {
    if n <= 1 {
        return base.to_string();
    }
    match base.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem}.{n}.{ext}"),
        _ => format!("{base}.{n}"),
    }
}

#[cfg(any(test, not(target_os = "macos")))]
fn xdg_trash_into(local: &crate::localfs::LocalPath, trash_dir: &Path) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let st = crate::localfs::lstat(local)?;
    let trash = crate::localfs::judge_io(trash_dir)?;
    let files_dir = trash.join("files").ok_or_else(crate::localfs::refused)?;
    let info_dir = trash.join("info").ok_or_else(crate::localfs::refused)?;
    crate::localfs::create_dir_all(&files_dir)?;
    crate::localfs::create_dir_all(&info_dir)?;

    let abs = if local.path().is_absolute() {
        local.path().to_path_buf()
    } else {
        std::env::current_dir()?.join(local.path())
    };
    let base = local.path().file_name().map(|n| n.to_string_lossy().into_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| "item".to_string());
    let encoded = percent_encode_path(&abs);
    let date = deletion_date();

    for n in 1..10_000 {
        let name = unique_trash_name(&base, n);
        let Some(info_path) = info_dir.child(format!("{name}.trashinfo")) else { continue };
        let Some(dest_path) = files_dir.child(&name) else { continue };
        if crate::localfs::lstat(&dest_path).is_ok() {
            continue;
        }
        let mut info_file = match crate::localfs::open_custom(&info_path, |o| {
            o.write(true).create_new(true);
        }) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        };
        let body = format!("[Trash Info]\nPath={encoded}\nDeletionDate={date}\n");
        if let Err(e) = info_file.write_all(body.as_bytes()) {
            drop(info_file);
            let _ = crate::localfs::remove_file(&info_path);
            return Err(e);
        }
        drop(info_file);

        let moved = match crate::localfs::rename(local, &dest_path) {
            Ok(()) => Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) && st.is_file && !st.is_link => {
                crate::localfs::copy(local, &dest_path).and_then(|_| crate::localfs::remove_file(local)).inspect_err(|_| {
                    let _ = crate::localfs::remove_file(&dest_path);
                })
            }
            Err(e) => Err(e),
        };
        return match moved {
            Ok(()) => Ok(dest_path.into_path_buf()),
            Err(e) => {
                let _ = crate::localfs::remove_file(&info_path);
                Err(e)
            }
        };
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "could not allocate unique trash entry"))
}

#[cfg(not(target_os = "macos"))]
fn recycle_local(local: &crate::localfs::LocalPath) -> Option<PathBuf> {
    if crate::localfs::lstat(local).is_err() {
        return None;
    }
    if gio_trash(local) {
        return None;
    }
    let trash_dir = xdg_trash_dir()?;
    xdg_trash_into(local, &trash_dir).ok()
}

/// Nothing says which app edits `.py`; the caller reveals the file instead.
pub fn edit_app_name() -> Option<String> {
    None
}

/// A symbolic link.
pub fn is_reparse(p: &Path) -> bool {
    p.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink())
}

/// A name is its own on Unix: the entry's last part, when the entry exists (a link not followed).
pub fn final_name(p: &Path) -> Option<String> {
    p.symlink_metadata().ok()?;
    Some(p.file_name()?.to_string_lossy().into_owned())
}

/// Renames `tmp` over `target` inside the judged folder through an unfollowed handle on the
/// folder itself, refusing if the folder's `(dev, ino)` identity changed since judgment.
pub fn replace_in_folder(folder: &Path, judged: Option<(u32, u64)>, tmp: &str, target: &str) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let folder = crate::localfs::judge_io(folder)?;
    let _ = folder.unfollowed(tmp).ok_or_else(crate::localfs::refused)?;
    let _ = folder.unfollowed(target).ok_or_else(crate::localfs::refused)?;
    let dir = crate::localfs::open_unfollowed(&crate::localfs::Unfollowed::from(folder.clone()), |o| {
        o.read(true);
    })?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `dir` is a valid open descriptor and `st` is writable.
    if unsafe { libc::fstat(dir.as_raw_fd(), &mut st) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Err(std::io::Error::other("the folder is not a folder"));
    }
    let now = super::files::stat_id(&st);
    if judged != Some(now) {
        return Err(std::io::Error::other("the folder is not the one that was judged"));
    }
    let c_tmp = std::ffi::CString::new(std::ffi::OsStr::new(tmp).as_bytes()).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let c_target = std::ffi::CString::new(std::ffi::OsStr::new(target).as_bytes()).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `dir` is an open directory fd and both C strings are NUL-terminated single file names.
    if unsafe { libc::renameat(dir.as_raw_fd(), c_tmp.as_ptr(), dir.as_raw_fd(), c_target.as_ptr()) } < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// The home folder's Downloads, when there is one.
pub fn downloads() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("HOME")?).join("Downloads");
    dir.is_dir().then_some(dir)
}

#[cfg(test)]
pub fn short_name(_p: &Path) -> Option<String> {
    None
}

/// A staging folder's entries for `sa::unsafe_entry`, never following a link: a symbolic link, a
/// folder, or a file with its hard link count. A folder that cannot be read reads as a link, so the
/// archive is refused.
pub fn stage_entries(dir: &Path) -> Vec<(String, Stat)> {
    use std::os::unix::fs::MetadataExt;
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![(String::new(), Stat::Reparse)] };
    rd.flatten()
        .map(|e| {
            let stat = match e.path().symlink_metadata() {
                Err(_) => Stat::Reparse,
                Ok(m) if m.file_type().is_symlink() => Stat::Reparse,
                Ok(m) if m.is_dir() => Stat::Dir,
                Ok(m) => Stat::File { links: u32::try_from(m.nlink()).unwrap_or(u32::MAX) },
            };
            (e.file_name().to_string_lossy().into_owned(), stat)
        })
        .collect()
}

#[cfg(test)]
mod recycle_tests {
    use super::*;
    use crate::test_tmp::TempDir;

    #[test]
    fn recycle_moves_file_and_ignores_missing() {
        let td = TempDir::new("recycle");
        let f = td.file("termurion-recycle-test.txt");
        std::fs::write(&f, b"bye").unwrap();
        let local = crate::localfs::LocalPath::judge(&f).unwrap();
        let trashed = recycle_local(&local);
        assert!(!f.exists(), "recycled file should no longer exist at {}", f.display());
        if let Some(t) = trashed {
            let _ = std::fs::remove_file(&t);
            #[cfg(not(target_os = "macos"))]
            if let Some(name) = t.file_name()
                && let Some(trash) = t.parent().and_then(|p| p.parent())
            {
                let _ = std::fs::remove_file(trash.join("info").join(format!("{}.trashinfo", name.to_string_lossy())));
            }
        }
        assert!(recycle(&td.file("missing.txt")).is_ok());
        assert!(recycle(Path::new("//server/share/x")).is_ok());
    }

    #[test]
    fn xdg_trash_writes_spec_info_and_handles_collisions() {
        let td = TempDir::new("xdg-trash");
        let trash = td.path().join("Trash");
        let f1 = td.path().join("a b.txt");
        std::fs::write(&f1, b"first").unwrap();
        let l1 = crate::localfs::LocalPath::judge(&f1).unwrap();
        let d1 = xdg_trash_into(&l1, &trash).unwrap();
        assert!(!f1.exists());
        assert_eq!(std::fs::read(&d1).unwrap(), b"first");
        let info1 = std::fs::read_to_string(trash.join("info/a b.txt.trashinfo")).unwrap();
        assert!(info1.starts_with("[Trash Info]\nPath="), "{info1}");
        assert!(info1.contains("a%20b.txt\nDeletionDate="), "{info1}");

        // Second file with the same name gets a unique name without overwriting the first.
        std::fs::write(&f1, b"second").unwrap();
        let l2 = crate::localfs::LocalPath::judge(&f1).unwrap();
        let d2 = xdg_trash_into(&l2, &trash).unwrap();
        assert_ne!(d1, d2);
        assert_eq!(std::fs::read(&d1).unwrap(), b"first");
        assert_eq!(std::fs::read(&d2).unwrap(), b"second");
        assert!(trash.join("info").join(format!("{}.trashinfo", d2.file_name().unwrap().to_string_lossy())).is_file());

        // Symlink is moved as a symlink without touching its target.
        let target = td.path().join("keep.txt");
        std::fs::write(&target, b"stay").unwrap();
        let link = td.path().join("sym.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let l_sym = crate::localfs::LocalPath::judge(&link).unwrap();
        let d_sym = xdg_trash_into(&l_sym, &trash).unwrap();
        assert!(link.symlink_metadata().is_err());
        assert!(d_sym.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&target).unwrap(), b"stay");

        assert_eq!(percent_encode_path(Path::new("/tmp/a b/caf\u{e9}")), "/tmp/a%20b/caf%C3%A9");
    }
}
