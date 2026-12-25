//! A signal that asks the app to end (SIGTERM, SIGINT, SIGHUP) is a quit the person or a tool
//! meant, so the session host is told before the process ends. SIGKILL and crashes tell nobody.

#[cfg(unix)]
use super::unix::quit_signal as imp;
#[cfg(windows)]
use super::windows::quit_signal as imp;

/// Runs `on_quit` once, off the signal handler, when such a signal arrives; the process then ends
/// by that signal, as it would have. Call once.
pub fn watch(on_quit: Box<dyn FnOnce() + Send>) {
    imp::watch(on_quit)
}
