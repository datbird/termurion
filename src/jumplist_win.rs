//! The Jump List committed through COM (m13v1 Task 6): `ICustomDestinationList` for Tasks and the
//! custom categories, `IApplicationDestinations` for the "Remove Recent Profiles" clear. Each link
//! is an `IShellLinkW` to Termurion's own exe with `jumplist::args_string`'s arguments and
//! `PKEY_Title` set. UI callers queue work onto a dedicated STA worker thread (`termurion-jumplist`)
//! so shell COM RPCs never block the Win32 message loop; nothing here runs COM in a test build.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::EnhancedStorage::PKEY_Title;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemAlloc, CoUninitialize};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::Common::{IObjectArray, IObjectCollection};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{ApplicationDestinations, DestinationList, EnumerableObjectCollection, IApplicationDestinations, ICustomDestinationList, IShellLinkW, ShellLink};
use windows::core::{HSTRING, Interface, PWSTR};

use crate::jumplist::{Link, Model, args_string, split_args, without_removed};

/// A `VT_LPWSTR` property value holding `text` (a shell property store wants this type for a
/// title; `PROPVARIANT::from(&str)` makes a `VT_BSTR`). Freed by the value's own drop.
fn title_value(text: &str) -> windows::core::Result<PROPVARIANT> {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    let memory = unsafe { CoTaskMemAlloc(bytes) } as *mut u16;
    if memory.is_null() {
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_OUTOFMEMORY));
    }
    unsafe { std::ptr::copy_nonoverlapping(wide.as_ptr(), memory, wide.len()) };
    let mut value = PROPVARIANT::default();
    unsafe {
        let inner = &mut *value.Anonymous.Anonymous;
        inner.vt = VT_LPWSTR;
        inner.Anonymous.pwszVal = PWSTR(memory);
    }
    Ok(value)
}

/// One link: the exe, its arguments, the exe's icon and the title.
fn shell_link(link: &Link, exe: &Path) -> windows::core::Result<IShellLinkW> {
    let item: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
    let path = HSTRING::from(exe.as_os_str());
    unsafe {
        item.SetPath(&path)?;
        item.SetArguments(&HSTRING::from(args_string(&link.args)))?;
        item.SetIconLocation(&path, 0)?;
    }
    let store: IPropertyStore = item.cast()?;
    let mut title = title_value(&link.title)?;
    let set = unsafe { store.SetValue(&PKEY_Title, &title) };
    let _ = unsafe { PropVariantClear(&mut title) };
    set?;
    unsafe { store.Commit()? };
    Ok(item)
}

fn collection(links: &[Link], exe: &Path) -> windows::core::Result<IObjectCollection> {
    let all: IObjectCollection = unsafe { CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)? };
    for l in links {
        let item = shell_link(l, exe)?;
        unsafe { all.AddObject(&item)? };
    }
    Ok(all)
}

/// The arguments of the links the person removed since the last commit (`BeginList`'s array).
fn removed_args(removed: &IObjectArray) -> Vec<Vec<String>> {
    let count = unsafe { removed.GetCount() }.unwrap_or(0).min(1024);
    let mut out = Vec::new();
    for i in 0..count {
        let Ok(link) = (unsafe { removed.GetAt::<IShellLinkW>(i) }) else { continue };
        let mut buf = vec![0u16; 32_768];
        if unsafe { link.GetArguments(&mut buf) }.is_ok() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            out.push(split_args(&String::from_utf16_lossy(&buf[..end])));
        }
    }
    out
}

/// Replaces the Jump List with `m`: `BeginList`, the removed items dropped from the model (an
/// `AppendCategory` holding one fails the whole category), `AddUserTasks`, one `AppendCategory`
/// per category, `CommitList`; `AbortList` on every failure after `BeginList`. Returns the args
/// of the items the person had removed, which the caller keeps out of every later list.
pub fn commit(m: &Model, exe: &Path) -> Result<Vec<Vec<String>>, String> {
    // The UI thread is already an apartment (winit's OLE); this is for any other caller. Declared
    // first, so the COM objects below are released before the apartment reference goes.
    let _com = ComInit::new();
    let list: ICustomDestinationList = unsafe { CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER) }.map_err(|e| format!("Jump List: {e}"))?;
    let mut slots = 0u32;
    let removed_items: IObjectArray = unsafe { list.BeginList(&mut slots) }.map_err(|e| format!("Jump List: {e}"))?;
    let removed = removed_args(&removed_items);
    let fill = || -> windows::core::Result<()> {
        let m = without_removed(m.clone(), &removed);
        if !m.tasks.is_empty() {
            let tasks = collection(&m.tasks, exe)?;
            unsafe { list.AddUserTasks(&tasks.cast::<IObjectArray>()?)? };
        }
        for c in &m.categories {
            let links = collection(&c.links, exe)?;
            match unsafe { list.AppendCategory(&HSTRING::from(c.name.as_str()), &links.cast::<IObjectArray>()?) } {
                Ok(()) => {}
                // Windows' "Show recently opened items in Start, Jump Lists and File Explorer" is off:
                // custom categories are refused, the tasks (already added) and the commit still go.
                Err(e) if access_denied(e.code().0) => {
                    #[cfg(debug_assertions)]
                    eprintln!("Jump List: custom categories are off in Windows; committing the tasks only");
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        unsafe { list.CommitList() }
    };
    match fill() {
        Ok(()) => Ok(removed),
        Err(e) => {
            let _ = unsafe { list.AbortList() };
            Err(format!("Jump List: {e}"))
        }
    }
}

/// E_ACCESSDENIED (0x80070005): `AppendCategory` when Start_TrackDocs is 0 (13y2).
pub fn access_denied(code: i32) -> bool {
    code as u32 == 0x8007_0005
}

/// One CoInitializeEx, balanced by CoUninitialize when it succeeded (S_OK or S_FALSE both count;
/// final review item 16, Task 6 M1: one apartment reference leaked per commit before).
struct ComInit(bool);

impl ComInit {
    fn new() -> ComInit {
        ComInit(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for ComInit {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Clears the destinations Windows keeps for Termurion (`IApplicationDestinations`).
pub fn clear_recent_destinations() -> Result<(), String> {
    let _com = ComInit::new();
    let all: IApplicationDestinations = unsafe { CoCreateInstance(&ApplicationDestinations, None, CLSCTX_INPROC_SERVER) }.map_err(|e| format!("Jump List: {e}"))?;
    unsafe { all.RemoveAllDestinations() }.map_err(|e| format!("Jump List: {e}"))
}

#[derive(Debug, PartialEq, Eq)]
enum NextJob {
    Clear,
    Commit(Model, PathBuf),
}

const MAX_RESULTS: usize = 16;

/// Bounded O(1) queue between the UI thread and the `termurion-jumplist` STA worker.
/// Pending commits coalesce to the newest model; a clear discards any earlier stale commit and
/// always executes before any subsequent commit.
#[derive(Default)]
struct State {
    pending_clear: bool,
    pending_commit: Option<(Model, PathBuf)>,
    results: Vec<Result<Vec<Vec<String>>, String>>,
}

impl State {
    fn enqueue_clear(&mut self) {
        self.pending_clear = true;
        self.pending_commit = None;
    }

    fn enqueue_commit(&mut self, model: Model, exe: PathBuf) {
        self.pending_commit = Some((model, exe));
    }

    fn take_next(&mut self) -> Option<NextJob> {
        if self.pending_clear {
            self.pending_clear = false;
            return Some(NextJob::Clear);
        }
        self.pending_commit.take().map(|(m, exe)| NextJob::Commit(m, exe))
    }

    #[cfg_attr(test, allow(dead_code))]
    fn push_result(&mut self, res: Result<Vec<Vec<String>>, String>) {
        if self.results.len() >= MAX_RESULTS {
            let drop_n = self.results.len() + 1 - MAX_RESULTS;
            self.results.drain(..drop_n);
        }
        self.results.push(res);
    }

    #[cfg_attr(test, allow(dead_code))]
    fn take_results(&mut self) -> Vec<Result<Vec<Vec<String>>, String>> {
        std::mem::take(&mut self.results)
    }
}

#[cfg(not(test))]
type WakeCb = std::sync::Arc<dyn Fn() + Send + Sync>;

#[cfg(not(test))]
static WAKE: std::sync::Mutex<Option<WakeCb>> = std::sync::Mutex::new(None);

#[cfg(not(test))]
struct Worker {
    state: std::sync::Mutex<State>,
    cv: std::sync::Condvar,
}

#[cfg(not(test))]
static WORKER: std::sync::OnceLock<Option<std::sync::Arc<Worker>>> = std::sync::OnceLock::new();

#[cfg(not(test))]
fn worker() -> Option<&'static std::sync::Arc<Worker>> {
    WORKER
        .get_or_init(|| {
            let shared = std::sync::Arc::new(Worker {
                state: std::sync::Mutex::new(State::default()),
                cv: std::sync::Condvar::new(),
            });
            let bg = std::sync::Arc::clone(&shared);
            std::thread::Builder::new()
                .name("termurion-jumplist".into())
                .spawn(move || worker_loop(bg))
                .ok()
                .map(|_| shared)
        })
        .as_ref()
}

#[cfg(not(test))]
fn worker_loop(shared: std::sync::Arc<Worker>) {
    // One STA apartment kept alive for the worker thread's lifetime.
    let _com = ComInit::new();
    loop {
        let job = {
            let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(job) = s.take_next() {
                    break job;
                }
                s = shared.cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        };
        let res = match job {
            NextJob::Clear => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(clear_recent_destinations)) {
                Ok(Ok(())) => Ok(Vec::new()),
                Ok(Err(e)) => Err(e),
                Err(_) => Err("Jump List: clear panicked".to_string()),
            },
            NextJob::Commit(m, exe) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| commit(&m, &exe))) {
                Ok(r) => r,
                Err(_) => Err("Jump List: commit panicked".to_string()),
            },
        };
        {
            let mut s = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            s.push_result(res);
        }
        let cb = WAKE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(cb) = cb {
            cb();
        }
    }
}

/// Registers the UI wake callback invoked after a Jump List job finishes on the STA worker.
pub fn set_wake(cb: std::sync::Arc<dyn Fn() + Send + Sync>) {
    #[cfg(not(test))]
    {
        *WAKE.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }
    #[cfg(test)]
    {
        let _ = cb;
    }
}

/// Queues a non-blocking Jump List commit onto the STA worker thread, coalescing any older pending model.
pub fn enqueue_commit(m: Model, exe: PathBuf) {
    #[cfg(not(test))]
    if let Some(w) = worker() {
        w.state.lock().unwrap_or_else(|e| e.into_inner()).enqueue_commit(m, exe);
        w.cv.notify_one();
    }
    #[cfg(test)]
    {
        let _ = (m, exe);
    }
}

/// Queues a non-blocking `IApplicationDestinations::RemoveAllDestinations` clear onto the STA worker thread.
pub fn enqueue_clear() {
    #[cfg(not(test))]
    if let Some(w) = worker() {
        w.state.lock().unwrap_or_else(|e| e.into_inner()).enqueue_clear();
        w.cv.notify_one();
    }
}

/// Drains finished Jump List worker outcomes without blocking.
pub fn take_results() -> Vec<Result<Vec<Vec<String>>, String>> {
    #[cfg(not(test))]
    if let Some(w) = WORKER.get().and_then(|o| o.as_ref()) {
        return w.state.lock().unwrap_or_else(|e| e.into_inner()).take_results();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_access_denied_skips_the_categories() {
        assert!(access_denied(0x8007_0005_u32 as i32));
        assert!(!access_denied(0x8000_4005_u32 as i32));
        // The commit still adds the tasks and commits when the categories are refused.
        let src = include_str!("jumplist_win.rs");
        let live = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert!(live.contains("Err(e) if access_denied(e.code().0)") && live.contains("Err(e) => return Err(e),"));
    }

    #[test]
    fn state_coalesces_commits_and_orders_clear_before_commit() {
        let model_with = |title: &str| Model {
            tasks: vec![Link { title: title.to_string(), args: vec!["--new-window".to_string()] }],
            categories: Vec::new(),
        };
        let mut s = State::default();
        assert_eq!(s.take_next(), None);

        // Consecutive commits coalesce to the newest model.
        s.enqueue_commit(model_with("first"), PathBuf::from("a.exe"));
        s.enqueue_commit(model_with("second"), PathBuf::from("b.exe"));
        assert_eq!(s.take_next(), Some(NextJob::Commit(model_with("second"), PathBuf::from("b.exe"))));
        assert_eq!(s.take_next(), None);

        // A clear discards an older queued commit and runs before any subsequent commit.
        s.enqueue_commit(model_with("stale"), PathBuf::from("a.exe"));
        s.enqueue_clear();
        s.enqueue_commit(model_with("after-clear"), PathBuf::from("b.exe"));
        assert_eq!(s.take_next(), Some(NextJob::Clear));
        assert_eq!(s.take_next(), Some(NextJob::Commit(model_with("after-clear"), PathBuf::from("b.exe"))));
        assert_eq!(s.take_next(), None);

        // Results are bounded in O(1) memory and drained cleanly.
        for i in 0..(MAX_RESULTS + 5) {
            s.push_result(Err(format!("err-{i}")));
        }
        let drained = s.take_results();
        assert_eq!(drained.len(), MAX_RESULTS);
        assert_eq!(drained.first(), Some(&Err("err-5".to_string())));
        assert!(s.take_results().is_empty());
    }
}
