//! Unix filesystem backend for `imgls`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::prompted::network_path;
use crate::util_imgls::{Entry, Fs, Owners};

pub struct RealFs {
    cwd: PathBuf,
    checked: RefCell<HashMap<PathBuf, crate::localfs::LocalPath>>,
    users: RefCell<HashMap<u32, String>>,
    groups: RefCell<HashMap<u32, String>>,
}

impl RealFs {
    pub fn new(cwd: PathBuf) -> RealFs {
        RealFs { cwd, checked: RefCell::default(), users: RefCell::default(), groups: RefCell::default() }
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

fn raw_lstat(path: &crate::localfs::Unfollowed) -> Option<libc::stat> {
    let c = CString::new(path.path().as_os_str().as_bytes()).ok()?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(c.as_ptr(), &mut st) } == 0 { Some(st) } else { None }
}

fn user_name(uid: u32, cache: &RefCell<HashMap<u32, String>>) -> String {
    if let Some(n) = cache.borrow().get(&uid) {
        return n.clone();
    }
    let mut buf = vec![0u8; 4096];
    let mut name = uid.to_string();
    loop {
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut out: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe { libc::getpwuid_r(uid as libc::uid_t, &mut pw, buf.as_mut_ptr().cast(), buf.len(), &mut out) };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 4, 0);
            continue;
        }
        if rc == 0 && !out.is_null() && !pw.pw_name.is_null() {
            name = unsafe { CStr::from_ptr(pw.pw_name) }.to_string_lossy().into_owned();
        }
        break;
    }
    cache.borrow_mut().insert(uid, name.clone());
    name
}

fn group_name(gid: u32, cache: &RefCell<HashMap<u32, String>>) -> String {
    if let Some(n) = cache.borrow().get(&gid) {
        return n.clone();
    }
    let mut buf = vec![0u8; 4096];
    let mut name = gid.to_string();
    loop {
        let mut gr: libc::group = unsafe { std::mem::zeroed() };
        let mut out: *mut libc::group = std::ptr::null_mut();
        let rc = unsafe { libc::getgrgid_r(gid as libc::gid_t, &mut gr, buf.as_mut_ptr().cast(), buf.len(), &mut out) };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 4, 0);
            continue;
        }
        if rc == 0 && !out.is_null() && !gr.gr_name.is_null() {
            name = unsafe { CStr::from_ptr(gr.gr_name) }.to_string_lossy().into_owned();
        }
        break;
    }
    cache.borrow_mut().insert(gid, name.clone());
    name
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
        let st = raw_lstat(&self.unfollowed(path)?)?;
        let mode = st.st_mode as u32;
        let fmt = mode & (libc::S_IFMT as u32);
        let is_dir = fmt == (libc::S_IFDIR as u32);
        let is_file = fmt == (libc::S_IFREG as u32);
        let is_link = fmt == (libc::S_IFLNK as u32);
        Some(Entry {
            is_dir,
            is_file,
            is_link,
            is_exec: is_file && (mode & 0o111) != 0,
            size: if is_dir { 0 } else { st.st_size.max(0) as u64 },
            mtime: st.st_mtime as i64,
            atime: st.st_atime as i64,
            ctime: st.st_ctime as i64,
            mode,
            nlink: st.st_nlink as u64,
            ino: st.st_ino as u64,
            blocks: st.st_blocks.max(0) as u64,
        })
    }

    fn exists(&self, path: &str) -> bool {
        self.full(path).is_some_and(|p| crate::localfs::stat(&p).is_ok())
    }

    fn owners(&self, path: &str, names: bool) -> Owners {
        let Some(st) = self.unfollowed(path).and_then(|u| raw_lstat(&u)) else {
            return Owners { owner: "?".into(), group: "?".into(), owner_id: "?".into(), group_id: "?".into() };
        };
        let (uid, gid) = (st.st_uid, st.st_gid);
        Owners {
            owner: if names { user_name(uid, &self.users) } else { String::new() },
            group: if names { group_name(gid, &self.groups) } else { String::new() },
            owner_id: uid.to_string(),
            group_id: gid.to_string(),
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
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn unix_fs_follows_perl_stat() {
        let _td = crate::test_tmp::TempDir::new("unix-imgls");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        image::RgbImage::new(2, 2).save(dir.join("a.png")).unwrap();
        std::fs::write(dir.join("b.txt"), b"").unwrap();
        std::fs::write(dir.join("run.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(dir.join("run.sh"), PermissionsExt::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("ro.txt"), b"x").unwrap();
        std::fs::set_permissions(dir.join("ro.txt"), PermissionsExt::from_mode(0o444)).unwrap();

        let fs = RealFs::new(dir.clone());
        let a = fs.lstat("./a.png").unwrap();
        assert!(a.is_file && !a.is_dir && !a.is_link && !a.is_exec);
        assert_eq!(a.size, std::fs::metadata(dir.join("a.png")).unwrap().len());
        assert!(a.nlink >= 1 && a.ino != 0);
        let who = fs.owners("./a.png", true);
        assert!(!who.owner.is_empty() && who.owner != "?");
        assert!(!who.owner_id.is_empty() && !who.group_id.is_empty());
        let bare = fs.owners("./a.png", false);
        assert_eq!((bare.owner.as_str(), bare.owner_id.as_str()), ("", who.owner_id.as_str()));
        assert!(fs.lstat("run.sh").unwrap().is_exec);
        assert_eq!(fs.lstat("ro.txt").unwrap().mode & 0o777, 0o444);
        assert!(fs.lstat("sub").unwrap().is_dir);
        assert!(fs.lstat(".").unwrap().is_dir && fs.lstat("./..").unwrap().is_dir);
        assert_eq!(fs.lstat("missing"), None);

        for p in ["//nohost/share", "\\\\nohost\\share", "/\\nohost\\share", "\\\\?\\UNC\\nohost\\s"] {
            assert_eq!(fs.lstat(p), None, "{p}");
            assert!(!fs.exists(p) && fs.list(p).is_err() && fs.open(p).is_none() && fs.dims(p).is_none(), "{p}");
        }

        let mut names = fs.list(".").unwrap();
        names.sort();
        assert_eq!(names, ["a.png", "b.txt", "ro.txt", "run.sh", "sub"]);
        assert_eq!(fs.dims("./a.png"), Some((2, 2)));
        assert_eq!(fs.dims("b.txt"), None);
        let mut x = Vec::new();
        fs.open("ro.txt").unwrap().read_to_end(&mut x).unwrap();
        assert_eq!(x, b"x");

        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        assert_eq!(h.run("imgls", &["-F", "--dimensions"]), 0);
        let out = String::from_utf8(h.out.clone()).unwrap();
        let data: String = b64(&std::fs::read(dir.join("a.png")).unwrap()).as_bytes().chunks(76).map(|c| format!("{}\n", std::str::from_utf8(c).unwrap())).collect();
        let params = "inline=1;height=1;width=3;preserveAspectRatio=true";
        assert!(out.starts_with(&format!("\x1b]1337;File={params};name=Li9hLnBuZw==;size={}:{data}\x07 [2 x 2]  a.png\n", a.size)), "{out:?}");
        assert!(out.contains(" run.sh*\n"), "{out:?}");
        assert!(out.ends_with(" sub/\n"), "{out:?}");

        // Symlink to a network share is shown as a link by lstat, never followed by exists/list/open.
        std::os::unix::fs::symlink("//nohost.invalid/share", dir.join("net")).unwrap();
        assert!(fs.lstat("net").is_some_and(|e| e.is_link));
        assert!(!fs.exists("net") && fs.list("net").is_err() && fs.lstat("net/x").is_none() && fs.open("net").is_none());
        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        assert_eq!(h.run("imgls", &["net"]), 0);
        assert_eq!(String::from_utf8(h.err.clone()).unwrap(), "imgls: net: No such file or directory\n");
    }
}
