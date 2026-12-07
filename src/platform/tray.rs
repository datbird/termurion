//! Menu bar / notification area icon text, badge, and tooltip updates per OS.

/// Updates the live status item / tray icon display (`Display::text`, `badge`, `error`).
/// Callers pass updates only when the resolved `Display` actually changes.
pub fn set_display(display: &crate::menu_bar_item::Display) {
    #[cfg(target_os = "macos")]
    super::macos::status_item::set_display(display);
    #[cfg(windows)]
    super::windows::notify::set_display(display);
    #[cfg(target_os = "linux")]
    super::linux::tray::set_display(display);
}
