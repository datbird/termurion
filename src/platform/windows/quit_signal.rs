//! Windows has no such signals: a logoff or shutdown arrives as WM_ENDSESSION (`logout`), and a
//! windowed app has no console to close.

pub fn watch(_on_quit: Box<dyn FnOnce() + Send>) {}
