//! The Control-Tab switcher model (`iTermTabSwitcher.swift`, `PTYTabView.m`):
//! most-recently-used tab list, 120 ms show delay, modifier-release commit,
//! "Last seen" formatting, tmux badges, and tab-bar-avoiding group placement.

use crate::mru::Mru;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::layout::Rect;
use crate::mouse::Mods;
use crate::palette::Rgb;

/// Quickly tapping and releasing the cycle chord switches tabs without flashing the overlay.
pub const SHOW_DELAY: Duration = Duration::from_millis(120);

/// Geometry constants matching `iTermTabSwitcher.swift` `Metrics` (in logical points).
pub const PREFERRED_PANEL_WIDTH: f32 = 560.0;
pub const ROW_HEIGHT: f32 = 54.0;
pub const MAX_VISIBLE_ROWS: usize = 8;
pub const PANEL_INSET: f32 = 4.0;
pub const PANEL_CORNER_RADIUS: f32 = 8.0;
pub const ROW_CORNER_RADIUS: f32 = 6.0;
pub const LEADING: f32 = 12.0;
pub const TRAILING: f32 = 12.0;
pub const ICON_SIZE: f32 = 28.0;
pub const ICON_SPACING: f32 = 10.0;
pub const COLUMN_SPACING: f32 = 12.0;
pub const LINE_SPACING: f32 = 2.0;
pub const TITLE_FONT_SIZE: f32 = 15.0;
pub const SECONDARY_FONT_SIZE: f32 = 12.0;
pub const BADGE_SIZE: f32 = 14.0;
pub const BADGE_SPACING: f32 = 6.0;
pub const COLOR_STRIPE_X: f32 = 4.0;
pub const COLOR_STRIPE_WIDTH: f32 = 4.0;
pub const COLOR_STRIPE_VERTICAL_INSET: f32 = 9.0;
pub const SCROLL_STEP: f32 = 24.0;
pub const SCREEN_MARGIN: f32 = 20.0;

/// Global preference key (`Settings > Appearance > Tabs > Control-Tab Switcher`).
pub const PREF_KEY: &str = "ShowTabSwitcherWhenCyclingTabs";

/// Whether `mods` includes at least one modifier key (`PTYTabView.m:kAllModifiers`).
/// Only bindings with a modifier keep the switcher open until modifier release.
pub fn has_cycle_modifier(mods: Mods) -> bool {
    mods.ctrl || mods.alt || mods.cmd || mods.shift
}

/// What one reading of the held modifiers does to a cycle under way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CyclePoll {
    /// Every cycle modifier is up: the switcher commits.
    pub commit_switcher: bool,
    /// Read again shortly: a cycle goes on, or a modifier is still held.
    pub watch: bool,
}

/// Whether the held modifiers are to be read: a cycle goes on (wherever it began, iTerm2
/// 9a61dea7c), or one ended with a modifier still held.
pub fn cycle_under_way(watching: bool, mru_mods: Option<Mods>, switcher_open: bool) -> bool {
    watching || mru_mods.is_some() || switcher_open
}

pub fn settle_cycle(switcher: Option<&Switcher>, mru_mods: &mut Option<Mods>, mru: &mut Mru, held: Mods) -> CyclePoll {
    if mru_mods.is_some_and(|c| !modifiers_still_held(c, held)) {
        *mru_mods = None;
        mru.commit();
    }
    let commit_switcher = switcher.is_some_and(|s| s.modifiers_released(held));
    let watch = (switcher.is_some() && !commit_switcher) || mru_mods.is_some() || held != Mods::default();
    CyclePoll { commit_switcher, watch }
}

/// The modifiers a cycle under way goes by when winit reports a change: the system's own when it
/// can be read (`live`), since winit reports none held once a web view takes the keyboard.
pub fn cycle_mods_held(winit: Mods, live: Option<Mods>) -> Mods {
    live.unwrap_or(winit)
}

/// The key and modifiers a page's key passed on to a terminal tab is encoded with: the chord's
/// own (`bits`, the page's), since winit reports none held while the page has the keyboard.
/// The text is the layout's, or off Windows the chord's own character (Shift-a is "A"). The
/// Shift-only character (`bare`, macOS) is what Option set to Meta or Esc+ sends.
pub fn passed_on_press(chord: &crate::menus::Chord, bits: u8, cmd_is_key: bool, layout: Option<String>, bare: Option<String>) -> (crate::keys::Key, Option<crate::keys::Key>, Mods, Option<String>) {
    let text = layout.or_else(|| crate::browser_keys::own_char(chord, None));
    (crate::browser_keys::terminal_key_of(&chord.key), bare.map(crate::keys::Key::Text), page_chord_mods(bits, cmd_is_key), text)
}

/// The system's modifiers (`held`) as a cycle reads them: Win as `cmd_read` says, then remapped
/// through `remap` (in-app remapping) as every key reader sees them.
/// `sides` are the sides last known (winit's, or the system's where it says them); only the ones
/// of modifiers `held` still has count.
pub fn live_cycle_mods(held: Mods, cmd_is_key: bool, cycle_uses_cmd: bool, remap: Option<&crate::remap::Tags>, sides: crate::keyproto::Sides) -> Mods {
    let held = cmd_read(held, cmd_is_key, cycle_uses_cmd);
    // A side counts only while its modifier is held; a held one with no side known counts as its
    // left key (`remap_in_app`).
    let sides = crate::keyproto::Sides {
        lctrl: sides.lctrl && held.ctrl,
        rctrl: sides.rctrl && held.ctrl,
        lalt: sides.lalt && held.alt,
        ralt: sides.ralt && held.alt,
        lwin: sides.lwin && held.cmd,
        rwin: sides.rwin && held.cmd,
        func: false,
    };
    match remap {
        Some(tags) => crate::remap::remap_in_app(tags, held, sides).0,
        None => held,
    }
}

/// The modifiers read from the system: Win is Cmd only where it is the Cmd key, or the cycle chord
/// holds it (elsewhere a held Win would stick on the next chord).
pub fn cmd_read(held: Mods, cmd_is_key: bool, cycle_uses_cmd: bool) -> Mods {
    Mods { cmd: held.cmd && (cmd_is_key || cycle_uses_cmd), ..held }
}

/// The modifiers a web page's chord says are held (`browser_keys` bits).
pub fn page_chord_mods(bits: u8, cmd_is_key: bool) -> Mods {
    use crate::browser_keys::{ALT, CTRL, SHIFT, WIN};
    Mods { shift: bits & SHIFT != 0, ctrl: bits & CTRL != 0, alt: bits & ALT != 0, cmd: cmd_is_key && bits & WIN != 0 }
}

/// A key the open switcher answers (`PTYTabView.m:switcherHandleKeyDown`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitcherKey {
    Cancel,
    Commit,
    Next,
    Previous,
    /// W, Backspace and Delete close the highlighted tab.
    Close,
}

/// The switcher's key for a Windows virtual key code from a web page. Left and Right commit, as any
/// other key does; a page's key cannot be passed on, so they end there.
pub fn switcher_key_of_vk(vk: u32) -> Option<SwitcherKey> {
    Some(match vk {
        0x1B => SwitcherKey::Cancel,
        0x0D | 0x25 | 0x27 => SwitcherKey::Commit,
        0x28 => SwitcherKey::Next,
        0x26 => SwitcherKey::Previous,
        0x57 | 0x08 | 0x2E => SwitcherKey::Close,
        _ => return None,
    })
}

/// The binding of `stroke` in a profile's key map that acts on the tab switched to (not an ignore
/// or "do nothing" row).
pub fn binding_in(map: &toml::Table, stroke: &crate::keystroke::Keystroke, agnostic: bool) -> Option<crate::keyaction::Binding> {
    stroke
        .find(map, agnostic)
        .and_then(|k| crate::keyaction::Binding::from_value(map.get(k)?))
        .filter(|b| !matches!(b.action, 22 | 24))
}

/// What the web key gate knows of an open switcher: while it is open every key is kept from the
/// page (iTerm2 catches them app-wide), the switcher's own, the highlighted tab's bindings and any
/// other key, which is meant for the tab switched to (`switcherHandleKeyDown`). It takes nothing
/// once the switcher is gone.
pub struct SwitcherGate {
    open: std::sync::Weak<()>,
}

impl SwitcherGate {
    pub fn new(switcher: &Switcher) -> Self {
        Self { open: std::sync::Arc::downgrade(&switcher.alive) }
    }

    /// Every key but a lone modifier.
    pub fn takes(&self, vk: u32, _mods: u8) -> bool {
        self.open.upgrade().is_some() && !crate::browser_keys::modifier_vk(vk)
    }
}

/// What the open switcher does with a key a web page raised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageAct {
    /// Commit, then the key acts on the tab switched to.
    PassOn,
    Key(SwitcherKey),
}

/// `switcherHandleKeyDown`'s order: Cycle Tabs goes on as ever (None), then the destination tab's
/// binding, then the switcher's own keys; any other key commits and goes on to the tab switched to.
pub fn page_switcher_act(cycles: bool, destination_binds: bool, vk: u32) -> Option<PageAct> {
    if cycles {
        None
    } else if destination_binds {
        Some(PageAct::PassOn)
    } else {
        Some(switcher_key_of_vk(vk).map_or(PageAct::PassOn, PageAct::Key))
    }
}

/// Where a key the open switcher passed on goes in the tab switched to (`switcherHandleKeyDown`
/// hands the event to the new first responder).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassOn {
    /// A global binding or a menu chord runs, as for any key.
    Chord,
    /// The page's address field has the keyboard: the key is typed into it.
    Field,
    /// The page gets the key.
    Page,
    /// The session gets it through the terminal's key encoder.
    Terminal,
}

/// `routed`: the key has a global binding or menu chord; `browser`: the tab switched to shows a
/// web page; `field`: that page's address field has the keyboard (the first responder there).
pub fn pass_on(routed: bool, browser: bool, field: bool) -> PassOn {
    match (routed, browser, field) {
        (true, _, _) => PassOn::Chord,
        (false, true, true) => PassOn::Field,
        (false, true, false) => PassOn::Page,
        (false, false, _) => PassOn::Terminal,
    }
}

/// What to do with a key the switcher passed on to a page, held until that page has keyboard
/// focus: the tab switched to is shown and focused on the next placement pass, after the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeldKeyStep {
    /// The page is up: the held press, then everything queued behind it, goes now.
    Send,
    /// Not yet: keep it.
    Wait,
    /// The bound passed first: all of it is dropped (logged once), never sent late.
    Drop,
}

/// What `HeldKey::queue` did with a key event that came while a key was held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queued {
    /// For another pane: not held, it goes its usual way.
    NotMine,
    /// Queued behind the held press.
    Queued,
    /// The queue is full: dropped (`HELD_QUEUE_MAX`).
    Full,
}

/// How many key events can wait behind a held press.
pub const HELD_QUEUE_MAX: usize = 64;

/// A key the switcher passed on to a page that is not up yet, and every key event for that page
/// that came after it, in order. They go together when the page is up, so the page sees them in
/// the order they were typed, or are dropped together at the bound.
#[derive(Debug)]
pub struct HeldKey<T> {
    /// The pane whose page gets them.
    pub pane: u64,
    /// The passed-on press (and its release, when it is made here) first, then the events queued
    /// behind them.
    items: Vec<T>,
    until: Instant,
    /// The page was already on screen and could take focus before the switch (the switcher
    /// went back to its own tab): nothing changes for it, so it is up now.
    up_already: bool,
    /// The frames the page had drawn when a placement pass showed it.
    shown_at: Option<u64>,
    /// The key code of the passed-on press when its release is still to come from the keyboard
    /// (the committing key on Linux): the real release goes to the page in its real place, queued
    /// here or sent its usual way after the send, so the page sees exactly one.
    release_of: Option<u32>,
}

/// How many owed releases are kept.
pub const OWED_MAX: usize = 16;

/// The release still owed by a passed-on press that was dropped (`HeldKey::owed_release`): the
/// page never got the press, so the release must not reach it either. Taken once, by the first
/// event for that key on that pane: its release is swallowed; a new press means the release was
/// missed (the window lost the keyboard), and it clears the debt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwedRelease {
    pub pane: u64,
    pub vk: u32,
}

impl OwedRelease {
    /// Whether the key event (`pane`, `vk`, press or release) is swallowed. Every dropped press
    /// owes its own release (review 1, M4: a second drop never overwrites a first debt); each
    /// debt is cleared by the first event for its key on its pane either way.
    pub fn take(owed: &mut Vec<OwedRelease>, pane: u64, vk: u32, pressed: bool) -> bool {
        match owed.iter().position(|o| o.pane == pane && o.vk == vk) {
            Some(i) => {
                owed.remove(i);
                !pressed
            }
            None => false,
        }
    }

    /// Records the debt of a dropped hold, once per key and pane, keeping the newest
    /// `OWED_MAX` (a debt whose key never comes again is forgotten in time).
    pub fn owe(owed: &mut Vec<OwedRelease>, debt: Option<OwedRelease>) {
        if let Some(d) = debt.filter(|d| !owed.contains(d)) {
            if owed.len() >= OWED_MAX {
                owed.remove(0);
            }
            owed.push(d);
        }
    }
}

impl<T> HeldKey<T> {
    pub fn new(pane: u64, press: Vec<T>, until: Instant, up_already: bool, release_of: Option<u32>) -> Self {
        Self { pane, items: press, until, up_already, shown_at: None, release_of }
    }

    /// A placement pass showed the page, which had drawn `frames` frames by then (the first only).
    pub fn note_shown(&mut self, frames: u64) {
        self.shown_at.get_or_insert(frames);
    }

    /// Whether a placement pass has shown the page since the hold.
    pub fn shown(&self) -> bool {
        self.shown_at.is_some()
    }

    /// A key event (`vk`, press or release) for `pane` while the hold lasts.
    pub fn queue(&mut self, pane: u64, vk: u32, pressed: bool, item: T) -> Queued {
        if pane != self.pane {
            return Queued::NotMine;
        }
        // The passed-on press's own release always has a place, so its press is never left
        // without one at the page (one past the bound at most).
        let own_release = !pressed && self.release_of == Some(vk);
        if own_release {
            self.release_of = None;
        } else if self.items.len() >= HELD_QUEUE_MAX {
            return Queued::Full;
        }
        self.items.push(item);
        Queued::Queued
    }

    /// The release the page is owed nothing for when the hold is dropped: the passed-on press's,
    /// if it has not come yet. Swallowed when it comes (`OwedRelease::take`).
    pub fn owed_release(&self) -> Option<OwedRelease> {
        self.release_of.map(|vk| OwedRelease { pane: self.pane, vk })
    }

    /// `reports_focus`: the engine tells Termurion when a page takes focus (WebView2, WKWebView);
    /// `focus_reported`: it did, for this page; `frames`: the frames the page has drawn now (None
    /// with no view), the signal where the engine reports nothing (the WebKitGTK helper drops a
    /// key sent to a page that has not drawn since its show). A page already up goes at once; a
    /// focus report counts only once the page was shown; the bound wins over everything, so
    /// nothing is sent long after it was typed.
    pub fn step(&self, now: Instant, reports_focus: bool, focus_reported: bool, frames: Option<u64>) -> HeldKeyStep {
        if now >= self.until {
            return HeldKeyStep::Drop;
        }
        let ready = frames.is_some()
            && (self.up_already
                || if reports_focus {
                    focus_reported && self.shown()
                } else {
                    matches!((self.shown_at, frames), (Some(at), Some(n)) if n > at)
                });
        if ready { HeldKeyStep::Send } else { HeldKeyStep::Wait }
    }

    /// The held press (and release), then the queued events, in order.
    pub fn into_items(self) -> Vec<T> {
        self.items
    }
}

/// Whether any modifier from `cycle` is still held in `current`
/// (`(modifierFlags & _cycleModifierFlags) != 0` in `PTYTabView.m`).
pub fn modifiers_still_held(cycle: Mods, current: Mods) -> bool {
    (cycle.ctrl && current.ctrl)
        || (cycle.alt && current.alt)
        || (cycle.cmd && current.cmd)
        || (cycle.shift && current.shift)
}

/// Whether the switcher row shows a tmux client or control-mode gateway badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TmuxBadge {
    None,
    /// The tab shows a tmux window (`iTermTabSwitcherItem.TmuxRole.client`).
    Client,
    /// A session in the tab runs tmux in control mode (`iTermTabSwitcherItem.TmuxRole.gateway`).
    Gateway,
}

impl TmuxBadge {
    pub fn description(self) -> Option<&'static str> {
        match self {
            TmuxBadge::None => None,
            TmuxBadge::Client => Some("tmux window"),
            TmuxBadge::Gateway => Some("tmux gateway"),
        }
    }
}

/// Formats how long ago a tab was last selected (`iTermTabSwitcherItem.lastSeenDescription`),
/// returning `None` for the currently active tab or a tab that was never previously active.
pub fn last_seen_text(last_seen: Option<Instant>, now: Instant) -> Option<String> {
    let seen = last_seen?;
    let secs = now.saturating_duration_since(seen).as_secs();
    if secs < 60 {
        return Some("Last seen just now".to_string());
    }
    let total_mins = secs / 60;
    let days = total_mins / (24 * 60);
    let hours = (total_mins / 60) % 24;
    let mins = total_mins % 60;
    let mut parts: Vec<String> = Vec::with_capacity(2);
    for (value, unit) in [(days, 'd'), (hours, 'h'), (mins, 'm')] {
        if value > 0 {
            parts.push(format!("{value}{unit}"));
            if parts.len() == 2 {
                break;
            }
        }
    }
    Some(format!("Last seen {} ago", parts.join(" ")))
}

/// Keeps only the first line, trimmed (`iTermTabSwitcherItem.singleLine`).
pub fn single_line(s: &str) -> String {
    s.lines().next().unwrap_or("").trim().to_string()
}

/// Abbreviates `home` prefix to `~` without touching the filesystem.
pub fn abbreviate_home(path: &str, home: Option<&Path>) -> String {
    let Some(h) = home.and_then(|p| p.to_str()).filter(|s| !s.is_empty()) else {
        return path.to_string();
    };
    if path == h {
        return "~".to_string();
    }
    if let Some(rest) = path.strip_prefix(h)
        && (rest.starts_with('/') || rest.starts_with('\\'))
    {
        return format!("~{rest}");
    }
    path.to_string()
}

/// Snapshot of what the switcher displays for one tab.
#[derive(Clone, Debug)]
pub struct SwitcherItem {
    pub tab_id: u64,
    pub title: String,
    pub icon: Option<crate::scene::TabImage>,
    pub status_text: Option<String>,
    pub status_color: Option<Rgb>,
    pub detail: Option<String>,
    pub directory: Option<String>,
    pub hostname: Option<String>,
    pub tab_color: Option<Rgb>,
    pub state_icon: Option<crate::scene::TabIcon>,
    pub dot_color: Option<Rgb>,
    pub tmux_badge: TmuxBadge,
    pub last_seen: Option<Instant>,
}

impl SwitcherItem {
    /// Remote host and directory, matching `iTermTabSwitcherItem.location`.
    pub fn location(&self) -> Option<String> {
        match (self.hostname.as_deref(), self.directory.as_deref()) {
            (Some(h), Some(d)) => Some(format!("{h}:{d}")),
            (Some(h), None) => Some(h.to_string()),
            (None, Some(d)) => Some(d.to_string()),
            (None, None) => None,
        }
    }

    /// Segments of the secondary line (`status · detail · location`), with optional per-segment color.
    pub fn secondary_segments(&self) -> Vec<(String, Option<Rgb>)> {
        let mut out: Vec<(String, Option<Rgb>)> = Vec::new();
        let mut push = |text: String, color: Option<Rgb>| {
            if !out.is_empty() {
                out.push((" \u{00b7} ".to_string(), None));
            }
            out.push((text, color));
        };
        if let Some(status) = &self.status_text {
            push(status.clone(), self.status_color);
        }
        if let Some(detail) = &self.detail {
            push(detail.clone(), None);
        }
        if let Some(loc) = self.location() {
            push(loc, None);
        }
        out
    }
}

/// Active Control-Tab switcher session state.
#[derive(Debug)]
pub struct Switcher {
    items: Vec<SwitcherItem>,
    selected: usize,
    cycle_mods: Mods,
    opened_at: Instant,
    visible: bool,
    /// Dropped with the switcher, so the web key gate knows at once that it closed.
    alive: std::sync::Arc<()>,
}

// A copy is not the open switcher: it has its own `alive`, so it never keeps a web gate taking keys.
impl Clone for Switcher {
    fn clone(&self) -> Self {
        Switcher { items: self.items.clone(), selected: self.selected, cycle_mods: self.cycle_mods, opened_at: self.opened_at, visible: self.visible, alive: Default::default() }
    }
}

impl Switcher {
    /// Starts a switcher session when `enabled`, `items.len() >= 2`, and `mods` has a modifier.
    /// Steps once in `forward` direction from the currently active tab.
    pub fn try_open(
        enabled: bool,
        items: Vec<SwitcherItem>,
        active_tab: u64,
        forward: bool,
        mods: Mods,
        now: Instant,
    ) -> Option<Switcher> {
        if !enabled || items.len() < 2 || !has_cycle_modifier(mods) {
            return None;
        }
        let initial = items.iter().position(|it| it.tab_id == active_tab).unwrap_or(0);
        let mut switcher = Switcher {
            items,
            selected: initial,
            cycle_mods: mods,
            opened_at: now,
            visible: false,
            alive: Default::default(),
        };
        switcher.step(forward);
        Some(switcher)
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Deadline for the initial 120 ms delay before the overlay appears; `None` once visible.
    pub fn show_deadline(&self) -> Option<Instant> {
        (!self.visible).then_some(self.opened_at + SHOW_DELAY)
    }

    /// Advances the show-delay timer; returns `true` on the transition from hidden to visible.
    pub fn tick(&mut self, now: Instant) -> bool {
        if !self.visible && now >= self.opened_at + SHOW_DELAY {
            self.visible = true;
            return true;
        }
        false
    }

    pub fn items(&self) -> &[SwitcherItem] {
        &self.items
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn highlighted(&self) -> Option<&SwitcherItem> {
        self.items.get(self.selected)
    }

    pub fn highlighted_id(&self) -> Option<u64> {
        self.highlighted().map(|it| it.tab_id)
    }

    pub fn cycle_mods(&self) -> Mods {
        self.cycle_mods
    }

    /// Moves the highlight forward or backward by one row, wrapping at the ends.
    pub fn step(&mut self, forward: bool) -> usize {
        let n = self.items.len();
        if n == 0 {
            self.selected = 0;
            return 0;
        }
        self.selected = if forward {
            (self.selected + 1) % n
        } else if self.selected == 0 {
            n - 1
        } else {
            self.selected - 1
        };
        self.selected
    }

    /// Sets the highlight to `index` if in range; returns `true` if the index changed.
    pub fn select_index(&mut self, index: usize) -> bool {
        if index >= self.items.len() || index == self.selected {
            return false;
        }
        self.selected = index;
        true
    }

    pub fn modifiers_released(&self, current: Mods) -> bool {
        !modifiers_still_held(self.cycle_mods, current)
    }

    /// Replaces the list while open (when a tab is added or closed). Keeps the highlighted tab
    /// selected if still present, or clamps to the same slot. Returns `false` if fewer than 2 tabs
    /// remain (the caller should cancel the switcher).
    pub fn reload(&mut self, items: Vec<SwitcherItem>) -> bool {
        if items.len() < 2 {
            return false;
        }
        let prev = self.highlighted_id();
        self.selected = prev
            .and_then(|id| items.iter().position(|it| it.tab_id == id))
            .unwrap_or_else(|| self.selected.min(items.len() - 1));
        self.items = items;
        true
    }
}

/// Panel width in logical points on a screen work area `work_w` points wide.
pub fn panel_width(work_w: f32) -> f32 {
    PREFERRED_PANEL_WIDTH.min((work_w - 2.0 * SCREEN_MARGIN).max(200.0))
}

/// Panel height in logical points for `count` tabs.
pub fn panel_height(count: usize) -> f32 {
    let visible = count.clamp(1, MAX_VISIBLE_ROWS) as f32;
    visible * ROW_HEIGHT + 2.0 * PANEL_INSET
}

/// Whether the screen has room for the preview panel beside the switcher list.
pub fn shows_preview(work_w: f32, preview_space: f32) -> bool {
    work_w - 2.0 * SCREEN_MARGIN >= PREFERRED_PANEL_WIDTH + preview_space
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.w > 0.0
        && a.h > 0.0
        && b.w > 0.0
        && b.h > 0.0
        && a.x < b.x + b.w
        && a.x + a.w > b.x
        && a.y < b.y + b.h
        && a.y + a.h > b.y
}

/// Places a group of `size` points centered in the portion of `anchor` not covered by `avoiding`,
/// clamped inside `work` (with `SCREEN_MARGIN`), avoiding `avoiding` if possible.
/// All coordinates are top-down logical points.
pub fn group_origin(size: (f32, f32), anchor: Rect, avoiding: Rect, work: Rect) -> (f32, f32) {
    let gap = SCREEN_MARGIN;
    let clamp = |x: f32, y: f32| -> (f32, f32) {
        if work.w <= 0.0 || work.h <= 0.0 {
            return (x, y);
        }
        let min_x = work.x + gap;
        let max_x = (work.x + work.w - gap - size.0).max(min_x);
        let min_y = work.y + gap;
        let max_y = (work.y + work.h - gap - size.1).max(min_y);
        (x.clamp(min_x, max_x), y.clamp(min_y, max_y))
    };
    let overlaps = |(x, y): (f32, f32)| -> bool {
        rects_intersect(Rect { x, y, w: size.0, h: size.1 }, avoiding)
    };

    let mut region = anchor;
    if rects_intersect(anchor, avoiding) {
        let pieces = [
            Rect { x: anchor.x, y: anchor.y, w: anchor.w, h: avoiding.y - anchor.y },
            Rect { x: anchor.x, y: avoiding.y + avoiding.h, w: anchor.w, h: anchor.y + anchor.h - (avoiding.y + avoiding.h) },
            Rect { x: anchor.x, y: anchor.y, w: avoiding.x - anchor.x, h: anchor.h },
            Rect { x: avoiding.x + avoiding.w, y: anchor.y, w: anchor.x + anchor.w - (avoiding.x + avoiding.w), h: anchor.h },
        ];
        if let Some(biggest) = pieces
            .into_iter()
            .filter(|r| r.w > 0.0 && r.h > 0.0)
            .max_by(|a, b| (a.w * a.h).total_cmp(&(b.w * b.h)))
        {
            region = biggest;
        }
    }
    let centered = clamp(region.x + (region.w - size.0) / 2.0, region.y + (region.h - size.1) / 2.0);
    if !overlaps(centered) {
        return centered;
    }
    let candidates = [
        clamp(centered.0, avoiding.y + avoiding.h + gap),
        clamp(centered.0, avoiding.y - gap - size.1),
        clamp(avoiding.x + avoiding.w + gap, centered.1),
        clamp(avoiding.x - gap - size.0, centered.1),
    ];
    candidates.into_iter().find(|&pt| !overlaps(pt)).unwrap_or(centered)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mru::Mru;

    /// A passed-on key waits for the page switched to to be up, keys typed after it wait behind
    /// it, and nothing goes late.
    #[test]
    fn a_held_key_goes_only_once_the_page_is_up() {
        use HeldKeyStep::*;
        let t0 = Instant::now();
        let until = t0 + std::time::Duration::from_secs(1);
        let held = |up: bool| HeldKey::new(7, vec!["down", "up"], until, up, None);
        // No report (the WebKitGTK helper): a frame drawn after the placement pass sends it.
        let mut h = held(false);
        assert_eq!(h.step(t0, false, false, Some(3)), Wait, "not shown yet");
        h.note_shown(3);
        h.note_shown(9);
        assert_eq!(h.step(t0, false, false, Some(3)), Wait, "shown, not drawn since");
        assert_eq!(h.step(t0, false, false, Some(4)), Send);
        // The engine reports focus (WebView2, WKWebView): a report counts once the page was shown.
        let mut h = held(false);
        assert_eq!(h.step(t0, true, true, Some(0)), Wait, "a stale report on a page not shown yet");
        h.note_shown(0);
        assert_eq!(h.step(t0, true, false, Some(5)), Wait, "drawn is not focused");
        assert_eq!(h.step(t0, true, true, Some(0)), Send);
        // The switcher went back to the page's own tab: it is up already.
        let h = held(true);
        assert_eq!(h.step(t0, false, false, Some(0)), Send);
        assert_eq!(h.step(t0, true, false, Some(0)), Send);
        // The pane went (no view): it waits, and the bound drops it.
        assert_eq!(h.step(t0, false, false, None), Wait);
        // The bound wins over a late focus.
        let mut h = held(false);
        h.note_shown(0);
        assert_eq!(h.step(until, false, false, Some(9)), Drop);
        assert_eq!(h.step(until, true, true, Some(0)), Drop);
    }

    /// Keys for the held page wait behind the held press, the press's own release takes its real
    /// place in the queue, another pane's keys are not held, and the queue is bounded.
    #[test]
    fn keys_typed_while_a_key_is_held_wait_behind_it() {
        let until = Instant::now() + std::time::Duration::from_secs(1);
        // Linux: only the press is held; the keyboard's release comes later.
        let mut h = HeldKey::new(7, vec!["k down"], until, false, Some(75));
        assert_eq!(h.queue(8, 76, true, "other pane"), Queued::NotMine);
        assert_eq!(h.queue(7, 76, true, "l down"), Queued::Queued, "typed before the release");
        assert_eq!(h.owed_release(), Some(OwedRelease { pane: 7, vk: 75 }));
        assert_eq!(h.queue(7, 75, false, "k up"), Queued::Queued, "the real release, in its place");
        assert_eq!(h.owed_release(), None, "nothing owed once it came");
        assert_eq!(h.queue(7, 76, false, "l up"), Queued::Queued);
        assert_eq!(h.into_items(), vec!["k down", "l down", "k up", "l up"]);
        // A press whose release is made here (a page raised it): nothing is owed.
        let h = HeldKey::new(7, vec!["k down", "k up"], until, false, None);
        assert_eq!(h.owed_release(), None);
        let mut h = HeldKey::new(7, vec![0u32], until, false, Some(5));
        for n in 1..HELD_QUEUE_MAX as u32 {
            assert_eq!(h.queue(7, 1, true, n), Queued::Queued);
        }
        assert_eq!(h.queue(7, 1, true, 99), Queued::Full);
        assert_eq!(h.queue(7, 1, false, 98), Queued::Full, "another release is bounded too");
        assert_eq!(h.queue(7, 5, false, 97), Queued::Queued, "the passed-on press's release always has a place");
        assert_eq!(h.into_items().len(), HELD_QUEUE_MAX + 1);
    }

    /// Review N1: the committing key's release reaches the page exactly once in every timing on
    /// Linux. Modeled end to end: the held press, the keyboard's release before or after the send
    /// (or never), and the bound.
    #[test]
    fn the_committing_keys_release_goes_exactly_once() {
        #[derive(Debug, PartialEq)]
        enum Ev { Down, Up }
        // What the page gets, given when the release comes relative to the hold's end.
        fn run(release_while_held: bool, release_after: bool, dropped: bool, up_already: bool) -> Vec<Ev> {
            let t0 = Instant::now();
            let until = t0 + std::time::Duration::from_secs(1);
            let mut page = Vec::new();
            let mut owed: Vec<OwedRelease> = Vec::new();
            let mut h = Some(HeldKey::new(7, vec![Ev::Down], until, up_already, Some(75)));
            // The keyboard route (`browser_winit_key`): the owed-release check, the queue, else forwarded.
            let mut key = |h: &mut Option<HeldKey<Ev>>, owed: &mut Vec<OwedRelease>, page: &mut Vec<Ev>, pressed: bool| {
                if OwedRelease::take(owed, 7, 75, pressed) {
                    return;
                }
                let ev = if pressed { Ev::Down } else { Ev::Up };
                match h.as_mut() {
                    Some(held) => assert_eq!(held.queue(7, 75, pressed, ev), Queued::Queued),
                    None => page.push(ev),
                }
            };
            if up_already {
                // The same tab: sent at once, before any release.
                assert_eq!(h.as_ref().unwrap().step(t0, false, false, Some(0)), HeldKeyStep::Send);
                page.extend(h.take().unwrap().into_items());
            } else if release_while_held {
                key(&mut h, &mut owed, &mut page, false);
            }
            if let Some(held) = h.take() {
                if dropped {
                    assert_eq!(held.step(until, false, false, Some(0)), HeldKeyStep::Drop);
                    OwedRelease::owe(&mut owed, held.owed_release());
                } else {
                    page.extend(held.into_items());
                }
            }
            if release_after {
                key(&mut h, &mut owed, &mut page, false);
            }
            page
        }
        use Ev::*;
        assert_eq!(run(true, false, false, false), vec![Down, Up], "the release came while held");
        assert_eq!(run(false, true, false, false), vec![Down, Up], "the release came after the send (real typing)");
        assert_eq!(run(false, true, false, true), vec![Down, Up], "the same tab: sent at once");
        assert_eq!(run(true, false, true, false), Vec::<Ev>::new(), "dropped at the bound with its release");
        assert_eq!(run(false, true, true, false), Vec::<Ev>::new(), "dropped, the late release is swallowed");
        // A release that never came: the next press of that key clears the debt and goes.
        let mut owed = vec![OwedRelease { pane: 7, vk: 75 }];
        assert!(!OwedRelease::take(&mut owed, 8, 75, false), "another pane's key is not swallowed");
        assert!(!OwedRelease::take(&mut owed, 7, 76, false), "another key is not swallowed");
        assert!(!OwedRelease::take(&mut owed, 7, 75, true), "a new press goes");
        assert!(owed.is_empty());
        assert!(!OwedRelease::take(&mut owed, 7, 75, false), "and its release too");
        // Review 1, M4: two drops in a row, the first key still held: each owes its own release.
        let mut owed = Vec::new();
        OwedRelease::owe(&mut owed, Some(OwedRelease { pane: 7, vk: 75 }));
        OwedRelease::owe(&mut owed, Some(OwedRelease { pane: 7, vk: 76 }));
        OwedRelease::owe(&mut owed, Some(OwedRelease { pane: 7, vk: 76 }));
        OwedRelease::owe(&mut owed, None);
        assert_eq!(owed.len(), 2, "one debt per key");
        assert!(OwedRelease::take(&mut owed, 7, 75, false), "the first key's late release is swallowed");
        assert!(OwedRelease::take(&mut owed, 7, 76, false), "and the second's");
        assert!(owed.is_empty());
        for vk in 0..OWED_MAX as u32 + 4 {
            OwedRelease::owe(&mut owed, Some(OwedRelease { pane: 7, vk }));
        }
        assert_eq!(owed.len(), OWED_MAX, "bounded");
        assert!(!owed.contains(&OwedRelease { pane: 7, vk: 0 }) && owed.contains(&OwedRelease { pane: 7, vk: OWED_MAX as u32 + 3 }), "the newest kept");
    }

    fn item(id: u64, title: &str, last_seen: Option<Instant>) -> SwitcherItem {
        SwitcherItem {
            tab_id: id,
            title: title.to_string(),
            icon: None,
            status_text: None,
            status_color: None,
            detail: None,
            directory: None,
            hostname: None,
            tab_color: None,
            state_icon: None,
            dot_color: None,
            tmux_badge: TmuxBadge::None,
            last_seen,
        }
    }

    fn ctrl() -> Mods {
        Mods { ctrl: true, ..Mods::default() }
    }

    fn mru_items(mru: &Mru, now: Instant, active: u64) -> Vec<SwitcherItem> {
        mru.order()
            .iter()
            .map(|&id| item(id, &format!("Tab {id}"), (id != active).then_some(now)))
            .collect()
    }

    #[test]
    fn the_switcher_orders_most_recent_first() {
        let mut mru = Mru::default();
        for id in [10, 20, 30] {
            mru.touch(id);
        }
        // 30 is active (most recent), then 20, then 10.
        let now = Instant::now();
        let items = mru_items(&mru, now, 30);
        let sw = Switcher::try_open(true, items, 30, true, ctrl(), now).unwrap();
        let ids: Vec<u64> = sw.items().iter().map(|it| it.tab_id).collect();
        assert_eq!(ids, vec![30, 20, 10]);
        assert_eq!(sw.highlighted_id(), Some(20));
    }

    #[test]
    fn release_switches_to_the_highlight() {
        let mut mru = Mru::default();
        for id in [1, 2, 3] {
            mru.touch(id);
        }
        let now = Instant::now();
        let mut sw = Switcher::try_open(true, mru_items(&mru, now, 3), 3, true, ctrl(), now).unwrap();
        sw.step(true);
        assert_eq!(sw.highlighted_id(), Some(1));
        assert!(!sw.modifiers_released(ctrl()));
        assert!(sw.modifiers_released(Mods::default()));
        assert_eq!(sw.highlighted_id(), Some(1));
        mru.touch(1);
        assert_eq!(mru.order(), &[1, 3, 2]);
    }

    #[test]
    fn escape_cancels() {
        let mut mru = Mru::default();
        for id in [1, 2, 3] {
            mru.touch(id);
        }
        let now = Instant::now();
        let mut sw = Switcher::try_open(true, mru_items(&mru, now, 3), 3, true, ctrl(), now).unwrap();
        sw.step(true);
        assert_eq!(sw.highlighted_id(), Some(1));
        // Cancelling drops the switcher without touching MRU, leaving tab 3 active and first.
        drop(sw);
        assert_eq!(mru.order(), &[3, 2, 1]);
    }

    #[test]
    fn switcher_drops_a_closed_tab() {
        let now = Instant::now();
        let items = vec![item(3, "Three", None), item(2, "Two", Some(now)), item(1, "One", Some(now))];
        let mut sw = Switcher::try_open(true, items.clone(), 3, true, ctrl(), now).unwrap();
        // Highlighted is tab 2; step to tab 1, then close tab 2 -> highlight stays on tab 1.
        sw.step(true);
        assert_eq!(sw.highlighted_id(), Some(1));
        assert!(sw.reload(vec![items[0].clone(), items[2].clone()]));
        assert_eq!(sw.highlighted_id(), Some(1));
        // Closing tab 1 leaves only tab 3 (< 2 tabs), so the switcher closes.
        assert!(!sw.reload(vec![items[0].clone()]));
    }

    fn shift_ctrl() -> Mods {
        Mods { shift: true, ..ctrl() }
    }

    /// iTerm2 9a61dea7c: a web view takes the modifier's release, so any cycle under way reads the
    /// held modifiers, wherever it began. Switcher off: the cycle starts in a terminal, lands on
    /// a browser tab and ends when Control is released.
    #[test]
    fn control_tab_switcher_stays_open_in_browser() {
        let mut mru = Mru::default();
        for id in [1, 2, 3] {
            mru.touch(id);
        }
        let mut mods = None;
        assert!(!cycle_under_way(false, mods, false), "nothing to read when idle");
        assert_eq!(mru.step(true), Some(2));
        mods = Some(ctrl());
        assert!(cycle_under_way(false, mods, false), "a cycle that never saw a page key is read too");
        let held = settle_cycle(None, &mut mods, &mut mru, ctrl());
        assert_eq!(held, CyclePoll { commit_switcher: false, watch: true });
        assert!(mru.cycling() && mods.is_some());
        let up = settle_cycle(None, &mut mods, &mut mru, Mods::default());
        assert_eq!(up, CyclePoll { commit_switcher: false, watch: false });
        assert!(!mru.cycling() && mods.is_none());
        assert_eq!(mru.order()[0], 2, "the landed tab is committed");
        // Pressed again: a new cycle, back to the tab just left.
        assert_eq!(mru.step(true), Some(3));
        // Shift coming up does not end a Ctrl+Shift cycle.
        mods = Some(shift_ctrl());
        assert!(settle_cycle(None, &mut mods, &mut mru, ctrl()).watch && mru.cycling());
    }

    /// The same with the switcher on: it stays open while Control is held and commits on release,
    /// and the modifiers are read until all are up.
    #[test]
    fn a_held_cycle_keeps_the_switcher_open_until_release() {
        let now = Instant::now();
        let mut mru = Mru::default();
        mru.touch(2);
        mru.touch(1);
        let items = mru_items(&mru, now, 1);
        let sw = Switcher::try_open(true, items, 1, true, ctrl(), now).unwrap();
        let mut mods = None;
        assert!(cycle_under_way(false, mods, true));
        assert_eq!(settle_cycle(Some(&sw), &mut mods, &mut mru, ctrl()), CyclePoll { commit_switcher: false, watch: true });
        assert_eq!(settle_cycle(Some(&sw), &mut mods, &mut mru, Mods::default()), CyclePoll { commit_switcher: true, watch: false });
        // Cancelled with Control still held: keep reading so the release is not lost.
        assert!(settle_cycle(None, &mut mods, &mut mru, ctrl()).watch);
        assert!(cycle_under_way(true, None, false));
        assert!(!settle_cycle(None, &mut mods, &mut mru, Mods::default()).watch);
    }

    /// Win is a modifier only where it is the Cmd key, or the cycle chord holds it.
    #[test]
    fn a_held_win_key_is_not_cmd_where_it_is_not() {
        let win = Mods { cmd: true, ..ctrl() };
        assert_eq!(cmd_read(win, false, false), ctrl());
        assert_eq!(cmd_read(win, true, false), win);
        assert_eq!(cmd_read(win, false, true), win);
        // A page's chord says which keys are held.
        use crate::browser_keys::{CTRL, SHIFT, WIN};
        assert_eq!(page_chord_mods(CTRL | SHIFT, false), shift_ctrl());
        assert_eq!(page_chord_mods(CTRL | WIN, false), ctrl());
        assert_eq!(page_chord_mods(CTRL | WIN, true), win);
    }

    /// I4 (iTerm2 `switcherHandleKeyDown`): with the switcher open, a web page never gets Escape,
    /// Return, the arrows or the close keys; the switcher does.
    #[test]
    fn the_switcher_takes_its_keys_from_a_web_page() {
        use SwitcherKey::*;
        let now = Instant::now();
        let mut mru = Mru::default();
        mru.touch(2);
        mru.touch(1);
        let sw = Switcher::try_open(true, mru_items(&mru, now, 1), 1, true, ctrl(), now).unwrap();
        let gate = SwitcherGate::new(&sw);
        for (vk, want) in [(0x1B, Cancel), (0x0D, Commit), (0x28, Next), (0x26, Previous), (0x25, Commit), (0x27, Commit), (0x57, Close), (0x08, Close), (0x2E, Close)] {
            assert_eq!(page_switcher_act(false, false, vk), Some(PageAct::Key(want)), "vk {vk:#x}");
            assert!(gate.takes(vk, crate::browser_keys::CTRL), "vk {vk:#x}");
        }
        // R-D7d: any other key, such as Control-C, is for the tab switched to, not the page left.
        assert_eq!(page_switcher_act(false, false, 0x43), Some(PageAct::PassOn), "Control-C");
        assert!(gate.takes(0x43, crate::browser_keys::CTRL));
        assert!(!gate.takes(0x11, crate::browser_keys::CTRL), "a modifier alone is no key");
        // Closed: the very next key is the page's, before any gate refresh.
        drop(sw);
        assert!(!gate.takes(0x1B, crate::browser_keys::CTRL));
    }

    /// N2: a key the tab being switched to binds is taken from the page and passed on to that tab
    /// (`commitSwitcherSelectionPassingEvent`), ahead of the switcher's own use of it.
    #[test]
    fn the_destination_tabs_binding_beats_the_switcher_over_a_page() {
        let now = Instant::now();
        let mut mru = Mru::default();
        mru.touch(2);
        mru.touch(1);
        let sw = Switcher::try_open(true, mru_items(&mru, now, 1), 1, true, ctrl(), now).unwrap();
        let chord = crate::browser_keys::chord_of(0x28, crate::browser_keys::CTRL).unwrap();
        let stroke = crate::keyroute::press_from_chord(&chord).stroke;
        let row: toml::Table = toml::from_str("Action = 11\nText = \"0x0a\"").unwrap();
        let mut map = toml::Table::new();
        map.insert(stroke.legacy(), toml::Value::Table(row));
        assert!(binding_in(&map, &stroke, false).is_some());
        assert_eq!(page_switcher_act(false, true, 0x28), Some(PageAct::PassOn), "Ctrl+Down bound there");
        assert_eq!(page_switcher_act(false, true, 0x4A), Some(PageAct::PassOn), "any bound key");
        assert_eq!(page_switcher_act(true, true, 0x09), None, "Cycle Tabs steps as before");
        assert!(SwitcherGate::new(&sw).takes(0x28, crate::browser_keys::CTRL));
    }

    /// HC-W2: with the switcher off, a held Control-Tab cycle that lands on a browser tab goes on
    /// until Control is really released (iTerm2 keeps one cycle); winit's empty report when the
    /// page takes the keyboard does not end it.
    #[test]
    fn a_cycle_onto_a_web_page_lasts_until_control_is_released() {
        let mut mru = Mru::default();
        for id in [3, 2, 1] {
            mru.touch(id);
        }
        assert_eq!(mru.step(true), Some(2));
        let mut cycle = Some(ctrl());
        let mut end = |winit: Mods, live: Option<Mods>, mru: &mut Mru| settle_cycle(None, &mut cycle, mru, cycle_mods_held(winit, live)).watch;
        assert!(end(Mods::default(), Some(ctrl()), &mut mru), "the page took the keyboard: Control is still down");
        assert_eq!(mru.step(true), Some(3), "the next Tab steps on in the same cycle");
        end(Mods::default(), Some(Mods::default()), &mut mru);
        assert_eq!(mru.step(true), Some(1), "released on tab 3: a new cycle starts from it");
        assert_eq!(cycle_mods_held(ctrl(), None), ctrl(), "no system read: winit's word");
    }

    /// Re-review N2: a key passed on to a terminal tab keeps the page's modifiers: Control-C is
    /// 0x03, F5 its escape sequence, whatever winit says is held.
    #[test]
    fn a_passed_on_key_is_encoded_with_its_own_modifiers() {
        use crate::browser_keys::{CTRL, chord_of};
        let bytes = |vk: u32, bits: u8| {
            // Off Windows the layout says nothing (`layout_text` is None).
            let (key, shifted, mods, text) = passed_on_press(&chord_of(vk, bits).unwrap(), bits, false, None, None);
            crate::keys::press_bytes_with(&key, Some(&key), shifted.as_ref(), text.as_deref(), mods, crate::keys::AltSide::Left, false, false, false, &crate::keys::KeyOptions { left_option: 2, right_option: 2, option_is_alt: true, app_keypad_allowed: false, left_changeable: true, right_changeable: false, right_unset: false })
        };
        assert_eq!(bytes(0x43, CTRL), Some(vec![0x03]));
        assert_eq!(bytes(0x74, 0), Some(b"\x1b[15~".to_vec()));
        assert_eq!(bytes(0x74, CTRL), Some(b"\x1b[15;5~".to_vec()));
        // Re-review r2 N4: Shift-a types "A" where the layout says nothing.
        assert_eq!(bytes(0x41, crate::browser_keys::SHIFT), Some(b"A".to_vec()));
    }

    /// R-B1a, R-B1b: off Windows the engine's text for the key is what it types: Shift-1 is "!",
    /// and an Option key set to Normal types its composed character.
    #[test]
    fn a_passed_on_key_types_the_engines_text() {
        use crate::browser_keys::{ALT, SHIFT, chord_of, event_text};
        let sent = |vk: u32, bits: u8, engine: &str, bare: &str, option: i64| {
            let typed = event_text(Some(engine));
            let (key, shifted, mods, text) = passed_on_press(&chord_of(vk, bits).unwrap(), bits, false, typed, event_text(Some(bare)));
            crate::keys::press_bytes_with(&key, Some(&key), shifted.as_ref(), text.as_deref(), mods, crate::keys::AltSide::Left, false, false, false, &crate::keys::KeyOptions { left_option: option, right_option: option, option_is_alt: true, app_keypad_allowed: false, left_changeable: true, right_changeable: false, right_unset: false })
        };
        assert_eq!(sent(0x31, SHIFT, "!", "!", 2), Some(b"!".to_vec()));
        if crate::platform::keys::OPTION_HAS_A_LAYER {
            // macOS gives Option's layer character as the text, and the Shift-only one as `bare`.
            assert_eq!(sent(0x41, ALT, "\u{e5}", "a", 0), Some("\u{e5}".as_bytes().to_vec()), "Option=Normal composes");
            assert_eq!(sent(0x41, ALT, "\u{e5}", "a", 2), Some(b"\x1ba".to_vec()), "Option=Esc+ sends Esc and the key's own a");
            // I1: Option-Shift-. under Esc+ is M->.
            assert_eq!(sent(0xBE, ALT | SHIFT, "\u{2d8}", ">", 2), Some(b"\x1b>".to_vec()), "Esc+ keeps Shift");
        } else {
            assert_eq!(sent(0x41, ALT, "a", "a", 0), Some(b"\x1ba".to_vec()), "Normal acts as Esc+ with no Option layer");
        }
    }

    /// Re-review note: the release poll reads the system's modifiers remapped as the key readers
    /// see them, as `cycle_held_now` does, so the two never disagree.
    #[test]
    fn the_live_modifiers_are_remapped_in_the_app() {
        let tags = crate::remap::Tags { left_control: 7, ..crate::remap::Tags::identity() };
        let none = crate::keyproto::Sides::default();
        let held = live_cycle_mods(ctrl(), false, false, Some(&tags), none);
        assert!(held.cmd && !held.ctrl, "left Control acts as Win: {held:?}");
        assert_eq!(live_cycle_mods(ctrl(), false, false, None, none), ctrl());
        // Re-review r2 N5: Right Control acting as Win starts a cycle (Cmd) that lasts while it
        // is held, and ends when the system says it is up, whatever side winit last knew.
        let tags = crate::remap::Tags { right_control: 7, ..crate::remap::Tags::identity() };
        let right = crate::keyproto::Sides { rctrl: true, ..none };
        let mut cycle = Some(live_cycle_mods(ctrl(), true, true, Some(&tags), right));
        assert!(cycle.is_some_and(|c| c.cmd && !c.ctrl), "{cycle:?}");
        let mut mru = Mru::default();
        for id in [2, 1] {
            mru.touch(id);
        }
        mru.step(true);
        assert!(settle_cycle(None, &mut cycle, &mut mru, live_cycle_mods(ctrl(), true, true, Some(&tags), right)).watch && cycle.is_some(), "still held");
        settle_cycle(None, &mut cycle, &mut mru, live_cycle_mods(Mods::default(), true, true, Some(&tags), right));
        assert!(cycle.is_none(), "released");
        let src = include_str!("app/tab_switcher_ui.rs");
        assert_eq!(src.matches("tab_switcher::live_cycle_mods(").count(), 2, "the poll and cycle_held_now read alike");
    }

    /// Review M2: an unbound key passed on reaches the page or the session switched to.
    #[test]
    fn a_passed_on_key_reaches_the_tab_switched_to() {
        assert_eq!(pass_on(true, true, false), PassOn::Chord);
        assert_eq!(pass_on(true, true, true), PassOn::Chord, "a menu chord runs first, as for any key");
        assert_eq!(pass_on(true, false, false), PassOn::Chord);
        assert_eq!(pass_on(false, true, false), PassOn::Page);
        // The page's address field has the keyboard: the key is typed into it (iTerm2's first
        // responder there is the field).
        assert_eq!(pass_on(false, true, true), PassOn::Field);
        assert_eq!(pass_on(false, false, false), PassOn::Terminal);
        assert_eq!(pass_on(false, false, true), PassOn::Terminal);
    }

    /// D7 note N2c: a copy of the switcher never keeps the page's keys once the switcher closes.
    #[test]
    fn a_copy_of_the_switcher_keeps_no_gate_open() {
        let now = Instant::now();
        let mut mru = Mru::default();
        mru.touch(2);
        mru.touch(1);
        let sw = Switcher::try_open(true, mru_items(&mru, now, 1), 1, true, ctrl(), now).unwrap();
        let gate = SwitcherGate::new(&sw);
        let copy = sw.clone();
        drop(sw);
        assert!(!gate.takes(0x1B, crate::browser_keys::CTRL));
        drop(copy);
    }

    #[test]
    fn only_bindings_with_a_modifier_show_it() {
        let now = Instant::now();
        let items = vec![item(1, "A", None), item(2, "B", Some(now))];
        assert!(Switcher::try_open(true, items.clone(), 1, true, Mods::default(), now).is_none());
        assert!(Switcher::try_open(false, items.clone(), 1, true, ctrl(), now).is_none());
        assert!(Switcher::try_open(true, items[..1].to_vec(), 1, true, ctrl(), now).is_none());
        assert!(Switcher::try_open(true, items, 1, true, Mods { shift: true, ..Mods::default() }, now).is_some());
    }

    #[test]
    fn last_seen_text_follows_iterm2() {
        let now = Instant::now();
        assert_eq!(last_seen_text(None, now), None);
        assert_eq!(last_seen_text(Some(now - Duration::from_secs(0)), now).as_deref(), Some("Last seen just now"));
        assert_eq!(last_seen_text(Some(now - Duration::from_secs(59)), now).as_deref(), Some("Last seen just now"));
        assert_eq!(last_seen_text(Some(now - Duration::from_secs(60)), now).as_deref(), Some("Last seen 1m ago"));
        assert_eq!(last_seen_text(Some(now - Duration::from_secs(2 * 3600 + 5 * 60 + 40)), now).as_deref(), Some("Last seen 2h 5m ago"));
        assert_eq!(last_seen_text(Some(now - Duration::from_secs(3 * 86400 + 4 * 3600 + 19 * 60)), now).as_deref(), Some("Last seen 3d 4h ago"));
    }

    #[test]
    fn show_delay_avoids_flash_on_quick_tap() {
        let t0 = Instant::now();
        let items = vec![item(1, "A", None), item(2, "B", Some(t0))];
        let mut sw = Switcher::try_open(true, items, 1, true, ctrl(), t0).unwrap();
        assert!(!sw.is_visible());
        assert_eq!(sw.show_deadline(), Some(t0 + Duration::from_millis(120)));
        assert!(!sw.tick(t0 + Duration::from_millis(119)));
        assert!(!sw.is_visible());
        assert!(sw.tick(t0 + Duration::from_millis(120)));
        assert!(sw.is_visible());
        assert_eq!(sw.show_deadline(), None);
        // Second tick does not re-trigger the show transition.
        assert!(!sw.tick(t0 + Duration::from_millis(200)));
    }

    #[test]
    fn ctrl_shift_backward_stays_open_while_ctrl_remains_held() {
        let now = Instant::now();
        let items = vec![item(1, "A", None), item(2, "B", Some(now)), item(3, "C", Some(now))];
        let cs = Mods { ctrl: true, shift: true, ..Mods::default() };
        let sw = Switcher::try_open(true, items, 1, false, cs, now).unwrap();
        assert_eq!(sw.highlighted_id(), Some(3));
        assert!(!sw.modifiers_released(ctrl()));
        assert!(sw.modifiers_released(Mods::default()));
    }

    #[test]
    fn group_origin_avoids_top_tab_bar() {
        let work = Rect { x: 0.0, y: 0.0, w: 1440.0, h: 900.0 };
        let anchor = Rect { x: 200.0, y: 100.0, w: 1000.0, h: 700.0 };
        let tab_bar = Rect { x: 200.0, y: 100.0, w: 1000.0, h: 38.0 };
        let size = (560.0, 224.0);
        let (x, y) = group_origin(size, anchor, tab_bar, work);
        assert!(y >= tab_bar.y + tab_bar.h, "placed below tab bar: y={y}");
        assert!(!rects_intersect(Rect { x, y, w: size.0, h: size.1 }, tab_bar));
    }
}
