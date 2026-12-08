//! Isolated `-suite` instances: strict suite name validation, process-wide active suite state,
//! storage subdirectory rooting, and IPC pipe/socket suffix helpers.

use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// Environment variable propagating the active suite name into child shells, `termurion-host`,
/// `it2`, `cc-status`, and `termurion-utils`.
pub const ENV_VAR: &str = "TERMURION_SUITE";

/// Environment variable propagating the suite's bound loopback API port on Windows.
pub const API_PORT_ENV: &str = "TERMURION_API_PORT";

/// Filename under `local_dir()` holding the bound ephemeral loopback API port for a suite.
pub const API_PORT_FILE: &str = "api-port";

/// Maximum byte length of a suite name.
pub const MAX_NAME: usize = 64;

/// Maximum badge label length rendered onto the Dock / taskbar / title badge.
pub const MAX_BADGE_LEN: usize = 16;

static ACTIVE: RwLock<Option<Option<String>>> = RwLock::new(None);

/// Returns `true` when `name` is a safe suite identifier: 1..=64 ASCII bytes from
/// `[A-Za-z0-9._-]`, never `"."`, `".."`, or containing `".."`.
pub fn validate(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && name != "."
        && !name.contains("..")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Sets the explicit CLI suite choice (`Some(name)` for `-suite <name>`, `None` for bare GUI launch
/// that ignores inherited `TERMURION_SUITE`). Refuses invalid suite names.
pub fn set_active(name: Option<String>) -> Result<(), String> {
    if let Some(ref s) = name
        && !validate(s)
    {
        return Err(format!("Invalid suite name: {s}"));
    }
    let mut guard = ACTIVE.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(name);
    Ok(())
}

/// Clears the explicit CLI state back to `None` so callers fall back to `TERMURION_SUITE`.
#[cfg(test)]
pub fn clear_explicit() {
    let mut guard = ACTIVE.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = None;
}

/// Pure resolution from an explicit three-state CLI selection and an optional environment value.
/// `None` = unset (CLI tools inherit `TERMURION_SUITE`); `Some(None)` = bare GUI (ignores env);
/// `Some(Some(name))` = explicit `-suite <name>`.
pub fn active_from(explicit: &Option<Option<String>>, env_val: Option<&str>) -> Option<String> {
    match explicit {
        Some(Some(name)) => validate(name).then(|| name.clone()),
        Some(None) => None,
        None => env_val.filter(|s| validate(s)).map(str::to_string),
    }
}

/// Pure resolution from an explicit CLI setting and an optional environment value.
pub fn resolve_active(explicit: Option<&str>, env_val: Option<&str>) -> Option<String> {
    if let Some(s) = explicit {
        return validate(s).then(|| s.to_string());
    }
    env_val.filter(|s| validate(s)).map(str::to_string)
}

/// Returns the active suite name from the explicit CLI selection, or falls back to a validated
/// `TERMURION_SUITE` environment variable when unset (`it2`, `cc-status`, `termurion-host`).
pub fn active() -> Option<String> {
    let explicit = ACTIVE.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let env_val = std::env::var(ENV_VAR).ok();
    active_from(&explicit, env_val.as_deref())
}

/// Returns `""` when no suite is active, or `"-suite-<name>"` when a suite is active.
pub fn pipe_suffix() -> String {
    active().map_or_else(String::new, |name| format!("-suite-{name}"))
}

/// Roots `base` under `<base>/suites/<name>` when a suite is active; returns `base` unchanged
/// otherwise.
pub fn apply_dir(base: PathBuf) -> PathBuf {
    match active() {
        Some(name) => base.join("suites").join(name),
        None => base,
    }
}

/// Joins `APP_FOLDER` onto `base` and applies active suite isolation when set.
pub fn app_dir(base: &Path) -> PathBuf {
    apply_dir(base.join(crate::platform::paths::APP_FOLDER))
}

/// Sanitizes and truncates a suite name for display in a dock, taskbar, or title badge.
pub fn badge_label(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(MAX_BADGE_LEN)
        .collect()
}

/// Reads and validates `TERMURION_API_PORT` from the environment (`1..=65535`).
pub fn env_port() -> Option<u16> {
    parse_port_str(std::env::var(API_PORT_ENV).ok().as_deref()?)
}

/// Parses a TCP port string (`1..=65535`).
pub fn parse_port_str(s: &str) -> Option<u16> {
    s.trim().parse::<u16>().ok().filter(|&p| p > 0)
}

/// Scoped test guard that serializes suite-state mutations across tests and restores prior state on
/// drop.
#[cfg(test)]
pub struct SuiteGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    prev: Option<Option<String>>,
}

#[cfg(test)]
static TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
impl SuiteGuard {
    pub fn new(name: Option<&str>) -> Self {
        let lock = TEST_MUTEX.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = ACTIVE.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        set_active(name.map(str::to_string)).expect("test suite name must be valid");
        Self { _lock: lock, prev }
    }

    pub fn unset() -> Self {
        let lock = TEST_MUTEX.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let prev = ACTIVE.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        clear_explicit();
        Self { _lock: lock, prev }
    }
}

#[cfg(test)]
impl Drop for SuiteGuard {
    fn drop(&mut self) {
        *ACTIVE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = self.prev.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_accepts_safe_names_and_refuses_hostile_ones() {
        for good in ["a", "dev", "work-1", "test_2.local", &"x".repeat(MAX_NAME)] {
            assert!(validate(good), "{good:?}");
        }
        let too_long = "x".repeat(MAX_NAME + 1);
        for bad in [
            "",
            ".",
            "..",
            "a..b",
            "..a",
            "a..",
            "a/b",
            "a\\b",
            "/a",
            "\\a",
            "a/",
            "a\\",
            "a b",
            "a\tb",
            "a\nb",
            "a\0b",
            "a:b",
            "caf\u{e9}",
            too_long.as_str(),
        ] {
            assert!(!validate(bad), "{bad:?}");
        }
    }

    #[test]
    fn active_state_and_helpers_follow_suite() {
        let _g = SuiteGuard::new(None);
        assert_eq!(active(), None);
        assert_eq!(pipe_suffix(), "");
        let base = PathBuf::from("/tmp/base");
        assert_eq!(apply_dir(base.clone()), base);

        set_active(Some("work_1".into())).unwrap();
        assert_eq!(active().as_deref(), Some("work_1"));
        assert_eq!(pipe_suffix(), "-suite-work_1");
        assert_eq!(apply_dir(base.clone()), PathBuf::from("/tmp/base/suites/work_1"));
        assert!(set_active(Some("../evil".into())).is_err());
        assert_eq!(active().as_deref(), Some("work_1"));

        set_active(None).unwrap();
        assert_eq!(active(), None);
    }

    #[test]
    fn resolve_active_falls_back_to_validated_env() {
        assert_eq!(resolve_active(Some("cli"), Some("env")), Some("cli".into()));
        assert_eq!(resolve_active(None, Some("env-1")), Some("env-1".into()));
        assert_eq!(resolve_active(None, Some("../bad")), None);
        assert_eq!(resolve_active(None, Some("")), None);
        assert_eq!(resolve_active(None, None), None);
    }

    #[test]
    fn bare_gui_ignores_inherited_suite_while_unset_cli_inherits() {
        let _g = SuiteGuard::unset();
        // CLI tools never call set_active, so ACTIVE stays None and TERMURION_SUITE is inherited.
        assert_eq!(active_from(&None, Some("env-suite")), Some("env-suite".into()));
        assert_eq!(active_from(&None, Some("../bad")), None);
        // Bare GUI calls set_active(None) -> Some(None), suppressing inherited TERMURION_SUITE.
        set_active(None).unwrap();
        let state = ACTIVE.read().unwrap().clone();
        assert_eq!(state, Some(None));
        assert_eq!(active_from(&state, Some("env-suite")), None);
        // Explicit -suite selects that suite regardless of inherited TERMURION_SUITE.
        set_active(Some("cli-suite".into())).unwrap();
        let state = ACTIVE.read().unwrap().clone();
        assert_eq!(active_from(&state, Some("env-suite")), Some("cli-suite".into()));
    }

    #[test]
    fn badge_label_truncates_and_sanitizes() {
        assert_eq!(badge_label("dev"), "dev");
        assert_eq!(badge_label("abcdefghijklmnopqr"), "abcdefghijklmnop");
        assert_eq!(badge_label("a/b:c_1-2.3"), "abc_1-2.3");
    }

    #[test]
    fn parse_port_str_checks_bounds() {
        assert_eq!(parse_port_str("1912"), Some(1912));
        assert_eq!(parse_port_str(" 65535\n"), Some(65535));
        assert_eq!(parse_port_str("0"), None);
        assert_eq!(parse_port_str("65536"), None);
        assert_eq!(parse_port_str("abc"), None);
    }
}
