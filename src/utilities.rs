//! The `utilities` folder: one link (or copy) of `termurion-utils` per utility name,
//! refreshed at every start when stale, and the PATH value that puts the folder at the end of a
//! new session's PATH (`PS:3273-3281`). Pure except `ensure`.

use std::ffi::OsStr;
use std::path::PathBuf;

/// The folder name that holds the utilities.
pub const FOLDER: &str = "utilities";

/// Binary suffix for this OS (`".exe"` on Windows, `""` on Unix).
pub const EXE_SUFFIX: &str = std::env::consts::EXE_SUFFIX;

/// iTerm2's it2api script (`util_api::script`), written into the folder.
pub const API_SCRIPT: &str = "it2api.py";

/// A file's length and modified time (nanoseconds since 1970), enough to tell a link or copy
/// of an older `termurion-utils` from a current one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub len: u64,
    pub modified: u64,
}

/// A utility file needs refreshing: it is missing, or its length or time differs from the
/// program's (a hard link shares both; `copy` keeps the time).
pub fn stale(src: Stamp, dst: Option<Stamp>) -> bool {
    dst != Some(src)
}

/// Returns `stem` with the OS executable suffix (`".exe"` on Windows, `""` on Unix).
pub fn exe_name(stem: &str) -> String {
    format!("{stem}{EXE_SUFFIX}")
}

/// iTerm2's PATH rule (`PS:3276-3279`): `base` split on the separator, the folder added as
/// one more component, joined again. Windows separates with `;`, Unix with `:`. An empty PATH
/// is one empty component, and the folder is added even when already present.
pub fn path_with(base: &str, dir: &str) -> String {
    let mut parts: Vec<&str> = base.split(PATH_SEP).collect();
    parts.push(dir);
    let mut sep = [0u8; 4];
    parts.join(PATH_SEP.encode_utf8(&mut sep))
}

/// The folder as a PATH entry: its plain local form, only when that is a local absolute path
/// with no PATH separator (which would split it into two entries).
pub fn path_entry(folder: &str) -> Option<String> {
    let local = crate::util_cli::local_form(folder);
    (crate::git_state::local_path_ok(local) && !local.contains(PATH_SEP)).then(|| local.to_string())
}

/// A new session's PATH with the utilities folder (`entry`, from `path_entry`) at the end:
/// Termurion's PATH by iTerm2's rule, the standard path when PATH is unset, and None (the
/// session keeps its inherited PATH) when Termurion's PATH is not Unicode.
pub fn session_path(path: Option<&OsStr>, system_root: &str, entry: &str) -> Option<String> {
    match path {
        Some(p) => p.to_str().map(|p| path_with(p, entry)),
        None => Some(path_with(&std_path(system_root), entry)),
    }
}

/// What `ensure` did: the folder, and each file it could not bring up to date as
/// "<file>: <error>".
#[derive(Debug, PartialEq, Eq)]
pub struct Ensured {
    pub folder: PathBuf,
    pub failed: Vec<String>,
}

/// The banner for files `ensure` could not bring up to date, when there are any.
pub fn refresh_banner(failed: &[String]) -> Option<String> {
    (!failed.is_empty()).then(|| format!("Some utilities could not be refreshed ({}). Close any running utility and restart Termurion.", failed.join("; ")))
}

pub use crate::platform::utilities::{EXE, PATH_SEP, ensure, folder, std_path};

/// What a start does about the folder: its path and the banner to show, if any.
pub fn at_launch(exe_dir: &std::path::Path) -> (Option<PathBuf>, Option<String>) {
    if !crate::platform::utilities::HAS_FOLDER {
        return (None, None);
    }
    match ensure(exe_dir) {
        Ok(done) => {
            let entry = path_entry(&done.folder.to_string_lossy());
            let banner = if let Some(text) = refresh_banner(&done.failed) {
                crate::host_base::log(&format!("termurion: {text}"));
                Some(text)
            } else if entry.is_none() {
                Some(format!("The utilities folder {} has a \"{}\" in its path, so it is not put on PATH.", done.folder.display(), PATH_SEP))
            } else {
                None
            };
            (Some(done.folder), banner)
        }
        Err(e) => (None, Some(format!("The utilities folder could not be made: {e}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_without_termurion_utils_reports_banner() {
        let (folder, banner) = at_launch(std::path::Path::new("/nonexistent"));
        assert!(folder.is_none());
        let text = banner.expect("missing termurion-utils produces a banner");
        assert!(text.starts_with("The utilities folder could not be made: "), "{text}");
    }

    #[test]
    fn path_follows_iterm2() {
        if crate::platform::IS_WINDOWS {
            let d = "C:\\T\\utilities";
            assert_eq!(path_with("C:\\W", d), "C:\\W;C:\\T\\utilities");
            assert_eq!(path_with("", d), format!(";{d}"), "an empty PATH is one empty component");
            assert_eq!(path_with("C:\\W;", d), format!("C:\\W;;{d}"));
            assert_eq!(path_with(&format!("C:\\W;{d}"), d), format!("C:\\W;{d};{d}"), "appended even when already present");
        } else {
            let d = "/opt/termurion/utilities";
            assert_eq!(path_with("/usr/bin", d), "/usr/bin:/opt/termurion/utilities");
            assert_eq!(path_with("", d), format!(":{d}"), "an empty PATH is one empty component");
            assert_eq!(path_with("/usr/bin:", d), format!("/usr/bin::{d}"));
            assert_eq!(path_with(&format!("/usr/bin:{d}"), d), format!("/usr/bin:{d}:{d}"), "appended even when already present");
        }
    }

    #[test]
    fn stale_follows_the_stamps() {
        let s = Stamp { len: 10, modified: 5 };
        assert!(stale(s, None));
        assert!(!stale(s, Some(s)));
        assert!(stale(s, Some(Stamp { len: 11, ..s })));
        assert!(stale(s, Some(Stamp { modified: 6, ..s })));
    }

    #[test]
    fn path_entry_is_local_absolute_and_whole() {
        if crate::platform::IS_WINDOWS {
            assert_eq!(path_entry("C:\\T\\utilities").as_deref(), Some("C:\\T\\utilities"));
            assert_eq!(path_entry("\\\\?\\C:\\T\\utilities").as_deref(), Some("C:\\T\\utilities"), "a verbatim local path in its plain form");
            for bad in ["", "utilities", "\\T\\utilities", "C:utilities", "C:\\a;b\\utilities", "\\\\host\\s\\utilities", "//host/s/utilities", "\\\\?\\UNC\\host\\s\\utilities"] {
                assert_eq!(path_entry(bad), None, "{bad}");
            }
        } else {
            assert_eq!(path_entry("/tmp/termurion/utilities").as_deref(), Some("/tmp/termurion/utilities"));
            for bad in ["", "utilities", "rel/utilities", "/tmp/a:b/utilities", "//host/s/utilities", "\\\\host\\s\\utilities"] {
                assert_eq!(path_entry(bad), None, "{bad}");
            }
        }
    }

    #[test]
    fn session_path_follows_iterm2() {
        if crate::platform::IS_WINDOWS {
            let d = "C:\\T\\utilities";
            assert_eq!(session_path(Some(OsStr::new("C:\\W")), "C:\\Windows", d).as_deref(), Some("C:\\W;C:\\T\\utilities"));
            assert_eq!(session_path(Some(OsStr::new("")), "C:\\Windows", d), Some(format!(";{d}")), "an empty PATH as the brief pins");
            assert_eq!(
                std_path("C:\\Windows"),
                "C:\\Windows\\system32;C:\\Windows;C:\\Windows\\System32\\Wbem;C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\;C:\\Windows\\System32\\OpenSSH\\"
            );
            assert_eq!(session_path(None, "C:\\Windows", d), Some(format!("{};{d}", std_path("C:\\Windows"))));
        } else {
            let d = "/tmp/termurion/utilities";
            assert_eq!(session_path(Some(OsStr::new("/usr/bin")), "", d).as_deref(), Some("/usr/bin:/tmp/termurion/utilities"));
            assert_eq!(session_path(Some(OsStr::new("")), "", d), Some(format!(":{d}")));
            assert_eq!(std_path(""), "/usr/bin:/bin:/usr/sbin:/sbin");
            assert_eq!(session_path(None, "", d), Some(format!("{}:{d}", std_path(""))));
        }
    }

    #[test]
    fn refresh_failures_make_a_banner() {
        assert_eq!(refresh_banner(&[]), None);
        assert_eq!(
            refresh_banner(&["imgcat.exe: Access is denied. (os error 5)".to_string(), "it2ul.exe: x".to_string()]).as_deref(),
            Some("Some utilities could not be refreshed (imgcat.exe: Access is denied. (os error 5); it2ul.exe: x). Close any running utility and restart Termurion.")
        );
    }
}
