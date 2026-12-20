//! Session Status, pure rules: priority patterns, row sort, snooze, shortcut labels, and the
//! display and notification text (iTerm2's `ToolStatus.swift` (`TS`) and
//! `StatusPrioritySettings.swift` (`SPS`); the wire status text and its default patterns live
//! in `tabstatus`). The app wires rows, storage and the settings popover in
//! `src/app/toolbelt_more_ui.rs`.

use std::collections::BTreeMap;

use alacritty_terminal::vte::ansi::Rgb;
use toml::Value;

use crate::layout::PaneId;

/// One priority pattern: a lowercase substring to match against status text, whether a match
/// posts a notification, and optional draw-time color overrides (`SPS`, `StatusPriorityEntry`).
#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    pub pattern: String,
    pub notify: bool,
    pub dot: Option<Rgb>,
    pub text: Option<Rgb>,
}

pub type Priority = Pattern;

impl Pattern {
    pub fn new(pattern: impl Into<String>, notify: bool) -> Self {
        Self { pattern: pattern.into(), notify, dot: None, text: None }
    }
}

/// The new-format storage key: an array of `{pattern, notify}` tables (`SPS:14`). iTerm2
/// stores this as JSON data; Termurion's globals are TOML, so it is a TOML array of tables
/// instead (ruling: no other storage format exists in Termurion's globals).
pub const PATTERNS_KEY: &str = "StatusPriorityEntries";
/// The legacy key: a plain array of pattern strings, migrated once (`SPS:13`).
pub const LEGACY_KEY: &str = "StatusPriorities";
/// Recorded once a saved priority list has had `done` and `error` inserted (`addedDoneAndErrorDefaultsKey`).
pub const ADDED_DONE_AND_ERROR_KEY: &str = "StatusPriorityAddedDoneAndError";
/// Recorded once a saved priority list has had `background` inserted (`addedBackgroundDefaultsKey`).
pub const ADDED_BACKGROUND_KEY: &str = "StatusPriorityAddedBackground";
/// Collapses each workgroup to one row (`merge_rows`).
pub const MERGE_KEY: &str = "StatusMergeWorkgroups";
/// Whether a session's status appears on its tab (text and colored dot).
pub const SUBTITLE_KEY: &str = "ShowSessionStatusInTabSubtitle";
/// When the Session Status tool was last shown, for the toolbelt's "recently used" ordering
/// (`ToolStatus.swift:22`).
pub const LAST_USE_KEY: &str = "NoSyncStatusToolLastUseDate";

/// Column titles and tooltips for the color wells (`StatusPriority.*Color*`).
pub const DOT_COLOR_COLUMN: &str = "Dot";
pub const TEXT_COLOR_COLUMN: &str = "Text";
pub const DOT_COLOR_TOOLTIP: &str = "Color of the dot for statuses that match this pattern. Leave it empty to use the color the program chose.";
pub const TEXT_COLOR_TOOLTIP: &str = "Color of the status text for statuses that match this pattern. Leave it empty to use the color the program chose.";

/// Parses `#rrggbb` (`StatusPrioritySettings.srgbColor(hex:)`).
pub fn srgb_color(hex: &str) -> Option<Rgb> {
    let digits = hex.strip_prefix('#')?;
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&digits[0..2], 16).ok()?;
    let g = u8::from_str_radix(&digits[2..4], 16).ok()?;
    let b = u8::from_str_radix(&digits[4..6], 16).ok()?;
    Some(Rgb { r, g, b })
}

/// Formats `c` as `#rrggbb` (`StatusPrioritySettings.hexString`).
pub fn hex_color(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

fn index_matching(status: &str, entries: &[Pattern]) -> Option<usize> {
    entries.iter().position(|e| {
        let p = e.pattern.to_lowercase();
        !p.is_empty() && status.contains(&p)
    })
}

/// Inserts `"done"` and `"error"` after whatever matches `"waiting"` (or first if nothing does),
/// with `"idle"`'s notify setting (`StatusPrioritySettings.addingDoneAndError(to:)`).
pub fn adding_done_and_error(saved: &[Pattern]) -> Vec<Pattern> {
    let turn_end_notify = index_matching("idle", saved).is_some_and(|i| saved[i].notify);
    let mut result = saved.to_vec();
    let mut insertion_index = index_matching("waiting", &result).map_or(0, |i| i + 1);
    for status in ["done", "error"] {
        if index_matching(status, &result).is_none() {
            result.insert(insertion_index, Pattern::new(status, turn_end_notify));
            insertion_index += 1;
        }
    }
    result
}

/// Inserts `"background"` after whatever matches `"working"`, else before `"idle"`, else last
/// (`StatusPrioritySettings.addingBackground(to:)`).
pub fn adding_background(saved: &[Pattern]) -> Vec<Pattern> {
    if index_matching("background", saved).is_some() {
        return saved.to_vec();
    }
    let insertion_index = index_matching("working", saved).map(|i| i + 1).or_else(|| index_matching("idle", saved)).unwrap_or(saved.len());
    let mut result = saved.to_vec();
    result.insert(insertion_index, Pattern::new("background", false));
    result
}

/// Loads stored patterns and applies one-time `done`/`error` and `background` migrations when
/// needed. Returns `(patterns, migrated)`.
pub fn load_patterns_with_migrations(entries: Option<&Value>, legacy: Option<&Value>, added_done_and_error: bool, added_background: bool) -> (Vec<Pattern>, bool) {
    let loaded = if let Some(arr) = entries.and_then(Value::as_array) {
        Some(
            arr.iter()
                .filter_map(|item| {
                    let t = item.as_table()?;
                    let pattern = t.get("pattern")?.as_str()?.to_string();
                    let notify = t.get("notify").and_then(Value::as_bool).unwrap_or(false);
                    let dot = t.get("dotColor").and_then(Value::as_str).and_then(srgb_color);
                    let text = t.get("textColor").and_then(Value::as_str).and_then(srgb_color);
                    Some(Pattern { pattern, notify, dot, text })
                })
                .collect::<Vec<_>>(),
        )
    } else {
        legacy.and_then(Value::as_array).map(|arr| arr.iter().filter_map(|item| item.as_str().map(|s| Pattern::new(s, false))).collect::<Vec<_>>())
    };
    match loaded {
        Some(saved) => {
            let mut migrated = false;
            let mut result = saved;
            if !added_done_and_error {
                result = adding_done_and_error(&result);
                migrated = true;
            }
            if !added_background {
                result = adding_background(&result);
                migrated = true;
            }
            (result, migrated)
        }
        None => (crate::tabstatus::PRIORITIES.iter().map(|p| Pattern::new(*p, false)).collect(), false),
    }
}

/// Loads stored patterns and applies the one-time `done`/`error` migration when `added_done_and_error`
/// is false and saved patterns were present. Returns `(patterns, migrated)`.
pub fn load_patterns_with_migration(entries: Option<&Value>, legacy: Option<&Value>, added_done_and_error: bool) -> (Vec<Pattern>, bool) {
    load_patterns_with_migrations(entries, legacy, added_done_and_error, true)
}

/// Migrates saved status priority patterns in `globals` once to include `done`, `error`, and `background`.
/// Returns true if `globals` changed.
pub fn migrate_globals(globals: &mut crate::globals::Globals) -> bool {
    let entries = globals.get(PATTERNS_KEY);
    let legacy = globals.get(LEGACY_KEY);
    let done = globals.bool(ADDED_DONE_AND_ERROR_KEY);
    let bg = globals.bool(ADDED_BACKGROUND_KEY);
    let (patterns, migrated) = load_patterns_with_migrations(entries.as_ref(), legacy.as_ref(), done, bg);
    if !migrated {
        return false;
    }
    globals.set(PATTERNS_KEY, patterns_value(&patterns));
    globals.unset(LEGACY_KEY);
    globals.set(ADDED_DONE_AND_ERROR_KEY, Value::Boolean(true));
    globals.set(ADDED_BACKGROUND_KEY, Value::Boolean(true));
    true
}

/// The stored patterns: the new format when present, else the legacy array migrated (notify
/// off), else iTerm2's defaults (`tabstatus::PRIORITIES`, notify off) (`SPS`'s `init`, trying
/// the new format first).
pub fn load_patterns(entries: Option<&Value>, legacy: Option<&Value>) -> Vec<Pattern> {
    load_patterns_with_migrations(entries, legacy, true, true).0
}

/// Patterns as the new-format value: an array of `{pattern, notify}` tables (with optional
/// `dotColor` and `textColor` only when set).
pub fn patterns_value(patterns: &[Pattern]) -> Value {
    Value::Array(
        patterns
            .iter()
            .map(|p| {
                let mut t = toml::Table::new();
                t.insert("pattern".to_string(), Value::String(p.pattern.clone()));
                t.insert("notify".to_string(), Value::Boolean(p.notify));
                if let Some(c) = p.dot {
                    t.insert("dotColor".to_string(), Value::String(hex_color(c)));
                }
                if let Some(c) = p.text {
                    t.insert("textColor".to_string(), Value::String(hex_color(c)));
                }
                Value::Table(t)
            })
            .collect(),
    )
}

/// First pattern whose non-empty lowercased pattern is contained in `text`.
fn matching_pattern<'a>(text: Option<&str>, patterns: &'a [Pattern]) -> Option<&'a Pattern> {
    let t = text?;
    let low = t.to_lowercase();
    patterns.iter().find(|p| !p.pattern.is_empty() && low.contains(&p.pattern.to_lowercase()))
}

/// The dot color override from the first matching pattern (`StatusPrioritySettings.dotColorOverride(for:)`).
pub fn dot_color_override(text: Option<&str>, patterns: &[Pattern]) -> Option<Rgb> {
    matching_pattern(text, patterns).and_then(|p| p.dot)
}

/// The status text color override from the first matching pattern (`StatusPrioritySettings.textColorOverride(for:)`).
pub fn text_color_override(text: Option<&str>, patterns: &[Pattern]) -> Option<Rgb> {
    matching_pattern(text, patterns).and_then(|p| p.text)
}

/// A status text's priority: the index of the first pattern it contains, case-insensitively;
/// `patterns.len()` when it matches none; `patterns.len() + 1` when there is no text at all,
/// or no pattern at all (`SPS:86-97`, `unmatchedPriority`: an empty list ranks every status
/// the same).
pub fn priority(text: Option<&str>, patterns: &[Pattern]) -> usize {
    match text {
        Some(t) if !patterns.is_empty() => {
            let low = t.to_lowercase();
            patterns.iter().position(|p| !p.pattern.is_empty() && low.contains(&p.pattern.to_lowercase())).unwrap_or(patterns.len())
        }
        _ => patterns.len() + 1,
    }
}

/// Whether a status text should notify: the first matching pattern's flag, or false with no
/// text or no match.
pub fn should_notify(text: Option<&str>, patterns: &[Pattern]) -> bool {
    matching_pattern(text, patterns).is_some_and(|p| p.notify)
}

/// A wire status value's display text: the six canonical values map to their localized,
/// capitalized form; anything else (free text, or a different case) passes through unchanged
/// (`SetTabStatusTrigger.localizedStatusForDisplay`, exact wire values only).
pub fn display_status(s: &str) -> String {
    crate::triggers::TAB_STATUS_CHOICES
        .iter()
        .find(|c| c.wire == s)
        .map_or_else(|| s.to_string(), |c| c.display.to_string())
}

/// One row of the Session Status tool: a pane's status plus what the tool needs to draw and
/// sort it. `changed` is a monotonic tick (iTerm2's `NSDate.it_timeSinceBoot()`), not a wall
/// clock.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusRow {
    pub pane: u64,
    pub snoozed: bool,
    pub priority: usize,
    pub changed: u64,
    pub name: String,
    pub status: Option<String>,
    pub detail: Option<String>,
    pub shortcut: Option<String>,
}

/// Sorts rows the way `ToolStatus.Status` orders (`TS:38-52`): un-snoozed before snoozed
/// regardless of priority or recency, then by priority, then older `changed` first, then by
/// pane (iTerm2 breaks a full tie on session id; a pane id is Termurion's stand-in).
pub fn sort_rows(rows: &mut [StatusRow]) {
    rows.sort_by(|a, b| a.snoozed.cmp(&b.snoozed).then(a.priority.cmp(&b.priority)).then(a.changed.cmp(&b.changed)).then(a.pane.cmp(&b.pane)));
}

/// Whether `candidate` represents its workgroup instead of `current` (`mergeRepresentativePrefers`,
/// `ToolStatus.swift:1333-1362`): a member that is not snoozed beats one that is, the shown peer of
/// a switcher beats a hidden sibling, then the more recent status wins, then the higher priority
/// (the smaller number), then the lower pane.
fn represents(candidate: (&StatusRow, bool), current: (&StatusRow, bool)) -> bool {
    let ((c, c_visible), (k, k_visible)) = (candidate, current);
    if c.snoozed != k.snoozed {
        return !c.snoozed;
    }
    if c_visible != k_visible {
        return c_visible;
    }
    if c.changed != k.changed {
        return c.changed > k.changed;
    }
    if c.priority != k.priority {
        return c.priority < k.priority;
    }
    c.pane < k.pane
}

/// "Merge workgroup statuses": each workgroup's rows collapse to one, the member that represents
/// it (`mergeByWorkgroup`, `ToolStatus.swift:812-826`); rows in no workgroup stay. `group_of` names
/// a pane's workgroup instance, `visible` says whether a pane is the shown peer of a switcher with
/// more than one peer. The rows are left in the order the groups were first met; sort them after.
pub fn merge_rows(rows: Vec<StatusRow>, group_of: &dyn Fn(u64) -> Option<String>, visible: &dyn Fn(u64) -> bool) -> Vec<StatusRow> {
    let mut out: Vec<StatusRow> = Vec::new();
    let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for row in rows {
        let Some(group) = group_of(row.pane) else {
            out.push(row);
            continue;
        };
        match at.get(&group) {
            Some(&i) => {
                if represents((&row, visible(row.pane)), (&out[i], visible(out[i].pane))) {
                    out[i] = row;
                }
            }
            None => {
                at.insert(group, out.len());
                out.push(row);
            }
        }
    }
    out
}

/// The row index to draw a separator above: the first snoozed row after an un-snoozed one, or
/// `None` when there is no such row (including when every row is snoozed: the separator never
/// sits at row 0). Assumes `rows` is already sorted by `sort_rows`.
pub fn separator_before(rows: &[StatusRow]) -> Option<usize> {
    let i = rows.iter().position(|r| r.snoozed)?;
    (i > 0).then_some(i)
}

/// The modifier word for a `SwitchTabModifier`/`SwitchPaneModifier` tag
/// (`iTermPreferences.maskForModifierTag:`, `keyroute::tag_mask`), or `None` for its "none"
/// and "function" tags. Win stands for Cmd and Alt for Option (project convention).
pub fn modifier_prefix(tag: i64) -> Option<&'static str> {
    match tag {
        1 => Some("Ctrl"),
        4 => Some("Win"),
        5 => Some("Alt"),
        6 => Some("Win+Alt"),
        9 | 10 => None,
        _ => Some("Win+Alt"),
    }
}

/// A row's shortcut label (`ToolStatus.shortcutLabel`, `TS:980-1026`): a pane shortcut when
/// the session is in the current tab and that tab has more than one pane, else a tab shortcut
/// for tabs 1 to 9 (a session in a background tab is reached by switching tabs, never by a
/// pane shortcut, even for the tab's only or active pane); tab 10 and beyond has no shortcut
/// at all. Each form is the modifier word plus the number, or "Pane N" / "Tab N" when that
/// switch modifier is "none".
pub fn shortcut_label(tab_index: usize, current_tab: bool, pane_ordinal: usize, panes_in_tab: usize, tab_tag: i64, pane_tag: i64) -> Option<String> {
    if current_tab && panes_in_tab > 1 && pane_ordinal != 0 {
        return Some(match modifier_prefix(pane_tag) {
            Some(prefix) => crate::shortcut_key::mode().show(&format!("{prefix}+{pane_ordinal}")),
            None => format!("Pane {pane_ordinal}"),
        });
    }
    if !(1..=9).contains(&tab_index) {
        return None;
    }
    Some(match modifier_prefix(tab_tag) {
        Some(prefix) => crate::shortcut_key::mode().show(&format!("{prefix}+{tab_index}")),
        None => format!("Tab {tab_index}"),
    })
}

/// The automatic per-pattern notification's title and body, posted when a matched pattern's
/// `notify` flag is set and the status text changed (`PS:25683-25700`). Unlike `watch_text`,
/// this uses the raw wire status text, not its display form.
pub fn notify_text(name: &str, status: &str) -> (String, String) {
    (format!("Session \u{201c}{name}\u{201d}"), format!("Status changed to \u{201c}{status}\u{201d}"))
}

/// The keys of the OSC 7501 records whose status the patterns notify for.
pub fn notifying_keys(records: &[crate::program_status::Display], patterns: &[Pattern]) -> std::collections::HashSet<String> {
    records.iter().filter(|r| should_notify(Some(&r.status), patterns)).map(|r| r.key.clone()).collect()
}

/// The Bell button's one-shot watch alert body (`iTermNotifyOnStatusChangeController.swift`,
/// `presentAlert`): the session name, then the old and new status in their display form,
/// `"none"` for an absent one.
pub fn watch_text(name: &str, from: Option<&str>, to: Option<&str>) -> String {
    let show = |s: Option<&str>| s.map(display_status).unwrap_or_else(|| "none".to_string());
    format!("{name} changed from \u{201c}{}\u{201d} to \u{201c}{}\u{201d}.", show(from), show(to))
}

/// What a pass of the watches decided: the alerts to show (pane, from, to), then the watches
/// that fired or lost their session and so disarm (`NOC`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fired {
    pub alerts: Vec<(PaneId, Option<String>, Option<String>)>,
    pub disarm_windows: Vec<u64>,
    pub disarm_sessions: Vec<PaneId>,
}

/// Filters out acknowledged status changes and updates matching watch baselines to the
/// acknowledged status so Notify on Status Change neither alerts nor disarms (`84dc60625`).
pub fn absorb_acknowledged(
    changes: &mut Vec<(PaneId, Option<String>, Option<String>)>,
    watches: &mut BTreeMap<PaneId, Option<String>>,
    acknowledged_panes: &[PaneId],
) -> Vec<(PaneId, Option<String>, Option<String>)> {
    let mut real = Vec::with_capacity(changes.len());
    for (pane, from, to) in changes.drain(..) {
        if acknowledged_panes.contains(&pane) {
            if let Some(base) = watches.get_mut(&pane) {
                *base = to;
            }
        } else {
            real.push((pane, from, to));
        }
    }
    real
}

/// The colored dot shown on a tab for `indicator`, hidden when `show_on_tabs` is off (`d81b6f6ea`).
pub fn tab_dot(indicator: Option<&str>, show_on_tabs: bool) -> Option<Rgb> {
    show_on_tabs.then(|| indicator.and_then(crate::tabstatus::xterm_color)).flatten()
}

/// The colored dot shown on a tab with user color overrides applied (`9c191a02f`).
pub fn tab_dot_with_patterns(status: &crate::tabstatus::Status, patterns: &[Pattern], show_on_tabs: bool) -> Option<Rgb> {
    show_on_tabs.then(|| status.display_dot_color(patterns)).flatten()
}

/// One pass of Notify on Status Change (`NOC:31-275`). A session watch compares the status its
/// pane has now with the one captured at arming and fires when they differ (a change back
/// before the pass gives nothing); a pane that is gone drops the watch with no alert. A
/// window watch (`armed_windows`: the window and its panes now, so panes made later count)
/// fires on the first change among its own panes. One alert per pane, whichever watch saw it
/// first; every watch that fired disarms.
pub fn fire(
    changes: &[(PaneId, Option<String>, Option<String>)],
    armed_windows: &[(u64, Vec<PaneId>)],
    sessions: &BTreeMap<PaneId, Option<String>>,
    now: &dyn Fn(PaneId) -> Option<Option<String>>,
) -> Fired {
    let mut out = Fired::default();
    for (pane, base) in sessions {
        match now(*pane) {
            None => out.disarm_sessions.push(*pane),
            Some(cur) if cur != *base => {
                out.alerts.push((*pane, base.clone(), cur));
                out.disarm_sessions.push(*pane);
            }
            Some(_) => {}
        }
    }
    for (window, panes) in armed_windows {
        let Some(change) = changes.iter().find(|c| panes.contains(&c.0)) else { continue };
        if !out.alerts.iter().any(|a| a.0 == change.0) {
            out.alerts.push(change.clone());
        }
        out.disarm_windows.push(*window);
    }
    out
}

/// The settings popover's instructional label (`SPS`, `StatusPriority.InstructionsLabel`).
pub const SETTINGS_TEXT: &str = "Statuses are sorted by priority. Items near the top have higher priority. Drag to reorder. Click to edit.";

/// The "+" button's new-pattern prompt: title, then informative text (`SPS`,
/// `StatusPriority.NewPatternTitle` / `NewPatternInfo`).
pub const NEW_PATTERN: (&str, &str) = ("New Priority Pattern", "Enter a substring to match against status text (case-insensitive).");

/// The Snooze button's tooltip (`ToolStatus.swift:1249-1253`): no row picked, a snoozed row, a row.
pub const SNOOZE_TIP_SELECT: &str = "Select a session to snooze it.";
pub const SNOOZE_TIP_UNSNOOZE: &str = "Un-snooze the selected session.";
pub const SNOOZE_TIP_SNOOZE: &str = "Snooze the selected session so it sinks to the bottom of the list and dims until its status changes.";
/// The Notify button's tooltips (`ToolStatus.swift:618-626`), armed or not, for a session or the window.
pub const NOTIFY_TIP_WATCHING_SESSION: &str = "Watching the selected session for a status change. An alert will appear on the next change, then turn this off.";
pub const NOTIFY_TIP_WATCHING_WINDOW: &str = "Watching this window for a session status change. An alert will appear on the next change, then turn this off.";
pub const NOTIFY_TIP_SESSION: &str = "Notify with an alert when the selected session\u{2019}s status changes.";
pub const NOTIFY_TIP_WINDOW: &str = "Notify with an alert when any session in this window changes status.";

/// The Snooze button's tooltip for the selection.
pub fn snooze_tip(selected: bool, snoozed: bool) -> &'static str {
    match (selected, snoozed) {
        (false, _) => SNOOZE_TIP_SELECT,
        (true, true) => SNOOZE_TIP_UNSNOOZE,
        (true, false) => SNOOZE_TIP_SNOOZE,
    }
}

/// The Notify button's tooltip: whether it targets the selected session (else the window) and
/// whether it is armed.
pub fn notify_tip(session: bool, armed: bool) -> &'static str {
    match (armed, session) {
        (true, true) => NOTIFY_TIP_WATCHING_SESSION,
        (true, false) => NOTIFY_TIP_WATCHING_WINDOW,
        (false, true) => NOTIFY_TIP_SESSION,
        (false, false) => NOTIFY_TIP_WINDOW,
    }
}

/// The "Merge workgroup statuses" checkbox: label, then tooltip (`SPS`,
/// `StatusPriority.MergeWorkgroups` / `MergeWorkgroupsTooltip`); `merge_rows` applies it.
pub const MERGE_LABEL: (&str, &str) = ("Merge workgroup statuses", "When enabled, only the most recent status from each workgroup is shown.");

/// The "Show status on tabs" checkbox's label (`SPS`, `StatusPriority.ShowStatusOnTabs`).
pub const SHOW_ON_TABS_LABEL: &str = "Show status on tabs";

/// The help popover's markdown (`ToolStatus.helpMarkdown`).
pub const HELP_TEXT: &str = "## Session Status\n\nThe **Session Status** tool shows the status of sessions across all tabs. Each entry displays the session name, a colored indicator dot, status text, and a keyboard shortcut to jump to that session.\n\n### Setting Status\n\n**Triggers:** Add a **Set Tab Status** trigger in **Prefs > Profiles > Advanced > Triggers**. It lets you set the status text, dot color, and text color when a regex matches terminal output.\n\n**Control Sequence (OSC 21337):** Programs can set tab status directly:\n\n`printf '\\e]21337;status=Working;indicator=#ffa500\\a'`\n\nSupported keys (separated by `;`):\n\n* `status=TEXT`: Sets the status text (e.g., \u{201c}Working\u{201d}, \u{201c}Waiting\u{201d}).\n* `indicator=COLOR`: Sets the dot color.\n* `status-color=COLOR`: Sets the status text color.\n* `detail=TEXT`: Sets optional detail text shown below the status (wraps up to 3 lines).\n\nColors use xterm format: `rgb:RR/GG/BB` (hex, 1-4 digits per component) or `#RRGGBB`.\n\nSet a key to empty to clear it: `status=` clears the status text.\n\n**Clear all status:** `printf '\\e]21337;status=;indicator=\\a'`\n\n**Program Status Protocol (OSC 7501):** A program can report that it is idle, working, waiting on you, done, or failed, and can report on several tasks at once. A session with more than one lists up to four of them, most urgent first, under its own row.\n\n### Priority Sorting\n\nSessions are sorted by priority. Click the settings button to configure which status keywords have the highest priority. The default order is: waiting, done, error, working, background, idle.\n\n### Snoozing\n\nRight-click a row and choose **Snooze** to move it to the bottom of the list and dim it, either until its status changes or for a fixed time. A snoozed entry automatically un-snoozes the next time its status changes, or when its time is up.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabstatus::{Status, aggregate};

    fn st(s: &str) -> Option<String> {
        Some(s.to_string())
    }

    #[test]
    fn watches_follow_iterm2() {
        let sessions: BTreeMap<PaneId, Option<String>> = [(1, st("idle"))].into();
        let working = |p: PaneId| (p == 1).then(|| st("working"));
        // A session watch fires on a status that differs from the one captured at arming.
        let f = fire(&[(1, st("idle"), st("working"))], &[], &sessions, &working);
        assert_eq!(f, Fired { alerts: vec![(1, st("idle"), st("working"))], disarm_windows: vec![], disarm_sessions: vec![1] });
        // A change back to the baseline before the tick gives nothing, and the watch stays.
        let back = |p: PaneId| (p == 1).then(|| st("idle"));
        assert_eq!(fire(&[(1, st("working"), st("idle"))], &[], &sessions, &back), Fired::default());
        // A watched pane that is gone is dropped silently.
        assert_eq!(fire(&[], &[], &sessions, &|_| None), Fired { alerts: vec![], disarm_windows: vec![], disarm_sessions: vec![1] });
        // A window fires on the first change among its own panes, and only those.
        let none = BTreeMap::new();
        let nothing = |_: PaneId| Some(None);
        let win = [(7, vec![1, 2])];
        let f = fire(&[(3, None, st("working")), (2, None, st("waiting"))], &win, &none, &nothing);
        assert_eq!(f, Fired { alerts: vec![(2, None, st("waiting"))], disarm_windows: vec![7], disarm_sessions: vec![] });
        assert_eq!(fire(&[(3, None, st("working"))], &win, &none, &nothing), Fired::default());
        // Armed both ways: one alert, both disarm.
        let both: BTreeMap<PaneId, Option<String>> = [(2, None)].into();
        let waiting = |p: PaneId| (p == 2).then(|| st("waiting"));
        let f = fire(&[(2, None, st("waiting"))], &win, &both, &waiting);
        assert_eq!(f, Fired { alerts: vec![(2, None, st("waiting"))], disarm_windows: vec![7], disarm_sessions: vec![2] });
        // A pane made after arming (a change from None) fires its window.
        let win = [(7, vec![1, 2, 4])];
        let f = fire(&[(4, None, st("idle"))], &win, &none, &nothing);
        assert_eq!(f.alerts, vec![(4, None, st("idle"))]);
        assert_eq!(f.disarm_windows, vec![7]);
        // Two windows armed over different panes each fire on their own change.
        let wins = [(7, vec![1]), (8, vec![2])];
        let f = fire(&[(1, None, st("a")), (2, None, st("b"))], &wins, &none, &nothing);
        assert_eq!(f.alerts, vec![(1, None, st("a")), (2, None, st("b"))]);
        assert_eq!(f.disarm_windows, vec![7, 8]);
    }

    fn row(pane: u64, snoozed: bool, changed: u64) -> StatusRow {
        StatusRow { pane, snoozed, priority: 0, changed, name: String::new(), status: None, detail: None, shortcut: None }
    }

    #[test]
    fn status_rows_sort_like_iterm2() {
        let patterns = vec![Pattern::new("wait", false), Pattern::new("work", false), Pattern::new("idle", false)];
        assert_eq!(priority(Some("Waiting for input"), &patterns), 0);
        assert_eq!(priority(Some("WORKING"), &patterns), 1);
        assert_eq!(priority(Some("done"), &patterns), 3, "unmatched ranks as count");
        assert_eq!(priority(None, &patterns), 4, "no text ranks below every pattern");
        // An empty list ranks everything count + 1, text or not (`SPS:87-89`).
        assert_eq!(priority(Some("waiting"), &[]), 1);
        assert_eq!(priority(None, &[]), 1);

        // A snoozed wait row (priority 0) still sinks after an un-snoozed idle row (priority 4).
        let mut rows = vec![
            StatusRow { pane: 1, snoozed: true, priority: 0, changed: 1, name: "wait".to_string(), status: None, detail: None, shortcut: None },
            StatusRow { pane: 2, snoozed: false, priority: 4, changed: 2, name: "idle".to_string(), status: None, detail: None, shortcut: None },
        ];
        sort_rows(&mut rows);
        assert_eq!(rows.iter().map(|r| r.pane).collect::<Vec<_>>(), vec![2, 1]);

        // Same priority: the older change (smaller `changed`) sorts first.
        let mut by_age = vec![row(5, false, 20), row(3, false, 10)];
        sort_rows(&mut by_age);
        assert_eq!(by_age.iter().map(|r| r.pane).collect::<Vec<_>>(), vec![3, 5]);

        // A full tie on snoozed, priority and changed breaks on pane id.
        let mut by_pane = vec![row(9, false, 10), row(4, false, 10)];
        sort_rows(&mut by_pane);
        assert_eq!(by_pane.iter().map(|r| r.pane).collect::<Vec<_>>(), vec![4, 9]);

        assert_eq!(separator_before(&[]), None);
        assert_eq!(separator_before(&[row(1, false, 0), row(2, false, 1)]), None, "nothing snoozed");
        assert_eq!(separator_before(&[row(1, true, 0), row(2, true, 1)]), None, "never row 0");
        assert_eq!(separator_before(&[row(1, false, 0), row(2, false, 1), row(3, true, 2)]), Some(2));

        // tabstatus::aggregate with a custom pattern list, "done" first: it beats "wait" when
        // the focused pane has no status.
        let custom = ["done", "wait", "work", "idle"];
        let focused = Status::default();
        let waiting = Status { status: Some("waiting".to_string()), ..Status::default() };
        let done = Status { status: Some("all done".to_string()), ..Status::default() };
        assert_eq!(aggregate(Some(&focused), &[&waiting, &done], &custom), Some(&done));
    }

    #[test]
    fn patterns_and_texts_follow_iterm2() {
        let defaults = load_patterns(None, None);
        assert_eq!(
            defaults,
            vec![
                Pattern::new("wait", false),
                Pattern::new("done", false),
                Pattern::new("error", false),
                Pattern::new("work", false),
                Pattern::new("background", false),
                Pattern::new("idle", false),
            ]
        );

        let legacy = Value::Array(vec![Value::String("a".to_string()), Value::String("b".to_string())]);
        let migrated = load_patterns(None, Some(&legacy));
        assert_eq!(migrated, vec![Pattern::new("a", false), Pattern::new("b", false)]);

        // entries wins over legacy when both are present.
        let entries = patterns_value(&[Pattern::new("c", true)]);
        assert_eq!(load_patterns(Some(&entries), Some(&legacy)), vec![Pattern::new("c", true)]);

        // patterns_value round-trips as an array of {pattern, notify} tables.
        let value = patterns_value(&migrated);
        let arr = value.as_array().expect("array");
        assert_eq!(arr[0]["pattern"].as_str(), Some("a"));
        assert_eq!(arr[0]["notify"].as_bool(), Some(false));
        assert_eq!(load_patterns(Some(&value), None), migrated);

        let notify_patterns = vec![Pattern::new("err", true), Pattern::new("wait", false)];
        assert!(should_notify(Some("an ERROR occurred"), &notify_patterns), "case-insensitive, first match's flag");
        assert!(!should_notify(Some("waiting"), &notify_patterns));
        assert!(!should_notify(None, &notify_patterns));

        assert_eq!(display_status("work"), "Working");
        assert_eq!(display_status("wait"), "Waiting");
        assert_eq!(display_status("idle"), "Idle");
        assert_eq!(display_status("done"), "Done");
        assert_eq!(display_status("error"), "Error");
        assert_eq!(display_status("background"), "Background");
        assert_eq!(display_status("Work"), "Work", "exact wire values only");

        assert_eq!(notify_text("zsh", "done"), ("Session \u{201c}zsh\u{201d}".to_string(), "Status changed to \u{201c}done\u{201d}".to_string()));

        // The brief's literal example uses "work" unmapped in watch_text's output, but the
        // source (iTermNotifyOnStatusChangeController.presentAlert) runs both sides through
        // SetTabStatusTrigger.localizedStatusForDisplay, the same table as display_status.
        // Followed the source here; see the report.
        assert_eq!(watch_text("zsh", None, Some("work")), "zsh changed from \u{201c}none\u{201d} to \u{201c}Working\u{201d}.");
        assert_eq!(watch_text("zsh", Some("idle"), Some("free text")), "zsh changed from \u{201c}Idle\u{201d} to \u{201c}free text\u{201d}.");

        // The named tooltip/prompt/label constants exist with iTerm2's exact wire values.
        assert_eq!(SETTINGS_TEXT, "Statuses are sorted by priority. Items near the top have higher priority. Drag to reorder. Click to edit.");
        assert_eq!(NEW_PATTERN, ("New Priority Pattern", "Enter a substring to match against status text (case-insensitive)."));
        assert_eq!(MERGE_LABEL, ("Merge workgroup statuses", "When enabled, only the most recent status from each workgroup is shown."));
        assert_eq!(SHOW_ON_TABS_LABEL, "Show status on tabs");
        assert!(HELP_TEXT.starts_with("## Session Status"));
        assert!(HELP_TEXT.contains("waiting, done, error, working, background, idle"));
    }

    #[test]
    fn the_tabs_checkbox_follows_iterm2() {
        assert_eq!(SHOW_ON_TABS_LABEL, "Show status on tabs");
        let pop = include_str!("status_popover_ui.rs");
        assert!(pop.contains("status_tool::SHOW_ON_TABS_LABEL"), "popover checkbox uses SHOW_ON_TABS_LABEL");
        let req = include_str!("app/requests_ui.rs").split("#[cfg(test)]").next().unwrap();
        let look = &req[req.find("fn tab_look(").unwrap()..req.find("fn set_tab_color_for(").unwrap()];
        assert!(look.contains("tab_dot(") || look.contains("show_on_tabs"), "dot follows Show status on tabs");
        assert_eq!(tab_dot(Some("#00ff00"), false), None, "off hides the colored dot on the tab");
        assert_eq!(tab_dot(Some("#00ff00"), true), crate::tabstatus::xterm_color("#00ff00"));
        assert_eq!(crate::tab_layout::subtitle_text("sub", Some("Working"), false), "sub");
    }

    #[test]
    fn the_default_order_is_waiting_done_error_working_idle() {
        let defaults = load_patterns(None, None);
        let names: Vec<&str> = defaults.iter().map(|p| p.pattern.as_str()).collect();
        assert_eq!(names, ["wait", "done", "error", "work", "background", "idle"]);
        let ranks: Vec<usize> = ["waiting", "done", "error", "working", "background", "idle"].into_iter().map(|s| priority(Some(s), &defaults)).collect();
        assert_eq!(ranks, vec![0, 1, 2, 3, 4, 5]);
        assert!(priority(Some("idle"), &defaults) < priority(Some("unmatched"), &defaults));
        // Workgroups and orchestration treat done and error as idle, background as working.
        let st = |text: &str| Status { status: Some(text.to_string()), ..Status::default() };
        assert_eq!(crate::session_state::reported_state(&st("done")), crate::session_state::State::Idle);
        assert_eq!(crate::session_state::reported_state(&st("error")), crate::session_state::State::Idle);
        assert_eq!(crate::session_state::reported_state(&st("background")), crate::session_state::State::Working);
    }

    #[test]
    fn saved_priorities_gain_done_and_error_below_waiting() {
        let p = |pat: &str, notify: bool| Pattern::new(pat, notify);
        let saved = vec![p("idle", false), p("wait", false), p("work", false)];
        let migrated = adding_done_and_error(&saved);
        assert_eq!(migrated.iter().map(|e| e.pattern.as_str()).collect::<Vec<_>>(), vec!["idle", "wait", "done", "error", "work"]);
        // Without waiting, done and error go first.
        assert_eq!(adding_done_and_error(&[p("work", false)]), vec![p("done", false), p("error", false), p("work", false)]);
        // Inherits idle's notify flag.
        let with_idle_notify = vec![p("wait", false), p("idle", true)];
        assert_eq!(adding_done_and_error(&with_idle_notify), vec![p("wait", false), p("done", true), p("error", true), p("idle", true)]);
        // Keeps existing matches and flags.
        let existing = vec![p("wait", true), p("err", true)];
        assert_eq!(adding_done_and_error(&existing), vec![p("wait", true), p("done", false), p("err", true)]);
        // Migrates saved entries once via ADDED_DONE_AND_ERROR_KEY.
        let entries = patterns_value(&saved);
        let (got, did) = load_patterns_with_migration(Some(&entries), None, false);
        assert!(did);
        assert_eq!(got.iter().map(|e| e.pattern.as_str()).collect::<Vec<_>>(), vec!["idle", "wait", "done", "error", "work"]);
        let (again, did_again) = load_patterns_with_migration(Some(&entries), None, true);
        assert!(!did_again);
        assert_eq!(again, saved);
    }

    #[test]
    fn acknowledging_is_not_a_change_for_notify() {
        let mut watches: BTreeMap<PaneId, Option<String>> = [(1, st("done"))].into();
        let armed_windows = vec![(7u64, vec![1u64])];
        let mut ack_changes = vec![(1u64, st("done"), st("idle"))];
        let ack = absorb_acknowledged(&mut ack_changes, &mut watches, &[1u64]);
        assert!(ack.is_empty(), "an acknowledged transition produces no change for notifications or watches");
        assert_eq!(watches.get(&1), Some(&st("idle")), "the watch stays armed with the acknowledged baseline");
        let f = fire(&ack, &armed_windows, &watches, &|p| (p == 1).then(|| st("idle")));
        assert_eq!(f, Fired::default());
        // The next real change alerts from the acknowledged baseline.
        let f2 = fire(&[(1, st("idle"), st("working"))], &armed_windows, &watches, &|p| (p == 1).then(|| st("working")));
        assert_eq!(f2.alerts, vec![(1, st("idle"), st("working"))]);
        assert_eq!(f2.disarm_sessions, vec![1]);
        assert_eq!(f2.disarm_windows, vec![7]);
    }

    #[test]
    fn the_help_text_follows_iterm2() {
        let expected = concat!(
            "## Session Status\n\n",
            "The **Session Status** tool shows the status of sessions across all tabs. Each entry displays the ",
            "session name, a colored indicator dot, status text, and a keyboard shortcut to jump to that session.\n\n",
            "### Setting Status\n\n",
            "**Triggers:** Add a **Set Tab Status** trigger in **Prefs > Profiles > Advanced > Triggers**. ",
            "It lets you set the status text, dot color, and text color when a regex matches terminal output.\n\n",
            "**Control Sequence (OSC 21337):** Programs can set tab status directly:\n\n",
            "`printf '\\e]21337;status=Working;indicator=#ffa500\\a'`\n\n",
            "Supported keys (separated by `;`):\n\n",
            "* `status=TEXT`: Sets the status text (e.g., \u{201c}Working\u{201d}, \u{201c}Waiting\u{201d}).\n",
            "* `indicator=COLOR`: Sets the dot color.\n",
            "* `status-color=COLOR`: Sets the status text color.\n",
            "* `detail=TEXT`: Sets optional detail text shown below the status (wraps up to 3 lines).\n\n",
            "Colors use xterm format: `rgb:RR/GG/BB` (hex, 1-4 digits per component) or `#RRGGBB`.\n\n",
            "Set a key to empty to clear it: `status=` clears the status text.\n\n",
            "**Clear all status:** `printf '\\e]21337;status=;indicator=\\a'`\n\n",
            "**Program Status Protocol (OSC 7501):** A program can report that it is idle, working, ",
            "waiting on you, done, or failed, and can report on several tasks at once. A session with ",
            "more than one lists up to four of them, most urgent first, under its own row.\n\n",
            "### Priority Sorting\n\n",
            "Sessions are sorted by priority. Click the settings button to configure which status ",
            "keywords have the highest priority. The default order is: waiting, done, error, working, background, idle.\n\n",
            "### Snoozing\n\n",
            "Right-click a row and choose **Snooze** to move it to the bottom of the list and ",
            "dim it, either until its status changes or for a fixed time. A snoozed entry ",
            "automatically un-snoozes the next time its status changes, or when its time is up.",
        );
        assert_eq!(HELP_TEXT, expected);
        assert!(!HELP_TEXT.contains('\u{2014}') && !HELP_TEXT.contains('\u{2013}') && !HELP_TEXT.contains('\u{2699}'));
        assert!(HELP_TEXT.chars().all(|c| (c as u32) <= 0x1f000));
    }

    #[test]
    fn shortcuts_follow_iterm2() {
        assert_eq!(modifier_prefix(1), Some("Ctrl"));
        assert_eq!(modifier_prefix(4), Some("Win"));
        assert_eq!(modifier_prefix(5), Some("Alt"));
        assert_eq!(modifier_prefix(6), Some("Win+Alt"));
        assert_eq!(modifier_prefix(9), None);
        assert_eq!(modifier_prefix(10), None);

        // Another pane (ordinal 2 of 3) of the current tab.
        assert_eq!(shortcut_label(1, true, 2, 3, 9, 1), Some(crate::platform::by_cmd("Ctrl+2", "\u{2303}2").to_string()));
        assert_eq!(shortcut_label(1, true, 2, 3, 9, 9), Some("Pane 2".to_string()), "pane modifier none");

        // Tab 4, another tab.
        assert_eq!(shortcut_label(4, false, 1, 1, 4, 9), Some(crate::platform::by_cmd("Ctrl+Shift+4", "\u{2318}4").to_string()));
        assert_eq!(shortcut_label(4, false, 1, 1, 9, 9), Some("Tab 4".to_string()), "tab modifier none");

        // Tab 10 and beyond has no shortcut at all.
        assert_eq!(shortcut_label(10, false, 1, 1, 4, 1), None);

        // The focused pane of a background tab still gets its tab's label, never a pane label,
        // even though it looks like "the" pane (ordinal 1 of a multi-pane tab).
        assert_eq!(shortcut_label(2, false, 1, 3, 4, 1), Some(crate::platform::by_cmd("Ctrl+Shift+2", "\u{2318}2").to_string()));

        // A single-pane current tab also falls through to the tab label (iTerm2 only gives a
        // pane shortcut when the current tab has more than one session).
        assert_eq!(shortcut_label(3, true, 1, 1, 4, 1), Some(crate::platform::by_cmd("Ctrl+Shift+3", "\u{2318}3").to_string()));
    }

    fn srow(pane: u64, changed: u64, status: &str) -> StatusRow {
        StatusRow { pane, snoozed: false, priority: 1, changed, name: String::new(), status: Some(status.into()), detail: None, shortcut: None }
    }

    /// `ToolStatus.mergeByWorkgroup` (`:812-826`): a workgroup shows its most recent status only.
    #[test]
    fn merge_statuses_follow_iterm2() {
        let rows = || vec![srow(1, 1, "idle"), srow(2, 3, "working"), srow(3, 2, "waiting"), srow(9, 5, "solo")];
        let group = |p: u64| (p <= 3).then(|| "wg-A".to_string());
        let none = |_: u64| false;
        let merged = merge_rows(rows(), &group, &none);
        let shown: Vec<(u64, &str)> = merged.iter().map(|r| (r.pane, r.status.as_deref().unwrap())).collect();
        assert_eq!(shown, vec![(2, "working"), (9, "solo")], "the time-3 status represents the workgroup; a session in none stays");
        // Off (no group lookup) shows all of them.
        let off = merge_rows(rows(), &|_| None, &none);
        assert_eq!(off.iter().map(|r| r.pane).collect::<Vec<_>>(), vec![1, 2, 3, 9]);
        // Two workgroups stay two rows.
        let two = merge_rows(rows(), &|p| match p { 1 | 2 => Some("A".to_string()), 3 => Some("B".to_string()), _ => None }, &none);
        assert_eq!(two.iter().map(|r| r.pane).collect::<Vec<_>>(), vec![2, 3, 9]);
        // A member that is not snoozed beats a snoozed one; the shown peer beats a more recent hidden one.
        let mut snoozed = rows();
        snoozed[1].snoozed = true;
        assert_eq!(merge_rows(snoozed, &group, &none)[0].pane, 3, "a snoozed member loses representation");
        assert_eq!(merge_rows(rows(), &group, &|p| p == 1)[0].pane, 1, "the shown peer of a switcher represents the group");
        // Ties: priority (smaller wins), then the lower pane.
        let mut tie = vec![srow(4, 7, "a"), srow(5, 7, "b")];
        tie[1].priority = 0;
        assert_eq!(merge_rows(tie, &|_| Some("G".into()), &none)[0].pane, 5);
        assert_eq!(merge_rows(vec![srow(6, 7, "a"), srow(4, 7, "b")], &|_| Some("G".into()), &none)[0].pane, 4);
        // The setting is no longer a no-op.
        assert!(!MERGE_LABEL.1.is_empty());
        let app = include_str!("app/toolbelt_more_ui.rs");
        assert!(app.contains("status_tool::merge_rows(rows,"), "Session Status applies the merge");
    }

    #[test]
    fn a_dot_override_recolors_only_existing_dots() {
        let green = crate::palette::rgb(0, 255, 0);
        let patterns = vec![Pattern { pattern: "wait".into(), notify: false, dot: Some(green), text: None }];
        let with_dot = Status { status: Some("Waiting".into()), indicator: Some("#5f87ff".into()), ..Status::default() };
        assert_eq!(with_dot.display_dot_color(&patterns), Some(green));
        assert_eq!(tab_dot_with_patterns(&with_dot, &patterns, true), Some(green));
        assert_eq!(tab_dot_with_patterns(&with_dot, &patterns, false), None);

        let without_dot = Status { status: Some("Waiting".into()), indicator: None, ..Status::default() };
        assert_eq!(without_dot.display_dot_color(&patterns), None, "a dot override never adds a dot");
        assert_eq!(tab_dot_with_patterns(&without_dot, &patterns, true), None);

        assert_eq!(DOT_COLOR_COLUMN, "Dot");
        assert_eq!(TEXT_COLOR_COLUMN, "Text");
        assert_eq!(DOT_COLOR_TOOLTIP, "Color of the dot for statuses that match this pattern. Leave it empty to use the color the program chose.");
        assert_eq!(TEXT_COLOR_TOOLTIP, "Color of the status text for statuses that match this pattern. Leave it empty to use the color the program chose.");
        let pop = include_str!("status_popover_ui.rs");
        assert!(pop.contains("DOT_COLOR_COLUMN") && pop.contains("TEXT_COLOR_COLUMN"));
        assert!(pop.contains("DOT_COLOR_TOOLTIP") && pop.contains("TEXT_COLOR_TOOLTIP"));
    }

    #[test]
    fn a_text_override_applies_without_a_program_color() {
        let green = crate::palette::rgb(0, 255, 0);
        let red = crate::palette::rgb(255, 0, 0);
        let patterns = vec![Pattern { pattern: "wait".into(), notify: false, dot: Some(green), text: Some(red) }];
        let text_only = Status { status: Some("Waiting".into()), ..Status::default() };
        assert_eq!(text_only.display_text_color(&patterns), Some(red));
        assert_eq!(text_only.display_dot_color(&patterns), None);

        let plain = vec![Pattern { pattern: "wait".into(), notify: false, dot: None, text: None }];
        assert_eq!(text_only.display_text_color(&plain), None);

        let with_prog = Status { status: Some("Waiting".into()), status_color: Some("#888888".into()), ..Status::default() };
        assert_eq!(with_prog.display_text_color(&plain), crate::tabstatus::xterm_color("#888888"));
    }

    #[test]
    fn the_first_matching_pattern_decides() {
        let red = crate::palette::rgb(255, 0, 0);
        let patterns = vec![
            Pattern { pattern: "working".into(), notify: false, dot: None, text: None },
            Pattern { pattern: "work".into(), notify: false, dot: Some(red), text: Some(red) },
        ];
        let st = Status {
            status: Some("working".into()),
            indicator: Some("#ff9500".into()),
            status_color: Some("#ff9500".into()),
            ..Status::default()
        };
        let orange = crate::tabstatus::xterm_color("#ff9500");
        assert_eq!(st.display_dot_color(&patterns), orange);
        assert_eq!(st.display_text_color(&patterns), orange);

        // An empty pattern matches nothing.
        let empty = vec![Pattern { pattern: String::new(), notify: false, dot: Some(red), text: Some(red) }];
        assert_eq!(st.display_dot_color(&empty), orange);
        assert_eq!(st.display_text_color(&empty), orange);

        // Serialization omits empty color keys and preserves set ones.
        let no_color = patterns_value(&[Pattern { pattern: "wait".into(), notify: false, dot: None, text: None }]);
        let t = no_color.as_array().unwrap()[0].as_table().unwrap();
        assert!(t.get("dotColor").is_none() && t.get("textColor").is_none());
        let colored = patterns_value(&[Pattern { pattern: "wait".into(), notify: true, dot: Some(red), text: Some(crate::palette::rgb(0, 255, 0)) }]);
        assert_eq!(load_patterns(Some(&colored), None), vec![Pattern { pattern: "wait".into(), notify: true, dot: Some(red), text: Some(crate::palette::rgb(0, 255, 0)) }]);
    }

    #[test]
    fn stored_and_api_colors_stay_the_programs() {
        let red = crate::palette::rgb(255, 0, 0);
        let green = crate::palette::rgb(0, 255, 0);
        let patterns = vec![Pattern { pattern: "wait".into(), notify: false, dot: Some(red), text: Some(green) }];
        let st = Status {
            status: Some("Waiting".into()),
            indicator: Some("#5f87ff".into()),
            status_color: Some("#5f87ff".into()),
            ..Status::default()
        };
        assert_eq!(st.display_dot_color(&patterns), Some(red));
        assert_eq!(st.display_text_color(&patterns), Some(green));
        assert_eq!(st.indicator.as_deref(), Some("#5f87ff"));
        assert_eq!(st.status_color.as_deref(), Some("#5f87ff"));

        let mut saved = toml::Table::new();
        crate::restore_state::save_tab_status(&mut saved, &st);
        let restored = crate::restore_state::load_tab_status(&toml::Value::Table(saved)).unwrap();
        assert_eq!(restored.indicator.as_deref(), Some("#5f87ff"));
        assert_eq!(restored.status_color.as_deref(), Some("#5f87ff"));

        let req = include_str!("app/requests_ui.rs");
        assert!(req.contains("display_dot_color"), "tab drawing uses draw-time dot override");
        let more = include_str!("app/toolbelt_more_ui.rs");
        assert!(more.contains("display_dot_color") && more.contains("display_text_color"), "Session Status tool uses draw-time overrides");
    }

    #[test]
    fn status_follows_a_rename() {
        let more = include_str!("app/toolbelt_more_ui.rs");
        let extra = &more[more.find("fn status_extra(").unwrap()..more.find("fn prune_snoozes(").unwrap()];
        assert!(extra.contains("self.session_label(id).0.hash(h)"));
        // Hidden peers in workgroups also hash their session label so renames refresh their row.
        assert!(extra.matches("session_label(").count() >= 2, "both visible and hidden peer renames invalidate status_extra");
        // Pattern color edits also invalidate status_extra.
        assert!(extra.contains("p.dot") && extra.contains("p.text"));
        // Terminal/trigger/script/Edit-Session title changes invalidate toolbelt rows.
        let req = include_str!("app/requests_ui.rs");
        let share = &req[req.find("fn share_window_title(").unwrap()..req.find("fn set_window_frame(").unwrap()];
        assert!(share.contains("self.tools_changed()"), "OSC window title rename updates Session Status");
        let trig = include_str!("app/triggers_ui.rs");
        let set_title = &trig[trig.find("TriggerRequest::SetTitle").unwrap()..trig.find("TriggerRequest::TabStatus").unwrap()];
        assert!(set_title.contains("self.tools_changed()"), "SetTitle trigger rename updates Session Status");
        let edit = include_str!("app/edit_session_ui.rs");
        let sess_edit = &edit[edit.find("pub(super) fn session_edit(").unwrap()..edit.find("pub(super) fn follow_edit_session(").unwrap()];
        assert!(sess_edit.contains("set_title(None)"), "Edit Session Name clears program title like set_name");
    }
}
