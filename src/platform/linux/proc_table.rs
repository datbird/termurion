//! The Linux process table, from `/proc`.

use std::collections::{HashSet, VecDeque};
use std::sync::OnceLock;

use crate::platform::proc_table::Row;
use crate::platform::unix::proc_table::{join_argv, split_nul};

/// The fields of `/proc/<pid>/stat` the job code uses.
#[derive(Debug, PartialEq)]
pub struct Stat {
    pub comm: String,
    pub state: char,
    pub ppid: u32,
    pub pgid: i32,
    pub sid: i32,
    pub tpgid: i32,
    /// Start time in clock ticks since boot.
    pub start: u64,
}

/// Parses one `stat` line. The name sits in parentheses and may hold spaces and parentheses
/// itself, so the fields are counted from the last `)`.
pub fn parse_stat(line: &str) -> Option<Stat> {
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    if close < open {
        return None;
    }
    let comm = line[open + 1..close].to_string();
    let rest: Vec<&str> = line[close + 1..].split_whitespace().collect();
    // After the name: state ppid pgrp session tty_nr tpgid ... starttime is the 20th.
    Some(Stat {
        comm,
        state: rest.first()?.chars().next()?,
        ppid: rest.get(1)?.parse().ok()?,
        pgid: rest.get(2)?.parse().ok()?,
        sid: rest.get(3)?.parse().ok()?,
        tpgid: rest.get(5)?.parse().ok()?,
        start: rest.get(19).and_then(|s| s.parse().ok()).unwrap_or(0),
    })
}

fn stat_of(pid: u32) -> Option<Stat> {
    // Bytes, not a string: the kernel cuts the name at 15 bytes, which can split a character.
    parse_stat(&String::from_utf8_lossy(&std::fs::read(format!("/proc/{pid}/stat")).ok()?))
}

fn row_of(pid: u32, s: Stat) -> Row {
    Row { pid, ppid: s.ppid, name: s.comm, background: s.tpgid != s.pgid, created: Some(s.start), identity: None }
}

/// Every live process. A zombie is gone for our purposes, and a process whose group is not its
/// terminal's foreground group (or that has no terminal) is background.
pub fn rows() -> Result<Vec<Row>, String> {
    let dir = std::fs::read_dir("/proc").map_err(|e| format!("/proc: {e}"))?;
    let mut out = Vec::new();
    for entry in dir.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        // The process may end between the listing and the read.
        let Some(s) = stat_of(pid) else { continue };
        if s.state == 'Z' {
            continue;
        }
        out.push(row_of(pid, s));
    }
    Ok(out)
}

/// Whether this kernel exposes `/proc/<pid>/task/<tid>/children` (`CONFIG_PROC_CHILDREN`).
fn has_children_file() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let me = std::process::id();
        std::fs::metadata(format!("/proc/{me}/task/{me}/children")).is_ok()
    })
}

/// Direct children of every thread of `pid`, from `/proc/<pid>/task/*/children`.
fn children_of(pid: u32, out: &mut Vec<u32>) {
    let Ok(dir) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return };
    for entry in dir.flatten() {
        let Ok(bytes) = std::fs::read(entry.path().join("children")) else { continue };
        for word in String::from_utf8_lossy(&bytes).split_whitespace() {
            if let Ok(child) = word.parse::<u32>() {
                out.push(child);
            }
        }
    }
}

/// Only the live processes in `roots` and their descendants, walking `/proc/<pid>/task/*/children`
/// so a look touches only the shells' trees instead of every process on the machine. Falls back
/// to `rows()` on kernels built without `CONFIG_PROC_CHILDREN`.
pub fn rows_under(roots: &[u32]) -> Result<Vec<Row>, String> {
    if roots.is_empty() {
        return Ok(Vec::new());
    }
    if !has_children_file() {
        return rows();
    }
    let mut seen: HashSet<u32> = HashSet::with_capacity(roots.len() * 4);
    let mut queue: VecDeque<u32> = VecDeque::with_capacity(roots.len() * 4);
    for &pid in roots {
        if seen.insert(pid) {
            queue.push_back(pid);
        }
    }
    let mut out = Vec::with_capacity(roots.len() * 2);
    let mut kids = Vec::new();
    while let Some(pid) = queue.pop_front() {
        let Some(s) = stat_of(pid) else { continue };
        if s.state == 'Z' {
            continue;
        }
        out.push(row_of(pid, s));
        if seen.len() >= 4096 {
            continue;
        }
        kids.clear();
        children_of(pid, &mut kids);
        for &child in &kids {
            if seen.len() >= 4096 {
                break;
            }
            if seen.insert(child) {
                queue.push_back(child);
            }
        }
    }
    Ok(out)
}

/// The folder process `pid` is in now, as the kernel resolves it (symbolic links followed). None when
/// the process is gone or its folder cannot be read.
pub fn cwd_of(pid: u32) -> Option<std::path::PathBuf> {
    let link = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    // A folder removed while the shell is in it reads "path (deleted)": nowhere to start a session.
    (!link.to_string_lossy().ends_with(" (deleted)")).then_some(link)
}

/// A process seen once: its start time is fixed at open, the rest is read when asked.
pub struct Opened {
    pid: u32,
    start: u64,
}

pub fn open(pid: u32) -> Option<Opened> {
    // A zombie is gone for our purposes.
    stat_of(pid).filter(|s| s.state != 'Z').map(|s| Opened { pid, start: s.start })
}

impl Opened {
    pub fn created(&self) -> u64 {
        self.start
    }

    pub fn image(&self) -> Option<String> {
        let link = std::fs::read_link(format!("/proc/{}/exe", self.pid)).ok()?;
        let path = link.to_string_lossy().into_owned();
        // A binary replaced while it runs reads "path (deleted)".
        Some(path.strip_suffix(" (deleted)").map_or(path.clone(), str::to_string))
    }

    pub fn cmdline(&self) -> Option<String> {
        let words = split_nul(&std::fs::read(format!("/proc/{}/cmdline", self.pid)).ok()?);
        (!words.is_empty()).then(|| join_argv(&words))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_parse() {
        let s = parse_stat("123 (a) b) S 1 123 123 34816 200 4194304 100 0 0 0 1 2 0 0 20 0 1 0 98765 1000 100").unwrap();
        assert_eq!((s.comm.as_str(), s.ppid, s.pgid, s.sid, s.tpgid), ("a) b", 1, 123, 123, 200));
        assert_eq!((s.state, s.start), ('S', 98765));
        assert!(parse_stat("garbage").is_none());
        assert!(parse_stat("1 (x) S 1").is_none(), "too short to trust");
    }

    #[test]
    fn a_name_cut_inside_a_character_still_parses() {
        // The kernel keeps 15 bytes of the name; here the last character is cut after its first byte.
        let mut line = b"77 (".to_vec();
        line.extend_from_slice(&[0xC3, 0xA9, 0xC3, 0xA9, 0xC3]);
        line.extend_from_slice(b") S 1 77 77 34816 77 0 0 0 0 0 0 0 0 0 20 0 1 0 555 1 1");
        let s = parse_stat(&String::from_utf8_lossy(&line)).unwrap();
        assert_eq!((s.ppid, s.tpgid, s.start), (1, 77, 555));
        assert!(s.comm.starts_with("\u{e9}\u{e9}"));
    }

    #[test]
    fn our_own_row_and_facts_are_there() {
        let me = std::process::id();
        let all = rows().unwrap();
        let mine = all.iter().find(|r| r.pid == me).expect("our row");
        assert_eq!(mine.ppid, std::os::unix::process::parent_id());
        let o = open(me).unwrap();
        assert!(o.created() > 0);
        assert!(o.image().unwrap().starts_with('/'));
        assert!(o.cmdline().is_some());
        assert!(open(4_000_000).is_none());
    }

    #[test]
    fn rows_under_finds_our_tree_matching_rows() {
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let me = std::process::id();
        let cid = child.id();
        let sub = rows_under(&[me]).unwrap();
        let all = rows().unwrap();
        let _ = child.kill();
        let _ = child.wait();
        for pid in [me, cid] {
            let from_sub = sub.iter().find(|r| r.pid == pid).expect("in rows_under");
            let from_all = all.iter().find(|r| r.pid == pid).expect("in rows");
            assert_eq!(from_sub, from_all);
            assert!(from_sub.created.is_some_and(|c| c > 0));
        }
        if has_children_file() {
            assert!(!sub.iter().any(|r| r.pid == 1), "subtree walk stays under root");
        }
    }
}
