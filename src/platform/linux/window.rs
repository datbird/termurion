//! Linux suite badge state and window title prefix formatting (`ShowSuiteNameInDockIcon`).

use std::sync::RwLock;

static BADGE: RwLock<Option<String>> = RwLock::new(None);

/// Updates the active suite badge shown in Linux window titles (`[suite] <title>`).
pub fn set_suite_badge(_handle: isize, badge: Option<&str>) {
    let clean = badge.map(crate::suite::badge_label).filter(|s| !s.is_empty());
    let mut guard = BADGE.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = clean;
}

/// Returns the active sanitized suite badge, if any.
pub fn active_badge() -> Option<String> {
    BADGE.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Formats `title` with `[<badge>] ` prefix when `badge` is `Some` and non-empty.
pub fn apply_title_badge(title: &str, badge: Option<&str>) -> String {
    match badge.filter(|b| !b.is_empty()) {
        Some(b) => format!("[{b}] {title}"),
        None => title.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_badge_formats_and_clears() {
        assert_eq!(apply_title_badge("bash", None), "bash");
        assert_eq!(apply_title_badge("bash", Some("")), "bash");
        assert_eq!(apply_title_badge("bash", Some("dev")), "[dev] bash");

        set_suite_badge(0, Some("qa-1"));
        assert_eq!(active_badge().as_deref(), Some("qa-1"));
        set_suite_badge(0, None);
        assert_eq!(active_badge(), None);
    }
}
