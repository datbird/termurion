//! Unix folders and files of the debug log: a per-user log folder, an owner-only file that is never
//! written through a link, its cap and `.old` generation, and the lock every disk write takes.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::dlog::{could_not_open, write, Write3, EXIT_FOOTER, FILE_NAME, MAX_FILE, OLD_NAME};
use crate::localfs::{self, LocalPath};

/// The per-user log folder: `~/Library/Logs/Termurion` on macOS, `$XDG_STATE_HOME/termurion` or
/// `~/.local/state/termurion` on Linux.
pub fn log_dirs_with(env: &dyn Fn(&str) -> Option<String>) -> Vec<LocalPath> {
    let home = env("HOME").filter(|h| Path::new(h).is_absolute());
    let base = if cfg!(target_os = "macos") {
        home.map(|h| Path::new(&h).join("Library").join("Logs").join("Termurion"))
    } else {
        let xdg = env("XDG_STATE_HOME").filter(|x| Path::new(x).is_absolute());
        xdg.map(|x| Path::new(&x).join("termurion")).or_else(|| home.map(|h| Path::new(&h).join(".local").join("state").join("termurion")))
    };
    let Some(dir) = base.and_then(LocalPath::judge) else { return Vec::new() };
    if localfs::create_dir_all(&dir).is_err() {
        return Vec::new();
    }
    vec![dir]
}

pub fn log_dirs() -> Vec<LocalPath> {
    log_dirs_with(&|k| std::env::var(k).ok())
}

/// One lock for every disk write of the log, so a second save never interleaves with the first.
pub(crate) static SAVE: Mutex<()> = Mutex::new(());

/// How long the exit save waits for a save already running.
const EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

pub(crate) fn remove_old_files() {
    let _one = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    for dir in log_dirs() {
        if let Some(f) = dir.unfollowed(FILE_NAME) {
            let _ = localfs::remove_unfollowed(&f);
        }
    }
}

/// The disk side of `write`: a new file is owner-only and never made through a link.
struct Disk {
    file: localfs::Unfollowed,
    handle: Option<std::fs::File>,
}

impl Write3 for Disk {
    fn create(&mut self, _: &Path) -> std::io::Result<()> {
        self.handle = None;
        match localfs::remove_unfollowed(&self.file) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        self.handle = Some(localfs::create_owner_only(&self.file)?);
        Ok(())
    }

    fn append(&mut self, _: &Path, chunk: &[u8]) -> std::io::Result<()> {
        use std::io::Write;
        match self.handle.as_mut() {
            Some(f) => f.write_all(chunk),
            None => Err(std::io::Error::other("no file is open for the log")),
        }
    }
}

/// Opens the log for appending without following a link; None when it is not there or not ours
/// (a plain file of this user, mode 0600, one name).
fn open_ours(file: &localfs::Unfollowed) -> Option<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let f = std::fs::OpenOptions::new().read(true).append(true).custom_flags(libc::O_NOFOLLOW).open(file.path()).ok()?;
    let m = f.metadata().ok()?;
    // SAFETY: geteuid has no arguments and cannot fail.
    let me = unsafe { libc::geteuid() };
    (m.is_file() && m.uid() == me && m.mode() & 0o077 == 0 && m.nlink() == 1).then_some(f)
}

/// Saves into one folder; the file's path. A file that is not ours is moved aside, and one the new
/// text would push past `cap` becomes the `.old` generation.
pub fn save_in_capped(dir: &LocalPath, header: &str, body: &str, footer: &str, append: bool, cap: u64) -> Result<PathBuf, String> {
    let file = dir.unfollowed(FILE_NAME).ok_or_else(|| could_not_open(dir.path()))?;
    let incoming = (header.len() + body.len() + footer.len()) as u64;
    let mut handle = None;
    if std::fs::symlink_metadata(file.path()).is_ok() {
        match open_ours(&file) {
            Some(f) if append && f.metadata().map_or(0, |m| m.len()) + incoming <= cap => handle = Some(f),
            Some(f) if append => {
                drop(f);
                let old = dir.unfollowed(OLD_NAME).ok_or_else(|| could_not_open(dir.path()))?;
                match localfs::remove_unfollowed(&old) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.to_string()),
                }
                localfs::rename_unfollowed(&file, &old).map_err(|e| e.to_string())?;
            }
            Some(_) => {}
            None => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                let to = dir.unfollowed(format!("debuglog.stale-{}-{}.txt", now.as_secs(), now.subsec_nanos())).ok_or_else(|| could_not_open(dir.path()))?;
                localfs::rename_unfollowed(&file, &to).map_err(|e| e.to_string())?;
            }
        }
    }
    let exists = handle.is_some();
    let mut disk = Disk { file: file.clone(), handle };
    write(file.path(), header, body, footer, append, exists, &mut disk)?;
    Ok(file.path().to_path_buf())
}

pub fn save_in(dir: &LocalPath, header: &str, body: &str, footer: &str, append: bool) -> Result<PathBuf, String> {
    save_in_capped(dir, header, body, footer, append, MAX_FILE)
}

/// A small owner-only file in the log folder (the state size files): replaced when it exists,
/// never written through a link.
pub fn save_private(name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    let _one = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    let mut first_error = None;
    for dir in log_dirs() {
        let Some(file) = dir.unfollowed(name) else { continue };
        let made = match localfs::remove_unfollowed(&file) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
        .and_then(|()| localfs::create_owner_only(&file))
        .and_then(|mut f| f.write_all(bytes));
        match made {
            Ok(()) => return Ok(file.path().to_path_buf()),
            Err(e) => {
                first_error.get_or_insert(e.to_string());
            }
        }
    }
    Err(first_error.unwrap_or_else(|| could_not_open(Path::new(name))))
}

/// Saves into the first folder that takes it.
pub fn save(header: &str, body: &str, footer: &str, append: bool) -> Result<PathBuf, String> {
    let _one = SAVE.lock().unwrap_or_else(|e| e.into_inner());
    save_locked(header, body, footer, append)
}

fn save_locked(header: &str, body: &str, footer: &str, append: bool) -> Result<PathBuf, String> {
    let mut first_error = None;
    for dir in log_dirs() {
        match save_in(&dir, header, body, footer, append) {
            Ok(p) => return Ok(p),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| could_not_open(Path::new(FILE_NAME))))
}

/// The exit save: a save already running finishes first; give up after EXIT_WAIT.
pub fn save_at_exit(taken: Option<(String, String)>, append: &dyn Fn() -> bool) {
    if let Some((h, b)) = taken {
        let start = std::time::Instant::now();
        let guard = loop {
            match SAVE.try_lock() {
                Ok(g) => break Some(g),
                Err(std::sync::TryLockError::Poisoned(p)) => break Some(p.into_inner()),
                Err(std::sync::TryLockError::WouldBlock) if start.elapsed() < EXIT_WAIT => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(std::sync::TryLockError::WouldBlock) => break None,
            }
        };
        if guard.is_some() {
            let _ = save_locked(&h, &b, EXIT_FOOTER, append());
        }
    }
}

/// The debug output is a Windows call; nothing on Unix reads it.
pub fn debug_output(_text: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tm-logstore-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_log_folder_follows_the_os_rules() {
        let home = scratch("home");
        let h = home.to_string_lossy().into_owned();
        let state = home.join("state");
        let s = state.to_string_lossy().into_owned();
        let env = |xdg: bool| {
            let (h, s) = (h.clone(), s.clone());
            move |k: &str| match k {
                "HOME" => Some(h.clone()),
                "XDG_STATE_HOME" if xdg => Some(s.clone()),
                _ => None,
            }
        };
        let got = log_dirs_with(&env(true));
        let plain = log_dirs_with(&env(false));
        if cfg!(target_os = "macos") {
            assert_eq!(got[0].path(), home.join("Library/Logs/Termurion"));
            assert_eq!(plain[0].path(), home.join("Library/Logs/Termurion"));
        } else {
            assert_eq!(got[0].path(), state.join("termurion"));
            assert_eq!(plain[0].path(), home.join(".local/state/termurion"));
        }
        assert!(got[0].path().is_dir());
        assert!(log_dirs_with(&|_| None).is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_save_writes_an_owner_only_file_and_appends() {
        use std::os::unix::fs::PermissionsExt;
        let d = scratch("save");
        let dir = LocalPath::judge(&d).unwrap();
        let p = save_in(&dir, "H1\n", "body1\n", "F1\n", false).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "H1\nbody1\nF1\n");
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        save_in(&dir, "H2\n", "body2\n", "F2\n", true).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "H1\nbody1\nF1\nH2\nbody2\nF2\n");
        save_in(&dir, "H3\n", "", "", false).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "H3\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_link_at_the_log_name_is_never_written_through() {
        let d = scratch("link");
        let target = d.join("victim.txt");
        std::fs::write(&target, "keep").unwrap();
        std::os::unix::fs::symlink(&target, d.join(FILE_NAME)).unwrap();
        let dir = LocalPath::judge(&d).unwrap();
        save_in(&dir, "H\n", "b\n", "F\n", true).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        assert_eq!(std::fs::read_to_string(d.join(FILE_NAME)).unwrap(), "H\nb\nF\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_full_file_becomes_the_old_generation() {
        let d = scratch("cap");
        let dir = LocalPath::judge(&d).unwrap();
        save_in_capped(&dir, "aaaa", "", "", false, 10).unwrap();
        save_in_capped(&dir, "bbbbbbbb", "", "", true, 10).unwrap();
        assert_eq!(std::fs::read_to_string(d.join(OLD_NAME)).unwrap(), "aaaa");
        assert_eq!(std::fs::read_to_string(d.join(FILE_NAME)).unwrap(), "bbbbbbbb");
        let _ = std::fs::remove_dir_all(&d);
    }
}
