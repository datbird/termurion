//! The process table, read per OS: every process's pid, parent and name, and the facts of one
//! opened process (start time, image, command line). `jobwatch` and `proctree` stay OS-free on top.

#[cfg(unix)]
use super::unix::proc_table as imp;
#[cfg(windows)]
use super::windows::proc_table as imp;

pub use imp::{cwd_of, open, rows, rows_under, wait_any, Opened};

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

#[cfg(test)]
mod tests {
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
