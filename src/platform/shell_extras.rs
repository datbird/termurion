//! Windows-only shell extras with no Unix meaning: the Jump List, the taskbar button's badge and the
//! DLL search hardening. On Unix these are `Ok(())` no-ops (the one place a silent success is
//! allowed): there is no taskbar button or Jump List to fill, and no DLL search path to restrict.

#[cfg(unix)]
use super::unix::shell_extras as imp;
#[cfg(windows)]
use super::windows::shell_extras as imp;

/// Registers the wake callback invoked after an asynchronous Jump List update finishes.
pub fn set_jump_list_wake(cb: std::sync::Arc<dyn Fn() + Send + Sync>) {
    imp::set_jump_list_wake(cb)
}

/// Queues a Jump List rebuild on the background STA worker without blocking the UI thread.
/// A test build never writes the real list.
pub fn jump_list_enqueue(m: crate::jumplist::Model, exe: std::path::PathBuf) {
    imp::jump_list_enqueue(m, exe)
}

/// Queues clearing the recent destinations Windows keeps for this app without blocking the UI thread.
pub fn jump_list_enqueue_clear() {
    imp::jump_list_enqueue_clear()
}

/// Drains any finished Jump List results without blocking.
pub fn jump_list_take_results() -> Vec<Result<Vec<Vec<String>>, String>> {
    imp::jump_list_take_results()
}

/// Puts `label` (the bell count; "" removes it) on the window's taskbar button.
pub fn taskbar_progress(hwnd: isize, label: &str) -> Result<(), String> {
    imp::taskbar_progress(hwnd, label)
}

/// A window's taskbar button is told when Explorer creates it again, so the badge can be set afresh.
pub fn taskbar_watch(hwnd: isize) {
    imp::taskbar_watch(hwnd)
}

/// Every taskbar overlay off, as the process ends.
pub fn taskbar_clear_all() {
    imp::taskbar_clear_all()
}

/// Restricts the process's DLL search to System32 and the app folder. Call first in `main`.
pub fn dll_hardening() -> Result<(), String> {
    imp::dll_hardening()
}

/// Disable App Nap: opts out of EcoQoS execution-speed throttling on Windows and App Nap via
/// `NSProcessInfo` on macOS; Linux returns `Unsupported`.
pub fn opt_out_of_power_throttling() -> Result<(), String> {
    imp::opt_out_of_power_throttling()
}

/// Adds Termurion to Explorer's "Open with" list for its file types, when its entry is absent or names
/// another program: per user, never a default association. Unix has no such list to write to.
pub fn register_open_with(exe: &std::path::Path) -> Result<(), String> {
    imp::register_open_with(exe)
}
