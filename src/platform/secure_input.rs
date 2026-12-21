//! Secure Keyboard Entry: the system mode that keeps other programs from reading keystrokes.
//! macOS has it (Carbon `EnableSecureEventInput`); Windows and Linux have no such mode and say so.

use super::{unsupported, Unsupported};

#[cfg(target_os = "macos")]
use super::macos::secure_input as imp;

/// Turns the mode on or off. The system's own answer (an `OSStatus`, 0 for success) comes back so
/// the caller can tell a refused call from a done one.
#[cfg(target_os = "macos")]
pub fn apply(on: bool) -> Result<i32, Unsupported> {
    Ok(if on { imp::enable() } else { imp::disable() })
}

#[cfg(not(target_os = "macos"))]
pub fn apply(_on: bool) -> Result<i32, Unsupported> {
    unsupported("Secure Keyboard Entry")
}

/// `set` with the system's refusal logged.
pub fn set(on: bool) -> Result<(), Unsupported> {
    let err = apply(on)?;
    if err != 0 {
        crate::rlog!("Secure keyboard entry {} failed with error {}", if on { "enable" } else { "disable" }, err);
    }
    Ok(())
}

/// Whether the mode is on right now, for anyone: another program turning it on counts.
pub fn active() -> bool {
    #[cfg(target_os = "macos")]
    {
        imp::is_enabled()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Whether this OS has the mode (the menu item says why not).
pub fn available() -> Result<(), Unsupported> {
    if cfg!(target_os = "macos") {
        Ok(())
    } else {
        unsupported("Secure Keyboard Entry")
    }
}
