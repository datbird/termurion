//! iTerm2's notifications: whether an alert posts (the profile's switches and filters, and
//! whether the user is looking), and its title and body.

use std::time::{Duration, Instant};

/// What an alert is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlertKind {
    Bell,
    Idle,
    NewOutput,
    SessionEnded,
    /// OSC 9 or OSC 1337 Notification (its own title, when it gave one).
    Terminal { title: Option<String>, message: String },
    /// A Post Notification trigger's message.
    Trigger(String),
    /// A granted site's web notification (13x6). Its text is the page's; `text` labels it with
    /// the origin so it can never read as a Termurion message.
    Web { origin: String, title: String, body: String },
}

/// The profile's notification switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlertPrefs {
    /// "Notification Center alerts".
    pub enabled: bool,
    pub bell: bool,
    pub idle: bool,
    pub new_output: bool,
    pub session_ended: bool,
    /// "Send escape sequence-generated alerts".
    pub terminal: bool,
    /// "Suppress alerts from active session".
    pub suppress_active: bool,
}

/// Whether an alert posts: notifications on, the filter on, not suppressed in the active
/// session, and (except for escape-sequence alerts) the user not looking at the session.
pub fn should_post(kind: &AlertKind, prefs: AlertPrefs, looking: bool, active: bool) -> bool {
    // The person granted the site: the profile's alert switches do not apply; only a suppressed
    // active session holds it back.
    if matches!(kind, AlertKind::Web { .. }) {
        return !(prefs.suppress_active && active);
    }
    if !prefs.enabled || (prefs.suppress_active && active) {
        return false;
    }
    let filter = match kind {
        AlertKind::Bell => prefs.bell,
        AlertKind::Idle => prefs.idle,
        AlertKind::NewOutput => prefs.new_output,
        AlertKind::SessionEnded => prefs.session_ended,
        AlertKind::Terminal { .. } => return prefs.terminal,
        AlertKind::Web { .. } => return true,
        AlertKind::Trigger(_) => true,
    };
    filter && !looking
}

/// iTerm2's title and body. `simple` is simpleNotifications; `end_text` is
/// sessionEndMessageText.
pub fn text(kind: &AlertKind, session: &str, tab: usize, simple: bool, end_text: &str) -> (String, String) {
    match kind {
        AlertKind::Bell => ("Bell".into(), format!("Session {session} #{tab} just rang a bell!")),
        AlertKind::Idle => ("Idle".into(), format!("Session {session} in tab #{tab} became idle.")),
        AlertKind::NewOutput => ("New Output".into(), format!("New output was received in {session}, tab #{tab}.")),
        AlertKind::SessionEnded => {
            let title = if end_text.is_empty() { "Session Ended" } else { end_text };
            (title.into(), format!("Session \"{session}\" in tab #{tab} just terminated."))
        }
        AlertKind::Terminal { title: Some(t), message } => (t.clone(), message.clone()),
        AlertKind::Terminal { title: None, message } => ("Alert".into(), if simple { message.clone() } else { format!("Session {session} #{tab}: {message}") }),
        AlertKind::Trigger(m) => (m.clone(), format!("A trigger fired in session \u{201c}{session}\u{201d} in tab #{tab}.")),
        AlertKind::Web { origin, title, body } => crate::browser_perms::notification_text(title, body, origin),
    }
}

/// "Periodically send an ASCII code when idle": due once `period` has passed since the
/// last output and since the last code sent.
pub fn idle_code_due(last_output: Instant, last_sent: Option<Instant>, now: Instant, period: Duration) -> bool {
    let from = last_sent.map_or(last_output, |s| s.max(last_output));
    now.saturating_duration_since(from) >= period
}

/// Whether the user sees a session: Termurion in front and the session's tab shown. A split
/// that is visible but not focused counts as seen.
pub fn looked_at(front: bool, tab_shown: bool) -> bool {
    front && tab_shown
}

/// Text from a program made safe to show: control, bidi and zero-width characters removed,
/// at most 200 characters (B5). Through the one sanitizer, `inert_files::display_text`.
pub fn safe_text(s: &str) -> String {
    crate::inert_files::display_text(s, 200, false)
}

/// A time from the settings, in `lo..=hi` seconds (a negative, huge, or NaN value would
/// panic in Duration).
pub fn safe_secs(v: f64, lo: f64, hi: f64) -> Duration {
    Duration::from_secs_f64(if v.is_nan() { lo } else { v.clamp(lo, hi) })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: AlertPrefs = AlertPrefs { enabled: true, bell: true, idle: true, new_output: true, session_ended: true, terminal: true, suppress_active: false };

    #[test]
    fn safe_text_removes_what_misleads() {
        assert_eq!(safe_text("a\u{202e}b\u{200b}c\nd\u{7}e"), "abcde");
        assert_eq!(safe_text("a\u{61c}b\u{180e}c\u{2028}d"), "abcd", "Arabic letter mark, Mongolian vowel separator, line separator");
        assert_eq!(safe_text(&"x".repeat(500)).len(), 200);
    }

    #[test]
    fn alert_texts_follow_iterm2() {
        let t = |k: &AlertKind| text(k, "bash", 2, false, "");
        assert_eq!(t(&AlertKind::Bell), ("Bell".into(), "Session bash #2 just rang a bell!".into()));
        assert_eq!(t(&AlertKind::Idle), ("Idle".into(), "Session bash in tab #2 became idle.".into()));
        assert_eq!(t(&AlertKind::NewOutput), ("New Output".into(), "New output was received in bash, tab #2.".into()));
        assert_eq!(t(&AlertKind::SessionEnded), ("Session Ended".into(), "Session \"bash\" in tab #2 just terminated.".into()));
        assert_eq!(text(&AlertKind::SessionEnded, "bash", 2, false, "Bye").0, "Bye", "SessionEndMessageText");
        assert_eq!(t(&AlertKind::Terminal { title: None, message: "hi".into() }), ("Alert".into(), "Session bash #2: hi".into()));
        assert_eq!(text(&AlertKind::Terminal { title: None, message: "hi".into() }, "bash", 2, true, "").1, "hi", "SimpleNotifications");
        assert_eq!(t(&AlertKind::Terminal { title: Some("Build".into()), message: "done".into() }), ("Build".into(), "done".into()), "OSC 1337 Notification's own title");
        assert_eq!(t(&AlertKind::Trigger("done".into())), ("done".into(), "A trigger fired in session \u{201c}bash\u{201d} in tab #2.".into()));
    }

    #[test]
    fn a_web_alert_is_labelled_with_its_origin() {
        let k = AlertKind::Web { origin: "https://a.b".into(), title: "Session Ended".into(), body: "bye".into() };
        assert_eq!(text(&k, "bash", 2, false, ""), ("https://a.b".into(), "Session Ended: bye".into()));
        assert!(should_post(&k, AlertPrefs { enabled: false, ..ALL }, true, false), "a granted site is shown even while looking");
        assert!(!should_post(&k, AlertPrefs { suppress_active: true, ..ALL }, true, true));
    }

    #[test]
    fn terminal_alerts_follow_the_filters() {
        let k = AlertKind::Terminal { title: None, message: "x".into() };
        assert!(should_post(&k, ALL, true, true), "escape-sequence alerts post while looking");
        assert!(!should_post(&k, AlertPrefs { enabled: false, ..ALL }, false, false), "Notification Center alerts off");
        assert!(!should_post(&k, AlertPrefs { terminal: false, ..ALL }, false, false));
        assert!(!should_post(&k, AlertPrefs { suppress_active: true, ..ALL }, true, true), "suppressed in the active session");
        assert!(should_post(&k, AlertPrefs { suppress_active: true, ..ALL }, false, false));
    }

    #[test]
    fn looking_blocks_posting() {
        for k in [AlertKind::Bell, AlertKind::Idle, AlertKind::NewOutput, AlertKind::SessionEnded, AlertKind::Trigger("t".into())] {
            assert!(!should_post(&k, ALL, true, true), "{k:?} while looking");
            assert!(should_post(&k, ALL, false, false), "{k:?}");
        }
        assert!(!should_post(&AlertKind::Idle, AlertPrefs { idle: false, ..ALL }, false, false));
        assert!(!should_post(&AlertKind::Bell, AlertPrefs { bell: false, ..ALL }, false, false));
    }

    #[test]
    fn osc9_and_notification_parse() {
        use base64::Engine;
        let b = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
        let mut s = crate::screen::Screen::new(20, 4);
        s.feed(b"\x1b]9;hello there\x07\x1b]9;4;1;50\x07");
        s.feed(format!("\x1b]1337;Notification=title={};message={};subtitle={}\x07", b("Build"), b("done"), b("ok")).as_bytes());
        let got: Vec<crate::screen::Request> = s.take_requests().into_iter().filter(|r| matches!(r, crate::screen::Request::Notify { .. })).collect();
        assert_eq!(got, vec![
            crate::screen::Request::Notify { title: None, message: "hello there".into() },
            crate::screen::Request::Notify { title: Some("Build".into()), message: "ok\ndone".into() },
        ]);
    }

    #[test]
    fn idle_code_every_period() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let p = Duration::from_secs(60);
        assert!(!idle_code_due(t0, None, t0 + Duration::from_secs(59), p));
        assert!(idle_code_due(t0, None, t0 + Duration::from_secs(60), p));
        assert!(!idle_code_due(t0, Some(t0 + Duration::from_secs(60)), t0 + Duration::from_secs(100), p), "a minute after the last one sent");
        assert!(idle_code_due(t0, Some(t0 + Duration::from_secs(60)), t0 + Duration::from_secs(120), p));
    }

    #[test]
    fn a_visible_split_is_looked_at() {
        assert!(looked_at(true, true), "Termurion in front, the pane's tab shown (focused or not)");
        assert!(!looked_at(false, true), "Termurion in the background");
        assert!(!looked_at(true, false), "another tab");
    }

    #[test]
    fn times_from_settings_are_safe() {
        use std::time::Duration;
        assert_eq!(safe_secs(-1.0, 1.0, 86400.0), Duration::from_secs(1));
        assert_eq!(safe_secs(1e30, 1.0, 86400.0), Duration::from_secs(86400));
        assert_eq!(safe_secs(f64::NAN, 1.0, 86400.0), Duration::from_secs(1));
        assert_eq!(safe_secs(5.0, 1.0, 86400.0), Duration::from_secs(5));
    }

    #[test]
    fn conemu_osc9_is_not_a_notification() {
        let mut s = crate::screen::Screen::new(20, 4);
        s.feed(b"\x1b]9;9;\"C:\\Users\\me\"\x07\x1b]9;1;500\x07");
        assert!(!s.take_requests().iter().any(|r| matches!(r, crate::screen::Request::Notify { .. })));
        assert_eq!(s.shell().cwd.as_deref(), Some("C:\\Users\\me"), "9;9 reports the folder");
    }
}
