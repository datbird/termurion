//! Prevent Sleep (13p, `SPC:106-188`): the one request is held while any live or buried session
//! whose profile has Prevent Sleep has not exited (and the PC is on power, or
//! PreventSleepOnBatteryToo). Looked at on every pass of the loop against a fingerprint (the
//! count, the power line, the key), so a pane's exit, a profile edit, an Undo Close stash or
//! restore and a tmux pane are all seen without a call site of their own (P16).

use super::*;

impl App {
    /// The sessions asking for Prevent Sleep: a stashed pane is not in `panes`, so it stops
    /// asking and Undo restores it.
    fn sleep_requesters(&self) -> usize {
        let panes: Vec<(bool, bool)> = self.panes.iter().map(|(id, p)| (self.profile_of(*id).is_some_and(|pr| pr.bool("Prevent Sleep")), p.exited.is_some())).collect();
        crate::sleep_guard::requesting(&panes)
    }

    /// Takes or drops the request when the fingerprint changed and pushes the status line to an
    /// open Settings window. Returns when the power line is due to be looked at again.
    pub(super) fn recompute_sleep(&mut self, now: Instant) -> Option<Instant> {
        let (requesting, battery_too) = (self.sleep_requesters(), self.globals.bool("PreventSleepOnBatteryToo"));
        // An unknown power line counts as on power (Decision).
        if let Some(d) = self.sleep_tracker.look(now, requesting, battery_too, || crate::power::sample().is_none_or(|s| s.on_ac)) {
            self.sleep.set(d.holding > 0);
            self.sleep_status = crate::sleep_guard::status_text(d.holding, d.requesting);
            for s in self.settings.iter_mut().chain(self.profiles_win.iter_mut()) {
                s.sleep_status = self.sleep_status.clone();
                s.request_redraw();
            }
        }
        self.sleep_tracker.due()
    }
}

#[cfg(test)]
mod tests {
    /// The checkbox is an ordinary profile row (a click writes the key and sets Edit::Changed, which
    /// refreshes and wakes the loop), and a restart or an undone close is seen on the next pass:
    /// the count follows the panes, so each takes effect without a call site of its own (iTerm2
    /// 0f4c69c52, 065289754). This keeps that so: the key is a bool row of the Session tab, the pass
    /// looks at the panes each time, and the sequence below holds the request exactly when it should.
    #[test]
    fn prevent_sleep_takes_effect_on_click_and_after_restart_session() {
        use crate::sleep_guard::{Decision, Tracker, requesting};
        use std::time::Instant;
        let row = crate::schema::find("Prevent Sleep").expect("the checkbox is a profile row");
        assert_eq!((row.kind, row.tab.as_str()), (crate::schema::Kind::Bool, "Session"));
        let m = include_str!("mod.rs");
        assert!(m.contains("let sleep_due = self.recompute_sleep(Instant::now());"), "looked at on every pass");
        let me = include_str!("sleep_ui.rs").split("#[cfg(test)]").next().unwrap();
        assert!(me.contains("self.panes.iter().map(") && me.contains("p.exited.is_some()"), "the count reads the panes' own exit state");
        let t0 = Instant::now();
        let mut t = Tracker::default();
        let mut pass = |panes: &[(bool, bool)]| t.look(t0, requesting(panes), false, || true);
        assert_eq!(pass(&[(false, false)]), Some(Decision { holding: 0, requesting: 0 }), "a session without the key");
        // The click: the key is on, the next pass holds the request.
        assert_eq!(pass(&[(true, false)]), Some(Decision { holding: 1, requesting: 1 }));
        // The shell exits: released.
        assert_eq!(pass(&[(true, true)]), Some(Decision { holding: 0, requesting: 0 }));
        // Restart Session starts a new shell in the same pane (exited cleared): held again.
        assert_eq!(pass(&[(true, false)]), Some(Decision { holding: 1, requesting: 1 }));
        // A restart over a live shell never lets go (the same fingerprint).
        assert_eq!(pass(&[(true, false)]), None);
        // Close for Undo Close takes the pane out of the list, Undo Close puts it back.
        assert_eq!(pass(&[]), Some(Decision { holding: 0, requesting: 0 }));
        assert_eq!(pass(&[(true, false)]), Some(Decision { holding: 1, requesting: 1 }));
    }

    /// The request is looked at in the loop's wake pass, folded into the one `wake` array.
    #[test]
    fn sleep_is_wired_into_the_wake() {
        let m = include_str!("mod.rs");
        assert!(m.contains("let sleep_due = self.recompute_sleep(Instant::now());"));
        assert!(m.contains("flicker_due, progress_due, sleep_due,"), "folded into the one wake array");
        assert!(m.contains("sleep: Default::default(),") && m.contains("s.sleep_status = self.sleep_status.clone();"));
        let me = include_str!("sleep_ui.rs").split("#[cfg(test)]").next().unwrap();
        assert!(!me.contains("thread::spawn") && !me.contains("set_timer"), "no second timer");
        assert!(include_str!("../settings_ui.rs").contains("s.key == \"Prevent Sleep\""));
    }
}
