//! OSC 21337, iTerm2's tab status: `key=value;key=value` with `\;` and `\\` escapes. The
//! keys are `indicator` (a colored dot), `status` (text), `status-color`, and `detail`. A
//! tab shows the focused pane's status, or else the one that matches the highest priority.

use alacritty_terminal::vte::ansi::Rgb;

/// The fields of a payload, unescaped. A field without `=` has an empty value.
pub fn parse(payload: &str) -> Vec<(String, String)> {
    let mut fields = vec![String::new()];
    let mut chars = payload.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some(';') => fields.last_mut().unwrap().push(';'),
                Some('\\') => fields.last_mut().unwrap().push('\\'),
                Some(other) => {
                    let f = fields.last_mut().unwrap();
                    f.push('\\');
                    f.push(other);
                }
                None => fields.last_mut().unwrap().push('\\'),
            },
            ';' => fields.push(String::new()),
            c => fields.last_mut().unwrap().push(c),
        }
    }
    fields
        .into_iter()
        .filter(|f| !f.is_empty())
        .map(|f| match f.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (f, String::new()),
        })
        .collect()
}

/// An xterm color: `rgb:r/g/b` (1 to 4 hex digits each) or `#rgb`, `#rrggbb`, `#rrrgggbbb`,
/// `#rrrrggggbbbb`.
pub fn xterm_color(s: &str) -> Option<Rgb> {
    // One component of 1 to 4 hex digits, scaled to 8 bits.
    let part = |h: &str| -> Option<u8> {
        if h.is_empty() || h.len() > 4 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(h, 16).ok()?;
        let max = (1u32 << (4 * h.len())) - 1;
        Some(((v * 255 + max / 2) / max) as u8)
    };
    if let Some(rest) = s.strip_prefix("rgb:") {
        let p: Vec<&str> = rest.split('/').collect();
        return match p[..] {
            [r, g, b] => Some(Rgb { r: part(r)?, g: part(g)?, b: part(b)? }),
            _ => None,
        };
    }
    let hex = s.strip_prefix('#')?;
    if hex.is_empty() || hex.len() % 3 != 0 || hex.len() > 12 {
        return None;
    }
    let n = hex.len() / 3;
    // `#` forms take the leading digits of each component.
    let lead = |i: usize| -> Option<u8> {
        let t = &hex[i * n..(i + 1) * n];
        if n == 1 { part(t) } else { u8::from_str_radix(&t[..2], 16).ok() }
    };
    Some(Rgb { r: lead(0)?, g: lead(1)?, b: lead(2)? })
}

/// Why a status that was true when it was set can stop being true on its own
/// (`VT100TabStatusExpirationReason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpiresOn {
    ProgressEnd,
}

/// An incremental update from OSC 21337 or `iterm2.set_status`, carrying visible fields,
/// background task count, and optional expiration with fallback (`VT100TabStatusUpdate`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Update {
    pub pairs: Vec<(String, String)>,
    pub expires_on: Option<ExpiresOn>,
    pub fallback: Option<Vec<(String, String)>>,
    pub background_tasks: Option<i64>,
    pub turn_open: Option<Option<bool>>,
    pub required_turn_open: Option<bool>,
}

impl Update {
    /// Clears all visible status fields while leaving background tasks untouched.
    pub fn clear() -> Vec<(String, String)> {
        ["indicator", "status", "status-color", "detail"].into_iter().map(|k| (k.to_string(), String::new())).collect()
    }

    /// Bookkeeping-only update (count, turn flag, and preconditions) with no visible fields
    /// (`VT100TabStatusUpdate.bookkeepingOnly`).
    pub fn bookkeeping_only(&self) -> Self {
        Self {
            background_tasks: self.background_tasks,
            turn_open: self.turn_open,
            required_turn_open: self.required_turn_open,
            ..Default::default()
        }
    }

    /// True when the update's preconditions hold against `status`.
    pub fn preconditions_hold(&self, status: &Status) -> bool {
        self.required_turn_open.is_none_or(|req| status.turn_open == Some(req))
    }

    /// True when the update asserts something about the session's status (visible fields or
    /// expiration), rather than only parking bookkeeping (`VT100TabStatusUpdate.assertsStatus`).
    pub fn asserts_status(&self) -> bool {
        !self.pairs.is_empty() || self.expires_on.is_some()
    }

    /// Parses an OSC 21337 payload, including `expires-on` and `then-*` fallback fields
    /// (`VT100Terminal.tabStatusUpdateForOSC21337Payload:`).
    pub fn parse_osc(payload: &str) -> Self {
        let mut out = Update::default();
        let mut fallback: Vec<(String, String)> = Vec::new();
        for (k, v) in parse(payload) {
            if k == "expires-on" {
                out.expires_on = if v == "progress-end" { Some(ExpiresOn::ProgressEnd) } else { None };
                continue;
            }
            if let Some(rest) = k.strip_prefix("then-") {
                if Self::known_field(rest, &v) {
                    fallback.push((rest.to_string(), v));
                }
                continue;
            }
            if matches!(k.as_str(), "indicator" | "status" | "status-color" | "detail") {
                out.pairs.push((k, v));
            }
        }
        if out.expires_on == Some(ExpiresOn::ProgressEnd) {
            out.fallback = Some(if fallback.is_empty() { Self::clear() } else { fallback });
        }
        out
    }

    fn known_field(key: &str, value: &str) -> bool {
        match key {
            "indicator" | "status-color" => value.is_empty() || xterm_color(value).is_some(),
            "status" | "detail" => true,
            _ => false,
        }
    }
}

/// A pane's status. Each field is absent until set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub indicator: Option<String>,
    pub status: Option<String>,
    pub status_color: Option<String>,
    pub detail: Option<String>,
    /// Claude Code's still-running background tasks, kept for a later idle prompt
    /// (`iTermSessionTabStatus.backgroundTaskCount`): RAM only, never part of what a status shows.
    pub background_tasks: i64,
    /// Whether the reporting agent's turn is open (`None` = unknown): RAM only, never part of
    /// what a status shows (`iTermSessionTabStatus.turnOpen`).
    pub turn_open: Option<bool>,
    /// When this status stops being true on its own (`VT100TabStatusExpirationReason`).
    pub expires_on: Option<ExpiresOn>,
}

pub type TabStatus = Status;

impl Status {
    /// The dot color to draw (`iTermSessionTabStatus.displayIndicatorColor`): the first
    /// matching pattern's override when an indicator dot exists, else the program's color.
    /// Never adds a dot when none was sent.
    pub fn display_dot_color(&self, patterns: &[crate::status_tool::Pattern]) -> Option<Rgb> {
        let program = self.indicator.as_deref().and_then(xterm_color)?;
        Some(crate::status_tool::dot_color_override(self.status.as_deref(), patterns).unwrap_or(program))
    }

    /// The status text color to draw (`iTermSessionTabStatus.displayStatusTextColor`): the
    /// first matching pattern's override (even without a program text color), else the
    /// program's text color.
    pub fn display_text_color(&self, patterns: &[crate::status_tool::Pattern]) -> Option<Rgb> {
        crate::status_tool::text_color_override(self.status.as_deref(), patterns)
            .or_else(|| self.status_color.as_deref().and_then(xterm_color))
    }

    /// Stores the background task count (`max(0, n)`); true when it changed.
    pub fn set_background_tasks(&mut self, n: i64) -> bool {
        let n = n.max(0);
        let changed = self.background_tasks != n;
        self.background_tasks = n;
        changed
    }

    /// Applies fields: a missing key leaves its field, an empty value clears it, a value sets
    /// it; unknown keys are ignored. True when something visible changed.
    pub fn apply(&mut self, pairs: &[(String, String)]) -> bool {
        let before = (self.indicator.clone(), self.status.clone(), self.status_color.clone(), self.detail.clone());
        for (k, v) in pairs {
            let field = match k.as_str() {
                "indicator" => &mut self.indicator,
                "status" => &mut self.status,
                "status-color" => &mut self.status_color,
                "detail" => &mut self.detail,
                _ => continue,
            };
            *field = (!v.is_empty()).then(|| v.clone());
        }
        (self.indicator.as_ref(), self.status.as_ref(), self.status_color.as_ref(), self.detail.as_ref()) != (before.0.as_ref(), before.1.as_ref(), before.2.as_ref(), before.3.as_ref())
    }

    /// No text, indicator, color or detail; the background count and expiration are not part of
    /// a visible status (`hasActiveStatus` ignores them).
    pub fn is_empty(&self) -> bool {
        self.indicator.is_none() && self.status.is_none() && self.status_color.is_none() && self.detail.is_none()
    }

    /// Text or an indicator is set: a color or a detail alone is no status
    /// (`iTermSessionTabStatus.hasActiveStatus`).
    pub fn is_active(&self) -> bool {
        self.indicator.is_some() || self.status.as_deref().is_some_and(|t| !t.is_empty())
    }
}

/// Governs a session's tab status expiration and keypress acknowledgment (`iTermTabStatusController`).
#[derive(Clone, Debug)]
pub struct Controller {
    progress_end_delay: std::time::Duration,
    armed_fallback: Option<Vec<(String, String)>>,
    generation: u64,
    progress_was_running: bool,
    head_start_elapsed: bool,
    operation_end_generation: u64,
    pending_deadline: Option<std::time::Instant>,
    acknowledged_gen: Option<u64>,
}

impl Default for Controller {
    fn default() -> Self {
        Self {
            progress_end_delay: std::time::Duration::from_secs(3),
            armed_fallback: None,
            generation: 0,
            progress_was_running: false,
            head_start_elapsed: false,
            operation_end_generation: 0,
            pending_deadline: None,
            acknowledged_gen: None,
        }
    }
}

impl Controller {
    /// Applies `update` to `status`; returns true when visible fields or bookkeeping changed.
    pub fn apply(&mut self, status: &mut Status, update: Update) -> bool {
        if !update.preconditions_hold(status) {
            return false;
        }
        let asserts = update.asserts_status();
        if asserts {
            let previous_was_held = status.expires_on.is_some() && self.head_start_elapsed && self.generation == self.operation_end_generation && status.background_tasks > 0;
            self.armed_fallback = None;
            status.expires_on = update.expires_on;
            if update.expires_on == Some(ExpiresOn::ProgressEnd) {
                self.armed_fallback = update.fallback.or_else(|| Some(Update::clear()));
            }
            self.pending_deadline = None;
            self.generation = self.generation.wrapping_add(1);
            if previous_was_held && status.expires_on.is_some() {
                self.operation_end_generation = self.generation;
            }
        }
        let mut changed = status.apply(&update.pairs);
        if let Some(t) = update.turn_open
            && status.turn_open != t
        {
            status.turn_open = t;
            changed = true;
        }
        if let Some(n) = update.background_tasks {
            changed |= status.set_background_tasks(n);
            if !asserts && self.head_start_elapsed && self.generation == self.operation_end_generation {
                changed |= self.expire_now(status);
            }
        }
        changed
    }

    /// Updates `background_tasks` as bookkeeping at `now`, releasing a held expiration if due.
    pub fn set_background_tasks(&mut self, status: &mut Status, n: i64, now: std::time::Instant) -> bool {
        let expired = self.tick(status, now);
        let mut changed = status.set_background_tasks(n);
        if self.head_start_elapsed && self.generation == self.operation_end_generation {
            changed |= self.expire_now(status);
        }
        expired || changed
    }

    /// Records a progress protocol state (`progressProtocolDidReport:`); explicit OSC 9;4,
    /// `set_status` `progress`, and `expire_progress` (15-second bar timeout) belong here,
    /// never screen reset.
    pub fn progress_protocol_did_report(&mut self, status: &Status, p: crate::progress::Progress, now: std::time::Instant) {
        if !Self::ends_operation(p) {
            self.progress_was_running = true;
            self.head_start_elapsed = false;
            self.pending_deadline = None;
            self.generation = self.generation.wrapping_add(1);
            return;
        }
        if !self.progress_was_running {
            return;
        }
        self.progress_was_running = false;
        self.generation = self.generation.wrapping_add(1);
        self.operation_end_generation = self.generation;
        if status.expires_on == Some(ExpiresOn::ProgressEnd) {
            self.pending_deadline = Some(now + self.progress_end_delay);
        }
    }

    /// Fires a pending expiration once its head start has elapsed; returns true if `status` changed.
    pub fn tick(&mut self, status: &mut Status, now: std::time::Instant) -> bool {
        if self.pending_deadline.is_some_and(|d| now >= d) {
            self.pending_deadline = None;
            self.head_start_elapsed = true;
            return self.expire_now(status);
        }
        false
    }

    pub fn deadline(&self) -> Option<std::time::Instant> {
        self.pending_deadline
    }

    /// Clears any armed expiration without dropping `progress_was_running`.
    pub fn clear(&mut self, status: &mut Status) {
        self.armed_fallback = None;
        self.pending_deadline = None;
        self.generation = self.generation.wrapping_add(1);
        status.expires_on = None;
    }

    /// Resets all status and progress-protocol tracking when the program exits.
    pub fn program_did_exit(&mut self, status: &mut Status) {
        *status = Status::default();
        self.armed_fallback = None;
        self.pending_deadline = None;
        self.generation = self.generation.wrapping_add(1);
        self.progress_was_running = false;
        self.head_start_elapsed = false;
        self.operation_end_generation = 0;
        self.acknowledged_gen = None;
    }

    /// Typing in a session showing `done` or `error` turns it `idle`, keeping `detail`
    /// (`TabStatusController.userDidPressKey`).
    pub fn user_did_press_key(&mut self, status: &mut Status) -> bool {
        let Some(text) = status.status.as_deref() else { return false };
        if !matches!(text.to_lowercase().as_str(), "done" | "error") {
            return false;
        }
        let pairs = vec![
            ("status".to_string(), "idle".to_string()),
            ("indicator".to_string(), "#00d75f".to_string()),
            ("status-color".to_string(), "#888888".to_string()),
        ];
        self.apply(status, Update { pairs, ..Default::default() })
    }

    pub fn mark_acknowledged(&mut self, generation: u64) {
        self.acknowledged_gen = Some(generation);
    }

    pub fn clear_acknowledged(&mut self) {
        self.acknowledged_gen = None;
    }

    pub fn is_acknowledged(&self, current_gen: u64) -> bool {
        self.acknowledged_gen == Some(current_gen)
    }

    fn ends_operation(p: crate::progress::Progress) -> bool {
        use crate::progress::Progress;
        matches!(p, Progress::Stopped | Progress::Error | Progress::ErrorAt(_))
    }

    fn expire_now(&mut self, status: &mut Status) -> bool {
        if status.expires_on != Some(ExpiresOn::ProgressEnd) || status.background_tasks != 0 {
            return false;
        }
        let Some(fallback) = self.armed_fallback.take() else { return false };
        status.expires_on = None;
        status.apply(&fallback)
    }
}

/// iTerm2's default priority patterns, highest first.
pub const PRIORITIES: [&str; 6] = ["wait", "done", "error", "work", "background", "idle"];

/// The status a tab shows: the focused pane's if it has one, else the other panes' status
/// whose text matches the earliest priority pattern (case-insensitive substring). A status
/// with no text ranks below every pattern, matched or not (`count + 1`; `SPS:86-97`).
pub fn aggregate<'a>(focused: Option<&'a Status>, others: &[&'a Status], priorities: &[&str]) -> Option<&'a Status> {
    if let Some(f) = focused.filter(|f| !f.is_empty()) {
        return Some(f);
    }
    let rank = |s: &Status| match s.status.as_deref() {
        Some(text) => {
            let text = text.to_lowercase();
            priorities.iter().position(|p| !p.is_empty() && text.contains(&p.to_lowercase())).unwrap_or(priorities.len())
        }
        None => priorities.len() + 1,
    };
    others.iter().copied().filter(|s| !s.is_empty()).enumerate().min_by_key(|(i, s)| (rank(s), *i)).map(|(_, s)| s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Screen;

    fn kv(k: &str, v: &str) -> (String, String) {
        (k.to_string(), v.to_string())
    }

    #[test]
    fn tab_status_parses_escapes() {
        assert_eq!(parse(r"status=a\;b;detail=c\\d"), vec![kv("status", "a;b"), kv("detail", r"c\d")]);
        assert_eq!(parse(r"status=x\ny;indicator"), vec![kv("status", r"x\ny"), kv("indicator", "")]);
        assert_eq!(parse("status=a=b"), vec![kv("status", "a=b")], "splits at the first =");
        assert_eq!(xterm_color("rgb:ff/80/00"), Some(Rgb { r: 255, g: 128, b: 0 }));
        assert_eq!(xterm_color("rgb:f/8/0"), Some(Rgb { r: 255, g: 136, b: 0 }));
        assert_eq!(xterm_color("rgb:ffff/0000/8080"), Some(Rgb { r: 255, g: 0, b: 128 }));
        assert_eq!(xterm_color("#0f0"), Some(Rgb { r: 0, g: 255, b: 0 }));
        assert_eq!(xterm_color("#102030"), Some(Rgb { r: 0x10, g: 0x20, b: 0x30 }));
        assert_eq!(xterm_color("red"), None);
        let mut st = Status::default();
        assert!(!st.apply(&[kv("bogus", "1")]), "unknown keys change nothing");
    }

    #[test]
    fn fields_are_tri_state() {
        let mut st = Status::default();
        assert!(st.apply(&[kv("status", "working"), kv("indicator", "#00ff00")]));
        assert!(st.apply(&[kv("detail", "x")]));
        assert_eq!(st.status.as_deref(), Some("working"), "absent keys stay");
        assert!(st.apply(&[kv("status", "")]));
        assert_eq!(st.status, None, "empty clears");
        assert!(!st.apply(&[kv("detail", "x")]), "same value: no change");
    }

    #[test]
    fn focused_pane_wins_then_priority() {
        let s = |t: &str| Status { status: Some(t.to_string()), ..Status::default() };
        let (idle, waiting, working) = (s("Idle"), s("Waiting for input"), s("working hard"));
        let empty = Status::default();
        assert_eq!(aggregate(Some(&idle), &[&waiting], &PRIORITIES), Some(&idle));
        assert_eq!(aggregate(Some(&empty), &[&idle, &working, &waiting], &PRIORITIES), Some(&waiting));
        assert_eq!(aggregate(None, &[&idle, &working], &PRIORITIES), Some(&working));
        let other = s("compiling");
        assert_eq!(aggregate(None, &[&other, &idle], &PRIORITIES), Some(&idle), "a match beats no match");
        assert_eq!(aggregate(None, &[&other], &PRIORITIES), Some(&other));
        assert_eq!(aggregate(None, &[&empty], &PRIORITIES), None);
    }

    #[test]
    fn a_status_needs_text_or_an_indicator() {
        let s = |k: &str, v: &str| {
            let mut st = Status::default();
            st.apply(&[kv(k, v)]);
            st
        };
        assert!(s("status", "busy").is_active());
        assert!(s("indicator", "#ff0000").is_active());
        assert!(!s("detail", "x").is_active());
        assert!(!s("status-color", "#ff0000").is_active());
        assert!(!Status::default().is_active());
    }

    /// The count follows iTerm2: stored as `max(0, n)`, no part of an empty status, cleared with an
    /// active status at a prompt and left alone when the status is inactive (`PTYSession.m:25702-25705`).
    #[test]
    fn background_tasks_follow_iterm2() {
        let mut st = Status::default();
        assert!(!st.set_background_tasks(-3), "a negative count stores 0: no change");
        assert_eq!(st.background_tasks, 0);
        assert!(st.set_background_tasks(4));
        assert!(!st.set_background_tasks(4));
        assert!(st.is_empty() && !st.is_active(), "the count is no status");
        assert!(!st.apply(&[kv("detail", "")]), "apply leaves it");
        assert_eq!(st.background_tasks, 4);
        assert!(st.set_background_tasks(-1));
        assert_eq!(st.background_tasks, 0);
        let mut sc = Screen::new(20, 4);
        assert!(sc.set_tab_background_tasks(4));
        let before = sc.tab_status_gen;
        sc.clear_tab_status();
        assert_eq!(sc.tab_status.background_tasks, 4, "an inactive status keeps its count");
        sc.apply_tab_status(&[kv("detail", "x")]);
        sc.clear_tab_status();
        assert_eq!(sc.tab_status.background_tasks, 4, "a detail alone is no active status");
        assert!(sc.tab_status_gen > before);
        sc.apply_tab_status(&[kv("status", "working")]);
        sc.clear_tab_status();
        assert_eq!(sc.tab_status, Status::default(), "an active status clears with its count");
        let mut other = Screen::new(20, 4);
        other.feed(b"\x1b]21337;status=busy\x07");
        other.set_tab_background_tasks(2);
        other.feed(b"\x1b]133;A\x07");
        assert_eq!(other.tab_status.background_tasks, 0);
    }

    /// TWEAKS 4c: an OSC 21337 status is the one the pass in `tick_status_change` reads, so it
    /// raises the pattern notification (`should_notify`) and the taskbar count (`is_waiting`)
    /// as a Set Tab Status trigger's does. (The parity note called both missing; they were wired
    /// in the Session Status tool and never recorded.)
    #[test]
    fn osc_21337_status_reaches_the_notification_and_the_badge() {
        let mut sc = Screen::new(20, 4);
        sc.feed(b"\x1b]21337;status=Waiting for input\x07");
        let text = sc.tab_status.status.clone();
        assert_eq!(text.as_deref(), Some("Waiting for input"));
        let pats = crate::status_tool::load_patterns(None, None);
        let names: Vec<&str> = pats.iter().map(|p| p.pattern.as_str()).collect();
        assert!(crate::bell_badge::is_waiting(text.as_deref(), &names), "the highest-priority pattern counts on the taskbar");
        let notify = [crate::status_tool::Pattern::new("waiting", true)];
        assert!(crate::status_tool::should_notify(text.as_deref(), &notify), "a pattern flagged to notify raises one");
        let alerts = include_str!("app/alerts_ui.rs");
        let tick = &alerts[alerts.find("fn tick_status_change").unwrap()..];
        let tick = &tick[..tick.find("\n    }\n").unwrap()];
        assert!(tick.contains("p.own().tab_status.status") && tick.contains("bell_badge::is_waiting") && tick.contains("self.status_changes(&changes)"));
        let more = include_str!("app/toolbelt_more_ui.rs");
        let changes = &more[more.find("fn status_changes").unwrap()..];
        assert!(changes[..changes.find("\n    }\n").unwrap()].contains("should_notify") && changes.contains("show_notification("));
    }

    #[test]
    fn prompt_start_clears_status() {
        let mut sc = Screen::new(20, 4);
        sc.feed(b"\x1b]21337;status=busy;indicator=#ff0000\x07");
        assert_eq!(sc.tab_status.status.as_deref(), Some("busy"));
        sc.feed(b"\x1b]133;A\x07");
        assert!(sc.tab_status.is_empty());
    }
    /// Each change moves the status's generation, past every other screen's; no change, or
    /// a prompt with nothing to clear, leaves it.
    #[test]
    fn status_changes_move_the_generation() {
        let mut sc = Screen::new(20, 4);
        let mut other = Screen::new(20, 4);
        assert_eq!(sc.tab_status_gen, 0);
        sc.feed(b"\x1b]21337;status=busy\x07");
        let first = sc.tab_status_gen;
        assert!(first > 0);
        sc.feed(b"\x1b]21337;status=busy\x07");
        assert_eq!(sc.tab_status_gen, first, "the same status again is no change");
        other.feed(b"\x1b]21337;detail=x\x07");
        assert!(other.tab_status_gen > first, "a later change on another screen ranks newer");
        sc.feed(b"\x1b]133;A\x07");
        let cleared = sc.tab_status_gen;
        assert!(cleared > other.tab_status_gen);
        sc.feed(b"\x1b]133;A\x07");
        assert_eq!(sc.tab_status_gen, cleared, "nothing to clear");
    }

    #[test]
    fn secondary_prompts_keep_the_status() {
        let mut sc = Screen::new(20, 4);
        sc.feed(b"\x1b]21337;status=busy\x07\x1b]133;A;k=s\x07\x1b]133;P;k=c\x07");
        assert_eq!(sc.tab_status.status.as_deref(), Some("busy"));
    }

    #[test]
    fn typing_in_a_done_session_turns_it_idle_without_notifying() {
        let mut sc = Screen::new(20, 4);
        sc.feed(b"\x1b]21337;status=done;indicator=#00d75f;detail=All tests pass\x07");
        assert_eq!(sc.tab_status.status.as_deref(), Some("done"));
        assert!(sc.acknowledge_status_key());
        assert_eq!(sc.tab_status.status.as_deref(), Some("idle"));
        assert_eq!(sc.tab_status.detail.as_deref(), Some("All tests pass"));
        assert_eq!(sc.tab_status.indicator.as_deref(), Some("#00d75f"));
        assert_eq!(sc.tab_status.status_color.as_deref(), Some("#888888"));
        assert!(sc.status_is_acknowledged());

        // Error also turns idle on keypress.
        sc.feed(b"\x1b]21337;status=error\x07");
        assert!(!sc.status_is_acknowledged(), "a new program report clears the acknowledgment mark");
        assert!(sc.acknowledge_status_key());
        assert_eq!(sc.tab_status.status.as_deref(), Some("idle"));
        assert!(sc.status_is_acknowledged());

        // Other statuses and absent statuses stay alone.
        for text in ["working", "waiting", "idle", "Deploying"] {
            sc.feed(format!("\x1b]21337;status={text}\x07").as_bytes());
            let before = sc.tab_status_gen;
            assert!(!sc.acknowledge_status_key(), "{text}");
            assert_eq!(sc.tab_status.status.as_deref(), Some(text));
            assert_eq!(sc.tab_status_gen, before);
        }
        let mut empty = Screen::new(20, 4);
        assert!(!empty.acknowledge_status_key());
        assert!(empty.tab_status.is_empty());
    }

    #[test]
    fn a_status_expires_when_its_progress_ends() {
        use std::time::{Duration, Instant};
        let t0 = Instant::now();
        let mut sc = Screen::new(20, 4);
        sc.feed(b"\x1b]21337;status=working;expires-on=progress-end;then-status=idle;then-detail=\x07");
        assert_eq!(sc.tab_status.expires_on, Some(ExpiresOn::ProgressEnd));

        // Stop without prior running does nothing.
        sc.feed(b"\x1b]9;4;0\x07");
        assert!(!sc.tick_tab_status(t0 + Duration::from_secs(10)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("working"));

        // Indeterminate then stopped expires after 3s head start.
        sc.feed(b"\x1b]9;4;3\x07");
        sc.feed(b"\x1b]9;4;0\x07");
        assert!(!sc.tick_tab_status(t0 + Duration::from_secs(2)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("working"));
        assert!(sc.tick_tab_status(t0 + Duration::from_secs(4)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("idle"));
        assert_eq!(sc.tab_status.expires_on, None);

        // Background tasks hold expiration past head start and release when 0.
        sc.feed(b"\x1b]21337;status=working;expires-on=progress-end\x07");
        sc.set_tab_background_tasks(2);
        sc.feed(b"\x1b]9;4;3\x07\x1b]9;4;0\x07");
        assert!(!sc.tick_tab_status(t0 + Duration::from_secs(4)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("working"));
        sc.set_tab_background_tasks_at(0, t0 + Duration::from_secs(5));
        assert!(sc.tab_status.is_empty(), "no then-* clears the status");

        // Error ends the operation; paused and percentage do not.
        sc.feed(b"\x1b]21337;status=working;expires-on=progress-end;then-status=idle\x07");
        sc.feed(b"\x1b]9;4;3\x07\x1b]9;4;4;50\x07");
        assert!(!sc.tick_tab_status(t0 + Duration::from_secs(10)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("working"));
        sc.feed(b"\x1b]9;4;2\x07");
        assert!(sc.tick_tab_status(t0 + Duration::from_secs(14)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("idle"));

        // cc_status scopes turn statuses to the turn.
        let u = crate::cc_status::map(&serde_json::json!({"hook_event_name": "PreToolUse"}), &mut || 0).unwrap();
        assert!(u.expires_on_progress_end);
        assert!(u.invocation().contains("expires_on: \"progress-end\""));
        let stop = crate::cc_status::map(&serde_json::json!({"hook_event_name": "Stop"}), &mut || 0).unwrap();
        assert!(!stop.expires_on_progress_end);
    }

    #[test]
    fn an_unknown_expires_on_is_refused_with_iterm2s_text() {
        use std::collections::BTreeMap;
        let args = |pairs: &[(&str, &str)]| -> BTreeMap<String, crate::expr::Value> {
            pairs.iter().map(|(k, v)| (k.to_string(), serde_json::json!(v))).collect()
        };
        let err = crate::builtin_fns::parse_set_status(&args(&[("expires_on", "tomorrow")])).unwrap_err();
        assert_eq!(err, "Unknown expires_on \u{201c}tomorrow\u{201d}. The only supported value is progress-end.");
        let err = crate::builtin_fns::parse_set_status(&args(&[("then_status", "idle")])).unwrap_err();
        assert_eq!(err, "The then_ arguments only mean something with expires_on, which was not given.");
        let err = crate::builtin_fns::parse_set_status(&args(&[("progress", "half")])).unwrap_err();
        assert_eq!(err, "Unknown progress \u{201c}half\u{201d}. The supported values are running and stopped.");
        let ok = crate::builtin_fns::parse_set_status(&args(&[("status", "working"), ("expires_on", "progress-end"), ("then_status", "idle"), ("progress", "running")])).unwrap();
        assert_eq!(ok.expires_on, Some(ExpiresOn::ProgressEnd));
        assert_eq!(ok.progress, Some(crate::progress::Progress::Indeterminate));
    }

    #[test]
    fn a_restored_status_shows_on_the_tab() {
        let mut saved = toml::Table::new();
        let st = Status {
            indicator: Some("#ff9500".into()),
            status: Some("working".into()),
            status_color: Some("#ff9500".into()),
            detail: Some("running tests".into()),
            background_tasks: 3,
            turn_open: None,
            expires_on: Some(ExpiresOn::ProgressEnd),
        };
        crate::restore_state::save_tab_status(&mut saved, &st);
        let restored = crate::restore_state::load_tab_status(&toml::Value::Table(saved)).expect("restored tab status");
        assert_eq!(restored.indicator.as_deref(), Some("#ff9500"));
        assert_eq!(restored.status.as_deref(), Some("working"));
        assert_eq!(restored.status_color.as_deref(), Some("#ff9500"));
        assert_eq!(restored.detail.as_deref(), Some("running tests"));
        assert_eq!(restored.background_tasks, 0, "background tasks are RAM only");
        assert_eq!(restored.expires_on, None, "expiration is not restored");

        let mut sc = Screen::new(20, 4);
        assert_eq!(sc.tab_status_gen, 0);
        sc.restore_tab_status(restored);
        assert!(sc.tab_status_gen > 0, "adopting a restored status notifies listeners");
        assert_eq!(sc.tab_status.status.as_deref(), Some("working"));

        let arrange = include_str!("app/arrange_ui.rs");
        assert!(arrange.contains("save_tab_status") && arrange.contains("load_tab_status") && arrange.contains("restore_tab_status"));
    }

    #[test]
    fn expire_progress_expires_an_expiring_status() {
        use std::time::{Duration, Instant};
        let mut sc = Screen::new(20, 4);
        sc.feed(b"\x1b]21337;status=working;expires-on=progress-end;then-status=idle\x07\x1b]9;4;3\x07");
        let generation = sc.progress_gen;
        assert!(sc.expire_progress(crate::progress::Progress::Indeterminate, generation));
        let deadline = sc.tab_status_deadline().expect("15-second bar timeout arms progress-end expiration");
        assert!(!sc.tick_tab_status(deadline - Duration::from_secs(1)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("working"));
        assert!(sc.tick_tab_status(deadline + Duration::from_millis(1)));
        assert_eq!(sc.tab_status.status.as_deref(), Some("idle"));
        assert_eq!(sc.tab_status.expires_on, None);

        // App::about_to_wait runs tick_tab_status after tick_progress so a timeout-armed
        // deadline is included in other_dues.
        let app = include_str!("app/mod.rs");
        let progress_pos = app.find("self.tick_progress();").unwrap();
        let tab_status_pos = app.find("let tab_status_due = self.tick_tab_status();").unwrap();
        let dues_pos = app.find("let other_dues =").unwrap();
        assert!(progress_pos < tab_status_pos && tab_status_pos < dues_pos);
        let _ = Instant::now();
    }
}
