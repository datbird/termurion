//! Windows-only extras: a Jump List, a taskbar badge and DLL search hardening have no Unix meaning,
//! so each call succeeds without doing anything.

pub fn set_jump_list_wake(_cb: std::sync::Arc<dyn Fn() + Send + Sync>) {}

pub fn jump_list_enqueue(_m: crate::jumplist::Model, _exe: std::path::PathBuf) {}

pub fn jump_list_enqueue_clear() {}

pub fn jump_list_take_results() -> Vec<Result<Vec<Vec<String>>, String>> {
    Vec::new()
}

pub fn taskbar_progress(_hwnd: isize, _label: &str) -> Result<(), String> {
    Ok(())
}

pub fn taskbar_watch(_hwnd: isize) {}

pub fn taskbar_clear_all() {}

pub fn dll_hardening() -> Result<(), String> {
    Ok(())
}

#[cfg(target_os = "macos")]
pub fn opt_out_of_power_throttling() -> Result<(), String> {
    use std::sync::OnceLock;
    use objc2_foundation::{ns_string, NSActivityOptions, NSProcessInfo};

    static ACTIVITY: OnceLock<()> = OnceLock::new();
    ACTIVITY.get_or_init(|| {
        let token = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
            NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
            ns_string!("Disable App Nap"),
        );
        // Retained for the process lifetime so App Nap stays disabled until exit.
        std::mem::forget(token);
    });
    Ok(())
}

#[cfg(not(target_os = "macos"))]
pub fn opt_out_of_power_throttling() -> Result<(), String> {
    Err(super::super::Unsupported { feature: "Disable App Nap", plural: false }.into())
}

/// Explorer's "Open with" list has no Unix meaning (a Windows-only extra).
pub fn register_open_with(_exe: &std::path::Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_shell_extras_are_noops() {
        set_jump_list_wake(std::sync::Arc::new(|| {}));
        jump_list_enqueue(crate::jumplist::Model { tasks: Vec::new(), categories: Vec::new() }, std::path::PathBuf::new());
        jump_list_enqueue_clear();
        assert!(jump_list_take_results().is_empty());
        assert!(taskbar_progress(1, "3").is_ok());
        assert!(dll_hardening().is_ok());
        taskbar_watch(1);
        taskbar_clear_all();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn disable_app_nap_succeeds_and_is_idempotent() {
        assert_eq!(opt_out_of_power_throttling(), Ok(()));
        assert_eq!(opt_out_of_power_throttling(), Ok(()));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn disable_app_nap_is_unsupported_on_linux() {
        let err = opt_out_of_power_throttling().unwrap_err();
        assert!(err.contains("Disable App Nap is not available on Linux"), "{err}");
    }
}
