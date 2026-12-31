//! Reads the process tree for `proctree` from the platform's process table: creation times, the
//! GUI flag from each program's PE header, and command lines. A watcher thread checks the panes'
//! shells and wakes the window when a job changes, and reads each shell's console input mode for
//! password prompt detection (`pwm_prompt::at_prompt`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::proctree::{self, Proc};
use crate::platform::proc_table::{self, Opened};

/// How often the watcher looks while Termurion is in front, and while it is not (iTerm2's
/// process cache rates).
pub const FAST: Duration = Duration::from_millis(500);
pub const SLOW: Duration = Duration::from_secs(5);
/// The most handles one wait takes (`WaitForMultipleObjects` allows 64; one is kept spare).
pub const MAX_WAIT: usize = 63;
/// The shortest time between two looks, so a handle that stays signaled (an exited process
/// something else still holds open) can never make the watcher spin.
const MIN_LOOK: Duration = Duration::from_millis(50);
/// Whether a program is a Windows-subsystem (GUI) program, from its PE header.
pub fn is_gui_exe(path: &str) -> bool {
    use std::io::Read;
    let mut head = [0u8; 1024];
    // The image path of a running process may be on a share: judged before it is opened.
    let n = crate::localfs::judge_io(path).and_then(|p| crate::localfs::open(&p)).and_then(|mut f| f.read(&mut head)).unwrap_or(0);
    subsystem(&head[..n]) == Some(2)
}

/// The PE optional header's Subsystem field (2 GUI, 3 console).
pub fn subsystem(head: &[u8]) -> Option<u16> {
    let at = |o: usize, n: usize| head.get(o..o + n);
    if at(0, 2)? != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(at(0x3C, 4)?.try_into().ok()?) as usize;
    if at(pe, 4)? != b"PE\0\0" {
        return None;
    }
    // The optional header starts 24 bytes in; Subsystem is at 68 for PE32 and PE32+.
    Some(u16::from_le_bytes(at(pe + 24 + 68, 2)?.try_into().ok()?))
}

/// Program facts kept between looks: the GUI flag by image path, command lines by
/// (pid, creation time), and (creation time, gui) by (pid, sequence number) on Windows.
#[derive(Default)]
pub struct Cache {
    gui: HashMap<String, bool>,
    lines: HashMap<(u32, u64), Option<String>>,
    meta: HashMap<(u32, u64), (u64, bool)>,
}

impl Cache {
    /// Whether the program at `path` is a GUI program (read once per path; Windows only).
    pub fn is_gui(&mut self, path: &str) -> bool {
        *self.gui.entry(path.to_string()).or_insert_with(|| is_gui_exe(path))
    }
}

/// The processes under the given shells, with creation times, GUI flags, and the command
/// lines of each shell's job. Only processes under a shell are opened.
pub fn snapshot(roots: &[u32], cache: &mut Cache) -> Result<Vec<Proc>, String> {
    snapshot_trees(roots, &[], cache).map(|(procs, _)| procs)
}

/// The folder of the shell the person is typing into under the session's shell `root`
/// (`proctree::foreground_shell`), as the system reads it now. None where the system cannot say.
/// A table read and a few process reads: for a new session's folder, never a frame or an output.
pub fn foreground_shell_dir(root: u32) -> Option<std::path::PathBuf> {
    let procs = snapshot(&[root], &mut Cache::default()).ok()?;
    let line = |p: &Proc| p.cmdline.clone().or_else(|| proc_table::open(p.pid).and_then(|h| h.cmdline()));
    let shell = proctree::foreground_shell(&procs, root, &line)?;
    proc_table::cwd_of(shell)
}

/// Each shell's whole tree, the shell first.
pub type Trees = HashMap<u32, Vec<Proc>>;

/// `snapshot`, plus each shell in `trees` (one of `roots`) with every process under it, the
/// shell first, each with its command line (the Jobs tool's tree). Command lines are read once
/// per process, kept by pid and creation time while the process lives.
pub fn snapshot_trees(roots: &[u32], trees: &[u32], cache: &mut Cache) -> Result<(Vec<Proc>, Trees), String> {
    let all = proc_table::rows_under(roots)?;
    let mut kids: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, r) in all.iter().enumerate() {
        if r.pid != r.ppid {
            kids.entry(r.ppid).or_default().push(i);
        }
    }
    let mut want: Vec<usize> = all.iter().enumerate().filter(|(_, r)| roots.contains(&r.pid)).map(|(i, _)| i).collect();
    let mut seen: HashSet<usize> = want.iter().copied().collect();
    let mut i = 0;
    while i < want.len() && want.len() < 4096 {
        for &k in kids.get(&all[want[i]].pid).map(Vec::as_slice).unwrap_or(&[]) {
            if seen.insert(k) {
                want.push(k);
            }
        }
        i += 1;
    }
    let mut procs = Vec::with_capacity(want.len());
    let mut live_meta: HashSet<(u32, u64)> = HashSet::new();
    for i in want {
        let row = &all[i];
        let (made, gui) = if let Some(created) = row.created {
            // Unix table readers already carry the start time, and PE GUI checks apply only on Windows.
            (created, false)
        } else if let Some(id) = row.identity {
            let key = (row.pid, id);
            live_meta.insert(key);
            if let Some(&cached) = cache.meta.get(&key) {
                cached
            } else {
                let h = proc_table::open(row.pid);
                let made = h.as_ref().map_or(0, Opened::created);
                let gui = crate::platform::IS_WINDOWS && h.as_ref().and_then(Opened::image).is_some_and(|p| cache.is_gui(&p));
                cache.meta.insert(key, (made, gui));
                (made, gui)
            }
        } else {
            let h = proc_table::open(row.pid);
            let made = h.as_ref().map_or(0, Opened::created);
            // The PE header check means nothing off Windows: skip even the image lookup.
            let gui = crate::platform::IS_WINDOWS && h.as_ref().and_then(Opened::image).is_some_and(|p| cache.is_gui(&p));
            (made, gui)
        };
        procs.push(Proc { pid: row.pid, ppid: row.ppid, name: row.name.clone(), created: made, gui, cmdline: None, background: row.background });
    }
    cache.meta.retain(|k, _| live_meta.contains(k));
    let mut live = HashSet::new();
    let mut line_of = |p: &mut Proc, cache: &mut Cache| {
        let key = (p.pid, p.created);
        live.insert(key);
        cache.lines.entry(key).or_insert_with(|| proc_table::open(p.pid).and_then(|h| h.cmdline()));
        p.cmdline = cache.lines[&key].clone();
    };
    for &root in roots {
        let Some(job) = proctree::display_job(&procs, root) else { continue };
        let Some(p) = procs.iter_mut().find(|p| p.pid == job.pid) else { continue };
        line_of(p, cache);
    }
    let mut out = HashMap::new();
    for &root in trees {
        let Some(shell) = procs.iter().find(|p| p.pid == root).cloned() else { continue };
        let mut tree: Vec<Proc> = std::iter::once(shell).chain(proctree::descendants(&procs, root).into_iter().cloned()).collect();
        for p in &mut tree {
            line_of(p, cache);
        }
        out.insert(root, tree);
    }
    cache.lines.retain(|k, _| live.contains(k));
    Ok((procs, out))
}

/// The processes the watcher waits on: with the key on, each watched shell's foreground job
/// (the shell itself when it runs the job), sorted, once each, at most `MAX_WAIT`; off, none.
pub fn wait_pids(jobs: &HashMap<u32, ShellJob>, on: bool) -> Vec<u32> {
    if !on {
        return Vec::new();
    }
    let mut pids: Vec<u32> = jobs.values().filter_map(|j| j.job.as_ref().map(|j| j.pid)).collect();
    pids.sort_unstable();
    pids.dedup();
    pids.truncate(MAX_WAIT);
    pids
}

/// The names an ancestry lost, in the old order (`PC:479-500`); growth or no change is empty.
pub fn ancestry_shrank(old: &[String], new: &[String]) -> Vec<String> {
    old.iter().filter(|n| !new.contains(n)).cloned().collect()
}

/// Logs a shrunken ancestry through `rlog!`: the line, then per vanished name whether a process
/// of that name is still in the process list. Job names are private values: the ring gets their
/// lengths, the debug log the names.
fn log_ancestry_shrink(procs: &[Proc], root: u32, old: &[String], now: &ShellJob) {
    let removed = ancestry_shrank(old, &now.ancestors);
    if removed.is_empty() {
        return;
    }
    let deepest = now.job.as_ref().map_or("nil".to_string(), |j| j.pid.to_string());
    crate::rlog!(
        "[ANCESTRYDIAG] tracked pid {}: ancestry shrank {} -> {} (removed {}), names {} -> {} (removed {}); deepest fg job pid={}",
        root,
        old.len(),
        now.ancestors.len(),
        removed.len(),
        crate::dlog::private_names(old),
        crate::dlog::private_names(&now.ancestors),
        crate::dlog::private_names(&removed),
        crate::dlog::name(&deepest)
    );
    for gone in &removed {
        let alive = procs.iter().any(|p| proctree::strip_exe(&p.name).eq_ignore_ascii_case(gone));
        crate::rlog!("[ANCESTRYDIAG] vanished {}: still in the process list: {}", crate::dlog::private(gone), alive);
    }
}

pub use crate::proctree::ShellJob;

#[derive(Default)]
struct Shared {
    roots: HashSet<u32>,
    jobs: HashMap<u32, ShellJob>,
    fast: bool,
    /// `FastForegroundJobUpdates`: the wait between looks ends when a watched foreground job
    /// exits. Off, the watcher only polls.
    fast_updates: bool,
    /// `LogForegroundJobAncestryDiagnostics`: a shrinking ancestry is logged (`PC:470-500`).
    ancestry_diagnostics: bool,
    error: Option<String>,
    /// Shells whose whole tree the Jobs tool shows, and each one's last tree.
    trees_wanted: HashSet<u32>,
    trees: HashMap<u32, Vec<Proc>>,
    /// Bumped whenever a kept tree changes (the Jobs tool refreshes on it).
    tree_gen: u64,
    /// Password prompt detection's debounce while it is on (`detectPasswordInput`,
    /// `detectPasswordInputDebounce`): each local shell's console input mode is read at every
    /// look. None: off, nothing is attached to.
    read_debounce: Option<f64>,
    /// The shells whose consoles Termurion owns (local panes; termurion-host reads its own), each
    /// with its pane's pause flag (a paused console is never read) and output budget.
    consoles: HashMap<u32, Console>,
    /// Each local shell's samples, debounced. A console whose mode could not be read is not
    /// at a prompt.
    prompts: HashMap<u32, crate::pwm_prompt::Debounce>,
}

/// A local pane's console as the watcher sees it: its pause flag and its output budget.
pub(crate) type Console = (Arc<std::sync::atomic::AtomicBool>, Arc<crate::pty_budget::Budget>);

/// The consoles a look reads: those not paused (Undo Close, an inline file question), each
/// with its flag for the check under `CONSOLE`. Never one with a full output budget: it is
/// mid-flood, not at a prompt, and an attach to it lets its reader read past the budget.
pub(crate) fn console_targets(consoles: &HashMap<u32, Console>) -> Vec<(u32, Arc<std::sync::atomic::AtomicBool>)> {
    consoles
        .iter()
        .filter(|(_, (p, b))| !p.load(std::sync::atomic::Ordering::Acquire) && b.queued() < crate::pty_budget::PTY_BUDGET)
        .map(|(pid, (p, _))| (*pid, p.clone()))
        .collect()
}

/// The consoles a look skips for a full budget, not a pause: each reads as not at a prompt,
/// so password input never stays on through a flood. A paused one keeps its state.
pub(crate) fn flooding_consoles(consoles: &HashMap<u32, Console>) -> Vec<u32> {
    consoles.iter().filter(|(_, (p, b))| !p.load(std::sync::atomic::Ordering::Acquire) && b.queued() >= crate::pty_budget::PTY_BUDGET).map(|(pid, _)| *pid).collect()
}

/// Takes a look's samples into each shell's debounced prompt state; true when one changed.
fn take_samples(s: &mut Shared, samples: Vec<(u32, bool, std::time::Instant)>) -> bool {
    let Some(debounce) = s.read_debounce else { return false };
    let mut changed = false;
    for (pid, prompt, at) in samples {
        // A shell forgotten while it was read stays forgotten.
        if s.consoles.contains_key(&pid) {
            changed |= s.prompts.entry(pid).or_default().sample(prompt, at, debounce).is_some();
        }
    }
    changed
}

/// Whether a foreground program named `name` stands between the shell and what the screen shows:
/// a multiplexer or a remote login (tmux, ssh, mosh), whose name says nothing about the screen.
pub fn stands_between(name: &str) -> bool {
    let base = name.trim().trim_end_matches(".exe").to_ascii_lowercase();
    matches!(base.as_str(), "tmux" | "ssh" | "mosh" | "mosh-client" | "autossh")
}

/// The watcher: a thread that looks at the registered shells' trees and calls `notify`
/// when a job changes.
#[derive(Clone)]
pub struct JobWatch {
    shared: Arc<Mutex<Shared>>,
}

impl JobWatch {
    pub fn start(notify: Arc<dyn Fn() + Send + Sync>) -> JobWatch {
        let shared = Arc::new(Mutex::new(Shared { fast: true, fast_updates: true, ..Default::default() }));
        let weak = Arc::downgrade(&shared);
        std::thread::spawn(move || {
            let mut cache = Cache::default();
            loop {
                let Some(shared) = weak.upgrade() else { return };
                let (roots, trees, fast, shells, waits) = {
                    let s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let trees: Vec<u32> = s.trees_wanted.iter().copied().collect();
                    let roots: Vec<u32> = s.roots.union(&s.trees_wanted).copied().collect();
                    let shells = if s.read_debounce.is_some() { (console_targets(&s.consoles), flooding_consoles(&s.consoles)) } else { Default::default() };
                    (roots, trees, s.fast, shells, wait_pids(&s.jobs, s.fast_updates))
                };
                drop(shared);
                let (shells, flooding) = shells;
                if !shells.is_empty() || !flooding.is_empty() {
                    // Each sample with its own time. Unknown (the mode could not be read) is
                    // never a password prompt; nor is one paused since it was picked (refused
                    // under `CONSOLE`, so no read runs on a paused console).
                    let mut samples: Vec<(u32, bool, std::time::Instant)> = shells.iter().map(|(pid, paused)| (*pid, crate::platform::pty::console_mode_unless(*pid, paused).is_ok_and(crate::pwm_prompt::at_prompt), std::time::Instant::now())).collect();
                    samples.extend(flooding.into_iter().map(|pid| (pid, false, std::time::Instant::now())));
                    let Some(shared) = weak.upgrade() else { return };
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let changed = take_samples(&mut s, samples);
                    drop(s);
                    if changed {
                        notify();
                    }
                }
                if !roots.is_empty() {
                    let result = snapshot_trees(&roots, &trees, &mut cache);
                    let Some(shared) = weak.upgrade() else { return };
                    let mut s = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let mut changed = false;
                    match result {
                        Ok((procs, got)) => {
                            s.error = None;
                            for r in &trees {
                                // A tree dropped while this snapshot ran stays dropped.
                                if !s.trees_wanted.contains(r) {
                                    continue;
                                }
                                let now = got.get(r).cloned().unwrap_or_default();
                                if s.trees.get(r) != Some(&now) {
                                    s.trees.insert(*r, now);
                                    s.tree_gen = s.tree_gen.wrapping_add(1);
                                }
                            }
                            for r in roots {
                                let now = ShellJob { job: proctree::display_job(&procs, r), ancestors: proctree::ancestors(&procs, r), root: proctree::root_name(&procs, r) };
                                if s.roots.contains(&r) && s.jobs.get(&r) != Some(&now) {
                                    if s.ancestry_diagnostics
                                        && let Some(old) = s.jobs.get(&r) {
                                            log_ancestry_shrink(&procs, r, &old.ancestors, &now);
                                        }
                                    s.jobs.insert(r, now);
                                    changed = true;
                                }
                            }
                        }
                        Err(e) => {
                            changed = s.error.as_ref() != Some(&e);
                            s.error = Some(e);
                        }
                    }
                    drop(s);
                    if changed {
                        notify();
                    }
                }
                // A job that ends wakes the next look at once (iTerm2's process exit source);
                // a job that starts is found by the look after the plain gap.
                let began = std::time::Instant::now();
                proc_table::wait_any(&waits, if fast { FAST } else { SLOW });
                if let Some(rest) = MIN_LOOK.checked_sub(began.elapsed()) {
                    std::thread::sleep(rest);
                }
            }
        });
        JobWatch { shared }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn watch(&self, shell: u32) {
        if shell != 0 {
            self.lock().roots.insert(shell);
        }
    }

    pub fn forget(&self, shell: u32) {
        let mut s = self.lock();
        s.roots.remove(&shell);
        s.jobs.remove(&shell);
        s.prompts.remove(&shell);
        s.consoles.remove(&shell);
        s.trees_wanted.remove(&shell);
        if s.trees.remove(&shell).is_some() {
            s.tree_gen = s.tree_gen.wrapping_add(1);
        }
    }

    /// The Jobs tool shows (or stops showing) this shell's tree: the watcher keeps the whole
    /// tree, command lines included, from its snapshots.
    pub fn set_tree_wanted(&self, shell: u32, on: bool) {
        if shell == 0 {
            return;
        }
        let mut s = self.lock();
        if on {
            s.trees_wanted.insert(shell);
        } else {
            s.trees_wanted.remove(&shell);
            if s.trees.remove(&shell).is_some() {
                s.tree_gen = s.tree_gen.wrapping_add(1);
            }
        }
    }

    /// The shell and every process under it, from the last snapshot (empty until the watcher
    /// has looked, or when the tree is not wanted). The UI thread never snapshots.
    pub fn tree(&self, shell: u32) -> Vec<Proc> {
        self.lock().trees.get(&shell).cloned().unwrap_or_default()
    }

    /// Changes whenever a kept tree changed.
    pub fn tree_gen(&self) -> u64 {
        self.lock().tree_gen
    }

    /// A local pane's shell: Termurion owns its console (and every close of it), so the watcher
    /// may read its input mode while `paused` (its pane's pause flag) is clear. A hosted
    /// shell's console is never attached to here.
    pub fn watch_console(&self, shell: u32, paused: Arc<std::sync::atomic::AtomicBool>, budget: Arc<crate::pty_budget::Budget>) {
        self.lock().consoles.insert(shell, (paused, budget));
    }

    /// Password prompt detection on with its debounce (seconds), or off (None): off, no
    /// console is attached to and every shell reads as not at a prompt.
    pub fn set_read_modes(&self, debounce: Option<f64>) {
        let mut s = self.lock();
        s.read_debounce = debounce;
        if debounce.is_none() {
            s.prompts.clear();
        }
    }

    /// The local shell's console is at a password prompt by its debounced samples (echo off,
    /// line input on); false when unknown.
    pub fn password_input(&self, shell: u32) -> bool {
        self.lock().prompts.get(&shell).is_some_and(|d| d.on)
    }

    /// `LogForegroundJobAncestryDiagnostics`, read by the watcher at each look.
    pub fn set_ancestry_diagnostics(&self, on: bool) {
        self.lock().ancestry_diagnostics = on;
    }

    /// `FastForegroundJobUpdates`: on, a watched foreground job's exit ends the wait at once;
    /// off, plain polling from the next look.
    pub fn set_fast_updates(&self, on: bool) {
        self.lock().fast_updates = on;
    }

    /// Termurion in front: look every 0.5 s; else every 5 s.
    pub fn set_fast(&self, fast: bool) {
        self.lock().fast = fast;
    }

    pub fn job(&self, shell: u32) -> ShellJob {
        self.lock().jobs.get(&shell).cloned().unwrap_or_default()
    }

    /// The last snapshot error, shown once by the window.
    pub fn error(&self) -> Option<String> {
        self.lock().error.clone()
    }

    #[cfg(test)]
    pub(crate) fn is_watching(&self, shell: u32) -> bool {
        self.lock().roots.contains(&shell)
    }

    #[cfg(test)]
    pub(crate) fn wants_tree(&self, shell: u32) -> bool {
        self.lock().trees_wanted.contains(&shell)
    }
}

/// `proctree::only_local_readers` as the process table is now; false when it cannot be read.
pub fn only_local_readers(root: u32) -> bool {
    let Ok((_, trees)) = snapshot_trees(&[root], &[root], &mut Cache::default()) else { return false };
    // Windows lists an ended process while a handle to it is open. A start time of 0 means it
    // could not be asked.
    let alive = |p: &Proc| p.created == 0 || crate::platform::proc::process_alive(p.pid, p.created);
    trees.get(&root).is_some_and(|procs| proctree::only_local_readers(procs, root, alive)) && !ssh_on_the_console_of(root)
}

/// Whether an ssh or it2ssh is on the console of the shell `root` with no parent that leads there:
/// Git Bash, MSYS2 and Cygwin end the fork that started it, and Windows forgets that one.
fn ssh_on_the_console_of(root: u32) -> bool {
    !on_the_console_of(root, &["ssh", "it2ssh"]).is_empty()
}

/// The running processes named one of `names` on the console of the shell `root`. Unix has no
/// console host, so none there.
fn on_the_console_of(root: u32, names: &[&str]) -> Vec<proc_table::Row> {
    let Some(host) = proc_table::console_host(root) else { return Vec::new() };
    let named = |r: &proc_table::Row| names.iter().any(|n| proctree::same_job(n, &r.name));
    let running = |pid: u32| proc_table::open(pid).is_some_and(|h| crate::platform::proc::process_alive(pid, h.created()));
    let ours = |r: &proc_table::Row| r.pid != root && named(r) && proc_table::console_host(r.pid) == Some(host) && running(r.pid);
    proc_table::rows().map(|rows| rows.into_iter().filter(ours).collect()).unwrap_or_default()
}

/// The it2sshes and their sshes on the console of the shell `root`, whoever their parents were.
/// Never a plain ssh of the person's own. Each with its start time.
pub fn it2ssh_on_the_console_of(root: u32) -> Vec<(u32, u64)> {
    let of_it2ssh = |r: &proc_table::Row| {
        let h = proc_table::open(r.pid)?;
        let p = Proc { pid: r.pid, ppid: r.ppid, name: r.name.clone(), created: h.created(), gui: false, cmdline: h.cmdline(), background: false };
        proctree::is_it2ssh_connection(&p).then_some((p.pid, p.created))
    };
    on_the_console_of(root, &["ssh", "it2ssh", "bash", "sh"]).iter().filter_map(of_it2ssh).collect()
}

/// Whether `root` or any descendant within depth 6 is a live `ssh` or `it2ssh` client.
pub fn has_ssh_client(root: u32) -> bool {
    if root == 0 {
        return false;
    }
    let Ok((_, trees)) = snapshot_trees(&[root], &[root], &mut Cache::default()) else {
        return false;
    };
    trees.get(&root).is_some_and(|procs| proctree::has_ssh_client(procs, root)) || ssh_on_the_console_of(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proctree::Job;

    /// Task 9 parked: the ring line keeps how many jobs vanished as plain numbers, the names private.
    #[test]
    fn ancestry_ring_line_counts_in_the_clear() {
        let _g = crate::dlog::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::dlog::clear_ring();
        let old: Vec<String> = vec!["zsh".into(), "secretjob".into(), "vim".into()];
        let now = ShellJob { job: None, ancestors: vec!["zsh".into()], root: None };
        log_ancestry_shrink(&[], 7, &old, &now);
        let ring = crate::dlog::ring_text();
        crate::dlog::clear_ring();
        assert!(ring.contains("ancestry shrank 3 -> 1 (removed 2), names <private"), "{ring}");
        assert!(!ring.contains("secretjob"), "{ring}");
    }

    /// A console whose output budget is full is mid-flood: never attached to, so no attach
    /// lets the readers read past their budgets while nothing takes the output.
    #[test]
    fn a_console_with_a_full_budget_is_not_read() {
        use crate::pty_budget::{Budget, PTY_BUDGET};
        let flag = || Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (full, room) = (Budget::new(), Budget::new());
        full.add(PTY_BUDGET);
        room.add(PTY_BUDGET - 1);
        let consoles: HashMap<u32, Console> = [(1, (flag(), full.clone())), (2, (flag(), room))].into_iter().collect();
        let ids = |c: &HashMap<u32, Console>| console_targets(c).into_iter().map(|t| t.0).collect::<Vec<_>>();
        assert_eq!(ids(&consoles), vec![2]);
        full.take(1);
        let mut got = ids(&consoles);
        got.sort();
        assert_eq!(got, vec![1, 2], "read again once the pane takes its output");
    }

    /// A flood ends password input: the console skipped for its full budget reads as not at a
    /// prompt. A paused one keeps what it had.
    #[test]
    fn a_flooding_console_is_not_at_a_prompt() {
        use crate::pty_budget::{Budget, PTY_BUDGET};
        let flag = |on| Arc::new(std::sync::atomic::AtomicBool::new(on));
        let full = || {
            let b = Budget::new();
            b.add(PTY_BUDGET);
            b
        };
        let mut s = Shared { read_debounce: Some(0.0), ..Default::default() };
        s.consoles.insert(1, (flag(false), full()));
        s.consoles.insert(2, (flag(true), full()));
        let now = std::time::Instant::now();
        for pid in [1, 2] {
            s.prompts.entry(pid).or_default().sample(true, now, 0.0);
        }
        assert_eq!(flooding_consoles(&s.consoles), vec![1], "the paused one is skipped for its pause");
        let samples = flooding_consoles(&s.consoles).into_iter().map(|pid| (pid, false, now)).collect();
        assert!(take_samples(&mut s, samples));
        assert!(!s.prompts[&1].on, "the flood turned password input off");
        assert!(s.prompts[&2].on, "the paused console keeps its state");
    }

    /// `PC:479-500`: the names that vanished from a shrinking ancestry, and the one log line.
    #[test]
    fn ancestry_diagnostics_follow_iterm2() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(ancestry_shrank(&names(&["claude", "node", "pwsh"]), &names(&["node", "pwsh"])), names(&["claude"]));
        assert!(ancestry_shrank(&names(&["node"]), &names(&["claude", "node"])).is_empty(), "growth is not a shrink");
        assert!(ancestry_shrank(&names(&["node"]), &names(&["node"])).is_empty());
        assert_eq!(ancestry_shrank(&names(&["claude", "pwsh"]), &names(&["node", "pwsh"])), names(&["claude"]), "a swap of equal length loses a name too: iTerm2 has no length guard");
        // The line holds the lists as private values: whole in the debug log, a length in the ring.
        assert_eq!(crate::dlog::names(&names(&["claude", "node"])).to_string(), "[\"claude\", \"node\"]");
        assert_eq!(crate::dlog::names(&[]).to_string(), "[]");
    }

    #[test]
    fn pe_subsystem_reads_the_header() {
        let mut h = vec![0u8; 400];
        h[0..2].copy_from_slice(b"MZ");
        h[0x3C..0x40].copy_from_slice(&128u32.to_le_bytes());
        h[128..132].copy_from_slice(b"PE\0\0");
        h[128 + 24 + 68..128 + 24 + 70].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(subsystem(&h), Some(2));
        assert_eq!(subsystem(b"not a program"), None);
    }

    fn job_of(pid: u32) -> ShellJob {
        ShellJob { job: Some(Job { name: String::new(), title: String::new(), cmdline: String::new(), pid }), ..Default::default() }
    }

    /// Review Focus 9: the wait set follows the rule.
    #[test]
    fn wait_pids_follow_the_rule() {
        let jobs: HashMap<u32, ShellJob> = [(10, job_of(11)), (20, job_of(20)), (30, ShellJob::default())].into_iter().collect();
        assert_eq!(wait_pids(&jobs, true), vec![11, 20]);
        assert_eq!(wait_pids(&jobs, false), Vec::<u32>::new());
        let many: HashMap<u32, ShellJob> = (0..100u32).map(|i| (1000 + i, job_of(500 - i))).collect();
        let got = wait_pids(&many, true);
        assert_eq!(got.len(), MAX_WAIT);
        assert_eq!(got, (0..MAX_WAIT as u32).map(|i| 401 + i).collect::<Vec<_>>(), "the smallest 63");
        let same: HashMap<u32, ShellJob> = [(1, job_of(7)), (2, job_of(7))].into_iter().collect();
        assert_eq!(wait_pids(&same, true), vec![7], "once each");
    }

    /// 13p S9 x 13q B7: a forgotten shell (an ended pane's) leaves the wait set at once, so no
    /// signaled handle of a dead shell wakes every look and no reused pid is waited on.
    #[test]
    fn a_forgotten_shell_leaves_the_wait_set() {
        let w = JobWatch { shared: Arc::new(Mutex::new(Shared { fast_updates: true, ..Default::default() })) };
        w.watch(10);
        w.watch(20);
        {
            let mut s = w.lock();
            s.jobs.insert(10, job_of(10));
            s.jobs.insert(20, job_of(21));
        }
        assert_eq!(wait_pids(&w.lock().jobs, true), vec![10, 21]);
        w.forget(10);
        assert_eq!(wait_pids(&w.lock().jobs, true), vec![21], "the ended shell is not waited on");
        assert!(!w.lock().roots.contains(&10), "nor looked at again");
        assert_eq!(w.job(10), ShellJob::default(), "nor reported");
    }

    #[test]
    fn snapshot_reuses_and_prunes_metadata_cache() {
        let me = std::process::id();
        let mut cache = Cache::default();
        cache.meta.insert((999_999, 42), (123, true));
        let procs = snapshot(&[me], &mut cache).unwrap();
        let mine = procs.iter().find(|p| p.pid == me).expect("our own process");
        assert!(mine.created > 0);
        assert!(!cache.meta.contains_key(&(999_999, 42)), "stale entry pruned");
        let second = snapshot(&[me], &mut cache).unwrap();
        let mine2 = second.iter().find(|p| p.pid == me).expect("our own process on second look");
        assert_eq!(mine2.created, mine.created);
        assert_eq!(mine2.gui, mine.gui);
    }

    /// `951bb2f5c`: Toolbelt Jobs follows its session's root pid and provider (here local
    /// `JobWatch` root + tree tracking), ignoring pid 0, doing nothing when unchanged, and
    /// switching cleanly when the root updates or ends.
    #[test]
    fn jobs_follows_the_root_pid_and_provider() {
        let w = JobWatch { shared: Arc::new(Mutex::new(Shared { fast_updates: true, ..Default::default() })) };
        w.watch(0);
        w.set_tree_wanted(0, true);
        assert!(w.lock().roots.is_empty(), "pid 0 is never watched");
        assert!(w.lock().trees_wanted.is_empty(), "pid 0 never wants a tree");

        w.watch(100);
        w.set_tree_wanted(100, true);
        assert!(w.lock().roots.contains(&100));
        assert!(w.lock().trees_wanted.contains(&100));
        let gen0 = w.tree_gen();

        // Setting the same tree want again leaves the generation untouched.
        w.set_tree_wanted(100, true);
        assert_eq!(w.tree_gen(), gen0);

        // Switch root pid (e.g. a local tmux pane whose pid arrived or changed).
        w.set_tree_wanted(100, false);
        w.forget(100);
        w.watch(200);
        w.set_tree_wanted(200, true);
        assert!(!w.lock().roots.contains(&100));
        assert!(!w.lock().trees_wanted.contains(&100));
        assert!(w.lock().roots.contains(&200));
        assert!(w.lock().trees_wanted.contains(&200));

        // Subtree-only snapshot collects our own process tree without scanning unrelated pids.
        let me = std::process::id();
        let mut cache = Cache::default();
        let (procs, trees) = snapshot_trees(&[me], &[me], &mut cache).unwrap();
        assert!(procs.iter().any(|p| p.pid == me));
        assert!(trees.get(&me).is_some_and(|t| t.iter().any(|p| p.pid == me)));
    }
}
