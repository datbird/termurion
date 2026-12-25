//! Unix twins of the file calls behind `localfs`. What has no Unix meaning yet says so.

use std::ffi::{CStr, CString, OsStr};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use super::super::files::Beneath;
use crate::localfs::{FileId, LocalPath, Unfollowed};

fn unsupported<T>(feature: &'static str) -> io::Result<T> {
    Err(io::Error::other(String::from(super::super::Unsupported { feature, plural: false })))
}

/// A Finder alias file (not a symbolic link) and where it points: Some on macOS when `path` is one,
/// with Err when its target cannot be found. Linux has no such files.
pub fn finder_alias(path: &std::path::Path) -> Option<Result<PathBuf, String>> {
    #[cfg(target_os = "macos")]
    return super::super::macos::alias::finder_alias(path);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}

/// Computes a stable `(dev, ino)` identity from `libc::stat` for `Stat::id` and folder checks.
pub(crate) fn stat_id(st: &libc::stat) -> (u32, u64) {
    let dev = st.st_dev as u64;
    (((dev >> 32) ^ dev) as u32, st.st_ino as u64)
}

/// Makes a folder and the ones above it that are missing, mode 0700 (this user alone).
pub fn create_private_dir_all(p: &LocalPath) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(p.path())
}

/// Opens the entry itself without following a symbolic link (`O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK`).
pub fn open_unfollowed(p: &Unfollowed, configure: impl FnOnce(&mut OpenOptions)) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = OpenOptions::new();
    configure(&mut options);
    options.custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK).open(p.path())
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor the call just returned, owned by no one else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_at(dir: &OwnedFd, name: &CStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: an open folder and a NUL-terminated name.
    owned(unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC) })
}

/// The type bits of the entry `name` itself.
fn kind_at(dir: &OwnedFd, name: &CStr) -> io::Result<libc::mode_t> {
    // SAFETY: an open folder, a NUL-terminated name and room for the answer.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st.st_mode & libc::S_IFMT)
}

fn list_fd(dir: OwnedFd, max: usize) -> io::Result<Beneath> {
    // A second descriptor for the stream, which closes the one it is given.
    let copy = dir.try_clone()?.into_raw_fd();
    // SAFETY: a folder descriptor handed over to the stream.
    let stream = unsafe { libc::fdopendir(copy) };
    if stream.is_null() {
        let e = io::Error::last_os_error();
        // SAFETY: the stream did not take it.
        drop(unsafe { OwnedFd::from_raw_fd(copy) });
        return Err(e);
    }
    let mut names = Vec::new();
    while names.len() <= max {
        // SAFETY: an open stream; the entry is read before the next call.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `d_name` is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        if kind_at(&dir, name).is_ok_and(|k| k == libc::S_IFREG || k == libc::S_IFDIR || k == libc::S_IFLNK) {
            names.push(OsStr::from_bytes(name.to_bytes()).to_os_string());
        }
    }
    // SAFETY: opened above, closed once.
    unsafe { libc::closedir(stream) };
    Ok(Beneath::Dir(names))
}

pub fn open_beneath(root: &LocalPath, parts: &[&OsStr], id: FileId, max: usize) -> io::Result<Beneath> {
    use std::os::unix::fs::OpenOptionsExt;
    let root = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(root.path())?;
    if crate::localfs::file_id_of(&root) != Some(id) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut dir = OwnedFd::from(root);
    let Some((last, way)) = parts.split_last() else { return list_fd(dir, max) };
    let name = |n: &OsStr| CString::new(n.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::NotFound));
    for part in way {
        dir = open_at(&dir, &name(part)?, libc::O_DIRECTORY)?;
    }
    let last = name(last)?;
    match kind_at(&dir, &last)? {
        libc::S_IFLNK => {
            let mut text = vec![0u8; 4096];
            // SAFETY: an open folder, a NUL-terminated name and a buffer of the length given.
            let n = unsafe { libc::readlinkat(dir.as_raw_fd(), last.as_ptr(), text.as_mut_ptr().cast(), text.len()) };
            text.truncate(usize::try_from(n).map_err(|_| io::Error::last_os_error())?);
            Ok(Beneath::Link(PathBuf::from(std::ffi::OsString::from_vec(text))))
        }
        libc::S_IFDIR => list_fd(open_at(&dir, &last, libc::O_DIRECTORY)?, max),
        libc::S_IFREG => Ok(Beneath::File(File::from(open_at(&dir, &last, libc::O_NONBLOCK)?))),
        _ => Ok(Beneath::Other),
    }
}

/// Makes a NEW file at the entry, readable and writable by this user alone (mode 0600), refusing an
/// existing entry (a planted file or link) and never following a link at the name.
pub fn create_owner_only(p: &Unfollowed) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new().write(true).create_new(true).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(p.path())
}

/// `create_new_like`: `O_CREAT | O_EXCL | O_NOFOLLOW` at the permission bits of `like`, then `fchmod` to
/// exactly them (the umask only ever narrows the mode a file is created with). Setuid, setgid and
/// sticky are never copied: the new file is a settings file, not a program.
pub fn create_new_like(p: &Unfollowed, like: Option<&File>) -> io::Result<File> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mode = match like {
        Some(f) => Some(f.metadata()?.permissions().mode() & 0o777),
        None => None,
    };
    let f = OpenOptions::new().write(true).create_new(true).mode(mode.unwrap_or(0o666)).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(p.path())?;
    if let Some(m) = mode {
        f.set_permissions(std::fs::Permissions::from_mode(m))?;
    }
    Ok(f)
}

/// The owner-only access list is a Windows fact; nothing on Unix calls this.
pub fn is_owner_only(_f: &File) -> bool {
    false
}

/// OpenSSH `ssh_config` Include permission check: regular file, owned by root or effective UID,
/// and not group- or world-writable (`mode & 0o022 == 0`).
pub fn is_safe_ssh_include(f: &File) -> bool {
    use std::os::unix::io::AsRawFd;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(f.as_raw_fd(), &mut st) } != 0 {
        return false;
    }
    let is_reg = (st.st_mode & libc::S_IFMT) == libc::S_IFREG;
    let my_uid = unsafe { libc::geteuid() };
    is_reg && (st.st_uid == 0 || st.st_uid == my_uid) && (st.st_mode & 0o022) == 0
}

pub fn link_count(_f: &File) -> io::Result<u32> {
    unsupported("Counting a file's names")
}

pub fn dacl_sddl(_p: &Unfollowed) -> io::Result<String> {
    unsupported("Reading an access list")
}

pub fn dacl_sddl_of(_f: &File) -> io::Result<String> {
    unsupported("Reading an access list")
}

pub fn final_path(_f: &File) -> Option<PathBuf> {
    None
}

/// The bytes free for the person on the file system holding a judged folder (`statvfs`).
pub fn free_space(dir: &LocalPath) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.path().as_os_str().as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from(st.f_bavail).saturating_mul(u64::from(st.f_frsize)))
}

/// Moves `from` to `to` in one step that fails when `to` exists, so nothing can appear at `to`
/// between a check and the move. A file system without that move gets a hard link, which is
/// just as exclusive, then the old name goes.
pub fn rename_no_replace(from: &LocalPath, to: &LocalPath) -> io::Result<()> {
    move_no_replace(from.path(), to.path(), &exclusive_rename_paths, &|a, b| std::fs::hard_link(a, b))
}

fn exclusive_rename_paths(from: &std::path::Path, to: &std::path::Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &std::path::Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e));
    exclusive_rename(&c(from)?, &c(to)?)
}

type Mover<'a> = &'a dyn Fn(&std::path::Path, &std::path::Path) -> io::Result<()>;

/// `rename_no_replace` with the exclusive move and the hard link given (a test fakes them).
fn move_no_replace(from: &std::path::Path, to: &std::path::Path, exclusive: Mover, link: Mover) -> io::Result<()> {
    let unsupported = |e: &io::Error| matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP | libc::EOPNOTSUPP));
    match exclusive(from, to) {
        Err(e) if unsupported(&e) => match link(from, to) {
            Ok(()) => std::fs::remove_file(from),
            // FAT and exFAT have no links either: the old check then rename, the best they allow.
            Err(e) if matches!(e.raw_os_error(), Some(libc::EPERM | libc::ENOTSUP | libc::EOPNOTSUPP | libc::EXDEV)) => {
                if std::fs::symlink_metadata(to).is_ok() {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                std::fs::rename(from, to)
            }
            Err(e) => Err(e),
        },
        done => done,
    }
}

#[cfg(target_os = "linux")]
fn exclusive_rename(from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()> {
    if unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), libc::RENAME_NOREPLACE) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

#[cfg(not(target_os = "linux"))]
fn exclusive_rename(from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()> {
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// macOS mounts `/net/<host>` (the autofs hosts map) and `/Network` on first touch, so a path
/// there is a network path: probing it would contact that host. Linux has no such folders.
pub fn is_auto_mount(path: &str) -> bool {
    cfg!(target_os = "macos") && auto_mount_text(path)
}

/// `/net` or `/Network` (any case, as APFS reads it) as the first folder, after `.` and `..`
/// are read the way the path walks.
fn auto_mount_text(path: &str) -> bool {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    path.starts_with('/') && parts.first().is_some_and(|f| f.eq_ignore_ascii_case("net") || f.eq_ignore_ascii_case("network"))
}

pub fn watch_tree(_dir: &LocalPath, _filter: u32) -> Option<*mut std::ffi::c_void> {
    None
}

pub fn entry_is_reparse(m: &std::fs::Metadata) -> bool {
    m.file_type().is_symlink()
}

pub fn entry_is_hidden(_m: &std::fs::Metadata) -> bool {
    false
}

/// Supports "open" (via the open judge) and "edit" (non-executing text edit); any other verb
/// is rejected.
pub fn shell_verb(verb: &str, p: &LocalPath, cwd: Option<&LocalPath>, background: bool) -> Result<(), String> {
    // The folder only matters to ShellExecute.
    let _ = cwd;
    match verb {
        "open" => {
            // open and xdg-open run programs: the open judge shows those, and hands the opener the
            // canonical path it judged (a link swapped after the judge no longer matters).
            match super::open_judge::judged_open(p.path()) {
                super::open_judge::Judged::Open(real) => crate::platform::shell_open::open_file(&real, background),
                super::open_judge::Judged::Missing(gone) => Err(format!("{} does not exist.", gone.display())),
                super::open_judge::Judged::Reveal(shown) => crate::platform::shell_open::reveal(&shown.to_string_lossy()),
            }
        }
        "edit" => {
            let real = prepare_edit(p)?;
            super::shell_open::edit_file(&real, background)
        }
        _ => Err(format!("Unsupported file verb: {verb}")),
    }
}

#[cfg(target_os = "macos")]
const EDIT_BLOCKED_MAC_TYPES: &[&str] = &[
    "exe", "dll", "so", "dylib", "o", "a", "bin", "elf", "pyc", "pyo", "class", "jar", "wasm", "app", "dmg", "pkg", "mpkg", "scpt", "scptd",
    "terminal", "command", "prefpane", "saver", "qlgenerator", "kext", "plugin", "osax", "webloc", "inetloc", "fileloc", "afploc", "vncloc",
    "ftploc", "mobileconfig", "sparsebundle", "sparseimage", "cdr",
];

#[cfg(not(target_os = "macos"))]
const EDIT_BLOCKED_LINUX_EXTRA: &[&str] = &[
    "html", "htm", "xhtml", "xht", "svg", "svgz", "mht", "mhtml", "xml", "xsl", "xslt", "dll", "so", "dylib", "o", "a", "bin", "elf", "pyc", "pyo",
    "class", "wasm",
];

fn has_blocked_edit_type(path: &std::path::Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        path.extension().is_some_and(|ext| EDIT_BLOCKED_MAC_TYPES.iter().any(|t| ext.eq_ignore_ascii_case(t)))
    }
    #[cfg(not(target_os = "macos"))]
    {
        super::open_judge::named_runnable(path)
            || path.extension().is_some_and(|ext| EDIT_BLOCKED_LINUX_EXTRA.iter().any(|t| ext.eq_ignore_ascii_case(t)))
    }
}

fn is_binary_magic(sample: &[u8]) -> bool {
    sample.starts_with(b"\x7fELF")
        || sample.starts_with(b"\xfe\xed\xfa\xce")
        || sample.starts_with(b"\xfe\xed\xfa\xcf")
        || sample.starts_with(b"\xce\xfa\xed\xfe")
        || sample.starts_with(b"\xcf\xfa\xed\xfe")
        || sample.starts_with(b"\xca\xfe\xba\xbe")
}

#[cfg(not(target_os = "macos"))]
fn has_active_linux_prefix(sample: &[u8]) -> bool {
    let stripped = sample.strip_prefix(b"\xef\xbb\xbf").unwrap_or(sample).trim_ascii_start();
    if stripped.starts_with(b"#!") {
        return true;
    }
    let head: Vec<u8> = stripped.iter().take(16).map(u8::to_ascii_lowercase).collect();
    head.starts_with(b"<html")
        || head.starts_with(b"<!doctype")
        || head.starts_with(b"<svg")
        || head.starts_with(b"<script")
        || head.starts_with(b"<?xml")
        || head.starts_with(b"[desktop entry]")
}

fn is_text_sample(f: &mut File) -> io::Result<bool> {
    use std::io::Read;
    let mut buf = [0u8; 4096];
    let n = f.read(&mut buf)?;
    let sample = &buf[..n];
    if is_binary_magic(sample) || sample.contains(&0) {
        return Ok(false);
    }
    #[cfg(not(target_os = "macos"))]
    if has_active_linux_prefix(sample) {
        return Ok(false);
    }
    Ok(true)
}

/// Validates and canonicalizes `p` for safe non-executing editing, returning the canonical path.
pub(crate) fn prepare_edit(p: &LocalPath) -> Result<PathBuf, String> {
    use std::os::fd::AsRawFd;
    #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
    let mut cur = crate::localfs::canonicalize(p).ok_or_else(|| format!("{} does not exist.", p.path().display()))?;
    if super::open_judge::shown_by_owner(cur.path()) {
        return Err(format!("{} is in a shared or foreign folder and cannot be edited.", cur.path().display()));
    }
    #[cfg(target_os = "macos")]
    {
        let mut resolved = false;
        for _ in 0..=super::open_judge::ALIAS_DEPTH {
            if super::open_judge::shown_by_owner(cur.path()) {
                return Err(format!("{} is in a shared or foreign folder and cannot be edited.", cur.path().display()));
            }
            match finder_alias(cur.path()) {
                None => {
                    resolved = true;
                    break;
                }
                Some(Ok(next)) => {
                    cur = crate::localfs::judge(&next)
                        .and_then(|lp| crate::localfs::canonicalize(&lp))
                        .ok_or_else(|| format!("{} alias target is unavailable.", cur.path().display()))?;
                }
                Some(Err(e)) => return Err(e),
            }
        }
        if !resolved {
            return Err("Alias chain is too deep.".to_string());
        }
        if super::open_judge::shown_by_owner(cur.path()) {
            return Err(format!("{} is in a shared or foreign folder and cannot be edited.", cur.path().display()));
        }
    }
    let unfollowed = crate::localfs::Unfollowed::from(cur.clone());
    let mut f = crate::localfs::open_unfollowed(&unfollowed, |o| {
        o.read(true);
    })
    .map_err(|e| format!("{}: {e}", cur.path().display()))?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `f` is an open file descriptor and `st` is writable.
    if unsafe { libc::fstat(f.as_raw_fd(), &mut st) } < 0 {
        return Err(format!("{}: {}", cur.path().display(), io::Error::last_os_error()));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(format!("{} is not a regular file.", cur.path().display()));
    }
    #[cfg(not(target_os = "macos"))]
    if (st.st_mode & 0o111) != 0 {
        return Err(format!("{} is executable and will not be opened for edit.", cur.path().display()));
    }
    if has_blocked_edit_type(cur.path()) {
        return Err(format!("{} is not a plain text file for editing.", cur.path().display()));
    }
    if !is_text_sample(&mut f).map_err(|e| format!("{}: {e}", cur.path().display()))? {
        return Err(format!("{} appears to be binary or active content and will not be opened for edit.", cur.path().display()));
    }
    Ok(cur.into_path_buf())
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;

    /// macOS: `/net` and `/Network` are network mounts, so the probe rule never touches them.
    #[test]
    fn auto_mount_folders_are_network_paths_on_macos() {
        let mac = cfg!(target_os = "macos");
        for p in ["/net/evil.example/x", "/Network/Servers/h/x", "/NET/h", "/net", "/a/../net/h/x", "//net/h"] {
            assert_eq!(is_auto_mount(p), mac, "{p}");
        }
        for p in ["/network-notes/x", "/home/u/net/x", "/netx/y"] {
            assert!(!is_auto_mount(p), "{p}");
        }
        assert_eq!(crate::netpath::may_probe("/net/evil.example/x", &crate::netpath::Probe::default()), !mac);
    }

    /// The new file takes the permission bits of the file it replaces and nothing more: setuid,
    /// setgid and sticky are not carried over.
    #[test]
    fn create_new_like_copies_permission_bits_only() {
        use std::os::unix::fs::PermissionsExt;
        let td = TempDir::new("newlike");
        let like_path = td.file("like");
        std::fs::write(&like_path, "x").unwrap();
        std::fs::set_permissions(&like_path, std::fs::Permissions::from_mode(0o6755)).unwrap();
        let like = File::open(&like_path).unwrap();
        assert_eq!(like.metadata().unwrap().permissions().mode() & 0o7777, 0o6755, "the source carries setuid and setgid");
        let local = crate::localfs::judge_io(td.path()).unwrap();
        let made = create_new_like(&local.unfollowed("made").unwrap(), Some(&like)).unwrap();
        assert_eq!(made.metadata().unwrap().permissions().mode() & 0o7777, 0o755);
        let plain = create_new_like(&local.unfollowed("plain").unwrap(), None).unwrap();
        assert!(plain.metadata().unwrap().permissions().mode() & 0o7000 == 0);
    }

    /// Every Unix open of a file (Semantic History, the Transfers menu) goes through the open
    /// judge, which shows a program and opens the canonical path it judged.
    #[test]
    fn opening_a_file_goes_through_the_open_judge() {
        let me = include_str!("files.rs");
        let body = &me[me.find("pub fn shell_verb(").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(body.contains("judged_open("), "{body}");
    }

    /// FAT and exFAT have neither the exclusive move nor hard links: the download still lands,
    /// through the old check then rename, and still never over an existing name.
    #[test]
    fn a_file_system_without_links_still_moves() {
        let _td = TempDir::new("nolink");
        let d = _td.to_path_buf();
        std::fs::create_dir_all(&d).unwrap();
        let (a, b, c) = (d.join("a"), d.join("b"), d.join("c"));
        std::fs::write(&a, "A").unwrap();
        std::fs::write(&b, "B").unwrap();
        let no_rename = |_: &std::path::Path, _: &std::path::Path| Err(io::Error::from_raw_os_error(libc::ENOTSUP));
        for code in [libc::EPERM, libc::ENOTSUP, libc::EXDEV] {
            let no_link = move |_: &std::path::Path, _: &std::path::Path| Err(io::Error::from_raw_os_error(code));
            assert_eq!(move_no_replace(&a, &b, &no_rename, &no_link).unwrap_err().kind(), io::ErrorKind::AlreadyExists, "{code}");
            assert_eq!(std::fs::read_to_string(&b).unwrap(), "B");
        }
        let no_link = |_: &std::path::Path, _: &std::path::Path| Err(io::Error::from_raw_os_error(libc::EPERM));
        move_no_replace(&a, &c, &no_rename, &no_link).unwrap();
        assert!(!a.exists() && std::fs::read_to_string(&c).unwrap() == "A");
        // Any other link error is the answer.
        std::fs::write(&a, "A").unwrap();
        let denied = |_: &std::path::Path, _: &std::path::Path| Err(io::Error::from_raw_os_error(libc::EACCES));
        assert_eq!(move_no_replace(&a, &d.join("e"), &no_rename, &denied).unwrap_err().raw_os_error(), Some(libc::EACCES));
    }

    /// The move never replaces: an existing name is refused and both files stay as they were.
    #[test]
    fn rename_no_replace_never_replaces() {
        let _td = TempDir::new("rnr");
        let d = _td.to_path_buf();
        std::fs::create_dir_all(&d).unwrap();
        let (a, b, c) = (d.join("a"), d.join("b"), d.join("c"));
        std::fs::write(&a, "A").unwrap();
        std::fs::write(&b, "B").unwrap();
        let judged = |p: &std::path::Path| LocalPath::judge(p).unwrap();
        let e = rename_no_replace(&judged(&a), &judged(&b)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists, "{e}");
        assert_eq!((std::fs::read_to_string(&a).unwrap(), std::fs::read_to_string(&b).unwrap()), ("A".into(), "B".into()));
        rename_no_replace(&judged(&a), &judged(&c)).unwrap();
        assert!(!a.exists() && std::fs::read_to_string(&c).unwrap() == "A");
    }

    #[test]
    fn open_unfollowed_opens_file_and_dir_and_rejects_symlink() {
        use std::io::Read;
        let td = TempDir::new("open-unfollowed");
        let dir = td.to_path_buf();
        let file = dir.join("real.txt");
        std::fs::write(&file, b"ok").unwrap();
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();

        let judged_dir = LocalPath::judge(&dir).unwrap();
        let mut f = open_unfollowed(&judged_dir.unfollowed("real.txt").unwrap(), |o| {
            o.read(true);
        })
        .unwrap();
        let mut s = String::new();
        f.read_to_string(&mut s).unwrap();
        assert_eq!(s, "ok");

        let d = open_unfollowed(&Unfollowed::from(judged_dir.clone()), |o| {
            o.read(true);
        });
        assert!(d.is_ok(), "opening a directory without following links should succeed: {d:?}");

        let err = open_unfollowed(&judged_dir.unfollowed("link.txt").unwrap(), |o| {
            o.read(true);
        })
        .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ELOOP), "{err}");
    }

    #[test]
    fn shell_verb_edit_validates_and_builds_non_executing_command() {
        use std::os::unix::fs::PermissionsExt;
        let td = TempDir::new("edit-verb");
        let dir = td.to_path_buf();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let missing = LocalPath::judge(dir.join("missing.txt")).unwrap();
        assert!(shell_verb("edit", &missing, None, false).is_err());

        let subdir = dir.join("sub");
        std::fs::create_dir_all(&subdir).unwrap();
        assert!(shell_verb("edit", &LocalPath::judge(&subdir).unwrap(), None, false).is_err());

        let txt = dir.join("note.txt");
        std::fs::write(&txt, "hello\n").unwrap();
        std::fs::set_permissions(&txt, std::fs::Permissions::from_mode(0o644)).unwrap();

        let py = dir.join("script.py");
        std::fs::write(&py, "print('hi')\n").unwrap();
        std::fs::set_permissions(&py, std::fs::Permissions::from_mode(0o644)).unwrap();

        let exec = dir.join("runme.txt");
        std::fs::write(&exec, "echo hi\n").unwrap();
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();

        let bin = dir.join("blob.dat");
        std::fs::write(&bin, b"\x7fELF\0\0\0").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o644)).unwrap();

        // Unknown verb is rejected.
        assert!(shell_verb("print", &LocalPath::judge(&txt).unwrap(), None, false).is_err());

        // Plain text, binary, and FIFO checks apply everywhere.
        let p_txt = prepare_edit(&LocalPath::judge(&txt).unwrap()).unwrap();
        assert_eq!(p_txt, std::fs::canonicalize(&txt).unwrap());
        assert!(prepare_edit(&LocalPath::judge(&bin).unwrap()).is_err());

        let fifo = dir.join("pipe.txt");
        let c_fifo = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o644) }, 0);
        assert!(prepare_edit(&LocalPath::judge(&fifo).unwrap()).is_err());

        if cfg!(not(target_os = "macos")) {
            // Linux blocks executable files, high_risk/runnable types, shebangs, and active HTML/SVG.
            assert!(shell_verb("edit", &LocalPath::judge(&exec).unwrap(), None, false).is_err());
            assert!(shell_verb("edit", &LocalPath::judge(&py).unwrap(), None, false).is_err());

            for (name, body) in [
                ("run.sh", "#!/bin/sh\necho hi\n"),
                ("run.csh", "echo hi\n"),
                ("run.ksh", "echo hi\n"),
                ("app.js", "console.log(1)\n"),
                ("app.jse", "x\n"),
                ("app.hta", "<script>x</script>\n"),
                ("job.wsf", "<job/>\n"),
                ("page.html", "<html><body>hi</body></html>\n"),
                ("pic.svg", "<svg xmlns='http://www.w3.org/2000/svg'/>\n"),
                ("shebang_no_ext", "#!/usr/bin/env python3\nprint(1)\n"),
                ("disguised_html", "  <!DOCTYPE html><html></html>"),
                ("desktop_no_ext", "[Desktop Entry]\nType=Application\nExec=sh\n"),
            ] {
                let f = dir.join(name);
                std::fs::write(&f, body).unwrap();
                std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
                assert!(prepare_edit(&LocalPath::judge(&f).unwrap()).is_err(), "Linux edit should refuse {name}");
            }
        } else {
            // macOS uses `open -t` so .py is safe, while binaries and bundle/installer types are refused.
            let p_py = prepare_edit(&LocalPath::judge(&py).unwrap()).unwrap();
            assert_eq!(p_py, std::fs::canonicalize(&py).unwrap());
            for name in ["pkg.pkg", "tool.command", "disk.dmg", "lib.dylib"] {
                let f = dir.join(name);
                std::fs::write(&f, "placeholder").unwrap();
                std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
                assert!(prepare_edit(&LocalPath::judge(&f).unwrap()).is_err(), "macOS edit should refuse {name}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_edit_follows_and_checks_finder_aliases() {
        use std::os::unix::fs::PermissionsExt;
        let td = TempDir::new("edit-alias");
        let dir = td.to_path_buf();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        let real_txt = dir.join("real.txt");
        std::fs::write(&real_txt, "hello\n").unwrap();
        let alias_txt = dir.join("alias.txt");
        crate::platform::macos::alias::make_alias(&real_txt, &alias_txt);
        assert_eq!(prepare_edit(&LocalPath::judge(&alias_txt).unwrap()).unwrap(), std::fs::canonicalize(&real_txt).unwrap());

        // Alias to binary is refused.
        let bin = dir.join("macho");
        std::fs::write(&bin, b"\xcf\xfa\xed\xfe\0\0\0\0").unwrap();
        let alias_bin = dir.join("innocent.txt");
        crate::platform::macos::alias::make_alias(&bin, &alias_bin);
        assert!(prepare_edit(&LocalPath::judge(&alias_bin).unwrap()).is_err());

        // Alias to directory is refused.
        let sub = dir.join("folder");
        std::fs::create_dir_all(&sub).unwrap();
        let alias_dir = dir.join("dir_alias.txt");
        crate::platform::macos::alias::make_alias(&sub, &alias_dir);
        assert!(prepare_edit(&LocalPath::judge(&alias_dir).unwrap()).is_err());

        // Dangling alias is refused.
        let gone = dir.join("gone.txt");
        std::fs::write(&gone, "temp").unwrap();
        let alias_gone = dir.join("dangling.txt");
        crate::platform::macos::alias::make_alias(&gone, &alias_gone);
        std::fs::remove_file(&gone).unwrap();
        assert!(prepare_edit(&LocalPath::judge(&alias_gone).unwrap()).is_err());
    }
}
