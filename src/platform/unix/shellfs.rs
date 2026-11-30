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
fn move_across_fs(local: &crate::localfs::LocalPath, dest: &crate::localfs::LocalPath, st: &crate::localfs::Stat) -> std::io::Result<()> {
    use std::io;
    if st.is_link {
        let target = crate::localfs::read_link(local).ok_or_else(|| io::Error::other("could not read symlink target"))?;
        std::os::unix::fs::symlink(&target, dest.path())?;
        if let Err(e) = crate::localfs::remove_unfollowed(&crate::localfs::Unfollowed::from(local.clone())) {
            let _ = crate::localfs::remove_unfollowed(&crate::localfs::Unfollowed::from(dest.clone()));
            return Err(e);
        }
        return Ok(());
    }
    if st.is_file {
        let mut src = crate::localfs::open(local)?;
        let mut dst = crate::localfs::open_custom(dest, |o| {
            o.write(true).create_new(true);
        })?;
        if let Err(e) = io::copy(&mut src, &mut dst) {
            drop(dst);
            let _ = crate::localfs::remove_file(dest);
            return Err(e);
        }
        drop(dst);
        drop(src);
        if let Err(e) = crate::localfs::remove_file(local) {
            let _ = crate::localfs::remove_file(dest);
            return Err(e);
        }
        return Ok(());
    }
    if st.is_dir {
        crate::localfs::copy_dir_no_follow(local, dest, &|t, l| std::os::unix::fs::symlink(t, l))?;
        if let Err(e) = crate::localfs::remove_dir_all(local) {
            let _ = crate::localfs::remove_dir_all(dest);
            return Err(e);
        }
        return Ok(());
    }
    Err(io::Error::other("cannot move special file across filesystems"))
}

#[cfg(any(test, not(target_os = "macos")))]
fn move_for_trash(local: &crate::localfs::LocalPath, dest: &crate::localfs::LocalPath, st: &crate::localfs::Stat) -> std::io::Result<()> {
    match crate::localfs::rename_no_replace(local, dest) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => move_across_fs(local, dest, st),
        Err(e) => Err(e),
    }
}

#[cfg(any(test, not(target_os = "macos")))]
fn xdg_trash_into(local: &crate::localfs::LocalPath, trash_dir: &Path) -> std::io::Result<PathBuf> {
    xdg_trash_into_with(local, trash_dir, &move_for_trash)
}

#[cfg(any(test, not(target_os = "macos")))]
fn xdg_trash_into_with(
    local: &crate::localfs::LocalPath,
    trash_dir: &Path,
    mover: &dyn Fn(&crate::localfs::LocalPath, &crate::localfs::LocalPath, &crate::localfs::Stat) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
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

        match mover(local, &dest_path, &st) {
            Ok(()) => return Ok(dest_path.into_path_buf()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = crate::localfs::remove_file(&info_path);
                continue;
            }
            Err(e) => {
                let _ = crate::localfs::remove_file(&info_path);
                return Err(e);
            }
        }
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
    fn recycle_ignores_missing_and_unjudged_without_touching_real_trash() {
        let td = TempDir::new("recycle-noop");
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

        // Directory is moved into Trash cleanly.
        let sub = td.path().join("folder");
        std::fs::create_dir_all(sub.join("inner")).unwrap();
        std::fs::write(sub.join("inner/item.txt"), b"inside").unwrap();
        let l_dir = crate::localfs::LocalPath::judge(&sub).unwrap();
        let d_dir = xdg_trash_into(&l_dir, &trash).unwrap();
        assert!(!sub.exists());
        assert_eq!(std::fs::read(d_dir.join("inner/item.txt")).unwrap(), b"inside");

        assert_eq!(percent_encode_path(Path::new("/tmp/a b/caf\u{e9}")), "/tmp/a%20b/caf%C3%A9");
    }

    #[test]
    fn xdg_trash_handles_exdev_and_race_collisions() {
        let td = TempDir::new("xdg-exdev");
        let trash = td.path().join("Trash");

        // Regular file across filesystems.
        let f = td.path().join("cross.txt");
        std::fs::write(&f, b"cross-fs").unwrap();
        let lf = crate::localfs::LocalPath::judge(&f).unwrap();
        let df = xdg_trash_into_with(&lf, &trash, &move_across_fs).unwrap();
        assert!(!f.exists());
        assert_eq!(std::fs::read(&df).unwrap(), b"cross-fs");

        // Dangling symlink across filesystems.
        let sym = td.path().join("dangling.sym");
        std::os::unix::fs::symlink(td.path().join("no-such-target"), &sym).unwrap();
        let ls = crate::localfs::LocalPath::judge(&sym).unwrap();
        let ds = xdg_trash_into_with(&ls, &trash, &move_across_fs).unwrap();
        assert!(sym.symlink_metadata().is_err());
        assert_eq!(std::fs::read_link(&ds).unwrap(), td.path().join("no-such-target"));

        // Non-empty directory with nested file and symlink across filesystems.
        let dir = td.path().join("tree");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub/a.txt"), b"abc").unwrap();
        std::os::unix::fs::symlink(Path::new("a.txt"), dir.join("sub/link.txt")).unwrap();
        let ld = crate::localfs::LocalPath::judge(&dir).unwrap();
        let dd = xdg_trash_into_with(&ld, &trash, &move_across_fs).unwrap();
        assert!(!dir.exists());
        assert_eq!(std::fs::read(dd.join("sub/a.txt")).unwrap(), b"abc");
        assert_eq!(std::fs::read_link(dd.join("sub/link.txt")).unwrap(), Path::new("a.txt"));

        // Simulated AlreadyExists race retries the next unique suffix and cleans stale .trashinfo.
        let r = td.path().join("race.txt");
        std::fs::write(&r, b"raced").unwrap();
        let lr = crate::localfs::LocalPath::judge(&r).unwrap();
        let attempts = std::cell::Cell::new(0);
        let dr = xdg_trash_into_with(&lr, &trash, &|src, dst, st| {
            let n = attempts.get();
            attempts.set(n + 1);
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
            }
            move_for_trash(src, dst, st)
        })
        .unwrap();
        assert_eq!(dr.file_name().unwrap(), "race.2.txt");
        assert!(!trash.join("info/race.txt.trashinfo").exists());
        assert!(trash.join("info/race.2.txt.trashinfo").is_file());

        // Move failure removes .trashinfo and leaves the source intact.
        let fail_f = td.path().join("fail.txt");
        std::fs::write(&fail_f, b"keep").unwrap();
        let l_fail = crate::localfs::LocalPath::judge(&fail_f).unwrap();
        let err = xdg_trash_into_with(&l_fail, &trash, &|_, _, _| Err(std::io::Error::other("io fail"))).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Other);
        assert!(fail_f.exists());
        assert!(!trash.join("info/fail.txt.trashinfo").exists());

        // EXDEV directory collision preserves the pre-existing Trash directory entry.
        let existing_dir = trash.join("files/dir_race");
        std::fs::create_dir_all(&existing_dir).unwrap();
        std::fs::write(existing_dir.join("keep.txt"), b"preserve").unwrap();
        let src_dir = td.path().join("dir_race");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(src_dir.join("new.txt"), b"incoming").unwrap();
        let l_src_dir = crate::localfs::LocalPath::judge(&src_dir).unwrap();
        let l_existing = crate::localfs::LocalPath::judge(&existing_dir).unwrap();
        let st_dir = crate::localfs::lstat(&l_src_dir).unwrap();
        let race_err = move_across_fs(&l_src_dir, &l_existing, &st_dir).unwrap_err();
        assert_eq!(race_err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(existing_dir.join("keep.txt")).unwrap(), b"preserve");
        assert!(src_dir.join("new.txt").exists());
    }
}
