//! Carbon's secure event input (`EnableSecureEventInput` and friends). While it is on, other
//! programs, key loggers included, get no key events; `ioreg -l -w 0 | grep SecureInput` names the
//! process that holds it.

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
    fn IsSecureEventInputEnabled() -> u8;
}

/// Enables it; the `OSStatus` (0 for success).
pub fn enable() -> i32 {
    // SAFETY: a plain system call with no arguments.
    unsafe { EnableSecureEventInput() }
}

pub fn disable() -> i32 {
    // SAFETY: as `enable`.
    unsafe { DisableSecureEventInput() }
}

/// Whether any process holds it.
pub fn is_enabled() -> bool {
    // SAFETY: as `enable`.
    unsafe { IsSecureEventInputEnabled() != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Enable and Disable nest: the mode stays on until every Enable has its Disable.
    #[test]
    fn secure_input_system_mode_nests() {
        let before = is_enabled();
        assert_eq!(enable(), 0);
        assert!(is_enabled());
        assert_eq!(enable(), 0);
        assert_eq!(disable(), 0);
        assert!(is_enabled(), "one Enable is still unmatched");
        assert_eq!(disable(), 0);
        assert_eq!(is_enabled(), before);
    }
}
