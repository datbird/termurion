//! The pick and drag model of Move Session to Split Pane, Swap With Session and title bar
//! drags: iTerm2's `SplitSelectionView.m` (half under the pointer, looks) and
//! `MovePaneController.m` (the drop). Pure; the app side is `app/pane_move_ui.rs`.

use crate::hexcolor;
use crate::layout::{Axis, PaneId, Rect};
use crate::palette::{rgb, Rgb};
use crate::tmux_edits::{move_pane, swap_panes};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    None,
    West,
    East,
    North,
    South,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drop {
    Split { axis: Axis, before: bool },
    Swap,
    Cancel,
}

pub const ALPHA: f32 = 0.9;
pub const SOURCE_MOVE: &str = "Select a destination pane";
pub const SOURCE_SWAP: &str = "Select pane to swap with";
pub const TARGET_MOVE: &str = "Click to move source pane to this split";
pub const TARGET_SWAP: &str = "Click to swap source pane with this one";
pub const SWAP_WITH_SESSION: &str = "Swap With Session\u{2026}";

#[derive(Clone, Debug, PartialEq)]
pub struct Colors {
    pub source_fill: Rgb,
    pub source_border: Rgb,
    pub source_inner: Rgb,
    pub target_fill: Rgb,
    pub target_border: Rgb,
    pub target_inner: Rgb,
}

/// `SplitSelectionView updateAtPoint:` in top-down coordinates (x, y from the pane's top left).
/// Swap modes are always the full pane; otherwise the nearer horizontal and vertical halves
/// compete by their distance to the edge over the size, the lower score wins (horizontal on a
/// tie), nothing changes when that is the current half or the best score is 0.4 or more, and a
/// switch needs the new distance below the current half's less the hysteresis.
pub fn half_at(current: Half, swap: bool, w: f32, h: f32, x: f32, y: f32, scale: f32) -> Half {
    if swap {
        return Half::Full;
    }
    let (horiz, hs, hd) = if x < w / 2.0 { (Half::West, x / w, x) } else { (Half::East, (w - x) / w, w - x) };
    let (vert, vs, vd) = if y < h / 2.0 { (Half::North, y / h, y) } else { (Half::South, (h - y) / h, h - y) };
    let (best, score, dist) = if vs < hs { (vert, vs, vd) } else { (horiz, hs, hd) };
    if current == best || score >= 0.4 {
        return current;
    }
    let current_dist = match current {
        Half::West => x,
        Half::East => w - x,
        Half::North => y,
        Half::South => h - y,
        Half::None | Half::Full => f32::INFINITY,
    };
    let hysteresis = (0.05 * w.min(h)).max(8.0 * scale);
    if current_dist == f32::INFINITY || dist < current_dist - hysteresis {
        best
    } else {
        current
    }
}

/// The part of the pane a target highlights (`drawTargetWithMessage:`).
pub fn half_rect(r: Rect, half: Half) -> Option<Rect> {
    let (hw, hh) = (r.w / 2.0, r.h / 2.0);
    Some(match half {
        Half::None => return None,
        Half::West => Rect { w: hw, ..r },
        Half::East => Rect { x: r.x + hw, w: hw, ..r },
        Half::North => Rect { h: hh, ..r },
        Half::South => Rect { y: r.y + hh, h: hh, ..r },
        Half::Full => r,
    })
}

/// `MovePaneController`: a drop on the source does nothing; a swap needs the full pane; a move
/// splits the destination (West and East side by side, North and West first; no half is below).
pub fn drop_plan(half: Half, swap: bool, same_pane: bool) -> Drop {
    if same_pane {
        return Drop::Cancel;
    }
    match (swap, half) {
        (true, Half::Full) => Drop::Swap,
        (false, Half::West) => Drop::Split { axis: Axis::Row, before: true },
        (false, Half::East) => Drop::Split { axis: Axis::Row, before: false },
        (false, Half::North) => Drop::Split { axis: Axis::Column, before: true },
        // No half chosen: below the target (`MovePaneController.m:254-255`, `:269`, `:288`).
        (false, Half::South | Half::None) => Drop::Split { axis: Axis::Column, before: false },
        _ => Drop::Cancel,
    }
}

/// `PTYSession isCompatibleWith:`: both outside tmux, or the same tmux gateway.
pub fn compatible(src_gateway: Option<u64>, dst_gateway: Option<u64>) -> bool {
    src_gateway == dst_gateway
}

/// The tmux command for a drop, from numeric pane ids only.
pub fn tmux_command(src: u32, dst: u32, plan: Drop) -> Option<String> {
    match plan {
        Drop::Split { axis, before } => Some(move_pane(src, dst, axis == Axis::Row, before)),
        Drop::Swap => Some(swap_panes(src, dst)),
        Drop::Cancel => None,
    }
}

/// Each Advanced color through `hexcolor::parse`, else iTerm2's fallback (`SplitSelectionView.m`).
pub fn colors(get: &dyn Fn(&str) -> String) -> Colors {
    let of = |key: &str, fallback: Rgb| hexcolor::parse(&get(key)).unwrap_or(fallback);
    Colors {
        source_fill: of("SplitPaneSourceFillColor", rgb(0, 128, 0)),
        source_border: of("SplitPaneSourceBorderColor", rgb(255, 255, 255)),
        source_inner: of("SplitPaneSourceInnerBorderColor", rgb(0, 0, 0)),
        target_fill: of("SplitPaneTargetDropFillColor", rgb(128, 0, 0)),
        target_border: of("SplitPaneTargetDropBorderColor", rgb(255, 255, 255)),
        target_inner: of("SplitPaneTargetDropInnerBorderColor", rgb(0, 0, 0)),
    }
}

/// The message's scale (iTerm2 steps the font from 24 points down to 8 until the text fits):
/// the largest that fits `rect_w`, within 8/16 and 24/16 of the cell height (`_cell_h` is kept
/// so the caller states which cell the text width was measured against).
pub fn message_scale(text_w_at_1: f32, rect_w: f32, _cell_h: f32) -> f32 {
    let fit = if text_w_at_1 > 0.0 { rect_w / text_w_at_1 } else { f32::INFINITY };
    fit.clamp(8.0 / 16.0, 24.0 / 16.0)
}

/// Candidate pane for occlusion-aware Move / Swap targeting (`SplitSelectionView.m`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickTarget {
    pub pane: PaneId,
    pub rect: Rect,
    pub floating: bool,
    pub workgroup: bool,
}

/// Whether `source` may become a float (`ace14a181`: workgroup members cannot become floats).
pub fn may_become_float(source_workgroup: bool) -> bool {
    !source_workgroup
}

/// Whether swapping `source` and `target` is allowed (`ace14a181`: swapping a workgroup member
/// with a float would make the workgroup member float, so it is refused).
pub fn swap_allowed(source_floating: bool, source_workgroup: bool, target_floating: bool, target_workgroup: bool) -> bool {
    !((source_floating && target_workgroup) || (target_floating && source_workgroup))
}

/// Whether a pane drag places a floating pane at the drop point instead of splitting a tiled
/// pane (`MovePaneController dropPlacesFloatingPaneOverFloat:`, `ace14a181`).
pub fn drop_places_float(drag_in_progress: bool, has_source: bool, source_workgroup: bool, over_float: bool, dragging_float: bool, ctrl_held: bool) -> bool {
    if !drag_in_progress || !has_source || !may_become_float(source_workgroup) {
        return false;
    }
    over_float || (dragging_float && !ctrl_held)
}

/// Whether visible floats in every tab should hide temporarily while Control is held during a drag
/// so tiled panes beneath them can be docked onto (`MovePaneController dragDidMove`).
pub fn should_hide_floats_for_drag(dragging: bool, ctrl_held: bool) -> bool {
    dragging && ctrl_held
}

/// Occlusion-aware target selection (`f74767055`, `SplitSelectionView locationIsCoveredByFloatingPane:`).
/// `targets` must list visible floats front-to-back followed by tiled panes. The first hit
/// occludes everything beneath it; floats are targets only in swap mode (when swap is allowed).
pub fn pick_target_at(targets: &[PickTarget], source: PaneId, source_floating: bool, source_workgroup: bool, swap: bool, x: f32, y: f32) -> Option<(PaneId, Rect)> {
    let hit = targets.iter().find(|t| t.rect.contains(x, y))?;
    if hit.pane == source {
        return None;
    }
    if !swap && hit.floating {
        return None;
    }
    if swap && !swap_allowed(source_floating, source_workgroup, hit.floating, hit.workgroup) {
        return None;
    }
    Some((hit.pane, hit.rect))
}

/// Dock split plan for dropping a float onto `half`, together with the pane that keeps focus
/// (`565d5f52b`: docking a float keeps focus on the docked pane).
pub fn dock_target(half: Half, same_pane: bool, source: PaneId) -> Option<(Drop, PaneId)> {
    let plan = drop_plan(half, false, same_pane);
    (plan != Drop::Cancel).then_some((plan, source))
}

/// What releasing a pane drag over a tab bar does for a floating pane (`TransferToTab` when
/// Control is held over another tab cell, else `NewTab` at `over_slot`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabBarFloatAction {
    TransferToTab { window_key: u64, tab: usize },
    NewTab { window_key: u64, slot: usize },
    Nothing,
}

pub fn tab_bar_float_drop(
    dragging_float: bool,
    ctrl_held: bool,
    same_window: bool,
    source_tab: Option<usize>,
    over_tab: Option<(u64, usize)>,
    over_slot: Option<(u64, usize)>,
) -> TabBarFloatAction {
    if dragging_float && ctrl_held {
        if let Some((window_key, tab)) = over_tab {
            if same_window && source_tab == Some(tab) {
                return TabBarFloatAction::Nothing;
            }
            return TabBarFloatAction::TransferToTab { window_key, tab };
        }
    }
    if let Some((window_key, slot)) = over_slot {
        TabBarFloatAction::NewTab { window_key, slot }
    } else {
        TabBarFloatAction::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::rgb;

    #[test]
    fn halves_follow_iterm2() {
        let h = |cur, swap, w, hh, x, y, s| half_at(cur, swap, w, hh, x, y, s);
        assert_eq!(h(Half::None, false, 200.0, 100.0, 10.0, 50.0, 1.0), Half::West);
        assert_eq!(h(Half::West, false, 200.0, 100.0, 100.0, 5.0, 1.0), Half::North);
        assert_eq!(h(Half::North, false, 200.0, 100.0, 60.0, 45.0, 1.0), Half::North);
        for cur in [Half::None, Half::West, Half::East, Half::North, Half::South] {
            assert_eq!(h(cur, false, 200.0, 100.0, 80.0, 50.0, 1.0), cur);
        }
        assert_eq!(h(Half::None, false, 200.0, 100.0, 190.0, 50.0, 1.0), Half::East);
        assert_eq!(h(Half::None, false, 200.0, 100.0, 100.0, 95.0, 1.0), Half::South);
        for (x, y) in [(10.0, 50.0), (190.0, 50.0), (100.0, 5.0), (100.0, 95.0)] {
            assert_eq!(h(Half::None, true, 200.0, 100.0, x, y, 1.0), Half::Full);
        }
        // Hysteresis: 8 minimum on a 20 x 20 pane. From West at (9.9, y) North's distance y must
        // be below 9.9 - 8.
        assert_eq!(h(Half::West, false, 20.0, 20.0, 9.9, 3.0, 1.0), Half::West);
        assert_eq!(h(Half::West, false, 20.0, 20.0, 9.9, 1.0, 1.0), Half::North);
        // 400 x 400 uses 20: from West at (150, y), y must be below 130.
        assert_eq!(h(Half::West, false, 400.0, 400.0, 150.0, 135.0, 1.0), Half::West);
        assert_eq!(h(Half::West, false, 400.0, 400.0, 150.0, 125.0, 1.0), Half::North);
        // The minimum scales with the window scale (16 at scale 2).
        assert_eq!(h(Half::West, false, 20.0, 20.0, 9.9, 1.0, 2.0), Half::West);
    }

    #[test]
    fn drop_plan_follows_iterm2() {
        let split = |axis, before| Drop::Split { axis, before };
        assert_eq!(drop_plan(Half::West, false, false), split(Axis::Row, true));
        assert_eq!(drop_plan(Half::East, false, false), split(Axis::Row, false));
        assert_eq!(drop_plan(Half::North, false, false), split(Axis::Column, true));
        assert_eq!(drop_plan(Half::South, false, false), split(Axis::Column, false));
        assert_eq!(drop_plan(Half::Full, true, false), Drop::Swap);
        // No half chosen: iTerm2 splits below the target (`MovePaneController.m:254-255`, `:269`, `:288`).
        assert_eq!(drop_plan(Half::None, false, false), Drop::Split { axis: Axis::Column, before: false });
        assert_eq!(tmux_command(1, 2, drop_plan(Half::None, false, false)).as_deref(), Some("move-pane -s \"%1\" -t \"%2\" -v"));
        assert_eq!(drop_plan(Half::Full, false, false), Drop::Cancel);
        assert_eq!(drop_plan(Half::None, true, false), Drop::Cancel);
        for half in [Half::None, Half::West, Half::East, Half::North, Half::South, Half::Full] {
            for swap in [false, true] {
                assert_eq!(drop_plan(half, swap, true), Drop::Cancel);
            }
        }
        let r = Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 };
        let at = |x, y, w, h| Some(Rect { x, y, w, h });
        assert_eq!(half_rect(r, Half::West), at(0.0, 0.0, 100.0, 100.0));
        assert_eq!(half_rect(r, Half::East), at(100.0, 0.0, 100.0, 100.0));
        assert_eq!(half_rect(r, Half::North), at(0.0, 0.0, 200.0, 50.0));
        assert_eq!(half_rect(r, Half::South), at(0.0, 50.0, 200.0, 50.0));
        assert_eq!(half_rect(r, Half::Full), Some(r));
        assert_eq!(half_rect(r, Half::None), None);
        assert_eq!(tmux_command(1, 2, split(Axis::Row, true)).as_deref(), Some("move-pane -s \"%1\" -t \"%2\" -h -b"));
        assert_eq!(tmux_command(1, 2, split(Axis::Column, false)).as_deref(), Some("move-pane -s \"%1\" -t \"%2\" -v"));
        assert_eq!(tmux_command(1, 2, Drop::Swap).as_deref(), Some("swap-pane -s \"%1\" -t \"%2\""));
        assert_eq!(tmux_command(1, 2, Drop::Cancel), None);
    }

    #[test]
    fn compatibility_follows_iterm2() {
        assert!(compatible(None, None));
        assert!(compatible(Some(4), Some(4)));
        assert!(!compatible(Some(4), Some(5)));
        assert!(!compatible(None, Some(4)));
        assert!(!compatible(Some(4), None));
    }

    #[test]
    fn looks_follow_iterm2() {
        let c = colors(&|_| String::new());
        assert_eq!(
            [c.source_fill, c.source_border, c.source_inner, c.target_fill, c.target_border, c.target_inner],
            [rgb(0, 128, 0), rgb(255, 255, 255), rgb(0, 0, 0), rgb(128, 0, 0), rgb(255, 255, 255), rgb(0, 0, 0)]
        );
        let one = colors(&|k| if k == "SplitPaneTargetDropFillColor" { "#123456".to_string() } else { String::new() });
        assert_eq!(one.target_fill, rgb(0x12, 0x34, 0x56));
        assert_eq!(Colors { target_fill: c.target_fill, ..one.clone() }, c);
        let junk = colors(&|_| "junk".to_string());
        assert_eq!(junk, c);
        assert_eq!(ALPHA, 0.9);
        assert_eq!(SOURCE_MOVE, "Select a destination pane");
        assert_eq!(SOURCE_SWAP, "Select pane to swap with");
        assert_eq!(TARGET_MOVE, "Click to move source pane to this split");
        assert_eq!(TARGET_SWAP, "Click to swap source pane with this one");
        assert_eq!(SWAP_WITH_SESSION, "Swap With Session\u{2026}");
        assert_eq!(message_scale(600.0, 300.0, 16.0), 8.0 / 16.0);
        assert_eq!(message_scale(10.0, 300.0, 16.0), 24.0 / 16.0);
        let s = message_scale(400.0, 300.0, 16.0);
        assert!((s * 400.0 - 300.0).abs() < 0.01 && (0.5..=1.5).contains(&s));
    }

    #[test]
    fn control_drag_docks_and_keeps_focus() {
        // Without Control, dragging a float keeps it floating; with Control, it hides floats and
        // offers split-half docking that keeps focus on the docked pane.
        assert!(drop_places_float(true, true, false, false, true, false));
        assert!(!drop_places_float(true, true, false, false, true, true));
        assert!(should_hide_floats_for_drag(true, true));
        assert!(!should_hide_floats_for_drag(true, false));
        assert_eq!(dock_target(Half::East, false, 7), Some((Drop::Split { axis: Axis::Row, before: false }, 7)));
        assert_eq!(dock_target(Half::North, false, 7), Some((Drop::Split { axis: Axis::Column, before: true }, 7)));
        assert_eq!(dock_target(Half::West, true, 7), None);
    }

    #[test]
    fn control_drag_to_another_tab_moves_it() {
        // Control-drag onto another tab cell transfers the float to that tab; same tab is a no-op;
        // plain drag onto the tab bar opens a new tab.
        assert_eq!(
            tab_bar_float_drop(true, true, true, Some(0), Some((1, 2)), Some((1, 2))),
            TabBarFloatAction::TransferToTab { window_key: 1, tab: 2 }
        );
        assert_eq!(
            tab_bar_float_drop(true, true, true, Some(2), Some((1, 2)), Some((1, 2))),
            TabBarFloatAction::Nothing
        );
        assert_eq!(
            tab_bar_float_drop(true, true, false, Some(0), Some((9, 0)), Some((9, 0))),
            TabBarFloatAction::TransferToTab { window_key: 9, tab: 0 }
        );
        assert_eq!(
            tab_bar_float_drop(true, false, true, Some(0), Some((1, 2)), Some((1, 2))),
            TabBarFloatAction::NewTab { window_key: 1, slot: 2 }
        );
    }

    #[test]
    fn swap_highlights_only_the_float() {
        // Front-to-back targets: float 20 covers the right half of tiled pane 2.
        let targets = [
            PickTarget { pane: 20, rect: Rect { x: 150.0, y: 50.0, w: 200.0, h: 150.0 }, floating: true, workgroup: false },
            PickTarget { pane: 2, rect: Rect { x: 100.0, y: 0.0, w: 300.0, h: 300.0 }, floating: false, workgroup: false },
        ];
        // Pointer over float 20 where it covers tiled pane 2: highlights ONLY float 20.
        assert_eq!(pick_target_at(&targets, 1, false, false, true, 200.0, 100.0), Some((20, targets[0].rect)));
        // Pointer over uncovered part of tiled pane 2: highlights tiled pane 2.
        assert_eq!(pick_target_at(&targets, 1, false, false, true, 120.0, 20.0), Some((2, targets[1].rect)));
        // In move mode (not swap), a float is never split and still occludes the tiled pane beneath.
        assert_eq!(pick_target_at(&targets, 1, false, false, false, 200.0, 100.0), None);
    }

    #[test]
    fn a_workgroup_member_never_becomes_a_float() {
        // Dragging a workgroup member over a float refuses float placement.
        assert!(!may_become_float(true));
        assert!(may_become_float(false));
        assert!(!drop_places_float(true, true, true, true, false, false));
        assert!(drop_places_float(true, true, false, true, false, false));

        // Swapping a workgroup member with a float (either direction) is refused.
        assert!(!swap_allowed(false, true, true, false));
        assert!(!swap_allowed(true, false, false, true));
        assert!(swap_allowed(false, true, false, false));
        let targets = [
            PickTarget { pane: 20, rect: Rect { x: 150.0, y: 50.0, w: 200.0, h: 150.0 }, floating: true, workgroup: false },
            PickTarget { pane: 2, rect: Rect { x: 100.0, y: 0.0, w: 300.0, h: 300.0 }, floating: false, workgroup: true },
        ];
        assert_eq!(pick_target_at(&targets, 1, false, true, true, 200.0, 100.0), None, "workgroup source cannot swap with float");
        assert_eq!(pick_target_at(&targets, 30, true, false, true, 120.0, 20.0), None, "float source cannot swap with workgroup tiled pane");
    }
}
