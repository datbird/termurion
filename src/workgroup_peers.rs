//! Peers (milestone 13y1, Task 4): the pure side of a workgroup's peer group. Who the members are,
//! which one a digit or an offset picks, and what a segment's label says. The app side (swapping the
//! visible member into the pane) is `app/workgroup_app.rs`.
//!
//! Citations: `WPP` `iTermWorkgroupPeerPort.swift`, `WMS` `WorkgroupModeSwitcherItem.swift` under
//! `~/gitrepos/iterm2-ref/sources/Workgroups`.

use crate::keystroke;
use crate::menus::{Chord, ChordKey};
use crate::workgroup::{Kind, Shortcut, Workgroup};

/// A member's label when its display name is empty (`WPP:94`).
pub const EMPTY_LABEL: &str = "Peer";

/// The peer group of `w`: the root then its peers, each (config id, label, custom shortcut)
/// (`WPP:86-96`: the port's members are the peers' configs, the leader's first).
pub fn members(w: &Workgroup) -> Vec<(String, String, Option<Shortcut>)> {
    let Some(root) = w.root() else { return Vec::new() };
    let label = |s: &crate::workgroup::SessionConfig| if s.display_name.is_empty() { EMPTY_LABEL.to_string() } else { s.display_name.clone() };
    let mut out = vec![(root.unique_identifier.clone(), label(root), root.peer_switch_shortcut.clone())];
    for s in w.children(&root.unique_identifier).into_iter().filter(|s| s.kind == Kind::Peer) {
        out.push((s.unique_identifier.clone(), label(s), s.peer_switch_shortcut.clone()));
    }
    out
}

/// The member index Cmd+Option+Shift+`digit` picks among `count`: 1 to 8 directly when in range, 9
/// the last (`WPP:461-485`).
pub fn by_digit(count: usize, digit: u32) -> Option<usize> {
    if count == 0 {
        return None;
    }
    match digit {
        1..=8 if digit as usize <= count => Some(digit as usize - 1),
        9 => Some(count - 1),
        _ => None,
    }
}

/// The member `offset` places from `active`, skipping members that are not `alive`, wrapping at
/// both ends; None with one member or when every other member is dead (`WPP:543-575`). An unknown
/// `active` counts from the first.
pub fn by_offset(ids: &[String], active: &str, offset: i32, alive: &dyn Fn(&str) -> bool) -> Option<String> {
    let count = ids.len() as i64;
    if count < 2 {
        return None;
    }
    let base = ids.iter().position(|i| i == active).unwrap_or(0) as i64;
    for step in 1..count {
        let at = (base + offset as i64 * step).rem_euclid(count) as usize;
        if alive(&ids[at]) {
            return Some(ids[at].clone());
        }
    }
    None
}

/// The built-in shortcut's text for member `position` (1-based) when it is one of the first
/// eight. The ninth-key rule for the last member needs the count (`segment_label`).
pub fn digit_label(position: usize) -> Option<String> {
    (1..=8).contains(&position).then(|| digit_text(position as u32))
}

/// The keys that pick peer `digit` (1 to 9): iTerm2's Cmd+Option+Shift+digit, pressed as
/// Ctrl+Shift+Alt+F<digit> (`shortcut_key`).
fn digit_text(digit: u32) -> String {
    let chord = Chord { key: ChordKey::Char(char::from_digit(digit, 10).unwrap_or('1')), cmd: true, alt: true, shift: true, ctrl: false };
    crate::shortcut_key::mode().label(&chord)
}

/// A segment's text: the label, an em space, then the custom shortcut or the built-in one
/// (`WMS:34-57`, `:88-110`). The last of nine or more members shows the 9 shortcut.
pub fn segment_label(label: &str, custom: Option<&str>, position: usize, count: usize) -> String {
    let suffix = match custom {
        Some(c) => Some(c.to_string()),
        None => digit_label(position).or_else(|| (position == count && position > 8).then(|| digit_text(9))),
    };
    match suffix.filter(|s| !s.is_empty()) {
        Some(s) => format!("{label}\u{2003}{s}"),
        None => label.to_string(),
    }
}

/// The peer-switch shortcut of member `config` (`ToolStatus.peerSwitchShortcutLabel`, the mode
/// switcher's own rule): its custom shortcut, else the digit of positions 1 to 8, else 9 for the last of
/// nine or more; None for any other member or one that is no peer.
pub fn switch_label(w: &Workgroup, config: &str) -> Option<String> {
    let all = members(w);
    let (i, (_, _, shortcut)) = all.iter().enumerate().find(|(_, (c, _, _))| c == config)?;
    if let Some(custom) = shortcut.as_ref().and_then(custom_label).filter(|c| !c.is_empty()) {
        return Some(custom);
    }
    digit_label(i + 1).or_else(|| (i + 1 == all.len() && i + 1 > 8).then(|| digit_text(9)))
}

/// The digit of a Cmd+Option+Shift+digit chord (1 to 9); Cmd+Option+digit selects a window and takes no part.
pub fn chord_digit(c: &Chord) -> Option<u32> {
    if !(c.alt && c.shift && c.cmd && !c.ctrl) {
        return None;
    }
    match c.key {
        ChordKey::Char(d) => d.to_digit(10).filter(|d| (1..=9).contains(d)),
        _ => None,
    }
}

/// Whether `key` is the stored custom shortcut (iTerm2's keystroke equality: character and flags).
pub fn shortcut_matches(s: &Shortcut, key: &keystroke::Keystroke) -> bool {
    keystroke::parse(&s.serialized).is_some_and(|k| k.same_key(key))
}

/// The text of a custom shortcut for a segment, None when it does not parse.
pub fn custom_label(s: &Shortcut) -> Option<String> {
    keystroke::parse(&s.serialized).map(|k| k.label())
}

/// Previous Peer and Next Peer are enabled with more than one peer (`WPP:486-490`).
pub fn menu_enabled(peer_count: usize) -> bool {
    peer_count > 1
}

/// The pane whose clippings `pane` uses: a member of a peer group shares the shown member's, any other
/// member (a split, a tab) its own.
pub fn clip_home(peer_member: bool, shown: Option<crate::layout::PaneId>, pane: crate::layout::PaneId) -> crate::layout::PaneId {
    if peer_member { shown.unwrap_or(pane) } else { pane }
}

/// Whether a member shows its spinner: its agent reported Working.
pub fn busy(state: crate::session_state::State) -> bool {
    state == crate::session_state::State::Working
}

/// The pane to focus after tmux rebuilds a tab's layout (`sessionToActivateAfterAdoptingBuriedSessions:`):
/// if `prev_focused` is still in the layout, focus stays on it (e.g. a split member); if a newly
/// adopted peer from the same peer group took `prev_focused`'s slot, focus follows the slot onto
/// that peer; otherwise focus falls back to `anchor`.
pub fn focus_after_peer_relayout(
    prev_focused: crate::layout::PaneId,
    layout_panes: &[crate::layout::PaneId],
    adopted: &[crate::layout::PaneId],
    anchor: crate::layout::PaneId,
    same_peer_group: &dyn Fn(crate::layout::PaneId, crate::layout::PaneId) -> bool,
) -> crate::layout::PaneId {
    if layout_panes.contains(&prev_focused) {
        return prev_focused;
    }
    for &cand in adopted {
        if same_peer_group(prev_focused, cand) {
            return cand;
        }
    }
    anchor
}

/// Whether a peer-group member is shown in a tab (either directly or via a filter/replay stand-in).
pub fn is_peer_in_tab<T: PartialEq>(pane: &T, tab_panes: &[T], live_of: &dyn Fn(&T) -> Option<T>) -> bool {
    tab_panes.iter().any(|s| s == pane || live_of(s).as_ref() == Some(pane))
}

/// Whether a peer should be left in its tab when the workgroup tears down (`keeping_peers_in_tabs`
/// for tmux workgroups, where tmux owns the panes in view; buried/parked peers are always closed).
pub fn should_keep_peer_on_teardown(keeping_peers_in_tabs: bool, is_leader: bool, in_tab: bool) -> bool {
    is_leader || (keeping_peers_in_tabs && in_tab)
}

/// When a parked filtered member returns to a tab, its saved filter is restored only if it is
/// the active pane of the active tab; otherwise the saved filter is dropped.
pub fn filter_to_restore_on_adopt(saved_filter: Option<String>, active_in_current_tab: bool) -> Option<String> {
    saved_filter.filter(|_| active_in_current_tab)
}

/// Global Search rows for the members of peer groups that no tab shows (iTerm2 3095d1d69): each is
/// (window, tab, pane) of the tab that shows the group, in group order. `tabs` is every tab's panes
/// and `groups` each group's live members. A member in a tab is already searched; a group with
/// none in a tab has no place to stand.
pub fn hidden_members(tabs: &[(usize, usize, Vec<crate::layout::PaneId>)], groups: &[Vec<crate::layout::PaneId>]) -> Vec<(usize, usize, crate::layout::PaneId)> {
    let mut out = Vec::new();
    for group in groups {
        let Some((win, tab)) = tabs.iter().find(|(_, _, panes)| group.iter().any(|g| panes.contains(g))).map(|(w, t, _)| (*w, *t)) else { continue };
        for pane in group {
            if !tabs.iter().any(|(_, _, panes)| panes.contains(pane)) && !out.iter().any(|(_, _, p)| p == pane) {
                out.push((win, tab, *pane));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menus::{Chord, ChordKey};
    use crate::workgroup::claude_code::{config, DIFF, MAIN, REVIEW};
    use crate::workgroup::Shortcut;

    /// A member is busy while its agent reports Working (12f's status); the toolbar's segment shows the spinner.
    #[test]
    fn busy_flags_follow_the_reported_status() {
        use crate::session_state::State;
        assert!(busy(State::Working));
        for s in [State::Idle, State::Waiting, State::Unknown] {
            assert!(!busy(s), "{s:?}");
        }
        assert!(include_str!("app/workgroup_toolbar_ui.rs").contains("crate::workgroup_peers::busy(session_state::reported_state("));
    }

    /// Clippings are the peer group's (`PSPP:30-55`): a split or tab member has its own.
    #[test]
    fn clippings_are_shared_within_a_peer_group_only() {
        assert_eq!(clip_home(true, Some(7), 3), 7, "a peer-group member uses the shown member's");
        assert_eq!(clip_home(false, Some(7), 3), 3, "a split or tab member keeps its own");
        assert_eq!(clip_home(true, None, 3), 3);
        let app = include_str!("app/workgroup_app.rs");
        let f = &app[app.find("fn clip_home").unwrap()..];
        assert!(f[..f.find("\n    }\n").unwrap()].contains("config_of(pane).is_some()"), "keyed by the peer group");
    }

    fn ids() -> Vec<String> {
        members(&config()).into_iter().map(|m| m.0).collect()
    }

    #[test]
    fn peer_activation_follows_iterm2() {
        let m = members(&config());
        assert_eq!(m, vec![(MAIN.to_string(), "Chat".to_string(), None), (DIFF.to_string(), "Diff".to_string(), None), (REVIEW.to_string(), "Code Review".to_string(), None)]);
        let ids = ids();
        let all = |_: &str| true;
        assert_eq!(by_offset(&ids, MAIN, 1, &all).as_deref(), Some(DIFF));
        assert_eq!(by_offset(&ids, MAIN, -1, &all).as_deref(), Some(REVIEW), "wraps");
        assert_eq!(by_offset(&ids, REVIEW, 1, &all).as_deref(), Some(MAIN), "wraps forward");
        assert_eq!(by_offset(&ids, MAIN, 1, &|id: &str| id != DIFF).as_deref(), Some(REVIEW), "a dead member is skipped");
        assert_eq!(by_offset(&ids, MAIN, 4, &all).as_deref(), Some(DIFF), "an offset past the end wraps");
        assert_eq!(by_offset(&ids[..1], MAIN, 1, &all), None, "one member");
        assert_eq!(by_offset(&ids, MAIN, 1, &|id: &str| id == MAIN), None, "every other member dead");
        assert_eq!(by_offset(&ids, "gone", 1, &all).as_deref(), Some(DIFF), "an unknown active id counts from the first");
        assert_eq!(by_offset(&[], MAIN, 1, &all), None);
    }

    #[test]
    fn an_empty_label_reads_peer() {
        let mut w = config();
        for s in &mut w.sessions {
            s.display_name.clear();
        }
        assert!(members(&w).iter().all(|m| m.1 == "Peer"));
    }

    #[test]
    fn members_are_the_root_then_its_peers_only() {
        let mut w = config();
        let split = crate::workgroup::presets::coding_agent_plus_diff().sessions[0].clone();
        let mut extra = split;
        extra.unique_identifier = "x".into();
        extra.parent_id = Some(MAIN.into());
        extra.kind = crate::workgroup::Kind::Tab;
        w.sessions.push(extra);
        assert_eq!(members(&w).len(), 3, "a tab is not a peer");
    }

    #[test]
    fn peer_shortcuts_follow_iterm2() {
        assert_eq!(by_digit(3, 2), Some(1));
        assert_eq!(by_digit(3, 4), None);
        assert_eq!(by_digit(3, 9), Some(2));
        assert_eq!(by_digit(3, 0), None);
        assert_eq!(by_digit(0, 9), None);
        assert_eq!(by_digit(12, 8), Some(7));
        assert_eq!(by_digit(12, 9), Some(11));
        assert_eq!(by_digit(8, 8), Some(7));
        assert_eq!(digit_label(1).as_deref(), Some(crate::platform::by_cmd("Ctrl+Shift+Alt+F1", "\u{2325}\u{21e7}\u{2318}1")));
        assert_eq!(digit_label(8).as_deref(), Some(crate::platform::by_cmd("Ctrl+Shift+Alt+F8", "\u{2325}\u{21e7}\u{2318}8")));
        assert_eq!(digit_label(9), None, "the 9 rule needs the count");
        assert_eq!(digit_label(0), None);
        assert_eq!(segment_label("Diff", None, 2, 3), crate::platform::by_cmd("Diff\u{2003}Ctrl+Shift+Alt+F2", "Diff\u{2003}\u{2325}\u{21e7}\u{2318}2"));
        assert_eq!(segment_label("Last", None, 12, 12), crate::platform::by_cmd("Last\u{2003}Ctrl+Shift+Alt+F9", "Last\u{2003}\u{2325}\u{21e7}\u{2318}9"), "the last of nine or more");
        assert_eq!(segment_label("Mid", None, 10, 12), "Mid", "no shortcut for it");
        assert_eq!(segment_label("Diff", Some("Ctrl+D"), 2, 3), "Diff\u{2003}Ctrl+D", "a custom shortcut replaces the digit");
        assert_eq!(segment_label("Diff", Some(""), 2, 3), "Diff");
    }

    fn chord(digit: char, alt: bool, shift: bool, cmd: bool, ctrl: bool) -> Chord {
        Chord { key: ChordKey::Char(digit), cmd, alt, shift, ctrl }
    }

    #[test]
    fn the_digit_chord_is_cmd_option_shift_only() {
        assert_eq!(chord_digit(&chord('3', true, true, true, false)), Some(3));
        assert_eq!(chord_digit(&chord('9', true, true, true, false)), Some(9));
        assert_eq!(chord_digit(&chord('0', true, true, true, false)), None);
        assert_eq!(chord_digit(&chord('3', true, false, true, false)), None, "Cmd+Option+3 is Select Window");
        assert_eq!(chord_digit(&chord('3', true, true, true, true)), None);
        assert_eq!(chord_digit(&chord('a', true, true, true, false)), None);
        assert_eq!(chord_digit(&chord('3', false, true, true, false)), None);
    }

    #[test]
    fn the_digit_chords_collide_with_no_menu_item() {
        for d in '1'..='9' {
            assert!(crate::commands::command_for_chord(&chord(d, true, true, true, false)).is_none(), "{d}");
        }
    }

    #[test]
    fn a_custom_shortcut_matches_its_key() {
        let k = crate::keystroke::Keystroke::new(0x64, crate::keystroke::OPTION | crate::keystroke::CONTROL, None, 0x64);
        let sc = Shortcut { serialized: k.serialized() };
        assert!(shortcut_matches(&sc, &k));
        let other = crate::keystroke::Keystroke::new(0x65, crate::keystroke::OPTION | crate::keystroke::CONTROL, None, 0x65);
        assert!(!shortcut_matches(&sc, &other));
        assert!(!shortcut_matches(&Shortcut { serialized: "garbage".into() }, &k));
        assert_eq!(custom_label(&sc).as_deref(), Some(crate::platform::by_cmd("Ctrl+Alt+D", "\u{2303}\u{2325}D")));
        assert_eq!(custom_label(&Shortcut { serialized: "garbage".into() }), None);
    }

    #[test]
    fn the_menu_needs_more_than_one_peer() {
        assert!(!menu_enabled(0));
        assert!(!menu_enabled(1));
        assert!(menu_enabled(2));
        assert!(menu_enabled(3));
    }

    /// Upstream 522847437 (F-650): switching peers in a tmux workgroup swaps the peer's pane into
    /// the slot; focus in the slot stays on the peer that now fills it instead of moving to a
    /// split neighbor, while focus in a split neighbor stays on the split neighbor.
    #[test]
    fn switching_peers_keeps_focus_in_the_slot() {
        let (leader, split, peer, unrelated) = (10, 11, 12, 99);
        let same_group = |a: u64, b: u64| {
            let group = [leader, peer];
            group.contains(&a) && group.contains(&b)
        };
        // Leader was focused, layout now holds [peer, split]: focus follows the slot to `peer`.
        assert_eq!(
            focus_after_peer_relayout(leader, &[peer, split], &[peer], split, &same_group),
            peer,
            "focus must follow the slot onto the newly adopted peer, not move to split"
        );
        // Control: split was focused, layout holds [peer, split]: focus stays on `split`.
        assert_eq!(
            focus_after_peer_relayout(split, &[peer, split], &[peer], split, &same_group),
            split,
            "focus on the split stays on the split"
        );
        // Unrelated pane leaves layout: falls back to `anchor`.
        assert_eq!(
            focus_after_peer_relayout(unrelated, &[peer, split], &[peer], split, &same_group),
            split,
        );
        let tabs_ui = include_str!("app/tmux_tabs_ui.rs");
        assert!(tabs_ui.contains("focus_after_peer_relayout("), "tmux_relayout must preserve focus in the peer slot");
        let wg_app = include_str!("app/workgroup_app.rs");
        assert!(wg_app.contains("switch_tmux_peer("), "activate_peer must switch tmux peers via tmux");
    }

    /// Upstream 87e3ae336 (F-654) & 33fb90776 (F-910): when a peer switch parks a filtered tmux
    /// workgroup member (leader or peer, including when pane %0 swaps into a filtered peer's slot),
    /// the member stays parked with its filter saved and restores it only when active in the current tab.
    #[test]
    fn a_parked_filtered_member_is_buried() {
        // Restore filter only when returning as the active pane of the current tab.
        assert_eq!(filter_to_restore_on_adopt(Some("MAINLINE4".into()), true).as_deref(), Some("MAINLINE4"));
        assert_eq!(filter_to_restore_on_adopt(Some("MAINLINE4".into()), false), None);
        assert_eq!(filter_to_restore_on_adopt(None, true), None);

        // Stand-in showing a tmux peer (%2) is treated as the peer in the tab; pane %0 replacing
        // it in tmux_layout_pane still resolves %0 != %2.
        assert_eq!(crate::tmux_windows::tmux_layout_pane(false, 0, Some((true, 2))), Some(2));
        assert_eq!(crate::tmux_windows::tmux_layout_pane(true, 0, None), Some(0));
        assert_ne!(crate::tmux_windows::tmux_layout_pane(false, 0, Some((true, 2))), Some(0));

        let tabs_ui = include_str!("app/tmux_tabs_ui.rs");
        assert!(tabs_ui.contains("tmux_filter_to_restore"), "parked filtered member saves and restores its filter");
    }

    /// iTerm2 3095d1d69: only the shown member of a peer group is in a tab, so Global Search adds the
    /// others, once each, next to the tab that shows the group.
    #[test]
    fn global_search_finds_text_in_a_hidden_peer() {
        // Window 1 tab 0 holds pane 1 (the group's shown member); panes 2 and 3 are hidden members.
        let tabs = vec![(1usize, 0usize, vec![1u64]), (1, 1, vec![9])];
        let groups = vec![vec![1u64, 2, 3]];
        assert_eq!(hidden_members(&tabs, &groups), vec![(1, 0, 2), (1, 0, 3)]);
        // Members that are in tabs at the same time (tmux) are not added again.
        assert_eq!(hidden_members(&tabs, &[vec![1, 9]]), vec![]);
        // A group with nothing in a tab (a buried leader) has no row to stand under.
        assert_eq!(hidden_members(&tabs, &[vec![4, 5]]), vec![]);
        // And the text is really found in the hidden screen.
        let mut hidden = crate::screen::Screen::with_scrollback(20, 4, 100);
        hidden.feed(b"needle in the hidden peer");
        let hits = crate::find::find_hits(&hidden, "needle").unwrap();
        assert_eq!(hits.len(), 1);
        let src = include_str!("app/find_ui.rs");
        let search = &src[src.find("fn global_search").unwrap()..src.find("fn global_title").unwrap()];
        assert!(search.contains("hidden_peer_panes()"), "Find Globally reads the hidden peers");
    }
}
