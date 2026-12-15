//! macOS Spaces support using public AppKit APIs only (`isOnActiveSpace` and
//! `NSWindowCollectionBehavior::CanJoinAllSpaces`). Moving a window to a specific Space
//! is intentionally unsupported because no public AppKit API allows it.

use objc2::rc::Retained;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSWindow, NSWindowCollectionBehavior};

use crate::desktops::{DesktopId, MACOS_PER_SPACE_UNAVAILABLE};

pub struct Manager;

fn window_of(view: isize) -> Option<Retained<NSWindow>> {
    if view == 0 {
        return None;
    }
    let mtm = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(mtm);
    app.windows()
        .iter()
        .find(|w| w.contentView().is_some_and(|v| Retained::as_ptr(&v) as isize == view))
}

pub(crate) fn updated_collection_behavior(
    current: NSWindowCollectionBehavior,
    pinned: bool,
) -> NSWindowCollectionBehavior {
    if pinned {
        // AppKit raises an exception if CanJoinAllSpaces and MoveToActiveSpace are both set.
        (current | NSWindowCollectionBehavior::CanJoinAllSpaces)
            & !NSWindowCollectionBehavior::MoveToActiveSpace
    } else {
        current & !NSWindowCollectionBehavior::CanJoinAllSpaces
    }
}

impl Manager {
    pub fn new() -> Option<Manager> {
        Some(Manager)
    }

    pub fn window_desktop(&self, _handle: isize) -> Option<DesktopId> {
        None
    }

    pub fn on_current(&self, handle: isize) -> Option<bool> {
        let w = window_of(handle)?;
        Some(w.isOnActiveSpace())
    }

    pub fn move_window(&self, _handle: isize, _id: DesktopId) -> Result<(), String> {
        Err(MACOS_PER_SPACE_UNAVAILABLE.to_string())
    }

    pub fn pin_all_spaces(&self, handle: isize, pinned: bool) -> Result<(), String> {
        let w = window_of(handle)
            .ok_or_else(|| "Window handle is not available on the main thread".to_string())?;
        let next = updated_collection_behavior(w.collectionBehavior(), pinned);
        w.setCollectionBehavior(next);
        Ok(())
    }

    pub fn is_pinned_all_spaces(&self, handle: isize) -> bool {
        window_of(handle).is_some_and(|w| w.collectionBehavior().contains(NSWindowCollectionBehavior::CanJoinAllSpaces))
    }

    pub fn list(&self) -> Vec<DesktopId> {
        Vec::new()
    }

    pub fn current(&self) -> Option<DesktopId> {
        None
    }

    pub fn supports_per_space_restore(&self) -> bool {
        false
    }

    pub fn uses_native_all_spaces(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manager_capabilities_and_refusals() {
        let m = Manager::new().expect("macOS desktop manager");
        assert!(!m.supports_per_space_restore());
        assert!(m.uses_native_all_spaces());
        assert!(m.list().is_empty());
        assert_eq!(m.current(), None);
        assert_eq!(m.window_desktop(0), None);
        assert_eq!(m.on_current(0), None);
        assert_eq!(m.move_window(0, 1).unwrap_err(), MACOS_PER_SPACE_UNAVAILABLE);
        assert!(m.pin_all_spaces(0, true).is_err());
    }

    #[test]
    fn collection_behavior_toggles_all_spaces_and_clears_move_to_active_space() {
        let initial = NSWindowCollectionBehavior::MoveToActiveSpace
            | NSWindowCollectionBehavior::FullScreenAuxiliary;
        let pinned = updated_collection_behavior(initial, true);
        assert!(pinned.contains(NSWindowCollectionBehavior::CanJoinAllSpaces));
        assert!(!pinned.contains(NSWindowCollectionBehavior::MoveToActiveSpace));
        assert!(pinned.contains(NSWindowCollectionBehavior::FullScreenAuxiliary));

        let unpinned = updated_collection_behavior(pinned, false);
        assert!(!unpinned.contains(NSWindowCollectionBehavior::CanJoinAllSpaces));
        assert!(unpinned.contains(NSWindowCollectionBehavior::FullScreenAuxiliary));
    }

    #[test]
    fn no_private_window_server_symbols() {
        let src = include_str!("desktops.rs");
        let forbidden = [
            ["CG", "S"].concat(),
            ["SL", "S"].concat(),
            ["Sky", "Light"].concat(),
        ];
        for needle in &forbidden {
            assert!(
                !src.contains(needle.as_str()),
                "src/platform/macos/desktops.rs must not reference private symbol {needle}"
            );
        }
    }
}
