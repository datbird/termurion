//! The Jump List (`jumplist_win`), the taskbar badge (`taskbar_win`) and DLL hardening (`dll`).

/// Registers the wake callback for asynchronous Jump List results (no-op in test builds).
pub fn set_jump_list_wake(cb: std::sync::Arc<dyn Fn() + Send + Sync>) {
    #[cfg(not(test))]
    crate::jumplist_win::set_wake(cb);
    #[cfg(test)]
    let _ = cb;
}

/// Queues a non-blocking Jump List update onto the STA worker (no-op in test builds).
pub fn jump_list_enqueue(m: crate::jumplist::Model, exe: std::path::PathBuf) {
    #[cfg(not(test))]
    crate::jumplist_win::enqueue_commit(m, exe);
    #[cfg(test)]
    let _ = (m, exe);
}

/// Queues a non-blocking Jump List clear onto the STA worker (no-op in test builds).
pub fn jump_list_enqueue_clear() {
    #[cfg(not(test))]
    crate::jumplist_win::enqueue_clear();
}

/// Drains finished Jump List worker outcomes without blocking.
pub fn jump_list_take_results() -> Vec<Result<Vec<Vec<String>>, String>> {
    #[cfg(not(test))]
    {
        crate::jumplist_win::take_results()
    }
    #[cfg(test)]
    {
        Vec::new()
    }
}

pub fn taskbar_progress(hwnd: isize, label: &str) -> Result<(), String> {
    crate::taskbar_win::set_badge(hwnd, label)
}

pub fn taskbar_watch(hwnd: isize) {
    crate::taskbar_win::watch(hwnd)
}

pub fn taskbar_clear_all() {
    crate::taskbar_win::clear_all()
}

pub fn dll_hardening() -> Result<(), String> {
    if crate::dll::harden_process() {
        Ok(())
    } else {
        Err("the DLL search is not fully restricted".to_string())
    }
}

pub fn opt_out_of_power_throttling() -> Result<(), String> {
    crate::power::opt_out_of_power_throttling()
}

pub fn register_open_with(exe: &std::path::Path) -> Result<(), String> {
    use crate::reg::Registry;
    let entries = crate::open_file::open_with_entries(exe);
    let mut reg = crate::reg::HkcuRegistry;
    if reg.get(&entries[1].0, &entries[1].1).as_deref() == Some(entries[1].2.as_str()) {
        return Ok(());
    }
    crate::reg::apply(&mut reg, &entries).map(|_| ())
}
