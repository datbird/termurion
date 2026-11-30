//! Unix folder watchers for Dynamic Profiles and Scripts: bounded snapshots of judged local
//! folders on a worker thread, waking immediately via a condition variable on commands or teardown.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::dynamic_profiles::{MAX_DEPTH as DP_MAX_DEPTH, MAX_ENTRIES as DP_MAX_ENTRIES};
use crate::localfs::{self, LocalPath};
use crate::platform::pty::Notify;
use crate::scripts::{self, RealFs, ScanResult};

/// A storm of changes never delays a Dynamic Profiles reload past this from the burst's first change.
const MAX_DEFER: Duration = Duration::from_secs(5);
/// How long the Scripts folder must stay quiet after a change before scanning again.
const SETTLE: Duration = Duration::from_millis(500);
/// Poll interval while watching an existing local folder.
const WATCH_POLL: Duration = Duration::from_millis(200);
/// Poll interval while waiting for a missing folder to appear or return.
const MISSING_POLL: Duration = Duration::from_millis(500);
/// Upper bound on Scripts directory entries tracked per snapshot.
const SCRIPTS_MAX_ENTRIES: usize = 2048;

/// Dynamic Profiles are supported natively on Unix via `dynamic_profiles_trust::open`.
pub fn dynamic_profiles() -> Result<(), crate::platform::Unsupported> {
    Ok(())
}

#[derive(Default)]
struct WakeInner {
    stop: bool,
    rescan: bool,
    hold: Option<bool>,
    answer: Option<bool>,
}

struct WakeState {
    inner: Mutex<WakeInner>,
    cv: Condvar,
}

impl WakeState {
    fn new() -> Arc<WakeState> {
        Arc::new(WakeState { inner: Mutex::new(WakeInner::default()), cv: Condvar::new() })
    }

    fn stop(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.stop = true;
            self.cv.notify_all();
        }
    }

    fn stopped(&self) -> bool {
        self.inner.lock().map(|g| g.stop).unwrap_or(true)
    }
}

static RUNNING: Mutex<Vec<Arc<WakeState>>> = Mutex::new(Vec::new());

fn register(wake: &Arc<WakeState>) {
    if let Ok(mut r) = RUNNING.lock() {
        r.push(wake.clone());
    }
}

fn unregister(wake: &Arc<WakeState>) {
    if let Ok(mut r) = RUNNING.lock() {
        r.retain(|w| !Arc::ptr_eq(w, wake));
    }
}

/// Stops every active `DynamicScanner` and `ScriptsScanner` worker thread. Safe to call twice.
pub fn stop_all() {
    let gone = if let Ok(mut r) = RUNNING.lock() { std::mem::take(&mut *r) } else { Vec::new() };
    for w in gone {
        w.stop();
    }
}

#[derive(Clone, PartialEq, Eq)]
struct DirSnapshot {
    root_mtime: Option<SystemTime>,
    entries: Vec<EntrySnap>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EntrySnap {
    rel: String,
    is_dir: bool,
    len: u64,
    modified: Option<SystemTime>,
}

/// Bounded BFS tree snapshot through `localfs` (never follows links, never probes network paths).
/// When `skip_hidden` is true (Scripts folder), dot-prefixed entries such as `.venv` are skipped.
fn snapshot(folder: &Path, max_entries: usize, max_depth: usize, skip_hidden: bool) -> Option<DirSnapshot> {
    let judged = LocalPath::judge(folder)?;
    let root_stat = localfs::stat(&judged).ok()?;
    if !root_stat.is_dir {
        return None;
    }
    let mut entries = Vec::new();
    let mut queue = std::collections::VecDeque::from([(judged, String::new(), 0usize)]);
    while let Some((dir, prefix, depth)) = queue.pop_front() {
        let left = max_entries.saturating_sub(entries.len()).saturating_add(1);
        let Ok(read) = localfs::entries_upto(&dir, left) else {
            continue;
        };
        for entry in read {
            let name = entry.name.to_string_lossy().into_owned();
            if skip_hidden && name.starts_with('.') {
                continue;
            }
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            entries.push(EntrySnap { rel: rel.clone(), is_dir: entry.stat.is_dir, len: entry.stat.len, modified: entry.stat.modified });
            if entries.len() > max_entries {
                break;
            }
            if entry.stat.is_dir && !entry.stat.is_link && !entry.stat.is_reparse && depth < max_depth
                && let Some(sub) = entry.local()
            {
                queue.push_back((sub, rel, depth + 1));
            }
        }
        if entries.len() > max_entries {
            break;
        }
    }
    entries.sort();
    Some(DirSnapshot { root_mtime: root_stat.modified, entries })
}

fn wait_step(wake: &WakeState, timeout: Duration) -> bool {
    let Ok(g) = wake.inner.lock() else {
        return true;
    };
    if g.stop {
        return true;
    }
    let (g, _) = wake.cv.wait_timeout(g, timeout).unwrap_or_else(|e| e.into_inner());
    g.stop
}

pub struct DynamicScanner {
    folder: PathBuf,
    reload: Arc<AtomicBool>,
    wake: Arc<WakeState>,
    #[cfg_attr(not(test), allow(dead_code))]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DynamicScanner {
    /// Watches `folder`, asking for a reload at start and `latency` after the last change.
    /// A folder refused by `system_local` asks once and starts no worker thread.
    pub fn start(folder: PathBuf, latency: Duration, notify: Notify) -> DynamicScanner {
        let reload = Arc::new(AtomicBool::new(false));
        let wake = WakeState::new();
        if !crate::dynamic_profiles::system_local(&folder) {
            reload.store(true, Ordering::SeqCst);
            notify();
            return DynamicScanner { folder, reload, wake, worker: None };
        }
        register(&wake);
        let (f, r, w) = (folder.clone(), reload.clone(), wake.clone());
        let worker = std::thread::spawn(move || run_dynamic(f, latency, notify, r, w));
        DynamicScanner { folder, reload, wake, worker: Some(worker) }
    }

    pub fn take_reload(&self) -> bool {
        self.reload.swap(false, Ordering::SeqCst)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Drop for DynamicScanner {
    fn drop(&mut self) {
        self.wake.stop();
        unregister(&self.wake);
    }
}

fn run_dynamic(folder: PathBuf, latency: Duration, notify: Notify, reload: Arc<AtomicBool>, wake: Arc<WakeState>) {
    let mut last = snapshot(&folder, DP_MAX_ENTRIES, DP_MAX_DEPTH, false);
    let mut due = Some(Instant::now());
    let mut first: Option<Instant> = None;

    loop {
        if wake.stopped() {
            break;
        }
        if due.is_some_and(|t| Instant::now() >= t) {
            due = None;
            first = None;
            reload.store(true, Ordering::SeqCst);
            notify();
        }
        let poll = if last.is_some() { WATCH_POLL } else { MISSING_POLL };
        let wait = due.map_or(poll, |t| t.saturating_duration_since(Instant::now()).min(poll).max(Duration::from_millis(1)));
        if wait_step(&wake, wait) {
            break;
        }
        let next = snapshot(&folder, DP_MAX_ENTRIES, DP_MAX_DEPTH, false);
        if next != last {
            let edge = next.is_some() != last.is_some();
            last = next;
            if edge {
                due = Some(Instant::now());
            } else {
                let now = Instant::now();
                let began = *first.get_or_insert(now);
                due = Some((now + latency).min(began + MAX_DEFER));
            }
        }
    }
}

#[derive(Debug)]
pub enum ScanEvent {
    /// The scan passed its time limit: `answer_slow` says whether it goes on.
    Slow,
    Done(ScanResult),
}

pub struct ScriptsScanner {
    folder: PathBuf,
    events: Receiver<ScanEvent>,
    wake: Arc<WakeState>,
    held: bool,
    active: bool,
    #[cfg(test)]
    force_slow: Arc<AtomicBool>,
    #[cfg_attr(not(test), allow(dead_code))]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl ScriptsScanner {
    /// Creates `folder` if missing and local, scans it at start, and watches for changes.
    pub fn start(folder: PathBuf, notify: Notify) -> ScriptsScanner {
        ScriptsScanner::start_with(folder, notify, &crate::netpath::read_reparse)
    }

    fn start_with(folder: PathBuf, notify: Notify, read_link: &dyn Fn(&Path) -> Option<PathBuf>) -> ScriptsScanner {
        let (event_tx, events) = mpsc::channel();
        let wake = WakeState::new();
        let force_slow = Arc::new(AtomicBool::new(false));
        if !scripts::ancestors_stay_local(&folder, read_link) {
            let _ = event_tx.send(ScanEvent::Done(ScanResult::default()));
            notify();
            return ScriptsScanner {
                folder,
                events,
                wake,
                held: false,
                active: false,
                #[cfg(test)]
                force_slow,
                worker: None,
            };
        }
        if let Some(judged) = LocalPath::judge(&folder) {
            let _ = localfs::create_dir_all(&judged);
        }
        register(&wake);
        let worker = ScriptWorker {
            folder: folder.clone(),
            events: event_tx,
            notify,
            wake: wake.clone(),
            disabled: false,
            held: false,
            #[cfg(test)]
            force_slow: force_slow.clone(),
        };
        let handle = std::thread::spawn(move || worker.run());
        ScriptsScanner {
            folder,
            events,
            wake,
            held: false,
            active: true,
            #[cfg(test)]
            force_slow,
            worker: Some(handle),
        }
    }

    pub fn try_event(&self) -> Option<ScanEvent> {
        self.events.try_recv().ok()
    }

    pub fn answer_slow(&self, go_on: bool) {
        if self.active
            && let Ok(mut g) = self.wake.inner.lock()
        {
            g.answer = Some(go_on);
            self.wake.cv.notify_all();
        }
    }

    pub fn hold(&mut self, on: bool) {
        if self.held != on {
            self.held = on;
            if self.active
                && let Ok(mut g) = self.wake.inner.lock()
            {
                g.hold = Some(on);
                self.wake.cv.notify_all();
            }
        }
    }

    pub fn rescan(&self) {
        if self.active
            && let Ok(mut g) = self.wake.inner.lock()
        {
            g.rescan = true;
            self.wake.cv.notify_all();
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }
}

impl Drop for ScriptsScanner {
    fn drop(&mut self) {
        self.wake.stop();
        unregister(&self.wake);
    }
}

struct ScriptWorker {
    folder: PathBuf,
    events: Sender<ScanEvent>,
    notify: Notify,
    wake: Arc<WakeState>,
    disabled: bool,
    held: bool,
    #[cfg(test)]
    force_slow: Arc<AtomicBool>,
}

impl ScriptWorker {
    fn drain_commands(&mut self, due: &mut Option<Instant>) -> bool {
        let Ok(mut g) = self.wake.inner.lock() else {
            return true;
        };
        if g.stop {
            return true;
        }
        if std::mem::take(&mut g.rescan) {
            *due = Some(Instant::now());
        }
        if let Some(on) = g.hold.take() {
            self.held = on;
            if !on {
                *due = Some(Instant::now());
            }
        }
        // Discard any stray or late answer when no slow-scan prompt is open.
        g.answer = None;
        false
    }

    fn run(mut self) {
        let mut last = snapshot(&self.folder, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true);
        let mut due = Some(Instant::now());
        loop {
            if self.drain_commands(&mut due) {
                break;
            }
            if self.held && due.is_some() {
                due = None;
            }
            if due.is_some_and(|t| Instant::now() >= t) {
                due = None;
                match self.scan_once() {
                    None => break,
                    Some(true) => {
                        due = Some(Instant::now());
                        continue;
                    }
                    Some(false) => {}
                }
            }
            let poll = if last.is_some() { WATCH_POLL } else { MISSING_POLL };
            let wait = due.map_or(poll, |t| t.saturating_duration_since(Instant::now()).min(poll).max(Duration::from_millis(1)));
            {
                let Ok(g) = self.wake.inner.lock() else {
                    break;
                };
                if g.stop {
                    break;
                }
                if !g.rescan && g.hold.is_none() {
                    let (g, _) = self.wake.cv.wait_timeout(g, wait).unwrap_or_else(|e| e.into_inner());
                    if g.stop {
                        break;
                    }
                }
            }
            if self.drain_commands(&mut due) {
                break;
            }
            let next = snapshot(&self.folder, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true);
            if next != last {
                let vanished = last.is_some() && next.is_none();
                last = next;
                if !self.held {
                    let next_due = if vanished { Instant::now() } else { Instant::now() + SETTLE };
                    due = Some(due.map_or(next_due, |d| d.min(next_due)));
                }
            }
        }
    }

    fn scan_once(&mut self) -> Option<bool> {
        if self.disabled {
            self.send(ScanEvent::Done(ScanResult::default()));
            return Some(false);
        }
        let start = Instant::now();
        let (mut gone, mut again, mut held) = (false, false, self.held);
        let result = {
            let (events, notify, wake) = (&self.events, &self.notify, &self.wake);
            #[cfg(test)]
            let force_slow = &self.force_slow;
            let mut elapsed = || {
                #[cfg(test)]
                if force_slow.swap(false, Ordering::SeqCst) {
                    return scripts::SCAN_LIMIT;
                }
                start.elapsed()
            };
            scripts::scan(&self.folder, &RealFs, &mut elapsed, &mut || {
                if let Ok(mut g) = wake.inner.lock() {
                    g.answer = None;
                }
                let _ = events.send(ScanEvent::Slow);
                notify();
                let Ok(mut g) = wake.inner.lock() else {
                    gone = true;
                    return false;
                };
                loop {
                    if g.stop {
                        gone = true;
                        return false;
                    }
                    if std::mem::take(&mut g.rescan) {
                        again = true;
                    }
                    if let Some(on) = g.hold.take() {
                        held = on;
                        again |= !on;
                    }
                    if let Some(go_on) = g.answer.take() {
                        return go_on;
                    }
                    g = wake.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                }
            })
        };
        self.held = held;
        if gone {
            return None;
        }
        if result.stopped {
            self.disabled = true;
        }
        self.send(ScanEvent::Done(result));
        Some(again)
    }

    fn send(&self, event: ScanEvent) {
        let _ = self.events.send(event);
        (self.notify)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scripts;
    use crate::test_tmp::TempDir;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, RwLock};
    use std::time::Instant;

    static WATCH_TEST_GATE: RwLock<()> = RwLock::new(());

    fn wait_for_reload(s: &DynamicScanner, within: Duration) -> bool {
        let until = Instant::now() + within;
        while Instant::now() < until {
            if s.take_reload() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn wait_for_done(s: &ScriptsScanner, want: &[&str]) -> Vec<String> {
        let until = Instant::now() + Duration::from_secs(6);
        let mut last = Vec::new();
        while Instant::now() < until {
            match s.try_event() {
                Some(ScanEvent::Done(r)) => {
                    last = scripts::all_scripts(&r.tree);
                    if last == want {
                        return last;
                    }
                }
                Some(ScanEvent::Slow) => s.answer_slow(true),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        last
    }

    fn worker_finished(handle: std::thread::JoinHandle<()>) -> bool {
        let until = Instant::now() + Duration::from_secs(3);
        while !handle.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        handle.is_finished()
    }

    #[test]
    fn dynamic_profile_watch_sees_changes_and_bursts() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        assert!(dynamic_profiles().is_ok());
        let tmp = TempDir::new("unix-dp-see");
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let mut s = DynamicScanner::start(
            tmp.0.clone(),
            Duration::from_millis(100),
            Arc::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            }),
        );
        assert_eq!(s.folder(), tmp.0);
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "no reload at start");
        let after_start = wakes.load(Ordering::SeqCst);
        assert!(!wait_for_reload(&s, Duration::from_millis(450)), "a reload with nothing changed");
        assert_eq!(wakes.load(Ordering::SeqCst), after_start, "an idle watch woke the app");

        std::fs::write(tmp.0.join("a.json"), "{}").unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "a new file was not seen");

        std::fs::write(tmp.0.join("a.json"), "{\"Profiles\": []}").unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "a modified file was not seen");

        std::fs::create_dir(tmp.0.join("sub")).unwrap();
        assert!(wait_for_reload(&s, Duration::from_secs(2)), "a new folder was not seen");

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker), "DynamicScanner worker did not stop on drop");

        let burst = TempDir::new("unix-dp-burst");
        let bs = DynamicScanner::start(burst.0.clone(), Duration::from_millis(800), Arc::new(|| {}));
        assert!(wait_for_reload(&bs, Duration::from_secs(2)));
        for i in 0..20 {
            std::fs::write(burst.0.join(format!("f{i}.json")), "{}").unwrap();
        }
        assert!(wait_for_reload(&bs, Duration::from_secs(4)), "the burst was not seen");
        assert!(!wait_for_reload(&bs, Duration::from_millis(1500)), "the burst asked for a second reload");
    }

    #[test]
    fn dynamic_profile_watch_stop_all_stops_every_watch() {
        let _guard = WATCH_TEST_GATE.write().unwrap();
        let dp_dir = TempDir::new("unix-stop-dp");
        let sc_dir = TempDir::new("unix-stop-sc");
        let mut dp = DynamicScanner::start(dp_dir.0.clone(), Duration::from_millis(50), Arc::new(|| {}));
        let mut sc = ScriptsScanner::start(sc_dir.0.clone(), Arc::new(|| {}));
        assert!(wait_for_reload(&dp, Duration::from_secs(2)));
        assert!(wait_for_done(&sc, &[]).is_empty());

        let dp_worker = dp.worker.take().unwrap();
        let sc_worker = sc.worker.take().unwrap();
        stop_all();
        assert!(worker_finished(dp_worker), "stop_all did not stop DynamicScanner");
        assert!(worker_finished(sc_worker), "stop_all did not stop ScriptsScanner");
    }

    #[test]
    fn scripts_scan_watch_sees_changes_holds_and_survives_removal() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-see");
        let dir = tmp.0.clone();
        std::fs::write(dir.join("a.py"), "").unwrap();
        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(s.folder(), dir);
        assert_eq!(wait_for_done(&s, &["a.py"]), ["a.py"]);

        s.hold(true);
        std::fs::write(dir.join("b.py"), "").unwrap();
        std::thread::sleep(Duration::from_millis(1200));
        assert!(s.try_event().is_none(), "a scan came while held");
        s.hold(false);
        assert_eq!(wait_for_done(&s, &["a.py", "b.py"]), ["a.py", "b.py"]);

        std::fs::remove_dir_all(&dir).unwrap();
        assert!(wait_for_done(&s, &[]).is_empty());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("c.py"), "").unwrap();
        assert_eq!(wait_for_done(&s, &["c.py"]), ["c.py"]);

        s.rescan();
        assert_eq!(wait_for_done(&s, &["c.py"]), ["c.py"]);

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker), "ScriptsScanner worker did not stop on drop");

        let net_tmp = TempDir::new("unix-sc-unc");
        let net_dir = net_tmp.0.join("Scripts");
        let above = net_tmp.0.clone();
        let read_link = move |p: &Path| (p == above).then(|| PathBuf::from("//h/share"));
        let mut net = ScriptsScanner::start_with(net_dir.clone(), Arc::new(|| {}), &read_link);
        assert!(net.worker.take().is_none());
        assert!(!net_dir.exists());
        assert!(matches!(net.try_event(), Some(ScanEvent::Done(r)) if r == ScanResult::default()));
    }

    #[test]
    fn scripts_scan_watch_skips_hidden_venv_and_does_not_starve_siblings() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-venv");
        let dir = tmp.0.clone();
        let venv = dir.join(".venv").join("lib").join("site-packages");
        std::fs::create_dir_all(&venv).unwrap();
        for i in 0..2150 {
            std::fs::write(venv.join(format!("m{i}.py")), "").unwrap();
        }
        let auto = dir.join("AutoLaunch");
        std::fs::create_dir_all(&auto).unwrap();
        std::fs::write(auto.join("a.py"), "").unwrap();

        let snap = snapshot(&dir, SCRIPTS_MAX_ENTRIES, scripts::MAX_DEPTH, true).unwrap();
        assert!(!snap.entries.iter().any(|e| e.rel.contains(".venv")), "hidden .venv must be skipped");
        assert!(snap.entries.iter().any(|e| e.rel == "AutoLaunch/a.py"));

        // BFS check: a deep folder cannot starve shallow siblings when the entry cap is tight.
        let bfs_tmp = TempDir::new("unix-sc-bfs");
        let bfs_dir = bfs_tmp.0.clone();
        std::fs::create_dir_all(bfs_dir.join("deep").join("l1").join("l2").join("l3")).unwrap();
        std::fs::write(bfs_dir.join("deep").join("l1").join("l2").join("l3").join("leaf.py"), "").unwrap();
        std::fs::create_dir_all(bfs_dir.join("sibling")).unwrap();
        std::fs::write(bfs_dir.join("sibling").join("s.py"), "").unwrap();
        let bfs_snap = snapshot(&bfs_dir, 4, scripts::MAX_DEPTH, true).unwrap();
        assert!(bfs_snap.entries.iter().any(|e| e.rel == "sibling"), "BFS must visit shallow sibling before deep subtrees: {:?}", bfs_snap.entries.iter().map(|e| &e.rel).collect::<Vec<_>>());

        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(wait_for_done(&s, &["AutoLaunch/a.py"]), ["AutoLaunch/a.py"]);
        std::fs::write(auto.join("b.py"), "").unwrap();
        assert_eq!(wait_for_done(&s, &["AutoLaunch/a.py", "AutoLaunch/b.py"]), ["AutoLaunch/a.py", "AutoLaunch/b.py"]);
        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker));
    }

    #[test]
    fn scripts_scan_watch_stray_answer_slow_is_ignored() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-stray");
        let dir = tmp.0.clone();
        std::fs::write(dir.join("a.py"), "").unwrap();
        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(wait_for_done(&s, &["a.py"]), ["a.py"]);

        // Stray answer while no slow prompt is open, followed by a rescan that hits Slow.
        s.answer_slow(false);
        std::thread::sleep(Duration::from_millis(250));
        s.answer_slow(false);
        s.force_slow.store(true, Ordering::SeqCst);
        s.rescan();

        let until = Instant::now() + Duration::from_secs(3);
        let mut saw_slow = false;
        while Instant::now() < until {
            match s.try_event() {
                Some(ScanEvent::Slow) => {
                    saw_slow = true;
                    break;
                }
                Some(ScanEvent::Done(r)) => panic!("stray answer_slow took effect prematurely: stopped={}", r.stopped),
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        assert!(saw_slow, "expected ScanEvent::Slow");
        std::thread::sleep(Duration::from_millis(80));
        assert!(s.try_event().is_none(), "stray answer_slow answered the new prompt");
        s.answer_slow(true);

        let until = Instant::now() + Duration::from_secs(3);
        let mut got_done = None;
        while Instant::now() < until {
            if let Some(ScanEvent::Done(r)) = s.try_event() {
                got_done = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let r = got_done.expect("Done after answer_slow(true)");
        assert!(!r.stopped);
        assert_eq!(scripts::all_scripts(&r.tree), ["a.py"]);
        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker));
    }

    #[test]
    fn scripts_scan_watch_rescan_and_unhold_are_not_delayed_by_settle() {
        let _guard = WATCH_TEST_GATE.read().unwrap();
        let tmp = TempDir::new("unix-sc-fast");
        let dir = tmp.0.clone();
        std::fs::write(dir.join("a.py"), "").unwrap();
        let mut s = ScriptsScanner::start(dir.clone(), Arc::new(|| {}));
        assert_eq!(wait_for_done(&s, &["a.py"]), ["a.py"]);

        std::fs::write(dir.join("b.py"), "").unwrap();
        let start = Instant::now();
        s.rescan();
        assert_eq!(wait_for_done(&s, &["a.py", "b.py"]), ["a.py", "b.py"]);
        assert!(start.elapsed() < Duration::from_millis(350), "rescan was delayed by SETTLE: {:?}", start.elapsed());

        s.hold(true);
        std::fs::write(dir.join("c.py"), "").unwrap();
        std::thread::sleep(Duration::from_millis(250));
        let start = Instant::now();
        s.hold(false);
        assert_eq!(wait_for_done(&s, &["a.py", "b.py", "c.py"]), ["a.py", "b.py", "c.py"]);
        assert!(start.elapsed() < Duration::from_millis(350), "hold(false) was delayed by SETTLE: {:?}", start.elapsed());

        let worker = s.worker.take().unwrap();
        drop(s);
        assert!(worker_finished(worker));
    }
}
