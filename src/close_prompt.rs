//! Prompt Before Closing: whether closing a session needs a confirmation, and iTerm2's
//! text for it (`iTermPromptOnCloseReason`).


use crate::proctree::{same_job, strip_exe};

/// `Prompt Before Closing 2`: never, always, or when jobs besides the ignore list run.
pub const NEVER: i64 = 0;
pub const ALWAYS: i64 = 1;
pub const IF_JOBS: i64 = 2;

/// iTerm2 lists at most this many jobs by name.
const LISTED: usize = 3;

/// Console hosts ConPTY starts: never a reason to ask.
const BUILT_IN: [&str; 2] = ["conhost", "OpenConsole"];

const FOOTER: &str = "You can change this setting in Settings > Profiles > Session";

/// "a", "a and b", "a, b, and c".
pub fn oxford(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// Why closing a session with this profile needs a confirmation, or None. `jobs` are the
/// image names of every process under the shell (not the shell).
pub fn close_reason(mode: i64, ignore: &[String], profile: &str, jobs: &[String]) -> Option<String> {
    match mode {
        ALWAYS => Some(format!("The profile \u{201c}{profile}\u{201d} always requires confirmation.")),
        IF_JOBS => {
            let running: Vec<String> = jobs
                .iter()
                .filter(|j| !BUILT_IN.iter().any(|b| same_job(b, j)) && !ignore.iter().any(|i| same_job(i, j)))
                .map(|j| strip_exe(j).to_string())
                .collect();
            if running.is_empty() {
                return None;
            }
            Some(if running.len() <= LISTED {
                format!("A session with profile \u{201c}{profile}\u{201d} is running {}.", oxford(&running))
            } else {
                let more = running.len() - LISTED;
                format!("A session with profile \u{201c}{profile}\u{201d} is running {}, and {more} other {}.", running[..LISTED].join(", "), if more == 1 { "job" } else { "jobs" })
            })
        }
        _ => None,
    }
}

/// The confirmation's text: each reason on its own line, then the footer.
pub fn message(reasons: &[String]) -> String {
    format!("{}\n\n{FOOTER}", reasons.join("\n"))
}

/// The profile's Jobs to Ignore.
pub fn ignore_list(p: &crate::profile::Profile) -> Vec<String> {
    p.get("Jobs to Ignore").and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())).unwrap_or_default()
}

/// A pinned tab's reason's priority among a quit's reasons (`POC:241-244`).
pub const PINNED_PRIORITY: u32 = 70;

/// A tab, window or quit close names each pinned tab (`POC:241-244`); `number` counts from 1.
pub fn pinned_reason(number: usize) -> String {
    format!("Tab #{number} is pinned.")
}

pub fn session_title(name: &str) -> String {
    format!("Close session \u{201c}{}\u{201d}?", crate::inert_files::shown_name(name))
}

/// The name a close confirmation gives a session (`nameForClosingSession:`, iTerm2 `d22f0c651`):
/// for a filter or Instant Replay stand-in, the live session's name, sanitized through `shown_name`.
pub fn closing_session_name(own_name: &str, live_name: Option<&str>) -> String {
    crate::inert_files::shown_name(live_name.unwrap_or(own_name))
}

/// Whether closing these sessions ends a tmux workgroup with remaining members (`closingEndsTmuxWorkgroup:`,
/// iTerm2 `8144be2b4` / `0ab0b9be1`): tmux hides panes' jobs so profile reasons may not apply, yet
/// closing still ends the workgroup and kills its other members' panes on the server.
pub fn closing_ends_tmux_workgroup(any_tmux_member: bool, cascade_warning: Option<&str>) -> bool {
    any_tmux_member && cascade_warning.is_some()
}

/// The attached tmux pane `(gateway, pane_id)` killed when closing a session or its filter/replay
/// stand-in (`tmuxPaneSessionClosedByClosing:`, iTerm2 `963670d99`).
pub fn tmux_pane_closed_by_closing(
    own_tmux: Option<(u64, u32)>,
    live_tmux: Option<(u64, u32)>,
    attached: &dyn Fn(u64) -> bool,
) -> Option<(u64, u32)> {
    let (gw, pane) = live_tmux.or(own_tmux)?;
    attached(gw).then_some((gw, pane))
}

pub fn tab_title(number: usize) -> String {
    format!("Close tab #{number}?")
}

pub fn window_title(number: usize) -> String {
    format!("Close Window #{number}?")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn close_reason_texts() {
        let ignore = names(&["ssh"]);
        assert_eq!(close_reason(IF_JOBS, &ignore, "Default", &names(&["vim.exe"])).as_deref(), Some("A session with profile \u{201c}Default\u{201d} is running vim."));
        assert_eq!(close_reason(IF_JOBS, &ignore, "P", &names(&["a", "b"])).as_deref(), Some("A session with profile \u{201c}P\u{201d} is running a and b."));
        assert_eq!(close_reason(IF_JOBS, &ignore, "P", &names(&["a", "b", "c"])).as_deref(), Some("A session with profile \u{201c}P\u{201d} is running a, b, and c."));
        assert_eq!(close_reason(IF_JOBS, &ignore, "P", &names(&["a", "b", "c", "d"])).as_deref(), Some("A session with profile \u{201c}P\u{201d} is running a, b, c, and 1 other job."));
        assert_eq!(close_reason(IF_JOBS, &ignore, "P", &names(&["a", "b", "c", "d", "e"])).as_deref(), Some("A session with profile \u{201c}P\u{201d} is running a, b, c, and 2 other jobs."));
        let msg = message(&["one".to_string(), "two".to_string()]);
        assert_eq!(msg, "one\ntwo\n\nYou can change this setting in Settings > Profiles > Session");
        assert_eq!(session_title("build"), "Close session \u{201c}build\u{201d}?");
        assert_eq!(tab_title(2), "Close tab #2?");
        assert_eq!(window_title(1), "Close Window #1?");
    }

    #[test]
    fn pinned_close_follows_iterm2() {
        assert_eq!(pinned_reason(2), "Tab #2 is pinned.");
    }

    #[test]
    fn ignore_list_matches_names() {
        let ignore = names(&["SSH", "plink.exe"]);
        assert_eq!(close_reason(IF_JOBS, &ignore, "P", &names(&["ssh.exe", "plink.exe", "conhost.exe", "OpenConsole.exe"])), None);
        assert!(close_reason(IF_JOBS, &ignore, "P", &names(&["ssh.exe", "git.exe"])).unwrap().ends_with("running git."));
    }

    #[test]
    fn never_and_always() {
        let jobs = names(&["vim"]);
        assert_eq!(close_reason(NEVER, &[], "P", &jobs), None);
        assert_eq!(close_reason(ALWAYS, &[], "P", &[]).as_deref(), Some("The profile \u{201c}P\u{201d} always requires confirmation."));
        assert_eq!(close_reason(IF_JOBS, &[], "P", &[]), None, "only the shell");
        assert_eq!(close_reason(7, &[], "P", &jobs), None, "an unknown mode is Never");
    }

    #[test]
    fn jobs_to_ignore_seeds_remote_logins() {
        let p = crate::profile::Profile::new("x");
        assert_eq!(ignore_list(&p), names(&["ssh", "telnet", "plink"]));
        assert_eq!(crate::profile::Profile::new("x").int("Prompt Before Closing 2"), NEVER);
    }

    /// Upstream 8144be2b4 (F-618), 0ab0b9be1 (F-801), d22f0c651 (F-846): closing a tmux
    /// workgroup member (or its filtered stand-in) asks confirmation when other members would
    /// end, and names the live member sanitized through `shown_name`.
    #[test]
    fn closing_a_member_asks_and_names_it() {
        let warn = crate::workgroup_run::close_warning(&[("WG".into(), 2)]);
        assert!(closing_ends_tmux_workgroup(true, warn.as_deref()));
        assert!(!closing_ends_tmux_workgroup(false, warn.as_deref()), "local member follows profile rules");
        assert!(!closing_ends_tmux_workgroup(true, None), "closing the whole workgroup needs no cascade warning");

        // Names the live session behind a stand-in, and sanitizes control/bidi/long remote names.
        assert_eq!(closing_session_name("Filter", Some("Diff")), "Diff");
        let dirty = "member\x1b[31m\r\n\u{202e}name";
        let sanitized = closing_session_name("Filter", Some(dirty));
        assert!(!sanitized.chars().any(char::is_control));
        assert!(!sanitized.contains('\u{202e}'));
        assert_eq!(session_title(dirty), format!("Close session \u{201c}{sanitized}\u{201d}?"));
        let long = "x".repeat(300);
        assert!(session_title(&long).chars().count() < 230);

        let close_ui = include_str!("app/close_ui.rs");
        assert!(close_ui.contains("self.workgroup_close_warning(&panes)"));
        assert!(close_ui.contains("close_prompt::session_title("));
    }

    /// Upstream 963670d99 (F-830): closing a filtered tmux pane (stand-in) resolves the attached
    /// live tmux pane and kills it on the server, rather than closing only the view.
    #[test]
    fn closing_a_filtered_pane_kills_it() {
        let attached = |gw: u64| gw == 10;
        // Stand-in (own_tmux = None) showing attached tmux pane (10, 1).
        assert_eq!(tmux_pane_closed_by_closing(None, Some((10, 1)), &attached), Some((10, 1)));
        // Direct tmux pane (10, 1).
        assert_eq!(tmux_pane_closed_by_closing(Some((10, 1)), None, &attached), Some((10, 1)));
        // Detached gateway or non-tmux pane kills nothing.
        assert_eq!(tmux_pane_closed_by_closing(None, Some((99, 1)), &attached), None);
        assert_eq!(tmux_pane_closed_by_closing(None, None, &attached), None);

        let tabs_ui = include_str!("app/tmux_tabs_ui.rs");
        assert!(tabs_ui.contains("tmux_kill_pane("));
        assert!(tabs_ui.contains("killing_panes"));
    }
}
