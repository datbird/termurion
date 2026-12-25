//! Windows file calls behind `localfs`: opening an entry without following a reparse point, the
//! owner-only file and its access list, link counts, free space, change watches, the facts of a
//! folder entry, and ShellExecute.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::PathBuf;

use super::super::files::Beneath;
use crate::localfs::{file_stat, FileId, LocalPath, Unfollowed};

/// Opens the entry itself with the options `configure` sets; the reparse point is never followed
/// (`FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS` are always set, last).
pub fn open_unfollowed(p: &Unfollowed, configure: impl FnOnce(&mut OpenOptions)) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    let mut options = OpenOptions::new();
    configure(&mut options);
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).open(p.path())
}

/// Holds a real folder (no junction or link) open: with no delete sharing it cannot be renamed or
/// removed, so nothing can be put in its place while the handle lives.
fn hold_folder(p: &std::path::Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE};
    let folder = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).open(p)?;
    plain_folder(&folder)?;
    Ok(folder)
}

fn plain_folder(folder: &File) -> io::Result<()> {
    let m = folder.metadata()?;
    if !m.is_dir() || entry_is_reparse(&m) {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(())
}

pub fn open_beneath(root: &LocalPath, parts: &[&std::ffi::OsStr], id: FileId, max: usize) -> io::Result<Beneath> {
    let held_root = hold_folder(root.path())?;
    if id_of_file(&held_root) != Some(id) {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut held = vec![held_root];
    let mut path = root.path().to_path_buf();
    let list = |path: &std::path::Path, folder: &File| -> io::Result<Beneath> {
        let names = std::fs::read_dir(path)?
            .flatten()
            .filter(|e| e.metadata().is_ok_and(|m| m.file_type().is_symlink() || !entry_is_reparse(&m)))
            .map(|e| e.file_name())
            .take(max + 1)
            .collect();
        // An empty folder can be made a junction in place; what it then listed is thrown away.
        plain_folder(folder)?;
        Ok(Beneath::Dir(names))
    };
    let Some((last, way)) = parts.split_last() else { return list(&path, &held[0]) };
    for part in way {
        path.push(part);
        held.push(hold_folder(&path)?);
    }
    path.push(last);
    let m = std::fs::symlink_metadata(&path)?;
    if m.file_type().is_symlink() {
        Ok(Beneath::Link(std::fs::read_link(&path)?))
    } else if entry_is_reparse(&m) {
        Ok(Beneath::Other)
    } else if m.is_dir() {
        let folder = hold_folder(&path)?;
        list(&path, &folder)
    } else {
        use std::os::windows::fs::OpenOptionsExt;
        let file = OpenOptions::new().read(true).custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT).open(&path)?;
        let m = file.metadata()?;
        Ok(if m.is_file() && !entry_is_reparse(&m) { Beneath::File(file) } else { Beneath::Other })
    }
}

/// Makes a folder and the ones above it that are missing. A folder under the user's own profile
/// inherits that folder's access list, which holds this user, the administrators and the system.
pub fn create_private_dir_all(p: &LocalPath) -> io::Result<()> {
    std::fs::DirBuilder::new().recursive(true).create(p.path())
}

/// Makes a NEW file at the entry, readable and writable by this user alone: owned by the user's SID
/// (an elevated token would own it as Administrators) with a protected DACL of one allow entry for
/// that SID (nothing inherited), `CREATE_NEW` so an existing entry (a
/// planted file or link) is refused rather than reused, and the reparse point never followed.
/// Another user's share of the folder gets no access, whatever the folder's own ACL says.
pub fn create_owner_only(p: &Unfollowed) -> io::Result<File> {
    let sid = crate::platform::windows::ipc::user_sid().map_err(io::Error::other)?;
    create_with_sddl(p, &format!("O:{sid}D:P(A;;FA;;;{sid})"))
}

/// `CREATE_NEW` of the entry with the security descriptor `sddl` (reparse points never followed).
fn create_with_sddl(p: &Unfollowed, sddl: &str) -> io::Result<File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_WRITE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows_sys::Win32::Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
    let sddl: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let name: Vec<u16> = p.path().as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: both strings are NUL-terminated and outlive the calls; the descriptor is freed once;
    // the handle is owned by the `File` made from it.
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) == 0 {
            return Err(io::Error::last_os_error());
        }
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
        let h = CreateFileW(name.as_ptr(), GENERIC_WRITE, FILE_SHARE_READ, &sa, CREATE_NEW, FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut());
        let err = io::Error::last_os_error();
        LocalFree(sd as HLOCAL);
        if h == INVALID_HANDLE_VALUE {
            return Err(err);
        }
        Ok(File::from_raw_handle(h as _))
    }
}

/// `create_new_like`: `CREATE_NEW` (an existing entry, a planted link included, is refused) and the
/// reparse point never followed. The new file gets the access list (DACL) of the file it replaces,
/// so a settings file locked to its owner stays locked; with no file to copy it inherits its
/// folder's list. The owner is the creator, as for any new file.
pub fn create_new_like(p: &Unfollowed, like: Option<&File>) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
    match like {
        Some(f) => create_with_sddl(p, &dacl_sddl_of(f)?),
        None => OpenOptions::new().write(true).create_new(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(p.path()),
    }
}

/// Whether the open file is this user's own plain single-link file with the owner-only DACL
/// `create_owner_only` makes: owned by the user's SID, protected, one allow entry (full access)
/// for that SID. The handle was opened with read access.
pub fn is_owner_only(f: &File) -> bool {
    let Ok(st) = file_stat(f) else { return false };
    let owner_only = |sid: &str| dacl_sddl_of(f).is_ok_and(|s| s == format!("D:P(A;;FA;;;{sid})"));
    st.is_file
        && !st.is_reparse
        && link_count(f).is_ok_and(|n| n == 1)
        && matches!((crate::platform::windows::ipc::file_owner_sid(f), crate::platform::windows::ipc::user_sid()), (Ok(a), Ok(b)) if a == b && owner_only(&b))
}

/// Regular non-reparse file check for `ssh_config` Include targets on Windows.
pub fn is_safe_ssh_include(f: &File) -> bool {
    file_stat(f).is_ok_and(|s| s.is_file && !s.is_reparse)
}

/// How many names (hard links) the open file has.
pub fn link_count(f: &File) -> io::Result<u32> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};
    // SAFETY: a valid handle and a zeroed out-structure.
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.nNumberOfLinks)
    }
}

/// The entry's DACL as SDDL text (a test reads back what `create_owner_only` set).
pub fn dacl_sddl(p: &Unfollowed) -> io::Result<String> {
    let f = open_unfollowed(p, |o| {
        o.read(true);
    })?;
    dacl_sddl_of(&f)
}

/// An open file's DACL as SDDL text (the handle was opened with read access).
pub fn dacl_sddl_of(f: &File) -> io::Result<String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{HLOCAL, LocalFree};
    use windows_sys::Win32::Security::Authorization::{ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    // SAFETY: the handle is open; the descriptor and the text are freed once.
    unsafe {
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let rc = GetSecurityInfo(f.as_raw_handle() as _, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), &mut sd);
        if rc != 0 {
            return Err(io::Error::from_raw_os_error(rc as i32));
        }
        let mut text: *mut u16 = std::ptr::null_mut();
        let ok = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, std::ptr::null_mut());
        let err = io::Error::last_os_error();
        LocalFree(sd as HLOCAL);
        if ok == 0 {
            return Err(err);
        }
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text as HLOCAL);
        Ok(out)
    }
}

/// The path an OPEN handle really names (`GetFinalPathNameByHandleW`, every link followed), so a
/// check on it is a check on what a read of that handle returns, whatever was swapped meanwhile.
/// None when the system cannot say (and on other hosts).
pub fn final_path(f: &File) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buf = vec![0u16; 4096];
    // SAFETY: an open handle and a buffer of the length given.
    let n = unsafe { GetFinalPathNameByHandleW(f.as_raw_handle() as _, buf.as_mut_ptr(), buf.len() as u32, 0) } as usize;
    (n != 0 && n < buf.len()).then(|| PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])))
}

/// The bytes free for the person on the drive holding a judged folder (`GetDiskFreeSpaceExW`).
pub fn free_space(dir: &LocalPath) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir.path().as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free = 0u64;
    // SAFETY: `wide` is NUL-terminated; the other outputs are optional.
    if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(free)
}

/// A move that never replaces: `AlreadyExists` when `to` is there. It is `MoveFileExW` with
/// no flags (the standard library's rename passes MOVEFILE_REPLACE_EXISTING), atomic against a file
/// that appears at the name at any time.
/// Windows has no folder that mounts on touch; UNC paths are `is_network_path`'s.
pub fn is_auto_mount(_path: &str) -> bool {
    false
}

pub fn rename_no_replace(from: &LocalPath, to: &LocalPath) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let wide = |p: &std::path::Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (f, t) = (wide(from.path()), wide(to.path()));
    // SAFETY: both are NUL-terminated wide strings that live through the call.
    if unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), 0) } != 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    // ERROR_ALREADY_EXISTS (183) and ERROR_FILE_EXISTS (80).
    Err(if matches!(e.raw_os_error(), Some(183) | Some(80)) { io::Error::from(io::ErrorKind::AlreadyExists) } else { e })
}

/// A change notification on the whole tree under a judged folder, None when it cannot be watched.
pub fn watch_tree(dir: &LocalPath, filter: u32) -> Option<windows_sys::Win32::Foundation::HANDLE> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::FindFirstChangeNotificationW;
    let wide: Vec<u16> = dir.path().as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    let h = unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 1, filter) };
    (h != INVALID_HANDLE_VALUE).then_some(h)
}

/// The volume and file id of an open handle. `FileIdInfo` gives the 128 bit id (exact on ReFS, whose
/// 64 bit index is not unique); only when it fails (an old file system) the 64 bit index of
/// `GetFileInformationByHandle` is used. None when neither can be read.
pub fn id_of_file(f: &File) -> Option<crate::localfs::FileId> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx};
    let handle = f.as_raw_handle() as _;
    // SAFETY: a valid handle and zeroed out-structures of the sizes passed.
    unsafe {
        let mut wide: FILE_ID_INFO = std::mem::zeroed();
        if GetFileInformationByHandleEx(handle, FileIdInfo, &mut wide as *mut _ as *mut _, std::mem::size_of::<FILE_ID_INFO>() as u32) != 0 {
            return known_id(crate::localfs::FileId { volume: wide.VolumeSerialNumber, file: u128::from_le_bytes(wide.FileId.Identifier) });
        }
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(handle, &mut info) == 0 {
            return None;
        }
        // Both sides of a comparison use this function on one file system, so they take the same branch.
        known_id(crate::localfs::FileId { volume: u64::from(info.dwVolumeSerialNumber), file: (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow) })
    }
}

/// A file id of zero names no file (a file system that cannot say): no id, so nothing matches it.
fn known_id(id: crate::localfs::FileId) -> Option<crate::localfs::FileId> {
    (id.file != 0).then_some(id)
}

/// The id of the entry at `p`, by opening it for attributes only (a link is followed when `follow`,
/// else the link itself is opened), so it compares like for like with `id_of_file`.
pub fn id_of_path(p: &LocalPath, follow: bool) -> Option<crate::localfs::FileId> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE};
    let configure = |o: &mut OpenOptions| {
        o.access_mode(FILE_READ_ATTRIBUTES).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    };
    let opened = if follow {
        // Backup semantics so a folder opens too.
        crate::localfs::open_custom(p, |o| {
            configure(o);
            o.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        })
    } else {
        open_unfollowed(&Unfollowed::from(p.clone()), configure)
    };
    id_of_file(&opened.ok()?)
}

pub fn entry_is_reparse(m: &std::fs::Metadata) -> bool {
    std::os::windows::fs::MetadataExt::file_attributes(m) & 0x400 != 0
}

pub fn entry_is_hidden(m: &std::fs::Metadata) -> bool {
    std::os::windows::fs::MetadataExt::file_attributes(m) & 0x2 != 0
}

/// ShellExecute `verb` ("open", "edit") on a judged file or folder: ShellExecute takes a file only
/// as a `LocalPath` (round 5 item 4).
pub fn shell_verb(verb: &str, p: &LocalPath, cwd: Option<&LocalPath>, background: bool) -> Result<(), String> {
    crate::platform::shell_open::shell_verb(verb, p.path(), cwd.map(|d| d.path()), background)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tmp::TempDir;

    #[test]
    fn an_all_zero_id_is_no_id() {
        use crate::localfs::FileId;
        assert_eq!(known_id(FileId { volume: 0, file: 0 }), None);
        assert_eq!(known_id(FileId { volume: 7, file: 0 }), None, "a zero file index names no file on any volume");
        assert_eq!(known_id(FileId { volume: 0, file: 5 }), Some(FileId { volume: 0, file: 5 }));
        // A real file has a real id.
        let td = TempDir::new("zid");
        let p = td.file("a");
        std::fs::write(&p, b"x").unwrap();
        assert!(id_of_file(&std::fs::File::open(&p).unwrap()).is_some_and(|id| id.file != 0));
    }

    /// The file that replaces another takes its access list: one made owner-only stays owner-only,
    /// where the folder's inherited list would let others in.
    #[test]
    fn create_new_like_copies_the_source_access_list() {
        let td = TempDir::new("newlike");
        let local = crate::localfs::judge_io(td.path()).unwrap();
        let first = local.unfollowed("first").unwrap();
        drop(create_owner_only(&first).unwrap());
        let like = open_unfollowed(&first, |o| {
            o.read(true);
        })
        .unwrap();
        let sid = crate::platform::windows::ipc::user_sid().unwrap();
        let want = format!("D:P(A;;FA;;;{sid})");
        assert_eq!(dacl_sddl_of(&like).unwrap(), want);
        let second = local.unfollowed("second").unwrap();
        drop(create_new_like(&second, Some(&like)).unwrap());
        assert_eq!(dacl_sddl(&second).unwrap(), want, "the new file is as private as the one it replaces");
        // With no file to copy, it inherits like any new file, and an existing entry is refused.
        let third = local.unfollowed("third").unwrap();
        drop(create_new_like(&third, None).unwrap());
        assert_ne!(dacl_sddl(&third).unwrap(), want);
        assert!(create_new_like(&second, Some(&like)).is_err());
    }
}
