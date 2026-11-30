//! Unix utilities folder under the user's app config/support folder: symlinks (or copies) of
//! `termurion-utils` (and `it2` if present) per utility name, brought up to date at every start.

use std::path::{Path, PathBuf};

use crate::localfs::{self, LocalPath};
use crate::utilities::{stale, Ensured, Stamp, API_SCRIPT, FOLDER};

pub const EXE: &str = "termurion-utils";
pub const PATH_SEP: char = ':';

pub fn default_folder(_exe_dir: &Path) -> PathBuf {
    crate::platform::paths::config_dir().join(FOLDER)
}

pub fn std_path(_system_root: &str) -> String {
    "/usr/bin:/bin:/usr/sbin:/sbin".to_string()
}

fn stamp_of(path: &LocalPath) -> Option<Stamp> {
    let st = localfs::stat(path).ok()?;
    if !st.is_file {
        return None;
    }
    let modified = st.modified?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    Some(Stamp { len: st.len, modified })
}

pub fn ensure(exe_dir: &Path) -> Result<Ensured, String> {
    ensure_in(exe_dir, &default_folder(exe_dir))
}

/// Ensures `folder` has symlinks (or copies if symlink fails) for every `util_cli::NAMES` entry
/// pointing at `exe_dir/termurion-utils` (and `exe_dir/it2` for `it2` when present), plus
/// `it2api.py`.
pub fn ensure_in(exe_dir: &Path, folder: &Path) -> Result<Ensured, String> {
    let exe_text = exe_dir.to_string_lossy();
    if crate::prompted::network_path(&exe_text) || crate::platform::files::is_auto_mount(&exe_text) {
        return Err(format!("Termurion runs from a network folder ({exe_text}), so the utilities are not put on PATH"));
    }
    if !crate::git_state::local_path_ok(&exe_text) {
        return Err(format!("Termurion's folder ({exe_text}) is not a local folder, so the utilities are not put on PATH"));
    }
    let exe_lp = LocalPath::judge(exe_dir).ok_or_else(|| format!("{} leads to a network folder, so the utilities are not put on PATH", exe_dir.display()))?;
    let src_lp = exe_lp.child(EXE).ok_or_else(|| format!("{} leads to a network folder", exe_dir.join(EXE).display()))?;
    let Some(src_stamp) = stamp_of(&src_lp) else {
        return Err(format!("{} is missing", src_lp.path().display()));
    };
    let it2_target = exe_lp.child("it2").and_then(|lp| stamp_of(&lp).map(|st| (lp, st)));

    let folder_text = folder.to_string_lossy();
    if crate::prompted::network_path(&folder_text) || crate::platform::files::is_auto_mount(&folder_text) {
        return Err(format!("The utilities folder ({folder_text}) is a network folder"));
    }
    if !crate::git_state::local_path_ok(&folder_text) {
        return Err(format!("The utilities folder ({folder_text}) is not a local folder"));
    }
    let folder_lp = LocalPath::judge(folder).ok_or_else(|| format!("{} leads to a network folder", folder.display()))?;
    localfs::create_dir_all(&folder_lp).map_err(|e| format!("{}: {e}", folder.display()))?;

    let mut failed = Vec::new();
    for name in crate::util_cli::NAMES {
        let (target_lp, target_stamp) = if name == "it2"
            && let Some((lp, st)) = &it2_target
        {
            (lp, *st)
        } else {
            (&src_lp, src_stamp)
        };
        if let Err(e) = refresh(&folder_lp, name, target_lp, target_stamp) {
            failed.push(format!("{name}: {e}"));
        }
    }

    if let Some(api_lp) = folder_lp.child(API_SCRIPT) {
        let script = crate::util_api::script();
        if localfs::read(&api_lp).ok().as_deref() != Some(script.as_bytes())
            && let Err(e) = localfs::write(&api_lp, script)
        {
            failed.push(format!("{API_SCRIPT}: {e}"));
        }
    } else {
        failed.push(format!("{API_SCRIPT}: refused symlink target"));
    }

    Ok(Ensured { folder: folder.to_path_buf(), failed })
}

fn refresh(folder_lp: &LocalPath, name: &str, target: &LocalPath, target_stamp: Stamp) -> std::io::Result<()> {
    let Some(dst_lp) = folder_lp.child(name) else {
        return Err(std::io::Error::other("refused symlink target"));
    };
    let mut need_replace = true;
    if let Ok(st) = localfs::lstat(&dst_lp) {
        if st.is_dir && !st.is_link {
            return Err(std::io::Error::other("a folder has this name"));
        }
        if st.is_link {
            if localfs::read_link(&dst_lp).as_deref() == Some(target.path()) && stamp_of(&dst_lp) == Some(target_stamp) {
                need_replace = false;
            }
        } else if !stale(target_stamp, stamp_of(&dst_lp)) {
            need_replace = false;
        }
        if need_replace {
            localfs::remove_file(&dst_lp)?;
        }
    }
    if need_replace && std::os::unix::fs::symlink(target.path(), dst_lp.path()).is_err() {
        localfs::copy(target, &dst_lp)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_exec(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[test]
    fn unix_utilities_requires_termurion_utils_binary() {
        let td = crate::test_tmp::TempDir::new("unix-utils-missing");
        let exe_dir = td.path().join("bin");
        let folder = td.path().join("utilities");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let err = ensure_in(&exe_dir, &folder).unwrap_err();
        assert!(err.contains("missing"), "expected missing binary error, got: {err}");
        assert!(!folder.exists(), "folder must not be made when binary is missing");
    }

    #[test]
    fn unix_utilities_creates_symlinks_and_it2api() {
        let td = crate::test_tmp::TempDir::new("unix-utils-ok");
        let exe_dir = td.path().join("bin");
        let folder = td.path().join("data").join("utilities");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let utils_bin = exe_dir.join(EXE);
        write_exec(&utils_bin, b"#!/bin/sh\necho utils\n");

        let done = ensure_in(&exe_dir, &folder).unwrap();
        assert_eq!(done.folder, folder);
        assert!(done.failed.is_empty(), "{:?}", done.failed);

        for name in crate::util_cli::NAMES {
            let link = folder.join(name);
            let meta = std::fs::symlink_metadata(&link).unwrap();
            assert!(meta.file_type().is_symlink(), "{name} should be a symlink");
            assert_eq!(std::fs::read_link(&link).unwrap(), utils_bin);
            assert!(crate::util_cli::name_of(&link.to_string_lossy()) == Some(name));
        }
        assert_eq!(std::fs::read_to_string(folder.join(API_SCRIPT)).unwrap(), crate::util_api::script());

        // Second pass preserves existing symlinks and unrelated files.
        std::fs::write(folder.join("custom.txt"), "keep").unwrap();
        let done2 = ensure_in(&exe_dir, &folder).unwrap();
        assert!(done2.failed.is_empty());
        assert_eq!(std::fs::read_to_string(folder.join("custom.txt")).unwrap(), "keep");

        // Adding standalone `it2` binary updates the `it2` symlink to point to `it2`.
        let it2_bin = exe_dir.join("it2");
        write_exec(&it2_bin, b"#!/bin/sh\necho it2\n");
        let done3 = ensure_in(&exe_dir, &folder).unwrap();
        assert!(done3.failed.is_empty());
        assert_eq!(std::fs::read_link(folder.join("it2")).unwrap(), it2_bin);
        assert_eq!(std::fs::read_link(folder.join("imgcat")).unwrap(), utils_bin);

        // Changing `it2api.py` rewrites it; a directory colliding with a utility name is reported and left untouched.
        std::fs::write(folder.join(API_SCRIPT), "stale").unwrap();
        std::fs::remove_file(folder.join("it2ul")).unwrap();
        std::fs::create_dir(folder.join("it2ul")).unwrap();
        std::fs::write(folder.join("it2ul").join("keep"), "mine").unwrap();
        let done4 = ensure_in(&exe_dir, &folder).unwrap();
        assert_eq!(done4.failed, vec!["it2ul: a folder has this name".to_string()]);
        assert_eq!(std::fs::read_to_string(folder.join(API_SCRIPT)).unwrap(), crate::util_api::script());
        assert_eq!(std::fs::read_to_string(folder.join("it2ul").join("keep")).unwrap(), "mine");
    }

    #[test]
    fn unix_utilities_refuses_network_and_relative_paths() {
        let td = crate::test_tmp::TempDir::new("unix-utils-net");
        let exe_dir = td.path().join("bin");
        let folder = td.path().join("utilities");
        std::fs::create_dir_all(&exe_dir).unwrap();
        write_exec(&exe_dir.join(EXE), b"x");

        assert!(ensure_in(Path::new("relative/bin"), &folder).is_err());
        assert!(ensure_in(Path::new("//nohost.invalid/share/bin"), &folder).is_err());
        assert!(ensure_in(&exe_dir, Path::new("//nohost.invalid/share/utilities")).is_err());
        assert!(ensure_in(&exe_dir, Path::new("relative/utilities")).is_err());
    }
}
