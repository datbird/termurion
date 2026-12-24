//! The Mac's input extras (`macos::input_extras`). Other systems have no Services menu and
//! report no trackpad gestures, fn key or haptics.

use std::sync::Arc;

use crate::macinput::MacInput;

pub type Sink = Arc<dyn Fn(isize, MacInput) + Send + Sync>;

#[cfg(target_os = "macos")]
pub use super::macos::input_extras::{Source, cancel_tap, fingers, forget, haptic, install, key_click, keyboard_type, set_services_source, show_definition, system_force_click, system_three_finger_tap};

#[cfg(not(target_os = "macos"))]
mod other {
    use super::Sink;
    use crate::platform::Unsupported;

    pub struct Source {
        pub has_selection: Box<dyn Fn() -> bool>,
        pub selection: Box<dyn Fn() -> Option<String>>,
    }

    pub fn install(_view: isize, _sink: Sink) -> Result<(), String> {
        static LOGGED: std::sync::Once = std::sync::Once::new();
        LOGGED.call_once(|| {
            for missing in [Unsupported { feature: "Trackpad gestures", plural: true }, Unsupported { feature: "Services", plural: true }] {
                crate::dlog!("{} are not available on {} yet", missing.feature, crate::platform::OS_NAME);
            }
        });
        Ok(())
    }

    pub fn set_services_source(_view: isize, _source: Source) {}
    pub fn forget(_view: isize) {}
    pub fn fingers() -> usize {
        0
    }
    pub fn cancel_tap() {}
    pub fn haptic() {}
    pub fn key_click() {}
    pub fn keyboard_type() -> Option<i64> {
        None
    }
    pub fn system_force_click() -> bool {
        false
    }
    pub fn system_three_finger_tap() -> i64 {
        0
    }
    pub fn show_definition(_view: isize, _word: &str, _x: f64, _y: f64) {}
}

#[cfg(not(target_os = "macos"))]
pub use other::*;
