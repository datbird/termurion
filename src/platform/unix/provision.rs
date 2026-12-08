//! Unix provisioning of Python environments: `RealRunner` (process-group runs, bounded HTTPS
//! downloads, SHA-256 verification, safe `.tar.gz`/`.zip` extraction through `localfs`) and the
//! serial `Provisioner` worker.

use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::localfs::{self, LocalPath};
use crate::script_provision::{run_job, wait_limited, Job, Outcome, Runner, Step, BUILD_TIMEOUT, CANCELED, STOPPED, STOP_WAIT};

pub(crate) use super::proc::KillJob;

const MAX_DOWNLOAD_BYTES: u64 = 256 << 20;
const MAX_EXTRACT_ENTRIES: u64 = 4096;
const MAX_EXTRACT_BYTES: u64 = 512 << 20;
const MAX_TAR_META: u64 = 64 << 10;
const PAX_KEYS: [&str; 9] = ["path", "mtime", "atime", "ctime", "uid", "gid", "uname", "gname", "LIBARCHIVE.creationtime"];

pub struct RealRunner {
    pub lines: std::sync::mpsc::Sender<String>,
    pub timeout: Duration,
    /// Set from outside to stop the running program or download.
    pub cancel: Option<Arc<AtomicBool>>,
}

fn duration_text(d: Duration) -> String {
    if d == BUILD_TIMEOUT { "an hour".to_string() } else { format!("{} seconds", d.as_secs()) }
}

fn plain_octal(field: &[u8], digits: bool) -> bool {
    let start = field.iter().position(|&b| b != b' ').unwrap_or(field.len());
    let end = start + field[start..].iter().position(|b| !(b'0'..=b'7').contains(b)).unwrap_or(field.len() - start);
    (!digits || end > start) && field[end..].iter().all(|&b| b == b' ' || b == 0)
}

fn validate_tar_name(name: &str) -> Result<(), String> {
    if name.contains('\0') {
        return Err("The archive is not safe to extract: a NUL byte in a name.".to_string());
    }
    if name.starts_with('/') {
        return Err("The archive is not safe to extract: an absolute path.".to_string());
    }
    if name.contains('\\') {
        return Err("The archive is not safe to extract: a backslash in a name.".to_string());
    }
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    if trimmed.is_empty() {
        return Err("The archive is not safe to extract: an empty name.".to_string());
    }
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err("The archive is not safe to extract: an invalid path component.".to_string());
        }
        if part.chars().any(|c| c.is_control()) {
            return Err("The archive is not safe to extract: a control character in a name.".to_string());
        }
    }
    Ok(())
}

fn make_extract_dir(p: &LocalPath) -> std::io::Result<()> {
    match localfs::create_dir(p) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && localfs::lstat(p).is_ok_and(|s| s.is_dir && !s.is_reparse) => Ok(()),
        other => other,
    }
}

fn open_extract_target(base: &LocalPath, name: &str, is_dir: bool) -> Result<LocalPath, String> {
    let parts: Vec<&str> = name.trim_end_matches('/').split('/').collect();
    let (last, above) = parts.split_last().ok_or_else(|| "an entry has no name".to_string())?;
    let mut folder = base.clone();
    for part in above {
        folder = folder.child(part).ok_or_else(|| localfs::refused().to_string())?;
        make_extract_dir(&folder).map_err(|e| format!("Could not create {}: {e}", folder.path().display()))?;
    }
    let item = folder.child(last).ok_or_else(|| localfs::refused().to_string())?;
    if is_dir {
        make_extract_dir(&item).map_err(|e| format!("Could not create {}: {e}", item.path().display()))?;
    }
    Ok(item)
}

fn walk_tgz_stream<R: Read>(reader: R, write_to: Option<&LocalPath>) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let bad = || "The archive is not safe to extract: it is not a gzip tar or it is damaged.".to_string();
    let mut archive = tar::Archive::new(flate2::read::MultiGzDecoder::new(reader));
    let mut entries = archive.entries().map_err(|_| bad())?.raw(true);
    let (mut path, mut long): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    let (mut pax, mut seen, mut total) = (false, 0u64, 0u64);

    for entry in entries.by_ref() {
        let mut entry = entry.map_err(|_| bad())?;
        let h = entry.header().clone();
        if h.as_ustar().is_none() && h.as_gnu().is_none() {
            return Err("The archive is not safe to extract: a header is neither ustar nor GNU.".to_string());
        }
        let raw = h.as_bytes();
        let numbers = [(100..108, false), (108..116, false), (116..124, false), (124..136, true), (136..148, false), (148..156, true)];
        if !numbers.into_iter().all(|(at, digits)| plain_octal(&raw[at], digits)) {
            return Err("The archive is not safe to extract: a header holds an invalid number.".to_string());
        }
        let size = h.entry_size().map_err(|_| bad())?;
        let kind = h.entry_type();
        if h.link_name_bytes().is_some_and(|l| !l.is_empty()) {
            return Err("The archive is not safe to extract: an entry is a link.".to_string());
        }
        if kind.is_pax_local_extensions() || kind.is_gnu_longname() {
            if size > MAX_TAR_META {
                return Err(bad());
            }
            let mut body = Vec::new();
            (&mut entry).take(MAX_TAR_META + 1).read_to_end(&mut body).map_err(|_| bad())?;
            if body.len() as u64 > MAX_TAR_META {
                return Err(bad());
            }
            if kind.is_gnu_longname() {
                if long.is_some() {
                    return Err(bad());
                }
                long = Some(body.strip_suffix(&[0]).unwrap_or(&body).to_vec());
            } else {
                if pax {
                    return Err(bad());
                }
                pax = true;
                for field in tar::PaxExtensions::new(&body) {
                    let field = field.map_err(|_| bad())?;
                    let key = field.key().map_err(|_| bad())?;
                    if key == "linkpath" {
                        return Err("The archive is not safe to extract: an entry is a link.".to_string());
                    }
                    if !PAX_KEYS.contains(&key) {
                        return Err(format!("The archive is not safe to extract: unsupported pax key {key}."));
                    }
                    if key == "path" {
                        if path.is_some() {
                            return Err(bad());
                        }
                        path = Some(field.value_bytes().to_vec());
                    }
                }
            }
            continue;
        }
        let name_bytes = match (path.take(), long.take()) {
            (Some(_), Some(_)) => return Err("The archive is not safe to extract: an entry has two names.".to_string()),
            (Some(n), None) | (None, Some(n)) => n,
            (None, None) => h.path_bytes().into_owned(),
        };
        pax = false;
        let text = std::str::from_utf8(&name_bytes).map_err(|_| "The archive is not safe to extract: a name is not UTF-8.".to_string())?;
        if kind != tar::EntryType::Regular && kind != tar::EntryType::Directory {
            return Err(format!("The archive is not safe to extract: \u{201c}{}\u{201d} is a link or special file.", text.escape_debug()));
        }
        validate_tar_name(text)?;
        let is_dir = kind == tar::EntryType::Directory;
        if (is_dir && size != 0) || (!is_dir && text.ends_with('/')) {
            return Err("The archive is not safe to extract: invalid directory entry.".to_string());
        }
        seen += 1;
        if seen > MAX_EXTRACT_ENTRIES {
            return Err("The archive is not safe to extract: it holds too many entries.".to_string());
        }
        total = total.checked_add(size).filter(|&t| t <= MAX_EXTRACT_BYTES).ok_or_else(|| "The archive is not safe to extract: it would expand to too much data.".to_string())?;

        let Some(base) = write_to else {
            if !is_dir {
                let wrote = std::io::copy(&mut (&mut entry).take(size + 1), &mut std::io::sink()).map_err(|_| bad())?;
                if wrote != size {
                    return Err("The archive is not safe to extract: an entry holds less data than it claims.".to_string());
                }
            }
            continue;
        };

        let target = open_extract_target(base, text, is_dir)?;
        if is_dir {
            continue;
        }
        let mode: u32 = if h.mode().unwrap_or(0) & 0o111 != 0 { 0o755 } else { 0o644 };
        let parent = target.parent().ok_or_else(|| localfs::refused().to_string())?;
        let fname = target.path().file_name().ok_or_else(|| localfs::refused().to_string())?;
        let unfollowed = parent.unfollowed(fname).ok_or_else(|| localfs::refused().to_string())?;
        let mut out = localfs::open_unfollowed(&unfollowed, |o| {
            o.write(true).create_new(true).mode(mode);
        })
        .map_err(|e| format!("Could not write {}: {e}", target.path().display()))?;
        // Ensure exact mode (0o755 or 0o644) regardless of process umask, on the open fd only.
        // SAFETY: `out.as_raw_fd()` is an open regular file created with `O_CREAT | O_EXCL | O_NOFOLLOW`.
        if unsafe { libc::fchmod(out.as_raw_fd(), mode as libc::mode_t) } != 0 {
            return Err(format!("Could not set permissions on {}: {}", target.path().display(), std::io::Error::last_os_error()));
        }
        let wrote = std::io::copy(&mut (&mut entry).take(size + 1), &mut out).map_err(|e| format!("Could not write {}: {e}", target.path().display()))?;
        if wrote != size {
            return Err("The archive is not safe to extract: an entry holds less data than it claims.".to_string());
        }
    }
    if pax || path.is_some() || long.is_some() {
        return Err("The archive is not safe to extract: a header describes an entry that never comes.".to_string());
    }
    Ok(())
}

fn extract_tgz_stream<R: Read + Seek>(mut reader: R, to: &Path) -> Result<(), String> {
    let base = localfs::judge_io(to).map_err(|e| format!("{}: {e}", to.display()))?;
    reader.seek(SeekFrom::Start(0)).map_err(|e| format!("{}: {e}", to.display()))?;
    walk_tgz_stream(BufReader::new(&mut reader), None)?;
    reader.seek(SeekFrom::Start(0)).map_err(|e| format!("{}: {e}", to.display()))?;
    localfs::create_dir_all(&base).map_err(|e| format!("Could not create {}: {e}", to.display()))?;
    walk_tgz_stream(BufReader::new(reader), Some(&base))
}

impl RealRunner {
    pub fn new(lines: std::sync::mpsc::Sender<String>) -> RealRunner {
        RealRunner { lines, timeout: BUILD_TIMEOUT, cancel: None }
    }

    /// A system tool from `/usr/bin` or `/bin` only, never `PATH`.
    pub fn system_tool(name: &str) -> Result<PathBuf, String> {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains('\0') || name == "." || name == ".." {
            return Err(format!("{name} is not a valid tool name."));
        }
        for dir in ["/usr/bin", "/bin"] {
            let candidate = Path::new(dir).join(name);
            if localfs::is_local_file(&candidate) {
                return Ok(candidate);
            }
        }
        Err(format!("{name} was not found in /usr/bin or /bin."))
    }

    fn label(step: &Step) -> String {
        let mut words = vec![step.program.file_stem().map_or_else(|| step.program.display().to_string(), |s| s.to_string_lossy().into_owned())];
        for a in &step.args {
            words.push(a.clone());
            if !a.starts_with('-') {
                break;
            }
        }
        words.join(" ")
    }

    fn run_watched(&mut self, step: &Step, watch: Option<&dyn Fn() -> bool>) -> Result<String, String> {
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};

        let label = Self::label(step);
        let (mut reader, writer) = std::io::pipe().map_err(|e| format!("Could not run {label}: {e}"))?;
        let err_writer = writer.try_clone().map_err(|e| format!("Could not run {label}: {e}"))?;
        let inherited = std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)));
        let mut cmd = Command::new(&step.program);
        cmd.args(&step.args)
            .env_clear()
            .envs(crate::script_runtime::child_env(inherited, &step.env))
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(err_writer)
            .process_group(0);
        let spawned = super::pty::spawn_gated(|| cmd.spawn());
        drop(cmd);
        let mut child = spawned.map_err(|e| format!("Could not run {label}: {e}"))?;
        let pgid = match libc::pid_t::try_from(child.id()).ok().filter(|p| *p > 0) {
            Some(p) => p,
            None => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("Could not run {label}: invalid pid"));
            }
        };
        let mut job = KillJob::from_child(pgid, child);

        let lines = self.lines.clone();
        let (read_tx, read_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut all, mut line, mut buf) = (Vec::new(), Vec::new(), [0u8; 4096]);
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        all.extend_from_slice(&buf[..n]);
                        for &b in &buf[..n] {
                            if b == b'\n' {
                                let text = String::from_utf8_lossy(&line);
                                let _ = lines.send(text.trim_end_matches('\r').to_string());
                                line.clear();
                            } else {
                                line.push(b);
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if !line.is_empty() {
                let _ = lines.send(String::from_utf8_lossy(&line).trim_end_matches('\r').to_string());
            }
            let _ = read_tx.send(String::from_utf8_lossy(&all).into_owned());
        });

        let deadline = std::time::Instant::now() + self.timeout;
        let status = loop {
            if let Some(code) = job.try_wait_leader() {
                break Ok(code);
            }
            if std::time::Instant::now() >= deadline {
                job.terminate();
                let within = duration_text(self.timeout);
                break match wait_limited(|| job.try_wait_leader(), STOP_WAIT) {
                    Some(_) => Err(format!("{label} did not finish within {within} and was stopped.")),
                    None => Err(format!("{label} did not finish within {within} and could not be stopped.")),
                };
            }
            if watch.is_some_and(|w| w()) {
                job.terminate();
                let _ = wait_limited(|| job.try_wait_leader(), STOP_WAIT);
                break Err(STOPPED.to_string());
            }
            std::thread::sleep(Duration::from_millis(50));
        };

        job.terminate();
        let _ = job.wait_reap();
        let output = read_rx.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
        let code = status?;
        if code == 0 {
            return Ok(output);
        }
        let code_text = if code == u32::MAX { "unknown".to_string() } else { code.to_string() };
        let tail: String = {
            let chars: Vec<char> = output.chars().collect();
            chars[chars.len().saturating_sub(2000)..].iter().collect()
        };
        let detail = if tail.is_empty() { String::new() } else { format!("\n{tail}") };
        Err(format!("{label} failed with status {code_text}.{detail}"))
    }
}

impl Runner for RealRunner {
    fn run(&mut self, step: &Step) -> Result<String, String> {
        match self.cancel.clone() {
            Some(flag) => self.run_watched(step, Some(&move || flag.load(Ordering::SeqCst))),
            None => self.run_watched(step, None),
        }
    }

    fn download(&mut self, url: &str, to: &Path) -> Result<(), String> {
        super::http::download_https_to_file(url, to, self.cancel.as_deref(), self.timeout, MAX_DOWNLOAD_BYTES)
    }

    fn sha256(&mut self, file: &Path) -> Result<String, String> {
        use sha2::{Digest, Sha256};
        let lp = localfs::judge_io(file).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
        let mut f = localfs::open(&lp).map_err(|e| format!("Could not read {}: {e}", file.display()))?;
        let (mut hasher, mut buf) = (Sha256::new(), vec![0u8; 64 * 1024]);
        loop {
            let n = match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("Could not read {}: {e}", file.display())),
            };
            hasher.update(&buf[..n]);
        }
        Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    fn extract(&mut self, archive: &Path, to: &Path) -> Result<(), String> {
        let lp = localfs::judge_io(archive).map_err(|e| format!("Could not read {}: {e}", archive.display()))?;
        let mut file = localfs::open(&lp).map_err(|e| format!("Could not read {}: {e}", archive.display()))?;
        let mut magic = [0u8; 4];
        let n = file.read(&mut magic).map_err(|e| format!("Could not read {}: {e}", archive.display()))?;
        file.seek(SeekFrom::Start(0)).map_err(|e| format!("Could not read {}: {e}", archive.display()))?;
        if n >= 2 && magic[0] == 0x1f && magic[1] == 0x8b {
            extract_tgz_stream(file, to)
        } else if n >= 4 && (magic == [0x50, 0x4b, 0x03, 0x04] || magic == [0x50, 0x4b, 0x05, 0x06]) {
            let len = localfs::file_stat(&file).map_err(|e| format!("Could not read {}: {e}", archive.display()))?.len;
            if len > MAX_EXTRACT_BYTES {
                return Err("The archive is not safe to extract: the archive is too large.".to_string());
            }
            let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
            file.take(MAX_EXTRACT_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("Could not read {}: {e}", archive.display()))?;
            if bytes.len() as u64 > MAX_EXTRACT_BYTES {
                return Err("The archive is not safe to extract: the archive is too large.".to_string());
            }
            let limits = crate::zip_check::Limits { entries: MAX_EXTRACT_ENTRIES, bytes: MAX_EXTRACT_BYTES };
            crate::extract::zip(&bytes, to, limits).map(|_| ())
        } else {
            Err("The archive is not safe to extract: unsupported archive format.".to_string())
        }
    }

    fn exists(&self, p: &Path) -> bool {
        localfs::local_exists(p)
    }

    fn find_file(&self, dir: &Path, name: &str) -> Option<PathBuf> {
        let d = LocalPath::judge(dir)?;
        let p = d.child(name)?;
        localfs::is_file(&p).then(|| p.into_path_buf())
    }

    fn list_dirs(&self, dir: &Path) -> Vec<PathBuf> {
        let Some(d) = LocalPath::judge(dir) else { return Vec::new() };
        let Ok(entries) = localfs::list_dir(&d, 4096) else { return Vec::new() };
        let mut out: Vec<PathBuf> = entries
            .into_iter()
            .filter(|(_, is_dir)| *is_dir)
            .filter_map(|(name, _)| d.child(&name).map(LocalPath::into_path_buf))
            .collect();
        out.sort();
        out
    }

    fn rename(&mut self, from: &Path, to: &Path) -> Result<(), String> {
        let from_lp = localfs::judge_io(from).map_err(|e| format!("Could not move {} to {}: {e}", from.display(), to.display()))?;
        let parent = to.parent().ok_or_else(|| format!("Could not move {} to {}: invalid destination", from.display(), to.display()))?;
        let parent_lp = localfs::judge_io(parent).map_err(|e| format!("Could not move {} to {}: {e}", from.display(), to.display()))?;
        let _ = localfs::create_dir_all(&parent_lp);
        let to_lp = localfs::judge_io(to).map_err(|e| format!("Could not move {} to {}: {e}", from.display(), to.display()))?;
        localfs::rename(&from_lp, &to_lp).map_err(|e| format!("Could not move {} to {}: {e}", from.display(), to.display()))
    }

    fn remove(&mut self, p: &Path) {
        let Some(parent) = p.parent() else { return };
        let Some(name) = p.file_name() else { return };
        let Some(parent_lp) = LocalPath::judge(parent) else { return };
        let Some(u) = parent_lp.unfollowed(name) else { return };
        if localfs::remove_unfollowed(&u).is_err()
            && let Some(lp) = LocalPath::judge(p)
            && localfs::lstat(&lp).is_ok_and(|s| s.is_dir && !s.is_reparse)
        {
            let _ = localfs::remove_dir_all(&lp);
        }
    }

    fn write(&mut self, p: &Path, text: &str) -> Result<(), String> {
        let parent = p.parent().ok_or_else(|| format!("Could not write {}: invalid path", p.display()))?;
        let parent_lp = localfs::judge_io(parent).map_err(|e| format!("Could not write {}: {e}", p.display()))?;
        let _ = localfs::create_dir_all(&parent_lp);
        let lp = localfs::judge_io(p).map_err(|e| format!("Could not write {}: {e}", p.display()))?;
        localfs::write(&lp, text).map_err(|e| format!("Could not write {}: {e}", p.display()))
    }

    fn log(&mut self, line: &str) {
        let _ = self.lines.send(line.to_string());
    }
}

/// Runs jobs on a single background worker thread in submission order.
pub struct Provisioner {
    jobs: std::sync::mpsc::Sender<(u64, Job)>,
    done: std::sync::mpsc::Receiver<(u64, Result<Outcome, String>)>,
    lines: std::sync::mpsc::Receiver<String>,
    next: std::cell::Cell<u64>,
    pending: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
}

impl Provisioner {
    pub fn start(uv_dir: PathBuf, notify: crate::platform::pty::Notify) -> Provisioner {
        use std::sync::mpsc::channel;
        let (jobs, job_rx) = channel::<(u64, Job)>();
        let (done_tx, done) = channel();
        let (line_tx, line_rx) = channel::<String>();
        let (app_lines, lines) = channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let wake = notify.clone();
        std::thread::spawn(move || {
            for line in line_rx {
                if app_lines.send(line).is_err() {
                    break;
                }
                wake();
            }
        });
        let left = pending.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        std::thread::spawn(move || {
            let mut runner = RealRunner::new(line_tx);
            runner.cancel = Some(stop.clone());
            for (id, job) in job_rx {
                let result = if stop.load(Ordering::SeqCst) { Err(CANCELED.to_string()) } else { run_job(&job, &uv_dir, &mut runner) };
                let result = match result {
                    Err(_) if stop.load(Ordering::SeqCst) => Err(CANCELED.to_string()),
                    other => other,
                };
                if left.fetch_sub(1, Ordering::SeqCst) == 1 {
                    stop.store(false, Ordering::SeqCst);
                }
                if done_tx.send((id, result)).is_err() {
                    break;
                }
                notify();
            }
        });
        Provisioner { jobs, done, lines, next: std::cell::Cell::new(1), pending, cancel }
    }

    pub fn submit(&self, job: Job) -> u64 {
        let id = self.next.get();
        self.next.set(id + 1);
        self.pending.fetch_add(1, Ordering::SeqCst);
        if self.jobs.send((id, job)).is_err() {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
        id
    }

    pub fn try_done(&self) -> Option<(u64, Result<Outcome, String>)> {
        self.done.try_recv().ok()
    }

    pub fn try_line(&self) -> Option<String> {
        self.lines.try_recv().ok()
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub fn busy(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }
}

/// There is no System32 folder on Unix.
pub fn system_directory() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tmp::TempDir;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;

    fn make_tgz(entries: &[(&str, u8, &[u8], &str, u32)]) -> Vec<u8> {
        let mut raw = Vec::new();
        for &(name, kind, data, link, mode) in entries {
            let mut h = tar::Header::new_ustar();
            let u = h.as_ustar_mut().unwrap();
            let nb = name.as_bytes();
            u.name[..nb.len()].copy_from_slice(nb);
            let lb = link.as_bytes();
            u.linkname[..lb.len()].copy_from_slice(lb);
            u.typeflag = [kind];
            h.set_mode(mode);
            h.set_size(data.len() as u64);
            h.set_mtime(0);
            h.set_cksum();
            raw.extend_from_slice(h.as_bytes());
            raw.extend_from_slice(data);
            raw.resize(raw.len().div_ceil(512) * 512, 0);
        }
        raw.resize(raw.len() + 1024, 0);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&raw).unwrap();
        gz.finish().unwrap()
    }

    #[test]
    fn system_tool_resolves_only_fixed_system_dirs() {
        let sh = RealRunner::system_tool("sh").unwrap();
        assert!(sh == Path::new("/bin/sh") || sh == Path::new("/usr/bin/sh"), "{sh:?}");
        assert!(RealRunner::system_tool("nonexistent-termurion-tool").is_err());
        assert!(RealRunner::system_tool("../sh").is_err());
        assert!(RealRunner::system_tool("/bin/sh").is_err());
        assert!(RealRunner::system_tool("").is_err());
    }

    #[test]
    fn runner_runs_and_checks_sha256() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut r = RealRunner::new(tx);
        let echo = Step { program: PathBuf::from("/bin/sh"), args: vec!["-c".into(), "echo termurion".into()], env: vec![] };
        assert_eq!(r.run(&echo), Ok("termurion\n".to_string()));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec!["termurion".to_string()]);

        let fail = Step { program: PathBuf::from("/bin/sh"), args: vec!["-c".into(), "echo boom; exit 3".into()], env: vec![] };
        let err = r.run(&fail).unwrap_err();
        assert!(err.contains("status 3") && err.contains("boom"), "{err}");

        let env_step = Step {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "printf '%s' \"$TERMURION_T\"".into()],
            env: vec![("TERMURION_T".into(), "yes".into())],
        };
        assert_eq!(r.run(&env_step), Ok("yes".to_string()));

        let td = TempDir::new("unix-prov-sha");
        let f = td.file("x.txt");
        std::fs::write(&f, "abc").unwrap();
        assert_eq!(r.sha256(&f), Ok("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string()));
    }

    #[test]
    fn runner_ends_process_group_on_timeout_and_cancel() {
        let started = std::time::Instant::now();
        let mut r = RealRunner { lines: std::sync::mpsc::channel().0, timeout: Duration::from_secs(2), cancel: None };
        let orphan = Step { program: PathBuf::from("/bin/sh"), args: vec!["-c".into(), "sleep 30 >/dev/null 2>&1 & echo left".into()], env: vec![] };
        let out = r.run(&orphan);
        assert!(out.as_deref().is_ok_and(|o| o.contains("left")), "{out:?}");
        assert!(started.elapsed() < Duration::from_secs(10));

        let started = std::time::Instant::now();
        let hung = Step { program: PathBuf::from("/bin/sh"), args: vec!["-c".into(), "sleep 30".into()], env: vec![] };
        let err = r.run(&hung).unwrap_err();
        assert!(err.contains("did not finish within 2 seconds and was stopped."), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10));

        let flag = Arc::new(AtomicBool::new(false));
        let flag2 = flag.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            flag2.store(true, Ordering::SeqCst);
        });
        let mut rc = RealRunner { lines: std::sync::mpsc::channel().0, timeout: Duration::from_secs(30), cancel: Some(flag) };
        assert_eq!(rc.run(&hung), Err(STOPPED.to_string()));
    }

    #[test]
    fn extract_tgz_preserves_exec_and_refuses_hostile_archives() {
        let td = TempDir::new("unix-prov-tgz");
        let mut r = RealRunner::new(std::sync::mpsc::channel().0);

        let good = make_tgz(&[
            ("uv-pkg/", b'5', b"", "", 0o755),
            ("uv-pkg/uv", b'0', b"#!/bin/sh\n", "", 0o755),
            ("uv-pkg/README.md", b'0', b"hi", "", 0o644),
        ]);
        let good_tgz = td.file("good.tar.gz");
        std::fs::write(&good_tgz, &good).unwrap();
        let out = td.join("good_out");
        r.extract(&good_tgz, &out).unwrap();
        assert_eq!(std::fs::metadata(out.join("uv-pkg/uv")).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(std::fs::metadata(out.join("uv-pkg/README.md")).unwrap().permissions().mode() & 0o777, 0o644);
        assert_eq!(std::fs::read_to_string(out.join("uv-pkg/README.md")).unwrap(), "hi");

        // Refuse symlinks, hardlinks, FIFOs, traversal, absolute paths, and non-archives.
        let bad_cases: &[(&str, Vec<u8>)] = &[
            ("symlink", make_tgz(&[("a/l", b'2', b"", "/etc/passwd", 0o777)])),
            ("hardlink", make_tgz(&[("a/h", b'1', b"", "/etc/passwd", 0o644)])),
            ("fifo", make_tgz(&[("a/f", b'6', b"", "", 0o644)])),
            ("traversal", make_tgz(&[("../evil", b'0', b"x", "", 0o644)])),
            ("absolute", make_tgz(&[("/tmp/evil", b'0', b"x", "", 0o644)])),
            ("not_archive", b"plain text".to_vec()),
        ];
        for (label, bytes) in bad_cases {
            let p = td.file(&format!("{label}.tar.gz"));
            std::fs::write(&p, bytes).unwrap();
            let dest = td.join(&format!("out_{label}"));
            assert!(r.extract(&p, &dest).is_err(), "{label}");
        }

        // Atomic dry-run: a valid first entry followed by a symlink leaves zero files in dest.
        let mixed = make_tgz(&[
            ("uv-pkg/", b'5', b"", "", 0o755),
            ("uv-pkg/good.txt", b'0', b"ok", "", 0o644),
            ("uv-pkg/evil_link", b'2', b"", "/etc/passwd", 0o777),
        ]);
        let mixed_tgz = td.file("mixed.tar.gz");
        std::fs::write(&mixed_tgz, &mixed).unwrap();
        let atomic_dest = td.join("atomic_out");
        assert!(r.extract(&mixed_tgz, &atomic_dest).is_err());
        assert!(!atomic_dest.exists());

        // Remove on a symlink does not delete the target.
        let target_file = td.file("kept.txt");
        r.write(&target_file, "keep").unwrap();
        let link = td.file("link.txt");
        std::os::unix::fs::symlink(&target_file, &link).unwrap();
        r.remove(&link);
        assert!(target_file.exists());
        assert!(std::fs::symlink_metadata(&link).is_err());
    }

    #[test]
    fn provisioner_runs_and_cancels_jobs() {
        let td = TempDir::new("unix-prov-worker");
        let woke = Arc::new(AtomicUsize::new(0));
        let counter = woke.clone();
        let p = Provisioner::start(td.to_path_buf(), Arc::new(move || { counter.fetch_add(1, Ordering::SeqCst); }));
        let id = p.submit(Job::Minors { backend: crate::script_runtime::Backend::Python { argv: vec!["/usr/bin/python3".into()], minor: "3.12".into() } });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let got = loop {
            if let Some(d) = p.try_done() {
                break d;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(got, (id, Ok(Outcome::Minors(vec!["3.12".into()]))));
        assert!(!p.busy());

        p.cancel();
        let id2 = p.submit(Job::Minors { backend: crate::script_runtime::Backend::Python { argv: vec!["/usr/bin/python3".into()], minor: "3.12".into() } });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let got2 = loop {
            if let Some(d) = p.try_done() {
                break d;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(got2, (id2, Err(CANCELED.to_string())));
    }
}
