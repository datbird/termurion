//! macOS lets a program read and set its window's place.

use objc2_app_kit::NSEvent;

pub fn session() -> crate::lock_location::Session {
    crate::lock_location::Session::Places
}

/// Bit 0 of the pressed buttons is the primary one.
pub fn primary_button_down() -> bool {
    NSEvent::pressedMouseButtons() & 1 != 0
}
