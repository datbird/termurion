//! App-wide session snooze state (indefinite and timed) and collapsed tab group attention
//! ranking (upstream `iTerm2 3c658db0b` and `99efdd29c`).

use std::collections::BTreeMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Arrangement dictionary key next to `"Tab Status"` (`SESSION_ARRANGEMENT_SNOOZE`).
pub const ARRANGEMENT_KEY: &str = "Snooze";
/// Timed snooze deadline key inside the `"Snooze"` arrangement dictionary.
pub const DEADLINE_KEY: &str = "Deadline";

/// Remembered custom snooze duration in minutes (`NoSyncCustomSnoozeDurationMinutes`).
pub const CUSTOM_DURATION_KEY: &str = "NoSyncCustomSnoozeDurationMinutes";
pub const DEFAULT_CUSTOM_MINUTES: i64 = 90;
pub const MAX_CUSTOM_HOURS: u32 = 168;
pub const MAX_CUSTOM_MINUTES: u32 = 59;

/// Exact dialog wording from `SnoozeDurationPrompt.swift`.
pub const CUSTOM_PROMPT_TITLE: &str = "Snooze For How Long?";
pub const CUSTOM_PROMPT_BODY: &str = "The snooze also ends if the status changes first.";
pub const CUSTOM_HOURS_LABEL: &str = "Hours:";
pub const CUSTOM_MINUTES_LABEL: &str = "Minutes:";

/// One snoozed session's state: the `tab_status_gen` it was snoozed at, plus an optional deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub status_gen: u64,
    pub deadline_at: Option<Instant>,
    pub deadline_wall: Option<SystemTime>,
}

/// App-wide store of snoozed panes keyed by `PaneId`.
#[derive(Clone, Debug, Default)]
pub struct SnoozeStore {
    entries: BTreeMap<u64, Entry>,
}

impl SnoozeStore {
    /// Returns true when no sessions are currently snoozed.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the entry for `pane`, if any.
    pub fn get(&self, pane: u64) -> Option<&Entry> {
        self.entries.get(&pane)
    }

    /// Returns true if `pane` is snoozed at `current_gen`.
    pub fn is_snoozed(&self, pane: u64, current_gen: u64) -> bool {
        self.entries.get(&pane).is_some_and(|e| e.status_gen == current_gen)
    }

    /// Snoozes `pane` indefinitely until its status changes. Returns true if state changed.
    pub fn snooze(&mut self, pane: u64, status_gen: u64) -> bool {
        let next = Entry { status_gen, deadline_at: None, deadline_wall: None };
        let changed = self.entries.get(&pane) != Some(&next);
        self.entries.insert(pane, next);
        changed
    }

    /// Snoozes `pane` for `duration` from `(now, wall_now)` or until its status changes.
    pub fn snooze_for(&mut self, pane: u64, status_gen: u64, duration: Duration, now: Instant, wall_now: SystemTime) -> bool {
        if duration.is_zero() {
            return false;
        }
        let (Some(at), Some(wall)) = (now.checked_add(duration), wall_now.checked_add(duration)) else {
            return false;
        };
        self.snooze_until(pane, status_gen, at, wall)
    }

    /// Snoozes `pane` until explicit `(deadline_at, deadline_wall)`.
    pub fn snooze_until(&mut self, pane: u64, status_gen: u64, deadline_at: Instant, deadline_wall: SystemTime) -> bool {
        let next = Entry { status_gen, deadline_at: Some(deadline_at), deadline_wall: Some(deadline_wall) };
        let changed = self.entries.get(&pane) != Some(&next);
        self.entries.insert(pane, next);
        changed
    }

    /// Ends the snooze for `pane`. Returns true if it was snoozed.
    pub fn unsnooze(&mut self, pane: u64) -> bool {
        self.entries.remove(&pane).is_some()
    }

    /// When `panes` taken together stop reading as snoozed: the earliest wall-clock deadline
    /// among them, or `None` when any pane is not snoozed (at its active generation) or all are
    /// indefinite.
    pub fn deadline_wall(&self, panes: &[u64], active_gen: impl Fn(u64) -> Option<u64>) -> Option<SystemTime> {
        if panes.is_empty() {
            return None;
        }
        let mut earliest: Option<SystemTime> = None;
        for &pane in panes {
            let status_gen = active_gen(pane)?;
            let entry = self.entries.get(&pane).filter(|e| e.status_gen == status_gen)?;
            if let Some(w) = entry.deadline_wall {
                earliest = Some(earliest.map_or(w, |cur| cur.min(w)));
            }
        }
        earliest
    }

    /// Returns true if `panes` is non-empty and every pane is currently snoozed.
    pub fn all_snoozed(&self, panes: &[u64], active_gen: impl Fn(u64) -> Option<u64>) -> bool {
        !panes.is_empty() && panes.iter().all(|&p| active_gen(p).is_some_and(|g| self.is_snoozed(p, g)))
    }

    /// Earliest timed snooze deadline, or `None` when no timed snoozes are active (zero idle
    /// timer wakeups).
    pub fn next_deadline(&self) -> Option<Instant> {
        self.entries.values().filter_map(|e| e.deadline_at).min()
    }

    /// Wakes every timed snooze whose deadline is at or before `now` and returns their pane ids.
    pub fn wake_expired(&mut self, now: Instant) -> Vec<u64> {
        let expired: Vec<u64> = self.entries.iter().filter_map(|(&id, e)| e.deadline_at.is_some_and(|d| d <= now).then_some(id)).collect();
        for id in &expired {
            self.entries.remove(id);
        }
        expired
    }

    /// Drops entries whose pane closed, cleared its status, or moved to a newer `tab_status_gen`.
    pub fn prune(&mut self, mut active_gen: impl FnMut(u64) -> Option<u64>) -> Vec<u64> {
        let stale: Vec<u64> = self.entries.iter().filter_map(|(&id, e)| (active_gen(id) != Some(e.status_gen)).then_some(id)).collect();
        for id in &stale {
            self.entries.remove(id);
        }
        stale
    }

    /// Encodes `pane`'s snooze for window restoration (`{}` or `{"Deadline": f64}`), or `None`
    /// if `pane` is not snoozed at `current_gen`.
    pub fn arrangement_value(&self, pane: u64, current_gen: u64) -> Option<toml::Value> {
        let entry = self.entries.get(&pane).filter(|e| e.status_gen == current_gen)?;
        let mut t = toml::Table::new();
        if let Some(wall) = entry.deadline_wall
            && let Ok(d) = wall.duration_since(UNIX_EPOCH)
        {
            t.insert(DEADLINE_KEY.into(), toml::Value::Float(d.as_secs_f64()));
        }
        Some(toml::Value::Table(t))
    }

    /// Restores a snooze from a saved `"Snooze"` arrangement value AFTER status restoration.
    /// Timed snoozes whose deadline already passed while closed are discarded (restored awake).
    pub fn restore_from_arrangement(&mut self, pane: u64, current_gen: u64, val: &toml::Value, now: Instant, wall_now: SystemTime) -> bool {
        let Some(t) = val.as_table() else { return false };
        if let Some(v) = t.get(DEADLINE_KEY) {
            let Some(secs) = v.as_float().or_else(|| v.as_integer().map(|i| i as f64)) else {
                return false;
            };
            if !secs.is_finite() || secs < 0.0 {
                return false;
            }
            let Some(deadline_wall) = UNIX_EPOCH.checked_add(Duration::from_secs_f64(secs)) else {
                return false;
            };
            let Ok(remaining) = deadline_wall.duration_since(wall_now) else {
                return false;
            };
            if remaining.is_zero() {
                return false;
            }
            let Some(deadline_at) = now.checked_add(remaining) else {
                return false;
            };
            return self.snooze_until(pane, current_gen, deadline_at, deadline_wall);
        }
        self.snooze(pane, current_gen)
    }

    /// Deterministic hash of all snooze entries (and their wall deadlines) for toolbelt cache keys.
    pub fn hash_into(&self, h: &mut impl Hasher) {
        self.entries.len().hash(h);
        for (&pane, e) in &self.entries {
            pane.hash(h);
            e.status_gen.hash(h);
            match e.deadline_wall.and_then(|w| w.duration_since(UNIX_EPOCH).ok()) {
                Some(d) => {
                    1u8.hash(h);
                    d.as_secs().hash(h);
                    d.subsec_nanos().hash(h);
                }
                None => 0u8.hash(h),
            }
        }
    }
}

/// Validates custom snooze `(hours, minutes)`: rejects `0h 0m` and out-of-range values
/// (`SnoozeDurationPrompt.interval(hours:minutes:)`).
pub fn custom_duration_interval(hours: i64, minutes: i64) -> Option<Duration> {
    if !(0..=i64::from(MAX_CUSTOM_HOURS)).contains(&hours)
        || !(0..=i64::from(MAX_CUSTOM_MINUTES)).contains(&minutes)
        || (hours == 0 && minutes == 0)
    {
        return None;
    }
    Some(Duration::from_secs((hours as u64) * 3600 + (minutes as u64) * 60))
}

/// Splits a remembered total-minutes value into `(hours, minutes)`, clamped to
/// `1..=(168 * 60 + 59)` (`SnoozeDurationPrompt.fieldValues(totalMinutes:)`).
pub fn custom_duration_fields(total_minutes: i64) -> (u32, u32) {
    let max = i64::from(MAX_CUSTOM_HOURS) * 60 + i64::from(MAX_CUSTOM_MINUTES);
    let clamped = total_minutes.clamp(1, max) as u32;
    (clamped / 60, clamped % 60)
}

/// Formats `deadline` for the disabled `"Snoozed until <time>"` menu item: time only when today,
/// short date + short time on another day (`SnoozeMenu.format`).
pub fn format_snoozed_until(deadline: SystemTime, wall_now: SystemTime) -> String {
    let now_secs = wall_now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let deadline_secs = deadline.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let today = crate::stamps::local(now_secs);
    let p = crate::stamps::local(deadline_secs);
    let time = crate::stamps::short_time(&p);
    let same_day = (p.year, p.month, p.day) == (today.year, today.month, today.day);
    if same_day {
        format!("Snoozed until {time}")
    } else {
        let date = crate::stamps::short_date(&p);
        format!("Snoozed until {date}, {time}")
    }
}

/// Picks a tab's winning active status (`PTYTab updateAggregatedTabStatusMayRing:`):
/// an awake active status beats a snoozed one (even the focused pane's); focused wins
/// among eligible panes, else lowest priority, breaking ties by pane order.
pub fn resolve_tab_status<'a, T>(
    focused: u64,
    panes: &[(u64, Option<&'a T>, bool)],
    priority_of: impl Fn(&T) -> usize,
) -> Option<&'a T> {
    let any_awake = panes.iter().any(|(_, st, snoozed)| st.is_some() && !snoozed);
    let eligible = |st: Option<&'a T>, snoozed: bool| -> Option<&'a T> {
        let s = st?;
        (!any_awake || !snoozed).then_some(s)
    };
    if let Some((_, st, snoozed)) = panes.iter().find(|(id, _, _)| *id == focused)
        && let Some(s) = eligible(*st, *snoozed)
    {
        return Some(s);
    }
    panes
        .iter()
        .enumerate()
        .filter_map(|(i, (_, st, snoozed))| eligible(*st, *snoozed).map(|s| (i, s)))
        .min_by_key(|(i, s)| (priority_of(s), *i))
        .map(|(_, s)| s)
}

/// Which icon a tab shows (`iTermTabIconKind` in `iTermTabGroupAttention.swift`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabIconKind {
    None,
    Idle,
    NewOutput,
    Bell,
    Dead,
    Status,
}

/// One member tab's attention candidate (`iTermTabAttentionCandidate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttentionCandidate {
    /// Icon kind the tab displays (with snoozed `Status` downgraded to `None`).
    pub kind: TabIconKind,
    /// Lower is more urgent; meaningful when `kind == TabIconKind::Status`.
    pub status_priority: usize,
    /// True when the member's session ended, regardless of `kind`.
    pub is_dead: bool,
    /// True when the member rang the bell, regardless of `kind`.
    pub ringing_bell: bool,
}

/// Winner of collapsed tab group attention ranking (`iTermTabGroupAttentionResult`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttentionResult {
    pub index: usize,
    pub kind: TabIconKind,
}

/// Most urgent indicator among a collapsed group's members (`TabGroupAttention.mostUrgent`).
/// Order: awake `Status` (by priority) > `Dead` (only when ALL members are dead) > `Bell` >
/// `NewOutput`/`Idle`. Ties go to the earliest member.
pub fn most_urgent_attention(candidates: &[AttentionCandidate]) -> Option<AttentionResult> {
    most_urgent_attention_iter(candidates.iter().copied())
}

/// Zero-allocation single-pass iterator version of [`most_urgent_attention`].
pub fn most_urgent_attention_iter<I>(candidates: I) -> Option<AttentionResult>
where
    I: IntoIterator<Item = AttentionCandidate>,
{
    let mut any = false;
    let mut all_dead = true;
    let mut best_status: Option<(usize, usize)> = None;
    let mut best_bell: Option<usize> = None;
    let mut best_activity: Option<(usize, TabIconKind)> = None;
    for (i, c) in candidates.into_iter().enumerate() {
        any = true;
        all_dead &= c.is_dead;
        if c.kind == TabIconKind::Status {
            if best_status.is_none_or(|(_, p)| c.status_priority < p) {
                best_status = Some((i, c.status_priority));
            }
        } else if c.ringing_bell && best_bell.is_none() {
            best_bell = Some(i);
        } else if matches!(c.kind, TabIconKind::NewOutput | TabIconKind::Idle) && best_activity.is_none() {
            best_activity = Some((i, c.kind));
        }
    }
    if !any {
        return None;
    }
    if let Some((index, _)) = best_status {
        Some(AttentionResult { index, kind: TabIconKind::Status })
    } else if all_dead {
        Some(AttentionResult { index: 0, kind: TabIconKind::Dead })
    } else if let Some(index) = best_bell {
        Some(AttentionResult { index, kind: TabIconKind::Bell })
    } else {
        best_activity.map(|(index, kind)| AttentionResult { index, kind })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indefinite_and_timed_snooze_wake_on_status_change_or_deadline() {
        let mut store = SnoozeStore::default();
        assert_eq!(store.next_deadline(), None, "idle store has zero wakeups");

        let t0 = Instant::now();
        let w0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        // Indefinite snooze has no deadline and wakes when status_gen changes or clears.
        assert!(store.snooze(1, 10));
        assert!(store.is_snoozed(1, 10));
        assert!(!store.is_snoozed(1, 11), "status gen change immediately reads awake");
        assert_eq!(store.next_deadline(), None, "indefinite snooze has zero timer wakeups");
        assert_eq!(store.prune(|id| (id == 1).then_some(11)), vec![1]);
        assert!(store.is_empty());

        // Timed snooze wakes at deadline or status change, whichever comes first.
        assert!(store.snooze_for(2, 20, Duration::from_secs(3600), t0, w0));
        assert!(store.is_snoozed(2, 20));
        assert_eq!(store.next_deadline(), Some(t0 + Duration::from_secs(3600)));
        assert_eq!(store.deadline_wall(&[2], |id| (id == 2).then_some(20)), Some(w0 + Duration::from_secs(3600)));

        // Not yet expired at 59 minutes.
        assert!(store.wake_expired(t0 + Duration::from_secs(59 * 60)).is_empty());
        assert!(store.is_snoozed(2, 20));

        // Expired at 60 minutes.
        assert_eq!(store.wake_expired(t0 + Duration::from_secs(60 * 60)), vec![2]);
        assert!(!store.is_snoozed(2, 20));
        assert_eq!(store.next_deadline(), None);

        // Status change before deadline also wakes timed snooze.
        assert!(store.snooze_for(3, 30, Duration::from_secs(900), t0, w0));
        assert_eq!(store.prune(|id| (id == 3).then_some(31)), vec![3]);
        assert_eq!(store.next_deadline(), None);
    }

    #[test]
    fn arrangement_round_trips_snooze_and_wakes_expired_deadlines() {
        let mut store = SnoozeStore::default();
        let t0 = Instant::now();
        let w0 = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

        // Indefinite snooze round-trips as {}.
        store.snooze(1, 5);
        let indef = store.arrangement_value(1, 5).expect("indefinite snooze saved");
        assert_eq!(indef.as_table().unwrap().len(), 0);

        // Timed snooze round-trips as {"Deadline": f64}.
        store.snooze_for(2, 6, Duration::from_secs(1800), t0, w0);
        let timed = store.arrangement_value(2, 6).expect("timed snooze saved");
        let deadline = timed.as_table().unwrap().get(DEADLINE_KEY).unwrap().as_float().unwrap();
        assert!((deadline - 1_700_001_800.0).abs() < 1e-6);

        // Awake or stale status_gen saves nothing.
        assert_eq!(store.arrangement_value(2, 7), None);
        assert_eq!(store.arrangement_value(99, 1), None);

        // Restore into a fresh store at w0 + 600s: both restore; timed has 1200s remaining.
        let mut restored = SnoozeStore::default();
        let t1 = t0 + Duration::from_secs(600);
        let w1 = w0 + Duration::from_secs(600);
        assert!(restored.restore_from_arrangement(1, 100, &indef, t1, w1));
        assert!(restored.is_snoozed(1, 100));
        assert_eq!(restored.deadline_wall(&[1], |_| Some(100)), None);

        assert!(restored.restore_from_arrangement(2, 200, &timed, t1, w1));
        assert!(restored.is_snoozed(2, 200));
        assert_eq!(restored.next_deadline(), Some(t1 + Duration::from_secs(1200)));

        // Expired while app was closed: restores awake.
        let mut late = SnoozeStore::default();
        let w_after = w0 + Duration::from_secs(1800);
        assert!(!late.restore_from_arrangement(2, 200, &timed, t1, w_after));
        assert!(!late.is_snoozed(2, 200));
        assert_eq!(late.next_deadline(), None);
    }

    #[test]
    fn custom_snooze_duration_rejects_zero_and_clamps_bounds() {
        assert_eq!(DEFAULT_CUSTOM_MINUTES, 90);
        assert_eq!(custom_duration_fields(DEFAULT_CUSTOM_MINUTES), (1, 30));
        assert_eq!(custom_duration_fields(0), (0, 1));
        assert_eq!(custom_duration_fields(-50), (0, 1));
        assert_eq!(custom_duration_fields(999_999), (168, 59));

        assert_eq!(custom_duration_interval(0, 0), None);
        assert_eq!(custom_duration_interval(-1, 10), None);
        assert_eq!(custom_duration_interval(0, -1), None);
        assert_eq!(custom_duration_interval(169, 0), None);
        assert_eq!(custom_duration_interval(0, 60), None);

        assert_eq!(custom_duration_interval(0, 1), Some(Duration::from_secs(60)));
        assert_eq!(custom_duration_interval(1, 30), Some(Duration::from_secs(5400)));
        assert_eq!(custom_duration_interval(168, 59), Some(Duration::from_secs(168 * 3600 + 59 * 60)));
    }

    #[test]
    fn tab_look_prefers_awake_session_over_snoozed() {
        let priority = |s: &&str| match *s {
            "Waiting" => 0,
            "Working" => 1,
            _ => 2,
        };
        // Focused pane 1 is snoozed, unfocused pane 2 is awake: awake wins.
        let panes = [(1, Some(&"Waiting"), true), (2, Some(&"Working"), false)];
        assert_eq!(resolve_tab_status(1, &panes, priority), Some(&"Working"));

        // When every pane is snoozed, focused pane wins again.
        let all_snoozed = [(1, Some(&"Waiting"), true), (2, Some(&"Working"), true)];
        assert_eq!(resolve_tab_status(1, &all_snoozed, priority), Some(&"Waiting"));

        // Focused pane has no status, two unfocused panes: awake beats snoozed even at worse priority.
        let unfocused = [(1, None, false), (2, Some(&"Waiting"), true), (3, Some(&"Working"), false)];
        assert_eq!(resolve_tab_status(1, &unfocused, priority), Some(&"Working"));
    }

    #[test]
    fn collapsed_group_attention_ranks_awake_status_dead_bell_activity() {
        let cand = |kind, priority, dead, bell| AttentionCandidate {
            kind,
            status_priority: priority,
            is_dead: dead,
            ringing_bell: bell,
        };

        assert_eq!(most_urgent_attention(&[]), None);
        assert_eq!(most_urgent_attention(&[cand(TabIconKind::None, 0, false, false)]), None);

        // Snoozed status arrives as TabIconKind::None, so it does not ask for attention.
        assert_eq!(
            most_urgent_attention(&[
                cand(TabIconKind::None, 0, false, false),
                cand(TabIconKind::NewOutput, 0, false, false),
            ]),
            Some(AttentionResult { index: 1, kind: TabIconKind::NewOutput })
        );

        // Dead fires only when ALL members are dead.
        assert_eq!(
            most_urgent_attention(&[
                cand(TabIconKind::None, 0, false, false),
                cand(TabIconKind::Dead, 0, true, false),
            ]),
            None
        );
        assert_eq!(
            most_urgent_attention(&[
                cand(TabIconKind::Dead, 0, true, false),
                cand(TabIconKind::Dead, 0, true, false),
            ]),
            Some(AttentionResult { index: 0, kind: TabIconKind::Dead })
        );

        // Precedence: Status > Dead (all dead) > Bell > NewOutput / Idle.
        assert_eq!(
            most_urgent_attention(&[
                cand(TabIconKind::NewOutput, 0, false, false),
                cand(TabIconKind::Bell, 0, false, true),
                cand(TabIconKind::Status, 2, false, false),
                cand(TabIconKind::Status, 0, false, false),
            ]),
            Some(AttentionResult { index: 3, kind: TabIconKind::Status })
        );

        // Dead member that rang the bell when another member is alive still surfaces Bell.
        assert_eq!(
            most_urgent_attention(&[
                cand(TabIconKind::NewOutput, 0, false, false),
                cand(TabIconKind::Dead, 0, true, true),
            ]),
            Some(AttentionResult { index: 1, kind: TabIconKind::Bell })
        );

        // Snoozed dead member when all members are dead still surfaces Dead.
        assert_eq!(
            most_urgent_attention(&[
                cand(TabIconKind::None, 0, true, false),
                cand(TabIconKind::Dead, 0, true, false),
            ]),
            Some(AttentionResult { index: 0, kind: TabIconKind::Dead })
        );

        // Dead member showing an awake status still counts toward all_dead.
        assert_eq!(
            most_urgent_attention(&[
                cand(TabIconKind::Dead, 0, true, false),
                cand(TabIconKind::Status, 1, true, false),
            ]),
            Some(AttentionResult { index: 1, kind: TabIconKind::Status })
        );
    }
}
