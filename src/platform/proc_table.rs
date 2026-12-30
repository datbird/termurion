//! The process table, read per OS: every process's pid, parent and name, and the facts of one
//! opened process (start time, image, command line). `jobwatch` and `proctree` stay OS-free on top.

#[cfg(unix)]
use super::unix::proc_table as imp;
#[cfg(windows)]
use super::windows::proc_table as imp;

pub use imp::{console_host, cwd_of, open, rows, rows_under, wait_any, Opened};

/// One process in the table.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub pid: u32,
    pub ppid: u32,
    /// The image name (Windows) or the kernel's command name (Unix).
    pub name: String,
    /// Not in its terminal's foreground group (Unix); always false on Windows.
    pub background: bool,
    /// Start time when the table reader already carries it (Linux stat ticks, macOS microseconds).
    pub created: Option<u64>,
    /// Monotonic process sequence number when the table reader carries one (Windows basic info).
    pub identity: Option<u64>,
}

/// The UTF-16 units in a folder string a child process reports with `length` bytes (its process
/// block is the child's to fill): none for zero, an odd count (half a unit) or more than 16384
/// units, else the count. The reader allocates and reads exactly this.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn dos_path_units(length: u16) -> Option<usize> {
    (length != 0 && length % 2 == 0 && length <= 32_768).then_some(usize::from(length) / 2)
}

/// A folder from its UTF-16 units: the block keeps a trailing separator ("C:\x\"), which goes;
/// a root ("C:\", three units) keeps it. Counted in units, not bytes.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn dos_path_from_units(units: &[u16]) -> std::path::PathBuf {
    let mut end = units.len();
    while end > 3 && units[end - 1] == u16::from(b'\\') {
        end -= 1;
    }
    std::path::PathBuf::from(String::from_utf16_lossy(&units[..end]))
}

#[cfg(test)]
mod tests {
    /// The length a child reports is never trusted: odd, zero and huge are refused (an odd one wrote
    /// a byte past the buffer), and the separator rule counts units, so "\\?\C:\" style roots and
    /// wide characters do not change it.
    #[test]
    fn a_childs_folder_length_is_bounded_and_even() {
        use super::{dos_path_from_units, dos_path_units};
        assert_eq!((dos_path_units(0), dos_path_units(1), dos_path_units(7)), (None, None, None));
        assert_eq!((dos_path_units(32_769), dos_path_units(65_535)), (None, None));
        assert_eq!((dos_path_units(2), dos_path_units(32_768)), (Some(1), Some(16_384)));
        let w = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert_eq!(dos_path_from_units(&w("C:\\x\\")), std::path::PathBuf::from("C:\\x"));
        assert_eq!(dos_path_from_units(&w("C:\\")), std::path::PathBuf::from("C:\\"), "a root keeps its separator");
        assert_eq!(dos_path_from_units(&w("C:\\a\\\\")), std::path::PathBuf::from("C:\\a"));
        // Three wide characters are six bytes but three units: the root rule is in units.
        assert_eq!(dos_path_from_units(&w("\u{4e2d}\u{4e2d}\\")), std::path::PathBuf::from("\u{4e2d}\u{4e2d}\\"));
        assert_eq!(dos_path_from_units(&w("\u{4e2d}\u{4e2d}\u{4e2d}\\")), std::path::PathBuf::from("\u{4e2d}\u{4e2d}\u{4e2d}"));
    }

    /// A shell's folder is read from the system (the process block on Windows): a process started in
    /// a folder reports it, and a gone process reports nothing.
    #[test]
    fn cwd_of_reads_a_process_folder() {
        let td = crate::test_tmp::TempDir::new("cwd-of");
        let judged = crate::localfs::judge(td.path()).expect("a temp folder is local");
        let mut cmd = if crate::platform::IS_WINDOWS {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        crate::localfs::set_cwd(&mut cmd, &judged);
        let mut child = cmd.stdout(std::process::Stdio::null()).spawn().expect("the helper starts");
        // The process may not have set its block up yet.
        let mut got = None;
        for _ in 0..40 {
            got = super::cwd_of(child.id());
            if got.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();
        let resolve = |p: std::path::PathBuf| crate::localfs::judge(p).and_then(|j| crate::localfs::canonicalize(&j)).map(|j| j.into_path_buf());
        assert_eq!(got.and_then(resolve), resolve(td.path().to_path_buf()));
        assert_eq!(super::cwd_of(4_000_000_000), None);
    }
}
