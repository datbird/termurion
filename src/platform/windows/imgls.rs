//! Windows filesystem backend for `imgls`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::prompted::network_path;
use crate::util_imgls::{Entry, Fs, Owners};

pub struct RealFs {
    cwd: PathBuf,
    checked: RefCell<HashMap<PathBuf, crate::localfs::LocalPath>>,
    names: RefCell<HashMap<String, String>>,
}

impl RealFs {
    pub fn new(cwd: PathBuf) -> RealFs {
        RealFs { cwd, checked: RefCell::default(), names: RefCell::default() }
    }

    fn full(&self, path: &str) -> Option<crate::localfs::LocalPath> {
        match self.folder_of(path)? {
            Ok((folder, name)) => folder.child(name),
            Err(whole) => crate::localfs::LocalPath::judge(whole),
        }
    }

    fn unfollowed(&self, path: &str) -> Option<crate::localfs::Unfollowed> {
        match self.folder_of(path)? {
            Ok((folder, name)) => folder.unfollowed(name),
            Err(whole) => crate::localfs::LocalPath::judge(whole).map(crate::localfs::Unfollowed::from),
        }
    }

    #[allow(clippy::type_complexity)]
    fn folder_of(&self, path: &str) -> Option<Result<(crate::localfs::LocalPath, std::ffi::OsString), PathBuf>> {
        use crate::localfs::LocalPath;
        if network_path(crate::util_cli::local_form(path)) {
            return None;
        }
        let p = crate::util_cli::join_local(&self.cwd, path);
        if network_path(&p.to_string_lossy()) {
            return None;
        }
        let ends_plain = matches!(p.components().next_back(), Some(std::path::Component::Normal(_)));
        let (Some(parent), Some(name), true) = (p.parent().filter(|d| !d.as_os_str().is_empty()), p.file_name(), ends_plain) else {
            return Some(Err(p));
        };
        let name = name.to_os_string();
        let known = self.checked.borrow().get(parent).cloned();
        let folder = match known {
            Some(f) => f,
            None => {
                let f = LocalPath::judge(parent)?;
                self.checked.borrow_mut().insert(parent.to_path_buf(), f.clone());
                f
            }
        };
        Some(Ok((folder, name)))
    }
}

mod win {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{FILETIME, HANDLE, HLOCAL, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        GROUP_SECURITY_INFORMATION, LookupAccountSidW, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SID_NAME_USE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_TAG_INFO, FILE_STANDARD_INFO, FileAttributeTagInfo, FileStandardInfo, GetFileInformationByHandle,
        GetFileInformationByHandleEx,
    };

    use crate::util_imgls::{Entry, Owners};

    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

    fn unix(ft: FILETIME) -> i64 {
        let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
        (ticks / 10_000_000) as i64 - 11_644_473_600
    }

    unsafe fn account(sid: PSID) -> String {
        unsafe {
            let mut name = [0u16; 256];
            let mut domain = [0u16; 256];
            let (mut n, mut d) = (name.len() as u32, domain.len() as u32);
            let mut kind: SID_NAME_USE = 0;
            if sid.is_null()
                || LookupAccountSidW(std::ptr::null(), sid, name.as_mut_ptr(), &mut n, domain.as_mut_ptr(), &mut d, &mut kind) == 0
            {
                return "?".into();
            }
            String::from_utf16_lossy(&name[..n as usize])
        }
    }

    pub fn owners(path: &crate::localfs::Unfollowed, names: bool, cache: &RefCell<HashMap<String, String>>) -> Owners {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL,
        };
        let unknown = || Owners { owner: "?".into(), group: "?".into(), owner_id: "?".into(), group_id: "?".into() };
        let Ok(file) = crate::localfs::open_unfollowed(path, |o| {
            o.access_mode(READ_CONTROL).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
        }) else {
            return unknown();
        };
        let h = file.as_raw_handle() as HANDLE;
        unsafe {
            let (mut owner, mut group): (PSID, PSID) = (null_mut(), null_mut());
            let mut sd: PSECURITY_DESCRIPTOR = null_mut();
            let err = GetSecurityInfo(
                h,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
                &mut owner,
                &mut group,
                null_mut(),
                null_mut(),
                &mut sd,
            );
            if err != 0 {
                return unknown();
            }
            let sid_of = |s: PSID| if s.is_null() { "?".to_string() } else { crate::platform::windows::ipc::sid_text(s).unwrap_or_else(|_| "?".into()) };
            let name_of = |s: PSID, id: &str| {
                if !names {
                    return String::new();
                }
                if let Some(n) = cache.borrow().get(id) {
                    return n.clone();
                }
                let n = account(s);
                cache.borrow_mut().insert(id.to_string(), n.clone());
                n
            };
            let (owner_id, group_id) = (sid_of(owner), sid_of(group));
            let got = Owners { owner: name_of(owner, &owner_id), group: name_of(group, &group_id), owner_id, group_id };
            LocalFree(sd as HLOCAL);
            got
        }
    }

    pub fn lstat(local: &crate::localfs::Unfollowed) -> Option<Entry> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        let path = local.path();
        let file = crate::localfs::open_unfollowed(local, |o| {
            o.access_mode(FILE_READ_ATTRIBUTES).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
        })
        .ok()?;
        let h = file.as_raw_handle() as HANDLE;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(h, &mut info) } == 0 {
            return None;
        }
        let mut standard: FILE_STANDARD_INFO = unsafe { std::mem::zeroed() };
        let size_of = std::mem::size_of::<FILE_STANDARD_INFO>() as u32;
        let alloc = if unsafe { GetFileInformationByHandleEx(h, FileStandardInfo, &mut standard as *mut _ as *mut _, size_of) } != 0 {
            standard.AllocationSize.max(0) as u64
        } else {
            0
        };
        let attrs = info.dwFileAttributes;
        let mut link = false;
        if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            let mut tag: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
            let n = std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32;
            if unsafe { GetFileInformationByHandleEx(h, FileAttributeTagInfo, &mut tag as *mut _ as *mut _, n) } != 0 {
                link = tag.ReparseTag == IO_REPARSE_TAG_SYMLINK || tag.ReparseTag == IO_REPARSE_TAG_MOUNT_POINT;
            }
        }
        let dir = !link && attrs & FILE_ATTRIBUTE_DIRECTORY != 0;
        let exec = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .is_some_and(|e| matches!(e.as_str(), "exe" | "bat" | "cmd" | "com"));
        let mode = if link {
            0o120777
        } else if dir {
            0o040777
        } else {
            let base = if attrs & FILE_ATTRIBUTE_READONLY != 0 { 0o100444 } else { 0o100666 };
            if exec { base | 0o111 } else { base }
        };
        Some(Entry {
            is_dir: dir,
            is_file: !dir && !link,
            is_link: link,
            is_exec: mode & 0o111 != 0,
            size: if dir { 0 } else { (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow) },
            mtime: unix(info.ftLastWriteTime),
            atime: unix(info.ftLastAccessTime),
            ctime: unix(info.ftCreationTime),
            mode,
            nlink: u64::from(info.nNumberOfLinks),
            ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
            blocks: alloc / 512,
        })
    }
}

fn errno_text(e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => "No such file or directory".into(),
        ErrorKind::NotADirectory => "Not a directory".into(),
        ErrorKind::PermissionDenied => "Permission denied".into(),
        _ => e.to_string(),
    }
}

impl Fs for RealFs {
    fn lstat(&self, path: &str) -> Option<Entry> {
        win::lstat(&self.unfollowed(path)?)
    }
    fn exists(&self, path: &str) -> bool {
        self.full(path).is_some_and(|p| crate::localfs::stat(&p).is_ok())
    }
    fn owners(&self, path: &str, names: bool) -> Owners {
        match self.unfollowed(path) {
            Some(p) => win::owners(&p, names, &self.names),
            None => Owners { owner: "?".into(), group: "?".into(), owner_id: "?".into(), group_id: "?".into() },
        }
    }
    fn list(&self, dir: &str) -> Result<Vec<String>, String> {
        let full = self.full(dir).ok_or_else(|| "No such file or directory".to_string())?;
        let entries = crate::localfs::entries(&full).map_err(|e| errno_text(&e))?;
        Ok(entries.into_iter().map(|e| e.name.to_string_lossy().into_owned()).collect())
    }
    fn open(&self, path: &str) -> Option<Box<dyn std::io::Read + '_>> {
        let f = crate::localfs::open(&self.full(path)?).ok()?;
        Some(Box::new(f))
    }
    fn dims(&self, path: &str) -> Option<(u32, u32)> {
        let f = std::io::BufReader::new(crate::localfs::open(&self.full(path)?).ok()?);
        image::ImageReader::new(f).with_guessed_format().ok()?.into_dimensions().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util_cli::Harness;
    use crate::util_osc::b64;
    use std::io::Read;

    #[test]
    fn win_fs_follows_perl_stat() {
        let _td = crate::test_tmp::TempDir::new("imgls");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        image::RgbImage::new(2, 2).save(dir.join("a.png")).unwrap();
        std::fs::write(dir.join("b.txt"), b"").unwrap();
        std::fs::write(dir.join("run.CMD"), b"@echo off\r\n").unwrap();
        std::fs::write(dir.join("ro.txt"), b"x").unwrap();
        let mut perm = std::fs::metadata(dir.join("ro.txt")).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(dir.join("ro.txt"), perm).unwrap();

        let fs = RealFs::new(dir.clone());
        let a = fs.lstat("./a.png").unwrap();
        assert!(a.is_file && !a.is_dir && !a.is_link && !a.is_exec);
        assert_eq!(a.mode, 0o100666);
        assert_eq!(a.size, std::fs::metadata(dir.join("a.png")).unwrap().len());
        assert!(a.nlink >= 1 && a.ino != 0);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        assert!((a.mtime - now).abs() < 600, "{} vs {now}", a.mtime);
        let who = fs.owners("./a.png", true);
        assert!(who.owner != "?" && !who.owner.is_empty(), "{}", who.owner);
        assert!(who.owner_id.starts_with("S-1-") && who.group_id.starts_with("S-1-"), "{} {}", who.owner_id, who.group_id);
        assert_eq!(fs.names.borrow().get(&who.owner_id), Some(&who.owner));
        let bare = fs.owners("./a.png", false);
        assert_eq!((bare.owner.as_str(), bare.owner_id.as_str()), ("", who.owner_id.as_str()));
        assert_eq!(fs.lstat("run.CMD").unwrap().mode, 0o100777);
        assert!(fs.lstat("run.CMD").unwrap().is_exec);
        assert_eq!(fs.lstat("ro.txt").unwrap().mode, 0o100444);
        let sub = fs.lstat("sub").unwrap();
        assert!(sub.is_dir && !sub.is_file);
        assert_eq!((sub.mode, sub.size), (0o040777, 0));
        assert!(fs.lstat(".").unwrap().is_dir && fs.lstat("./..").unwrap().is_dir);
        assert_eq!(fs.lstat("missing"), None);
        for p in ["\\\\nohost\\share", "/\\nohost\\share", "\\/nohost/share", "\\\\?\\UNC\\nohost\\s"] {
            assert_eq!(fs.lstat(p), None, "{p}");
            assert!(!fs.exists(p) && fs.list(p).is_err() && fs.open(p).is_none() && fs.dims(p).is_none(), "{p}");
        }
        let mut names = fs.list(".").unwrap();
        names.sort();
        assert_eq!(names, ["a.png", "b.txt", "ro.txt", "run.CMD", "sub"]);
        assert!(fs.list("b.txt").is_err());
        assert_eq!(fs.dims("./a.png"), Some((2, 2)));
        assert_eq!(fs.dims("b.txt"), None);
        let mut x = Vec::new();
        fs.open("ro.txt").unwrap().read_to_end(&mut x).unwrap();
        assert_eq!(x, b"x");

        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        assert_eq!(h.run("imgls", &["-F", "--dimensions"]), 0);
        let out = String::from_utf8(h.out.clone()).unwrap();
        let data: String = b64(&std::fs::read(dir.join("a.png")).unwrap()).as_bytes().chunks(76).map(|c| format!("{}\n", std::str::from_utf8(c).unwrap())).collect();
        assert!(data.matches('\n').count() > 1);
        let params = "inline=1;height=1;width=3;preserveAspectRatio=true";
        assert!(out.starts_with(&format!("\x1b]1337;File={params};name=Li9hLnBuZw==;size={}:{data}\x07 [2 x 2]  a.png\n", a.size)), "{out:?}");
        assert!(out.ends_with(" run.CMD*\n\x1b]1337;File=inline=1;height=1;width=3;preserveAspectRatio=true;name=b25lX3BpeGVsX2JsYWNr;size=96:iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIW2NgYGD4DwABBAEAwS2OUAAAAABJRU5ErkJggg==\x07          sub/\n"), "{out:?}");
        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        assert_eq!(h.run("imgls", &["-l", "b.txt"]), 0);
        let out = String::from_utf8(h.out.clone()).unwrap();
        assert!(out.contains(" -rw-rw-rw- 1 "), "{out:?}");

        let made = std::process::Command::new("cmd.exe")
            .args(["/c", "mklink", "/J"])
            .arg(dir.join("jn"))
            .arg(dir.join("sub"))
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(made, "mklink /J needs no privilege");
        std::fs::write(dir.join("sub").join("in.txt"), b"").unwrap();
        let jn = fs.lstat("jn").unwrap();
        assert!(jn.is_link && !jn.is_dir && !jn.is_file && jn.mode == 0o120777);
        assert!(fs.exists("jn"));
        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        assert_eq!(h.run("imgls", &["jn"]), 0);
        assert!(String::from_utf8(h.out.clone()).unwrap().ends_with(" in.txt\n"));
        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        assert_eq!(h.run("imgls", &["-F", "-d", "jn"]), 0);
        assert!(String::from_utf8(h.out.clone()).unwrap().ends_with(" jn@\n"));
        match std::os::windows::fs::symlink_dir("\\\\nohost.invalid\\share", dir.join("net")) {
            Ok(()) => {
                assert!(fs.lstat("net").is_some_and(|e| e.is_link));
                assert!(!fs.exists("net") && fs.list("net").is_err() && fs.lstat("net/x").is_none() && fs.open("net").is_none());
                let mut h = Harness { cwd: dir.clone(), ..Default::default() };
                assert_eq!(h.run("imgls", &["net"]), 0);
                assert_eq!(String::from_utf8(h.err.clone()).unwrap(), "imgls: net: No such file or directory\n");
            }
            Err(e) => eprintln!("MEASURED: no symbolic link to a network path made ({e}); util_cli's may_open test covers the rule"),
        }
        let _ = std::fs::remove_dir(dir.join("jn"));
        let _ = std::fs::remove_dir(dir.join("net"));

        let mut perm = std::fs::metadata(dir.join("ro.txt")).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perm.set_readonly(false);
        std::fs::set_permissions(dir.join("ro.txt"), perm).unwrap();
    }
}
