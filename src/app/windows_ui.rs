//! Many terminal windows. The current window's state lives in `App`'s own fields; every
//! other window's state waits in a `WinSlot`, and `enter` swaps a window in before its
//! events run or its frame is drawn.

use super::*;
use winit::dpi::{PhysicalPosition, PhysicalSize};

/// What belongs to one window.
pub(super) struct WinSlot {
    pub(super) gpu: Option<Gpu>,
    pub(super) tabs: Vec<Tab>,
    pub(super) active: usize,
    menu_bar: Option<menu::MenuBar>,
    cursor: (f32, f32),
    drag: Drag,
    pointer_down: Option<PointerDown>,
    hover: Option<(PaneId, crate::find::Match)>,
    /// A Win-click target is under the pointer (the hand shows even with the underline off).
    /// The URL shown while hovering, and its pane.
    hover_preview: Option<(PaneId, String)>,
    hover_hand: bool,
    /// What `update_hover` last computed for: pane, cell and the two hover keys (P2).
    hover_key: Option<(PaneId, i32, usize, bool, bool)>,
    /// A command click waiting out the double-click time: when, which pane, the clicked buffer row (13s Task 9).
    command_click: Option<(Instant, PaneId, usize)>,
    /// The first-selection notice on show (13s Task 9).
    command_info: Option<selection_ui::CommandInfo>,
    find_bar_rect: Option<Rect>,
    find_mode_rect: Option<Rect>,
    find_old_buttons: Option<scene::OldFind>,
    /// The title bars drawn last frame (pane, geometry), for clicks.
    title_bars: Vec<(PaneId, crate::pane_title::Geometry)>,
    title_press: Option<super::pane_title_ui::TitlePress>,
    /// The tab bar as last laid out, in points, not scrolled (`build_frame`).
    pub(super) tab_bar: crate::tab_layout::Bar,
    /// Cached tab-bar layout for this window.
    pub(super) tab_bar_cache: Option<crate::tab_layout::BarCache>,
    /// The tab bar's scroll offset in points.
    tab_scroll: f32,
    /// The tab under the pointer, and whether the pointer is on its close button.
    tab_hover: Option<(usize, bool)>,
    /// Every layout brings the selected tab into view, until the bar is scrolled by hand.
    tab_keep_selected: bool,
    /// The selected tab's id and the tab count at the last layout: a change selects anew.
    tab_seen: Option<(u64, usize)>,
    /// The press on the tab bar: what it hit, its click count, Alt, Shortcut, Shift, and the tab's id.
    tab_press: Option<super::TabPress>,
    /// Multi-tab selection state for this window (`TabMultiSelection`).
    pub(super) multi_selection: crate::tab_layout::TabMultiSelection,
    /// Pre-removal display order snapshot for status-sorted tab bars.
    pub(super) pre_removal_tab_order: Option<Vec<u64>>,
    /// `SelectsTabsOnMouseDown` as it was when the window opened.
    tab_selects_on_down: bool,
    dropdown_views: crate::dropdown_views::Opened,
    /// A side tab bar's preferred width in points.
    side_bar_preferred: f32,
    /// A side tab bar's scroll offset in points.
    side_bar_scroll: f32,
    /// Per-window vertical tab bar search query, sort order, and 2-second pointer-hold state.
    pub(super) tab_bar_order: crate::tab_bar_order::BarOrderState,
    /// Whether the vertical tab bar's search field has keyboard focus.
    pub(super) tab_search_focused: bool,
    /// The tab bar's flash in full screen.
    pub(super) tab_flash: crate::tab_flash::Flash,
    /// The window kept its size when the tab bar showed, to stay on screen (`PT _excursionPrevented`).
    excursion_prevented: bool,
    /// The tab bar took room from the sessions at the last layout, full screen aside.
    bar_was_visible: bool,
    /// How much the window grew for the tab bar when it last showed (pixels).
    bar_grown: (f32, f32),
    /// A side tab bar's group chips as last drawn (pixels, window coordinates) and their ids.
    side_chips: Vec<(Rect, String)>,
    /// The slot a dragged tab would drop at in this window's bar (the drop marker).
    tab_drop_marker: Option<usize>,
    /// The tab bar and each tab's rect as last drawn (pixels, window coordinates): where a
    /// tab dragged from another window drops (`window_bar_hit`).
    pub(super) tab_bar_drawn: Option<(Rect, Vec<Rect>, Vec<crate::tab_drag::Pill>)>,
    /// The pointer is on a side bar's drag handle (the resize pointer shows).
    side_handle_hover: bool,
    /// The tab whose tooltip the pointer is waiting on or showing, and when it settled there.
    tab_tip: Option<(usize, Instant)>,
    block_buttons: Vec<blocks_ui::BlockButton>,
    block_hover: Option<(PaneId, u32, i32, i32)>,
    porthole_hits: Vec<porthole_ui::PortholeHit>,
    overlay_drawn: Vec<(mouse::Overlay, Rect)>,
    /// The session picker's buttons this window drew (`chat_session_app`).
    picker_hits: Vec<(PaneId, Rect)>,
    cmd_button_hits: Vec<(PaneId, Rect, crate::cmdbuttons::Button)>,
    /// The offscreen command lines this window drew (`offscreen_ui`).
    offscreen_hits: Vec<(PaneId, Rect, i32)>,
    /// The inline chat panels' rectangles this window drew (`inline_chat_ui`).
    inline_hits: Vec<inline_chat_ui::PanelHit>,
    /// The AI indicators' rectangles this window drew, for a press on them (`chat_session_app`).
    chat_indicator_hits: Vec<(PaneId, Rect, crate::scene::IndicatorKind)>,
    pub(super) focused: bool,
    font_sig: String,
    /// The faces of this window's panes (`fonts_ui::PaneFaces`): the renderer is per window.
    pane_faces: fonts_ui::PaneFaces,
    pub(super) win_style: i64,
    win_slot: Option<(String, u32)>,
    win_locks: crate::winmodel::Locks,
    loc_lock: Option<crate::lock_location::LockLocation>,
    pub(super) win_title: Option<String>,
    window_menu_text: (String, String),
    border_applied: Option<u32>,
    theme_applied: Option<bool>,
    menu_refused: Option<bool>,
    first_mouse_down: bool,
    ffm_entered: bool,
    caption_hover: Option<crate::caption::Button>,
    caption_pressed: Option<crate::caption::Button>,
    caption_label_w: f32,
    caption_name_w: f32,
    zoom_restore: Option<Rect>,
    /// Which kind of surface the window was made with (decided at creation, `transparency::SurfaceKind`).
    pub(super) win_alpha_surface: crate::transparency::SurfaceKind,
    /// The window's Use Transparency toggle and its full screen bookkeeping.
    pub(super) win_transparency: crate::transparency::WinTransparency,
    /// Making this window an alpha window failed once: it stays opaque and is not tried again.
    pub(super) win_alpha_failed: bool,
    /// The window follows the current desktop (its profile's Space is All Desktops).
    pub(super) win_follow_desktop: bool,
    /// The monitor this window's profile anchors it to (`placement::anchor`).
    pub(super) win_anchor: Option<usize>,
    /// The blur radius the system was last told for this window (`App::blur_applied`).
    pub(super) blur_applied: Option<f32>,
    /// The taskbar and Alt+Tab look `presence_tick` last applied (winit's skip is set on a change only).
    pub(super) look_seen: Option<crate::presence::Look>,
    mru: Mru,
    mru_mods: Option<Mods>,
    cycle_watch: bool,
    pub(super) tab_switcher: Option<super::tab_switcher_ui::TabSwitcherUi>,
    laid_out: Option<crate::statusbar_layout::Room>,
    /// Set on a profile's hotkey window.
    pub(super) hotkey: Option<super::hotkey_ui::HotkeyWin>,
    pub(super) broadcast: crate::broadcast::Broadcast,
    pub(super) broadcast_tabs: std::collections::BTreeSet<u64>,
    belt: super::toolbelt_ui::Belt,
    /// Instant Replay's panel, and the tab and pane it last saw in front.
    replay_window: Option<crate::replay_window::ReplayWindow>,
    replay_seen: Option<(u64, PaneId)>,
    /// The password manager open over this window.
    pwm_window: Option<super::pwm_app::PwmWin>,
    /// This window's dynamic tool web views by tool name, and what each was made for (13x Task 2).
    tool_views: HashMap<String, crate::platform::browser::WebView>,
    tool_loaded: HashMap<String, super::tool_web_ui::Loaded>,
    /// What Shell > ssh > Disconnect last showed: the focused session's identity, None for none
    /// (the outer None: not shown yet). Per window, since each window has its own menu bar.
    ssh_menu_shown: Option<(Option<String>, bool, bool, bool)>,
    /// What Shell > ssh > Download Files last showed in this window (P21).
    download_files_shown: Option<bool>,
    /// Whether this window showed blinking text at its last `tick_cursor`.
    text_blinking: bool,
    /// Window > Notify on Status Change is armed for this window (`PseudoTerminal.m:1350`).
    pub(super) status_armed: bool,
    /// The IME's composition in this window (13k): per window, since panes are shared.
    pub(super) ime: crate::ime::State,
    pub(super) ime_handback: Option<KeyEvent>,
    pub(super) dead_key: crate::keyproto::DeadKeyState,
    pub(super) caps_lock: crate::keyproto::CapsLockState,
    pub(super) unreported_focus_click: Option<mouse::FocusClick>,
    /// When this window may draw after pane output (13l: `cadence::Pacer`).
    pub(super) pacer: crate::cadence::Pacer,
    /// The animated kitty images this window's last frame drew.
    pub(super) kitty_drawn: Vec<u64>,
    /// The panes of that frame that drew one.
    pub(super) kitty_panes: Vec<PaneId>,
    /// The FPS meter's average and frame count for this window (13l).
    pub(super) fps: crate::perf_stats::MovingAverage,
    pub(super) frame_number: u64,
    /// Per-window followed profile + deleted-profile snapshot for rich tab content.
    pub(super) tab_content_profile: crate::tab_content::TabContentProfileSnapshot,
    pub(super) tab_content_config: crate::tab_content::TabContentConfig,
    pub(super) rich_tab_lines: Vec<Vec<crate::tab_content::RichLine>>,
    pub(super) rich_chip_lines: Vec<(String, Vec<crate::tab_content::RichLine>)>,
}

impl WinSlot {
    /// Its Lock Size and Lock Layout.
    pub(super) fn locks(&self) -> crate::winmodel::Locks {
        self.win_locks
    }

    /// The tab it has in front.
    pub(super) fn active_tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub(super) fn new(gpu: Gpu) -> WinSlot {
        WinSlot {
            gpu: Some(gpu),
            tabs: Vec::new(),
            active: 0,
            menu_bar: None,
            cursor: (0.0, 0.0),
            drag: Drag::None,
            pointer_down: None,
            hover: None,
            hover_preview: None,
            hover_hand: false,
            hover_key: None,
            command_click: None,
            command_info: None,
            find_bar_rect: None,
            find_mode_rect: None,
            find_old_buttons: None,
            title_bars: Vec::new(),
            title_press: None,
            tab_bar: crate::tab_layout::Bar::default(),
            tab_bar_cache: None,
            tab_scroll: 0.0,
            tab_hover: None,
            tab_keep_selected: true,
            tab_seen: None,
            tab_press: None,
            multi_selection: crate::tab_layout::TabMultiSelection::default(),
            pre_removal_tab_order: None,
            tab_selects_on_down: true,
            dropdown_views: Default::default(),
            side_bar_preferred: crate::tab_position::DEFAULT_SIDE_WIDTH,
            side_bar_scroll: 0.0,
            tab_bar_order: Default::default(),
            tab_search_focused: false,
            tab_flash: crate::tab_flash::Flash::new(),
            excursion_prevented: false,
            bar_was_visible: false,
            bar_grown: (0.0, 0.0),
            side_chips: Vec::new(),
            tab_drop_marker: None,
            tab_bar_drawn: None,
            side_handle_hover: false,
            tab_tip: None,
            block_buttons: Vec::new(),
            block_hover: None,
            porthole_hits: Vec::new(),
            overlay_drawn: Vec::new(),
            picker_hits: Vec::new(),
            cmd_button_hits: Vec::new(),
            offscreen_hits: Vec::new(),
            inline_hits: Vec::new(),
            chat_indicator_hits: Vec::new(),
            focused: false,
            font_sig: String::new(),
            pane_faces: Default::default(),
            win_style: 0,
            win_slot: None,
            win_locks: Default::default(),
            loc_lock: None,
            win_title: None,
            window_menu_text: Default::default(),
            border_applied: None,
            theme_applied: None,
            menu_refused: None,
            first_mouse_down: false,
            ffm_entered: false,
            caption_hover: None,
            caption_pressed: None,
            caption_label_w: 0.0,
            caption_name_w: 0.0,
            zoom_restore: None,
            win_alpha_surface: Default::default(),
            win_transparency: crate::transparency::WinTransparency::new(true),
            win_alpha_failed: false,
            win_follow_desktop: false,
            win_anchor: None,
            blur_applied: None,
            look_seen: None,
            mru: Mru::default(),
            mru_mods: None,
            cycle_watch: false,
            tab_switcher: None,
            laid_out: None,
            hotkey: None,
            broadcast: Default::default(),
            broadcast_tabs: Default::default(),
            belt: Default::default(),
            replay_window: None,
            replay_seen: None,
            pwm_window: None,
            tool_views: HashMap::new(),
            tool_loaded: HashMap::new(),
            ssh_menu_shown: None,
            download_files_shown: None,
            text_blinking: false,
            status_armed: false,
            ime: Default::default(),
            ime_handback: None,
            dead_key: Default::default(),
            caps_lock: Default::default(),
            unreported_focus_click: None,
            pacer: Default::default(),
            kitty_drawn: Vec::new(),
            kitty_panes: Vec::new(),
            fps: crate::perf_stats::MovingAverage::new(crate::perf_stats::FPS_ALPHA),
            frame_number: 0,
            tab_content_profile: Default::default(),
            tab_content_config: Default::default(),
            rich_tab_lines: Vec::new(),
            rich_chip_lines: Vec::new(),
        }
    }
}

/// The windows whose Notify on Status Change is armed: the current one (its key and arm) and
/// each parked one (`status_changes`).
pub(super) fn armed_windows(current: Option<(u64, bool)>, parked: &[(u64, bool)]) -> Vec<u64> {
    current.into_iter().chain(parked.iter().copied()).filter(|(_, on)| *on).map(|(k, _)| k).collect()
}

/// The window id as the registry keys it.
pub(super) fn key(id: WindowId) -> u64 {
    u64::from(id)
}

/// A tab that leaves a window for another: its id leaves the window's broadcasting tabs and
/// its panes the window's broadcast domains and sources (ReorderTabs across windows, Move Tab
/// to New Window, Merge All Windows).
fn leave_broadcast(broadcast: &mut crate::broadcast::Broadcast, broadcast_tabs: &mut std::collections::BTreeSet<u64>, tab: &Tab) {
    broadcast_tabs.remove(&tab.id);
    broadcast.forget(&tab.layout.panes());
}

impl App {
    /// Reads the monitor's rate again: the window moved, resized or changed scale, possibly onto
    /// another display.
    pub(super) fn refresh_display_hz(&mut self) {
        if let Some(g) = self.gpu.as_mut() {
            g.display_hz = display_hz_of(&g.window);
        }
    }

    /// Takes the tab at `at` out of the current window to move it to another: its replays
    /// end, the window's MRU forgets it, and it leaves the window's broadcast settings. The
    /// caller chooses the new active tab.
    pub(super) fn take_tab(&mut self, at: usize) -> Tab {
        let was_active = at == self.active;
        let panes = self.tabs[at].layout.panes();
        self.end_replays(&panes);
        let tab = self.tabs.remove(at);
        self.forget_multi_tab(tab.id, was_active || self.tabs.is_empty());
        self.mru.forget(tab.id);
        leave_broadcast(&mut self.broadcast, &mut self.broadcast_tabs, &tab);
        self.sync_tab_switcher();
        tab
    }

    /// A changed `LeftTabBarWidth` reaches every open window's side bar.
    pub(super) fn apply_side_bar_width(&mut self) {
        let stored = super::side_bar_default(&self.globals);
        if !side_bar_width_changed(&mut self.side_bar_setting, stored) {
            return;
        }
        let side = crate::tab_position::vertical(self.tab_position());
        take_side_bar_width(stored, side, &mut self.side_bar_preferred, &mut self.laid_out);
        for (_, s) in self.windows.parked_mut() {
            take_side_bar_width(stored, side, &mut s.side_bar_preferred, &mut s.laid_out);
        }
    }

    /// Swaps a slot's fields with the live ones.
    pub(super) fn swap_live(&mut self, s: &mut WinSlot) {
        use std::mem::swap;
        swap(&mut self.gpu, &mut s.gpu);
        swap(&mut self.tabs, &mut s.tabs);
        swap(&mut self.active, &mut s.active);
        swap(&mut self.menu_bar, &mut s.menu_bar);
        swap(&mut self.cursor, &mut s.cursor);
        swap(&mut self.drag, &mut s.drag);
        swap(&mut self.pointer_down, &mut s.pointer_down);
        swap(&mut self.hover, &mut s.hover);
        swap(&mut self.hover_preview, &mut s.hover_preview);
        swap(&mut self.hover_hand, &mut s.hover_hand);
        swap(&mut self.hover_key, &mut s.hover_key);
        swap(&mut self.command_click, &mut s.command_click);
        swap(&mut self.command_info, &mut s.command_info);
        swap(&mut self.find_bar_rect, &mut s.find_bar_rect);
        swap(&mut self.find_mode_rect, &mut s.find_mode_rect);
        swap(&mut self.find_old_buttons, &mut s.find_old_buttons);
        swap(&mut self.title_bars, &mut s.title_bars);
        swap(&mut self.title_press, &mut s.title_press);
        swap(&mut self.tab_bar, &mut s.tab_bar);
        swap(&mut self.tab_bar_cache, &mut s.tab_bar_cache);
        swap(&mut self.tab_scroll, &mut s.tab_scroll);
        swap(&mut self.tab_hover, &mut s.tab_hover);
        swap(&mut self.tab_keep_selected, &mut s.tab_keep_selected);
        swap(&mut self.tab_seen, &mut s.tab_seen);
        swap(&mut self.tab_press, &mut s.tab_press);
        swap(&mut self.multi_selection, &mut s.multi_selection);
        swap(&mut self.pre_removal_tab_order, &mut s.pre_removal_tab_order);
        swap(&mut self.tab_selects_on_down, &mut s.tab_selects_on_down);
        swap(&mut self.dropdown_views, &mut s.dropdown_views);
        swap(&mut self.side_bar_preferred, &mut s.side_bar_preferred);
        swap(&mut self.side_bar_scroll, &mut s.side_bar_scroll);
        swap(&mut self.tab_bar_order, &mut s.tab_bar_order);
        swap(&mut self.tab_search_focused, &mut s.tab_search_focused);
        swap(&mut self.tab_flash, &mut s.tab_flash);
        swap(&mut self.excursion_prevented, &mut s.excursion_prevented);
        swap(&mut self.bar_was_visible, &mut s.bar_was_visible);
        swap(&mut self.bar_grown, &mut s.bar_grown);
        swap(&mut self.side_chips, &mut s.side_chips);
        swap(&mut self.tab_drop_marker, &mut s.tab_drop_marker);
        swap(&mut self.tab_bar_drawn, &mut s.tab_bar_drawn);
        swap(&mut self.side_handle_hover, &mut s.side_handle_hover);
        swap(&mut self.tab_tip, &mut s.tab_tip);
        swap(&mut self.block_buttons, &mut s.block_buttons);
        swap(&mut self.block_hover, &mut s.block_hover);
        swap(&mut self.porthole_hits, &mut s.porthole_hits);
        swap(&mut self.overlay_drawn, &mut s.overlay_drawn);
        swap(&mut self.picker_hits, &mut s.picker_hits);
        swap(&mut self.cmd_button_hits, &mut s.cmd_button_hits);
        swap(&mut self.offscreen_hits, &mut s.offscreen_hits);
        swap(&mut self.inline_hits, &mut s.inline_hits);
        swap(&mut self.chat_indicator_hits, &mut s.chat_indicator_hits);
        swap(&mut self.focused, &mut s.focused);
        swap(&mut self.font_sig, &mut s.font_sig);
        swap(&mut self.pane_faces, &mut s.pane_faces);
        swap(&mut self.win_style, &mut s.win_style);
        swap(&mut self.win_slot, &mut s.win_slot);
        swap(&mut self.win_locks, &mut s.win_locks);
        swap(&mut self.loc_lock, &mut s.loc_lock);
        swap(&mut self.win_title, &mut s.win_title);
        swap(&mut self.window_menu_text, &mut s.window_menu_text);
        swap(&mut self.border_applied, &mut s.border_applied);
        swap(&mut self.theme_applied, &mut s.theme_applied);
        swap(&mut self.menu_refused, &mut s.menu_refused);
        swap(&mut self.first_mouse_down, &mut s.first_mouse_down);
        swap(&mut self.ffm_entered, &mut s.ffm_entered);
        swap(&mut self.caption_hover, &mut s.caption_hover);
        swap(&mut self.caption_pressed, &mut s.caption_pressed);
        swap(&mut self.caption_label_w, &mut s.caption_label_w);
        swap(&mut self.caption_name_w, &mut s.caption_name_w);
        swap(&mut self.zoom_restore, &mut s.zoom_restore);
        swap(&mut self.win_alpha_surface, &mut s.win_alpha_surface);
        swap(&mut self.win_transparency, &mut s.win_transparency);
        swap(&mut self.win_alpha_failed, &mut s.win_alpha_failed);
        swap(&mut self.win_follow_desktop, &mut s.win_follow_desktop);
        swap(&mut self.win_anchor, &mut s.win_anchor);
        swap(&mut self.blur_applied, &mut s.blur_applied);
        swap(&mut self.look_seen, &mut s.look_seen);
        swap(&mut self.mru, &mut s.mru);
        swap(&mut self.mru_mods, &mut s.mru_mods);
        swap(&mut self.cycle_watch, &mut s.cycle_watch);
        swap(&mut self.tab_switcher, &mut s.tab_switcher);
        swap(&mut self.laid_out, &mut s.laid_out);
        swap(&mut self.hotkey, &mut s.hotkey);
        swap(&mut self.broadcast, &mut s.broadcast);
        swap(&mut self.broadcast_tabs, &mut s.broadcast_tabs);
        swap(&mut self.belt, &mut s.belt);
        swap(&mut self.replay_window, &mut s.replay_window);
        swap(&mut self.replay_seen, &mut s.replay_seen);
        swap(&mut self.pwm_window, &mut s.pwm_window);
        swap(&mut self.tool_views, &mut s.tool_views);
        swap(&mut self.tool_loaded, &mut s.tool_loaded);
        swap(&mut self.ssh_menu_shown, &mut s.ssh_menu_shown);
        swap(&mut self.download_files_shown, &mut s.download_files_shown);
        swap(&mut self.text_blinking, &mut s.text_blinking);
        swap(&mut self.status_armed, &mut s.status_armed);
        swap(&mut self.ime, &mut s.ime);
        swap(&mut self.ime_handback, &mut s.ime_handback);
        swap(&mut self.dead_key, &mut s.dead_key);
        swap(&mut self.caps_lock, &mut s.caps_lock);
        swap(&mut self.unreported_focus_click, &mut s.unreported_focus_click);
        swap(&mut self.pacer, &mut s.pacer);
        swap(&mut self.kitty_drawn, &mut s.kitty_drawn);
        swap(&mut self.kitty_panes, &mut s.kitty_panes);
        swap(&mut self.fps, &mut s.fps);
        swap(&mut self.frame_number, &mut s.frame_number);
        swap(&mut self.tab_content_profile, &mut s.tab_content_profile);
        swap(&mut self.tab_content_config, &mut s.tab_content_config);
        swap(&mut self.rich_tab_lines, &mut s.rich_tab_lines);
        swap(&mut self.rich_chip_lines, &mut s.rich_chip_lines);
    }

    /// The terminal window whose password manager is `id`, when it is parked.
    pub(super) fn window_of_pwm(&self, id: WindowId) -> Option<WindowId> {
        self.windows.parked().find(|(_, s)| s.pwm_window.as_ref().is_some_and(|w| w.id() == id)).and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()))
    }

    /// Every terminal window with a password manager open, the current one first.
    pub(super) fn pwm_owners(&self) -> Vec<WindowId> {
        let current = self.pwm_window.as_ref().and(self.current_window());
        let parked = self.windows.parked().filter(|(_, s)| s.pwm_window.is_some()).filter_map(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()));
        current.into_iter().chain(parked).collect()
    }

    /// Every open password manager, the current window's first.
    pub(super) fn pwm_windows(&self) -> Vec<&super::pwm_app::PwmWin> {
        self.pwm_window.iter().chain(self.windows.parked().filter_map(|(_, s)| s.pwm_window.as_ref())).collect()
    }

    /// The terminal window whose Instant Replay panel is `panel`, when it is parked.
    pub(super) fn window_of_replay_panel(&self, panel: WindowId) -> Option<WindowId> {
        self.windows.parked().find(|(_, s)| s.replay_window.as_ref().is_some_and(|w| w.id() == panel)).and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()))
    }

    /// Every window's Instant Replay panel hides while Termurion is not the active app
    /// (`hidesOnDeactivate`, `IRX:23`).
    pub(super) fn replay_panels_follow_app(&mut self) {
        let fg = super::hotkey_ui::foreground();
        let active = fg != 0 && super::hotkey_ui::ours(fg);
        if let Some(w) = self.replay_window.as_mut() {
            w.set_shown(active);
        }
        for (_, s) in self.windows.parked_mut() {
            if let Some(w) = s.replay_window.as_mut() {
                w.set_shown(active);
            }
        }
    }

    /// Makes a terminal window current. False for a window that is not one.
    pub(super) fn enter(&mut self, id: WindowId) -> bool {
        let k = key(id);
        if self.windows.current() == Some(k) {
            return true;
        }
        // The live fields go into a slot, `Parked::enter` swaps the window in, and the slot's
        // fields come back live.
        let mut live = WinSlot::new_empty();
        self.swap_live(&mut live);
        let entered = self.windows.enter(k, &mut live);
        self.swap_live(&mut live);
        self.menu_peek.clear();
        if entered {
            self.sync_pane_activity();
        }
        entered
    }

    /// Leaves no window current (after walking the windows from a state with none current):
    /// the current one's state is parked and the live fields are empty again.
    pub(super) fn leave_windows(&mut self) {
        if self.windows.current().is_none() {
            return;
        }
        let mut live = WinSlot::new_empty();
        self.swap_live(&mut live);
        self.windows.leave(live);
    }

    /// The id of the window that shows `pane`, the current one or a parked one.
    pub(super) fn pane_window_id(&self, pane: PaneId) -> Option<WindowId> {
        if self.tabs.iter().any(|t| t.has_pane(pane)) {
            return self.current_window();
        }
        self.windows.parked().find(|(_, s)| s.tabs.iter().any(|t| t.has_pane(pane))).and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()))
    }

    /// Lock Layout of the window that shows `pane` forbids `op` (false for a pane no window shows).
    pub(super) fn pane_window_forbids(&self, pane: PaneId, op: crate::winmodel::LayoutOp) -> bool {
        if self.tabs.iter().any(|t| t.has_pane(pane)) {
            return self.win_locks.forbids(op);
        }
        self.windows.parked().find(|(_, s)| s.tabs.iter().any(|t| t.has_pane(pane))).is_some_and(|(_, s)| s.win_locks.forbids(op))
    }

    /// Makes the window that shows `pane` current. False when no window shows it.
    pub(super) fn enter_pane_window(&mut self, pane: PaneId) -> bool {
        if self.tabs.iter().any(|t| t.has_pane(pane)) {
            return true;
        }
        let found = self.windows.parked().find(|(_, s)| s.tabs.iter().any(|t| t.has_pane(pane))).map(|(k, _)| *k);
        let Some(k) = found else { return false };
        let id = self.windows.parked().find(|(kk, _)| **kk == k).and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()));
        id.is_some_and(|id| self.enter(id))
    }

    /// Every window's menu bar: the current window's and each parked window's.
    pub(super) fn menu_bars(&self) -> impl Iterator<Item = &menu::MenuBar> {
        self.menu_bar.iter().chain(self.windows.parked().filter_map(|(_, s)| s.menu_bar.as_ref()))
    }

    /// Every window's Move Session items follow that window's own sessions (FIXES 1).
    pub(super) fn sync_move_session_items(&mut self) {
        if let Some(bar) = &self.menu_bar {
            menu::set_move_session_items(bar, &self.tabs, self.active, &self.panes);
        }
        for (_, slot) in self.windows.parked() {
            if let Some(bar) = &slot.menu_bar {
                menu::set_move_session_items(bar, &slot.tabs, slot.active, &self.panes);
            }
        }
    }

    pub(super) fn menu_bars_mut(&mut self) -> impl Iterator<Item = &mut menu::MenuBar> {
        self.menu_bar.iter_mut().chain(self.windows.parked_mut().filter_map(|(_, s)| s.menu_bar.as_mut()))
    }

    /// Every terminal window for the Window menu: (registry key, number, its title as the OS
    /// shows it without the label, its title without the number), by number. A window not
    /// drawn yet is "Untitled".
    pub(super) fn window_menu_entries(&self) -> Vec<(u64, usize, String, String)> {
        let current = self.windows.current();
        self.registry
            .order()
            .into_iter()
            .filter_map(|k| {
                let texts = if current == Some(k) { Some(&self.window_menu_text) } else { self.windows.parked().find(|(kk, _)| **kk == k).map(|(_, s)| &s.window_menu_text) }?;
                let (text, title) = if texts.0.is_empty() { (crate::wintitle::UNTITLED.to_string(), crate::wintitle::UNTITLED.to_string()) } else { texts.clone() };
                Some((k, self.registry.number(k)?, text, title))
            })
            .collect()
    }

    /// The current window's id.
    pub(super) fn current_window(&self) -> Option<WindowId> {
        self.gpu.as_ref().map(|g| g.window.id())
    }

    /// The tab each window other than the current one has in front, for windows on screen
    /// (not minimized, not a hidden hotkey window).
    pub(super) fn parked_front_tabs(&self) -> Vec<&Tab> {
        self.parked_fronts().into_iter().map(|(_, t)| t).collect()
    }

    /// Those windows, each with the tab it has in front.
    pub(super) fn parked_fronts(&self) -> Vec<(&Gpu, &Tab)> {
        let on_screen = |w: &Window| w.is_visible() != Some(false) && w.is_minimized() != Some(true);
        self.windows.parked().filter_map(|(_, s)| s.gpu.as_ref().filter(|g| on_screen(&g.window)).and_then(|g| s.tabs.get(s.active).map(|t| (g, t)))).collect()
    }

    /// The tab each window other than the current one has in front, minimized and hidden
    /// windows too.
    pub(super) fn parked_front_tabs_all(&self) -> Vec<&Tab> {
        self.windows.parked().filter_map(|(_, s)| s.tabs.get(s.active)).collect()
    }

    /// The window `id` (live or parked) heard something: its next frame is built anew.
    pub(super) fn scene_changed(&self, id: WindowId) {
        let live = self.gpu.as_ref().filter(|g| g.window.id() == id);
        if let Some(g) = live.or_else(|| self.windows.parked().find_map(|(_, s)| s.gpu.as_ref().filter(|g| g.window.id() == id))) {
            g.scene.changed();
        }
    }

    /// Asks every window to draw.
    pub(super) fn redraw_all(&self) {
        for (_, s) in self.windows.parked() {
            if let Some(g) = &s.gpu {
                g.redraw();
            }
        }
    }

    /// Asks this window alone to draw again: a clock whose frame only this window shows must
    /// not repaint the others (their frames would cancel its animations).
    pub(super) fn redraw_here(&self) {
        if let Some(g) = &self.gpu {
            g.redraw();
        }
    }

    /// Asks the window that holds `pane` (live or parked) to draw again, and no other.
    pub(super) fn redraw_pane_window(&self, pane: PaneId) {
        if self.tabs.iter().any(|t| t.layout.panes().contains(&pane)) {
            return self.redraw_here();
        }
        for (_, slot) in self.windows.parked() {
            if slot.tabs.iter().any(|t| t.layout.panes().contains(&pane))
                && let Some(g) = &slot.gpu {
                    g.redraw();
                }
        }
    }

    /// Opens a terminal window with one tab of `guid` (the default profile when None).
    pub(super) fn open_window(&mut self, event_loop: &ActiveEventLoop, guid: Option<&str>) -> Result<WindowId, String> {
        self.open_window_with(event_loop, NewWindow::Profile(guid.map(str::to_string)))
    }

    /// The current window's title from its first tab's profile (iTerm2 keeps the initial
    /// profile's custom window title, `PT:486-491`, `:887-890`): that session's profile, else
    /// `guid`'s, else the default profile.
    pub(super) fn apply_custom_window_title(&mut self, guid: Option<&str>) {
        let session = self.tabs.first().and_then(|t| self.panes.get(&t.focused())).and_then(|p| self.store.get(&p.profile));
        let profile = session.or_else(|| guid.and_then(|g| self.store.get(g))).unwrap_or_else(|| self.store.default_profile());
        self.win_title = crate::wintitle::custom_window_format(profile.bool("Use Custom Window Title"), &profile.string("Custom Window Title"));
    }

    /// A new window's first session is for a Window object, with the pane it comes from.
    fn begin_window_start(&mut self, pane: Option<PaneId>, dir: Option<std::path::PathBuf>) {
        self.start_object = crate::start_dir::Object::Window;
        self.window_previous_pane = pane;
        self.window_previous_dir = dir;
    }

    fn end_window_start(&mut self) {
        self.start_object = crate::start_dir::Object::Tab;
        self.window_previous_pane = None;
        self.window_previous_dir = None;
    }

    fn open_window_with(&mut self, event_loop: &ActiveEventLoop, first: NewWindow) -> Result<WindowId, String> {
        let hotkey = matches!(first, NewWindow::Hotkey(..) | NewWindow::HotkeyRestored(..));
        let mut attrs = crate::platform::window::attributes().with_title("Termurion").with_window_icon(crate::presence::window_icon()).with_inner_size(LogicalSize::new(1000.0, 650.0));
        if hotkey {
            // A hotkey window starts hidden and has no taskbar button (a Quake-style window).
            attrs = crate::platform::window_style::skip_taskbar(attrs.with_visible(false));
        }
        // A window whose profiles want transparency is made for alpha (its surface cannot change later).
        // A tmux window opened in the background shows without taking the focus.
        if matches!(&first, NewWindow::Tabs(ts) if ts.first().is_some_and(|t| self.background_windows.remove(&t.id))) {
            attrs = attrs.with_active(false);
        }
        // A resident Termurion keeps one hidden, empty window with its GPU: the next window is that one (R3).
        let reused = self.resident;
        let mut kind = self.surface_kind_for(&first);
        let made = loop {
            if reused {
                // Wayland destroyed the resident window: a new one takes its slot first.
                break self.remake_resident_window(event_loop).map(|()| None);
            }
            let mut a = attrs.clone();
            if kind == crate::transparency::SurfaceKind::Alpha {
                a = crate::platform::window_style::no_redirection_bitmap(a);
            }
            let made = event_loop.create_window(a).map_err(|e| e.to_string()).and_then(|w| self.gpu_for(event_loop, Arc::new(w), kind));
            // No second instance on this machine: the window is made again, opaque.
            if made.is_err() && kind == crate::transparency::SurfaceKind::Alpha {
                self.transparency_unavailable = true;
                kind = crate::transparency::SurfaceKind::Opaque;
                continue;
            }
            break made.map(Some);
        };
        let gpu = match made {
            Ok(g) => g,
            Err(e) => {
                super::ssh_url_app::forget_hotkey_url(&mut self.hotkey_urls, &first);
                // A tab on its way to the new window stays where it was.
                // Unless Wayland's resident window could not be made again: then it is buried again,
                // not left in a slot with no window (review I5).
                if reused && self.gpu.is_none() {
                    match first {
                        NewWindow::Tab(tab) | NewWindow::TornOff(tab, _) => self.rebury_tabs(vec![tab], &e),
                        NewWindow::Tabs(tabs) => self.rebury_tabs(tabs, &e),
                        _ => {}
                    }
                    return Err(e);
                }
                match first {
                    NewWindow::Tab(tab) | NewWindow::TornOff(tab, _) => self.tabs.push(tab),
                    NewWindow::Tabs(tabs) => self.tabs.extend(tabs),
                    NewWindow::Profile(_) | NewWindow::ProfilesIn(..) | NewWindow::Arrangement(..) | NewWindow::Restored(_) | NewWindow::Orphans(_) | NewWindow::Hotkey(..) | NewWindow::HotkeyRestored(..) => {}
                }
                // Pinned or grouped tabs coming back keep the order's rules, and tmux hears
                // a changed order.
                if self.settle_tabs() {
                    self.tmux_reorder();
                }
                self.relayout();
                return Err(e);
            }
        };
        let previous = self.current_window();
        // "Reuse previous session's directory" for a new window reads the focused pane of the
        // window that was current; the swap below puts an empty window in its place (R3).
        let from_pane = self.focused_id();
        let from_dir = self.previous_dir();
        let id = match &gpu {
            Some(g) => g.window.id(),
            None => previous.ok_or("no resident window")?,
        };
        let mut new_slot = gpu.map(|gpu| {
            let mut slot = WinSlot::new(gpu);
            slot.win_alpha_surface = kind;
            slot
        });
        match new_slot.as_mut() {
            Some(slot) => self.swap_live(slot),
            // The resident window is current and empty already: it is a window again, with the hook,
            // the watches and the subclasses it was made with.
            None => self.leave_resident_for(hotkey),
        }
        // Edge drags snap to the cell grid, and follow AllowLiveResize.
        self.install_sizing();
        // A forced Theme's title bar survives system setting changes.
        self.guard_theme();
        if let (Some(h), true) = (self.hwnd(), new_slot.is_some()) {
            crate::platform::display::watch(h);
            crate::platform::input::first_mouse_watch(h);
            self.taskbar_watch(h);
            crate::platform::logout::watch(h);
        }
        self.apply_suite_badge();
        // iTerm2 reads it once per tab bar it makes: a change affects new windows only.
        self.tab_selects_on_down = self.globals.bool("SelectsTabsOnMouseDown");
        self.dropdown_views.open(self.globals.bool("UseOldStyleDropDownViews"));
        // A new window's side bar starts at `LeftTabBarWidth`.
        self.side_bar_preferred = super::side_bar_default(&self.globals);
        if let Some(slot) = new_slot {
            if let Some(old) = self.windows.current() {
                self.windows.park(old, slot);
            }
            self.windows.start(key(id));
            // The screen reader's host (the key is the window's: the slot is current already). A
            // resident window gets its host back in `leave_resident_for`.
            self.access_install_host();
            self.registry.open(key(id));
            let number = self.registry.number(key(id)).unwrap_or(0);
            crate::rlog!("window opened: number {}", number);
        }
        let first_guid = match &first {
            NewWindow::Profile(g) => g.clone(),
            NewWindow::ProfilesIn(g, _) => Some(g.clone()),
            NewWindow::Tab(t) | NewWindow::TornOff(t, _) => self.panes.get(&t.focused()).map(|p| self.store.shared_guid(&p.profile)),
            NewWindow::Tabs(ts) => ts.first().and_then(|t| self.panes.get(&t.focused())).map(|p| self.store.shared_guid(&p.profile)),
            NewWindow::Arrangement(w, _) | NewWindow::Restored(w) => self.first_arrangement_guid(w),
            NewWindow::Orphans(_) => None,
            NewWindow::Hotkey(g, _) | NewWindow::HotkeyRestored(g, _) => Some(g.clone()),
        };
        // A new window's Use Transparency is the first profile's Initial Use Transparency (`PT:864`).
        let initial = crate::transparency::initial_use(first_guid.as_deref().and_then(|g| self.store.get(g)), self.store.default_profile());
        self.win_transparency = crate::transparency::WinTransparency::new(initial);
        self.apply_fonts();
        self.size_window(first_guid.as_deref());
        let style = first_guid.as_deref().and_then(|g| self.store.get(g)).unwrap_or_else(|| self.store.default_profile()).int("Window Type");
        // A git command's single-use window is never full screen (`iTermController.m`
        // `openSingleUseWindowWithCommand:` uses the default window type instead).
        let style = if self.start_command_override.is_some() && matches!(style, crate::frames::FULL_SCREEN | crate::frames::LION_FULL_SCREEN) { crate::frames::NORMAL } else { style };
        let applies_space = matches!(first, NewWindow::Profile(_) | NewWindow::ProfilesIn(..) | NewWindow::Hotkey(..));
        let arranged = matches!(first, NewWindow::Arrangement(..) | NewWindow::Restored(_) | NewWindow::HotkeyRestored(..));
        let torn_at = match &first {
            NewWindow::TornOff(_, at) => Some(*at),
            _ => None,
        };
        match first {
            NewWindow::Profile(guid) => {
                self.begin_window_start(from_pane, from_dir);
                self.new_tab(guid.as_deref());
                self.end_window_start();
            }
            NewWindow::ProfilesIn(guid, rest) => {
                self.begin_window_start(from_pane, from_dir);
                self.new_tab(Some(&guid));
                self.end_window_start();
                // The rest join the new window: tabs, or splits of its active pane.
                match rest {
                    crate::settings_ui::Rest::Tabs(guids) => guids.iter().for_each(|g| self.new_tab(Some(g))),
                    crate::settings_ui::Rest::Splits(side_by_side, guids) => guids.iter().for_each(|g| self.split(if side_by_side { Axis::Row } else { Axis::Column }, Some(g))),
                }
            }
            NewWindow::Tab(tab) | NewWindow::TornOff(tab, _) => {
                self.tabs.push(tab);
                self.active = 0;
                self.relayout();
            }
            NewWindow::Tabs(tabs) => {
                self.tabs.extend(tabs);
                self.active = 0;
                self.settle_tabs();
                // Groups tmux saved as collapsed stay so, as in the window they were made for.
                for gw in self.tmux_gateways() {
                    self.tmux_settle_restored_groups(gw);
                }
                self.relayout();
            }
            NewWindow::Arrangement(w, name) => {
                if let Err(e) = self.apply_arrangement_window(&w, name.as_deref(), false) {
                    self.banners.set_clearing("arrangement", e);
                }
            }
            NewWindow::Restored(w) => {
                if let Err(e) = self.apply_arrangement_window(&w, None, true) {
                    self.banners.set_clearing("arrangement", e);
                }
            }
            NewWindow::Orphans(sessions) => self.adopt_orphans(&sessions),
            NewWindow::Hotkey(guid, previous) => {
                self.begin_window_start(from_pane, from_dir);
                // A launch URL for this profile is its first session (`createWindowWithURL:`); a
                // tab that does not start falls back to the profile's own.
                let url = self.hotkey_urls.remove(&guid);
                if !url.is_some_and(|u| self.open_ssh_url(&u, Some(guid.clone()))) {
                    self.new_tab(Some(&guid));
                }
                self.end_window_start();
                let mut h = super::hotkey_ui::HotkeyWin::new(guid);
                h.previous = previous;
                self.hotkey = Some(h);
            }
            NewWindow::HotkeyRestored(guid, w) => {
                if let Err(e) = self.apply_arrangement_window(&w, None, true) {
                    self.banners.set_clearing("arrangement", e);
                }
                self.hotkey = Some(super::hotkey_ui::HotkeyWin::new(guid));
            }
        }
        // The first tab's profile may give the window a title (`PT:887-890`); an arrangement's
        // window keeps its own.
        if !arranged {
            self.apply_custom_window_title(first_guid.as_deref());
            self.init_tab_content_profile(first_guid.as_deref());
        }
        self.menus_once_per_window();
        // An arrangement's window has its own frame, style, and locks. A hotkey window's
        // frame is its style's (it is not placed like a new window).
        let restored_hotkey = hotkey && arranged;
        let steps = crate::winmodel::open_steps(arranged || restored_hotkey);
        if let Some((x, y)) = torn_at {
            // A torn-off tab's window has its top-left corner where the tab was dropped.
            self.claim_slot();
            if let Some(g) = &self.gpu {
                g.window.set_outer_position(PhysicalPosition::new(x, y));
            }
        } else if steps.place && !hotkey {
            self.place_window();
        } else {
            self.claim_slot();
        }
        if torn_at.is_some() || !(steps.place && !hotkey) {
            self.anchor_from_profile(first_guid.as_deref());
        }
        // The profile's Space puts a new window on a desktop (P8: a profile launch or a hotkey
        // window's first opening, never an arrangement, restoration, tab or orphan window).
        if applies_space {
            let space = first_guid.as_deref().and_then(|g| self.store.get(g)).unwrap_or_else(|| self.store.default_profile()).int("Space");
            self.apply_space(space);
        }
        if steps.profile_style && style != crate::frames::NORMAL {
            self.apply_window_style(style, false);
        }
        // After the style, so a Maximized or Full Screen style does not restore it again.
        if steps.profile_window && !hotkey {
            self.apply_window_profile(first_guid.as_deref());
        }
        // A restored window (hotkey ones too) keeps its arrangement's "Has Toolbelt".
        if !arranged && !self.tabs.is_empty() {
            self.open_toolbelt_on_first_tab(first_guid.as_deref());
        }
        if self.tabs.is_empty() {
            // The shell did not start: the window closes again (keeping no frame for its
            // slot), the one before comes back, and the banner says why.
            let why = self.banners.text().unwrap_or_default();
            if let Some((guid, slot)) = self.win_slot.take() {
                self.slots.give(&guid, slot);
            }
            if reused {
                // The resident window stays: nothing started in it.
                self.hotkey = None;
                self.go_resident();
                return Err(why);
            }
            self.drop_current_window();
            if let Some(p) = previous {
                self.enter(p);
            }
            return Err(why);
        }
        // Square corners are set once, when the window is made (iTerm2 needs a restart).
        self.apply_corners();
        self.apply_border();
        // A hotkey window made by its hotkey shows now; a restored one waits for the hotkey.
        if hotkey && !arranged {
            self.roll_in();
        }
        // The resident window was hidden: a regular window shows now (a hotkey window waits for its key).
        if reused && !hotkey {
            self.show_awake_window();
        } else if !hotkey && let (Some(t), Some(g)) = (self.activation.take(), &self.gpu) {
            // A new window for a click or a second start comes front with its token (GNOME).
            let _ = crate::platform::window::activate(&g.window, Some(&t));
        }
        // A saved hotkey window restored after the launch fallback ran, whose own hotkey failed,
        // would stay hidden with nothing to show it: it becomes a regular window.
        if restored_hotkey && first_guid.as_deref().is_some_and(|g| crate::hotkey::restored_unreachable(self.hotkeys_registered, g, &self.hotkeys_reachable)) {
            self.release_hotkey_windows(true);
        }
        Ok(id)
    }

    /// Wayland: the resident window cannot be hidden, so it is destroyed (`go_resident`). Its
    /// slot stays current under the old id, and the device, adapter and queue are kept for the
    /// next window and for panels opened meanwhile (`prefs_gpu`).
    pub(super) fn drop_resident_window(&mut self) {
        let Some(g) = self.gpu.take() else { return };
        self.prefs_gpu = Some(g.shared());
        self.resident_window_gone = Some(g.window.id());
        menu::window_gone(&g.window);
        self.menu_bar = None;
        let window = g.window.clone();
        drop(g);
        // Anything still holding the window keeps it on screen: the log says so.
        crate::host_base::log(&format!("resident: window destroyed ({} other holders)", Arc::strong_count(&window) - 1));
    }

    /// Makes a window for the resident slot again after `drop_resident_window`, on the kept
    /// device, with what `open_window_with` and `recreate_window_for_alpha` install per window.
    /// It is still resident: the caller wakes it as it would the hidden window.
    pub(super) fn remake_resident_window(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let Some(old) = self.resident_window_gone else { return Ok(()) };
        if self.gpu.is_some() {
            return Ok(());
        }
        let attrs = crate::platform::window::attributes().with_title("Termurion").with_window_icon(crate::presence::window_icon()).with_inner_size(LogicalSize::new(1000.0, 650.0));
        let window = Arc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
        window.set_ime_allowed(true);
        // An opaque window: one whose profile wants alpha is remade for it as any window is. A
        // device lost meanwhile is not reused: the window gets fresh handles (review I3).
        let kept = self.prefs_gpu.as_ref().filter(|_| !self.gpu_recovery_blocks());
        let gpu = match kept {
            Some(h) => init_gpu_from(window.clone(), h),
            None => self.gpu_for(event_loop, window.clone(), crate::transparency::SurfaceKind::Opaque),
        }?;
        self.win_alpha_surface = crate::transparency::SurfaceKind::Opaque;
        self.gpu = Some(gpu);
        self.resident_window_gone = None;
        self.rekey_window(old, window.id());
        self.look_seen = None;
        self.border_applied = None;
        self.theme_applied = None;
        self.font_sig = String::new();
        self.pane_faces = Default::default();
        self.install_sizing();
        self.guard_theme();
        self.install_menus();
        crate::host_base::log("resident: window made again");
        Ok(())
    }

    /// Tabs whose window could not be made while resident: every session in them is buried again
    /// (still running, listed in Buried Sessions), and a notification says so.
    fn rebury_tabs(&mut self, tabs: Vec<Tab>, why: &str) {
        let window = self.current_window().map(key).unwrap_or_default();
        for t in tabs {
            for pane in t.layout.panes() {
                let name = self.session_title(pane);
                self.buried.bury(crate::bury::Buried { pane, window, tab: t.id, name });
            }
        }
        self.menus_dirty = true;
        self.refresh_buried_menu();
        self.outside_note("bury", format!("A window could not be made ({why}); the sessions stay buried."));
    }

    /// A Wake after an in-place wake found no window (`wake_in_place`): the window is made, then
    /// woken with the tabs that came meanwhile. Nothing came (every tab failed): it stays resident.
    pub(super) fn pay_wake_owed(&mut self, event_loop: &ActiveEventLoop) {
        if !std::mem::take(&mut self.wake_owed) || !self.resident || self.tabs.is_empty() {
            return;
        }
        if let Err(e) = self.remake_resident_window(event_loop) {
            crate::host_base::log(&format!("resident: no window for the wake: {e}"));
            return;
        }
        self.wake_from_resident(super::resident_ui::Wake::InPlace);
        self.relayout();
        self.redraw();
    }

    /// The current window is gone (its last tab closed): another window becomes current.
    /// False when it was the last one.
    pub(super) fn drop_current_window(&mut self) -> bool {
        let Some(k) = self.windows.current() else { return false };
        self.save_window_frame();
        // Its hosted web views move to the window that shows their pane, or close, while their
        // parent window still exists.
        if let Some(hwnd) = self.view() {
            self.close_hosted_views(hwnd);
        }
        self.forget_window(k);
        if let Some(g) = &self.gpu {
            menu::window_gone(&g.window);
        }
        let mut live = WinSlot::new_empty();
        self.swap_live(&mut live);
        // `close_current` drops the closed window (which closes the OS window) and swaps the
        // next one into `live`.
        let next = self.windows.close_current(&mut live);
        self.swap_live(&mut live);
        // A hotkey window, even hidden, keeps Termurion running (iTerm2).
        let hotkeys = self.hotkey_windows().len();
        let regular = self.registry.order().len().saturating_sub(hotkeys);
        if next.is_none() || !crate::hotkey::keeps_running(regular, hotkeys) {
            return false;
        }
        self.relayout();
        self.redraw();
        true
    }

    /// Closes one window and its sessions (Cmd+Shift+W, the close box). The last window
    /// closing ends Termurion.
    pub(super) fn close_window(&mut self, id: WindowId, event_loop: &ActiveEventLoop) {
        // A window the person closed ends the quit grace period (`PT:4775`).
        self.note_interaction();
        // Termurion's own confirmation first, then tmux's question (iTerm2's order).
        if !self.enter(id) || !self.confirm_close(close_ui::Closing::Window) || self.tmux_close_window() {
            return;
        }
        self.close_window_now(event_loop);
    }

    /// Closes the current window's sessions as one undoable close, asking nothing.
    pub(super) fn close_window_now(&mut self, event_loop: &ActiveEventLoop) {
        let focused = self.focused_id();
        self.replay_event(crate::replay::ReplayEvent::WindowClosed, focused, event_loop);
        let panes: Vec<PaneId> = self.tabs.iter().flat_map(|t| t.all_panes()).collect();
        self.begin_undo(crate::undo_close::Kind::Window, &panes);
        for p in panes {
            self.close_pane(p, event_loop);
        }
        self.end_undo();
    }

    /// Close Tab for the tab `index` (the menu's Close Tab, a tab's close button, a middle
    /// click): a tmux tab asks tmux; any other asks the close confirmation, then closes.
    pub(super) fn close_tab_at(&mut self, index: usize, event_loop: &ActiveEventLoop) {
        if index >= self.tabs.len() || !self.layout_allowed(crate::winmodel::LayoutOp::CloseTab) || self.tmux_close_tab(index) {
            return;
        }
        if self.confirm_close(close_ui::Closing::Tab(index)) {
            self.close_tab_now(index, event_loop);
        }
    }

    /// Closes the current window's tab `index` and its sessions as one undoable close, asking
    /// nothing.
    pub(super) fn close_tab_now(&mut self, index: usize, event_loop: &ActiveEventLoop) {
        let Some(panes) = self.tabs.get(index).map(|t| t.all_panes()) else { return };
        let saved_order = self.pre_removal_tab_order.take();
        self.pre_removal_tab_order = saved_order.clone().or_else(|| self.capture_pre_removal_tab_order());
        self.begin_undo(crate::undo_close::Kind::Tab, &panes);
        for id in panes {
            self.close_pane(id, event_loop);
        }
        self.end_undo();
        self.pre_removal_tab_order = saved_order;
    }

    /// A session the person closes: alone in its tab it closes as the tab.
    pub(super) fn close_session_undoable(&mut self, id: PaneId, event_loop: &ActiveEventLoop) {
        if self.tmux_kill_pane(id) {
            return;
        }
        let panes = self.tabs.iter().find(|t| t.has_pane(id)).map(|t| t.all_panes()).unwrap_or_default();
        let kind = if panes.len() > 1 { crate::undo_close::Kind::Session } else { crate::undo_close::Kind::Tab };
        self.begin_undo(kind, if kind == crate::undo_close::Kind::Session { std::slice::from_ref(&id) } else { &panes });
        self.close_pane(id, event_loop);
        self.end_undo();
    }

    pub(super) fn window_number(&self) -> usize {
        self.windows.current().and_then(|k| self.registry.number(k)).unwrap_or(0)
    }

    /// The current window's title before its number: the title rules, then the tmux client's
    /// name when the number shows (`PT:3105-3122`).
    pub(super) fn caption_base(&self) -> String {
        let focused = self.tabs.get(self.active).map(|t| t.focused());
        // The gate is the FORMAT being non-empty, not its evaluated text (`PT:13636-13639`).
        let custom = self.win_title.as_deref().filter(|f| !f.is_empty()).map(|f| self.window_title_text(f, focused));
        let title = crate::wintitle::caption_title(
            custom.as_deref(),
            self.tab_bar_visible(),
            self.globals.bool("ShowWindowTitleWhenTabBarInvisible"),
            focused.map(|f| self.window_title(f)).as_deref(),
            focused.map(|f| self.session_title(f)).as_deref(),
            self.globals.bool("HTMLTabTitles"),
        );
        let client = focused.and_then(|f| self.tmux_client_of(f));
        crate::tmux_windows::window_title(&title, self.globals.bool("WindowNumber"), self.globals.bool("TmuxIncludeClientNameInWindowTitle"), client.as_deref())
    }

    /// Whether the current window has a title bar to carry the number label: decorated, not
    /// full screen, and not a Compact or Minimal window (whose own caption draws the label,
    /// `compact_caption`).
    fn window_titled(&self) -> bool {
        let decorated = self.gpu.as_ref().is_some_and(|g| g.window.is_decorated());
        crate::wintitle::has_title_bar(decorated, self.full_screen(), self.compact_window())
    }

    /// Whether the current window is a Compact or Minimal window: its type as the Theme
    /// themes it (`frames::themed`) is one of the compact forms, and it is not full screen. Worked
    /// out here, never stored: `win_style` stays the unthemed type (arrangements, hotkey slides
    /// and snapping read it), so a Theme change needs no new type.
    pub(super) fn compact_window(&self) -> bool {
        !self.full_screen() && self.compact_type()
    }

    /// Whether the window's themed type is a compact form, full screen or not: the caption
    /// subclass follows this, not `compact_window` (in full screen winit's style has no title bar
    /// and the subclass leaves the frame alone, so a full screen round trip changes nothing).
    pub(super) fn compact_type(&self) -> bool {
        use crate::frames;
        frames::is_compact(frames::themed(self.win_style, crate::tab_theme::compact_theme(self.tab_style())))
    }

    /// The current window's OS caption (`PT setWindowTitle:subtitle:`): `caption_base` with the
    /// "N. " prefix or the shortcut label (R11). Also its Window menu texts: the caption as
    /// iTerm2's window title (the prefix, no label) and the title without the number.
    pub(super) fn caption_text(&self) -> (String, (String, String)) {
        use crate::wintitle::{caption, number_prefix};
        let base = self.caption_base();
        let show = self.globals.bool("WindowNumber");
        let accessory = self.globals.bool("UseShortcutAccessoryViewController");
        let titled = self.window_titled();
        let number = self.window_number();
        let shown = caption(&base, show, accessory, titled, self.globals.int("SwitchWindowModifier"), number);
        let text = format!("{}{base}", number_prefix(show, accessory, titled, number).unwrap_or_default());
        (shown, (text, base))
    }

    /// What a Compact or Minimal window's caption draws: its title, and the number label
    /// right-aligned (R11).
    pub(super) fn compact_caption(&self) -> (String, Option<String>) {
        let show = self.globals.bool("WindowNumber");
        let accessory = self.globals.bool("UseShortcutAccessoryViewController");
        crate::wintitle::compact_caption(&self.caption_base(), show, accessory, self.globals.int("SwitchWindowModifier"), self.window_number())
    }

    /// A window closed: its number and id go, and so do its API variables.
    pub(super) fn forget_window(&mut self, k: u64) {
        let closing_hwnd = if self.windows.current() == Some(k) {
            self.hwnd()
        } else {
            self.windows.parked().find(|(pk, _)| **pk == k).and_then(|(_, s)| s.gpu.as_ref()).and_then(|g| super::menu::hwnd_of(&g.window))
        };
        if let Some(h) = closing_hwnd {
            crate::platform::window::forget_suite_badge(h);
        }
        if let Some(g) = self.registry.guid(k) {
            self.api_vars.forget(crate::api_vars::Scope::Window, g);
        }
        // The saved performance logs and counters of a window number go with it (it is reused).
        if let Some(n) = self.registry.number(k) {
            self.perf_frames.remove(&(n + 1));
            self.perf.forget_window(n + 1);
        }
        self.hdr_window_gone(self.window_of_key(k));
        crate::rlog!("window closed: number {}", self.registry.number(k).unwrap_or(0));
        self.access_forget_window(k);
        self.registry.close(k);
        if self.registry.order().is_empty() {
            crate::rlog!("the last window closed");
        }
        self.refresh_window_list();
    }

    /// The window that shows `pane`, the current one or a parked one.
    pub(super) fn pane_window(&self, pane: PaneId) -> Option<PaneWindow<'_>> {
        let holding = |tabs: &[Tab]| tabs.iter().position(|t| t.layout.panes().contains(&pane));
        if let Some(tab) = holding(&self.tabs) {
            let key = self.windows.current()?;
            return Some(PaneWindow { key, tabs: &self.tabs, tab, front: self.tabs.get(self.active), title: self.win_title.as_deref(), hotkey: self.hotkey.is_some() });
        }
        self.windows
            .parked()
            .find_map(|(k, s)| holding(&s.tabs).map(|tab| PaneWindow { key: *k, tabs: &s.tabs, tab, front: s.active_tab(), title: s.win_title.as_deref(), hotkey: s.hotkey.is_some() }))
    }
}

/// What the variables need of a window: its registry key, its tabs, the index of the one
/// holding the pane, the one in front, its Edit Window Title text, and whether it is a hotkey
/// window.
pub(super) struct PaneWindow<'a> {
    pub(super) key: u64,
    pub(super) tabs: &'a [Tab],
    pub(super) tab: usize,
    pub(super) front: Option<&'a Tab>,
    pub(super) title: Option<&'a str>,
    pub(super) hotkey: bool,
}

impl WinSlot {
    /// This parked window is going: its tool views close (while their parent exists); the view ids
    /// they had, for the app-wide map.
    pub(super) fn close_tool_views(&mut self) -> Vec<crate::webhost::ViewId> {
        self.tool_views.clear();
        self.tool_loaded.drain().map(|(_, l)| l.id).collect()
    }
}

impl WinSlot {
    pub(super) fn new_empty() -> WinSlot {
        WinSlot {
            gpu: None,
            tabs: Vec::new(),
            active: 0,
            menu_bar: None,
            cursor: (0.0, 0.0),
            drag: Drag::None,
            pointer_down: None,
            hover: None,
            hover_preview: None,
            hover_hand: false,
            hover_key: None,
            command_click: None,
            command_info: None,
            find_bar_rect: None,
            find_mode_rect: None,
            find_old_buttons: None,
            title_bars: Vec::new(),
            title_press: None,
            tab_bar: crate::tab_layout::Bar::default(),
            tab_bar_cache: None,
            tab_scroll: 0.0,
            tab_hover: None,
            tab_keep_selected: true,
            tab_seen: None,
            tab_press: None,
            multi_selection: crate::tab_layout::TabMultiSelection::default(),
            pre_removal_tab_order: None,
            tab_selects_on_down: true,
            dropdown_views: Default::default(),
            side_bar_preferred: crate::tab_position::DEFAULT_SIDE_WIDTH,
            side_bar_scroll: 0.0,
            tab_bar_order: Default::default(),
            tab_search_focused: false,
            tab_flash: crate::tab_flash::Flash::new(),
            excursion_prevented: false,
            bar_was_visible: false,
            bar_grown: (0.0, 0.0),
            side_chips: Vec::new(),
            tab_drop_marker: None,
            tab_bar_drawn: None,
            side_handle_hover: false,
            tab_tip: None,
            block_buttons: Vec::new(),
            block_hover: None,
            porthole_hits: Vec::new(),
            overlay_drawn: Vec::new(),
            picker_hits: Vec::new(),
            cmd_button_hits: Vec::new(),
            offscreen_hits: Vec::new(),
            inline_hits: Vec::new(),
            chat_indicator_hits: Vec::new(),
            focused: false,
            font_sig: String::new(),
            pane_faces: Default::default(),
            win_style: 0,
            win_slot: None,
            win_locks: Default::default(),
            loc_lock: None,
            win_title: None,
            window_menu_text: Default::default(),
            border_applied: None,
            theme_applied: None,
            menu_refused: None,
            first_mouse_down: false,
            ffm_entered: false,
            caption_hover: None,
            caption_pressed: None,
            caption_label_w: 0.0,
            caption_name_w: 0.0,
            zoom_restore: None,
            win_alpha_surface: Default::default(),
            win_transparency: crate::transparency::WinTransparency::new(true),
            win_alpha_failed: false,
            win_follow_desktop: false,
            win_anchor: None,
            blur_applied: None,
            look_seen: None,
            mru: Mru::default(),
            mru_mods: None,
            cycle_watch: false,
            tab_switcher: None,
            laid_out: None,
            hotkey: None,
            broadcast: Default::default(),
            broadcast_tabs: Default::default(),
            belt: Default::default(),
            replay_window: None,
            replay_seen: None,
            pwm_window: None,
            tool_views: HashMap::new(),
            tool_loaded: HashMap::new(),
            ssh_menu_shown: None,
            download_files_shown: None,
            text_blinking: false,
            status_armed: false,
            ime: Default::default(),
            ime_handback: None,
            dead_key: Default::default(),
            caps_lock: Default::default(),
            unreported_focus_click: None,
            pacer: Default::default(),
            kitty_drawn: Vec::new(),
            kitty_panes: Vec::new(),
            fps: crate::perf_stats::MovingAverage::new(crate::perf_stats::FPS_ALPHA),
            frame_number: 0,
            tab_content_profile: Default::default(),
            tab_content_config: Default::default(),
            rich_tab_lines: Vec::new(),
            rich_chip_lines: Vec::new(),
        }
    }
}

/// A window's surface and renderer on the first window's device.
pub(super) fn init_gpu_shared(window: Arc<Window>, from: &Gpu) -> Result<Gpu, String> {
    init_gpu_from(window, &from.shared())
}

/// The same on kept handles.
pub(super) fn init_gpu_from(window: Arc<Window>, from: &crate::gpu_shared::GpuShared) -> Result<Gpu, String> {
    let px = FONT_PX * window.scale_factor() as f32;
    let win = match from {
        #[cfg(not(target_os = "macos"))]
        crate::gpu_shared::GpuShared::Wgpu { .. } => {
            let on = crate::gpu_window::GpuHandles::of(from)?;
            crate::gpu_window::WgpuWindow::open_new(window.clone(), &on, &on, false, &super::first_font(), px)?
        }
        #[cfg(target_os = "macos")]
        crate::gpu_shared::GpuShared::Metal(m) => crate::metal_backend::MetalWindow::open(window.clone(), m, &super::first_font(), px)?,
    };
    Ok(Gpu { win, shape: None, fx: None, bar: Default::default(), layout: None, title_sent: Default::default(), proxy_sent: Default::default(), scene: Default::default(), painted_at: 0, display_hz: display_hz_of(&window), hdr: Default::default(), window })
}

impl App {
    /// Window > New Window and New Window with Current Profile.
    pub(super) fn new_window(&mut self, event_loop: &ActiveEventLoop, guid: Option<&str>) {
        if let Err(e) = self.open_window(event_loop, guid) {
            self.banners.set("window", format!("Could not open a window: {e}"));
            self.redraw();
        }
    }
}

impl App {
    /// The Profiles menu shows the tag tree after its fixed items: untagged profiles, a submenu per
    /// tag, "Open All" where a menu holds several (`iTermProfilesMenuController.m`). It is rebuilt
    /// only when a profile it shows changed (`MenuCache`), never per output batch, and the muda
    /// items only when the tree differs.
    pub(super) fn refresh_profiles_menu(&mut self) {
        let Some(bar) = &mut self.menu_bar else { return };
        let Some(tree) = bar.profile_cache.rebuild(&self.store.profiles) else { return };
        if bar.profile_items == tree {
            return;
        }
        let Some((sub, fixed)) = &bar.profiles else { return };
        while sub.remove_at(*fixed).is_some() {}
        if let Err(e) = append_profile_nodes(sub, &tree) {
            self.banners.set("menu", format!("Profiles menu: {e}"));
        }
        bar.profile_items = tree;
        self.jump_list_due = true;
    }

    /// A profile picked in the Profiles menu: a tab, or a window with Alt held.
    pub(super) fn open_profile_from_menu(&mut self, guid: &str) {
        let option = crate::platform::input::alt_down();
        self.open_profile(guid, option);
    }

    /// Opens a profile (swapped by openProfilesInNewWindow; a profile that refuses tabs always
    /// gets a window): the menu item, or its alternate with `option`, and a profile shortcut.
    pub(super) fn open_profile(&mut self, guid: &str, option: bool) {
        use crate::winmodel::{OpenRequest, Target, open_target};
        let prevent = self.store.get(guid).is_some_and(|p| p.bool("Prevent Opening in a Tab"));
        match open_target(OpenRequest::ProfileMenu { option }, prevent, self.globals.bool("OpenProfilesInNewWindow")) {
            Target::Tab => self.new_tab(Some(guid)),
            Target::Window => {
                self.pending_windows.push(NewWindow::Profile(Some(guid.to_string())));
                self.redraw();
            }
        }
    }

    /// "Open All" in the menu at `path`: every profile of it and its submenus as tabs, or with
    /// Alt (`window`) in a new window (`newSessionsInWindow:`).
    pub(super) fn open_all_from_menu(&mut self, path: &str, window: bool) {
        let guids = self.menu_bar.as_ref().map(|b| crate::profile_menu::open_all_guids(&b.profile_items, path)).unwrap_or_default();
        if guids.is_empty() {
            return;
        }
        self.open_selected_profiles(guids, if window { crate::settings_ui::How::TabsInNewWindow } else { crate::settings_ui::How::Tab }, crate::settings_ui::Opener::Menu);
    }

    /// The saved profile a Cmd+Ctrl shortcut key opens: the first one holding it (P8).
    pub(super) fn profile_for_shortcut(&self, key: char) -> Option<String> {
        self.store.profiles.iter().find(|p| crate::profile_menu::stored_key(&p.string("Shortcut")) == Some(key)).map(|p| p.guid())
    }
}

/// The menu entry for a profile: its name, and the shortcut as accelerator text. Where the OS
/// draws shortcuts itself (macOS), the name only; `profile_accelerator` gives the key equivalent.
fn profile_menu_text(name: &str, shortcut: Option<char>) -> String {
    let name = name.replace('&', "&&");
    match shortcut {
        Some(k) if !crate::platform::chrome::NATIVE_ACCELERATORS => format!("{name}\t{}", crate::shortcut_key::mode().show(&format!("Ctrl+Win+{k}"))),
        _ => name,
    }
}

/// A profile's Ctrl+Cmd key as a native key equivalent, where the OS draws shortcuts (macOS).
fn profile_accelerator(shortcut: Option<char>) -> Option<muda::accelerator::Accelerator> {
    if !crate::platform::chrome::NATIVE_ACCELERATORS {
        return None;
    }
    let key = crate::menus::ChordKey::Char(shortcut?.to_ascii_lowercase());
    crate::menus::accelerator(&crate::menus::Chord { key, cmd: true, alt: false, shift: false, ctrl: true })
}

fn append_profile_nodes(sub: &muda::Submenu, nodes: &[crate::profile_menu::Node]) -> Result<(), muda::Error> {
    use crate::profile_menu::Node;
    for node in nodes {
        match node {
            Node::Profile { guid, name, shortcut } => sub.append(&muda::MenuItem::with_id(format!("{}{guid}", menu::PROFILE_ID), profile_menu_text(name, *shortcut), true, profile_accelerator(*shortcut)))?,
            Node::Folder { name, children } => {
                let folder = muda::Submenu::new(name.replace('&', "&&"), true);
                append_profile_nodes(&folder, children)?;
                sub.append(&folder)?;
            }
            Node::More => sub.append(&muda::MenuItem::new("More profiles are in Settings", false, None))?,
            Node::OpenAll { path } => {
                sub.append(&muda::PredefinedMenuItem::separator())?;
                sub.append(&muda::MenuItem::with_id(format!("{}{path}", menu::PROFILE_ALL_ID), "Open All", true, None))?;
            }
        }
    }
    Ok(())
}

/// What a new window starts with.
pub(super) enum NewWindow {
    /// One tab of a profile (the default one when None).
    Profile(Option<String>),
    /// The Profiles window's several profiles in one window: the first, and the rest as its tabs or splits.
    ProfilesIn(String, crate::settings_ui::Rest),
    /// A tab moved from another window.
    Tab(Tab),
    /// A tab dragged out of every tab bar, and the screen point it was dropped at (the new
    /// window's top-left corner).
    TornOff(Tab, (i32, i32)),
    /// Tabs brought back by Undo Close.
    Tabs(Vec<Tab>),
    /// A window table from an arrangement, and the saved arrangement's name (None for
    /// window restoration, a file, or Duplicate Window).
    Arrangement(crate::arrangement::Value, Option<String>),
    /// A window table of the saved state, restored at launch: the only window whose panes may
    /// adopt the chat references they saved (`arrangement::reference_for`).
    Restored(crate::arrangement::Value),
    /// Host sessions nobody claimed at launch: (host session id, pid), a tab each.
    Orphans(Vec<(u64, u32)>),
    /// A profile's hotkey window, made on its first press (and the window that was in
    /// front before the press).
    Hotkey(String, Option<isize>),
    /// A hotkey window from the saved state: made hidden, shown by its hotkey.
    HotkeyRestored(String, crate::arrangement::Value),
}

impl NewWindow {
    /// The tabs this queued window makes from profiles; any other kind counts as one.
    pub(super) fn queued_tabs(&self) -> usize {
        match self {
            NewWindow::ProfilesIn(_, rest) => 1 + rest.guids().count(),
            _ => 1,
        }
    }
}

/// The resident wake's ONE window (final review item 3): the first profile tab asked for while
/// resident queues a window (`wake` remembers where), and every later one before it opens joins it
/// as a tab (`default` names the default profile for a tab of none). iTerm2 opens one window with
/// N tabs, never N windows. True when a window was queued (the loop must be woken for it).
pub(super) fn queue_wake_tab(pending: &mut Vec<NewWindow>, wake: &mut Option<usize>, guid: Option<String>, default: &str) -> bool {
    let tab = |g: Option<String>| g.unwrap_or_else(|| default.to_string());
    match wake.and_then(|i| pending.get_mut(i)) {
        Some(NewWindow::ProfilesIn(_, crate::settings_ui::Rest::Tabs(rest))) => {
            rest.push(tab(guid));
            false
        }
        Some(w @ NewWindow::Profile(_)) => {
            let NewWindow::Profile(first) = std::mem::replace(w, NewWindow::Orphans(Vec::new())) else { unreachable!() };
            *w = NewWindow::ProfilesIn(tab(first), crate::settings_ui::Rest::Tabs(vec![tab(guid)]));
            false
        }
        _ => {
            pending.push(NewWindow::Profile(guid));
            *wake = Some(pending.len() - 1);
            true
        }
    }
}

impl App {
    /// The tabs queued windows will make: a resident wake's tabs join one window, so a caller that
    /// compares before and after counts tabs, not windows.
    pub(super) fn pending_tabs(&self) -> usize {
        self.pending_windows.iter().map(NewWindow::queued_tabs).sum()
    }

    pub(super) fn open_pending(&mut self, event_loop: &ActiveEventLoop, w: NewWindow) {
        if let Err(e) = self.open_window_with(event_loop, w) {
            self.banners.set("window", format!("Could not open a window: {e}"));
            self.redraw();
        }
    }

    pub(super) fn window_id_of_key(&self, k: u64) -> Option<WindowId> {
        self.window_of_key(k)
    }

    /// The window id of a registry key, current or parked.
    fn window_of_key(&self, k: u64) -> Option<WindowId> {
        if self.windows.current() == Some(k) {
            return self.current_window();
        }
        self.windows.parked().find(|(kk, _)| **kk == k).and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()))
    }

    /// Brings a window to the front and makes it current.
    pub(super) fn focus_terminal_window(&mut self, id: WindowId) {
        if !self.enter(id) {
            return;
        }
        self.bring_forward();
        self.last_window = Some(id);
    }

    /// Alt+Win+1 to 9.
    pub(super) fn select_window_number(&mut self, digit: u8) {
        let Some(k) = self.registry.switch_target(digit) else { return };
        let hidden = self.hidden_hotkey_key(k);
        if let Some(id) = self.window_of_key(k) {
            // A hidden hotkey window comes back the way its hotkey shows it (iTerm2).
            if hidden && self.enter(id) {
                self.roll_in();
            } else {
                self.focus_terminal_window(id);
            }
        }
    }

    /// Next Window and Previous Window: by number, wrapping.
    pub(super) fn step_window(&mut self, forward: bool) {
        let Some(k) = self.windows.current() else { return };
        // Hidden hotkey windows take no part, nor open ones when excluded from cycling.
        let mut at = k;
        let next = loop {
            let n = if forward { self.registry.next(at) } else { self.registry.previous(at) };
            match n {
                Some(n) if n != k && self.cycling_skips_key(n) => at = n,
                other => break other,
            }
        };
        if let Some(id) = next.filter(|n| *n != k).and_then(|n| self.window_of_key(n)) {
            self.focus_terminal_window(id);
        }
    }

    /// Window > Move Tab to New Window (not the window's only tab).
    pub(super) fn move_tab_to_new_window(&mut self) {
        self.move_tab_at_to_new_window(self.active);
    }

    /// Moves the tab at `at` to a new window (`PT it_moveTabToNewWindow:`, `PT:14593-14620`):
    /// not the window's only tab, nor one holding a loaded recording; it leaves its group, as
    /// a torn-off tab does (`ungroup:YES`). The selected tab stays selected, or its neighbor
    /// is, its group expanded.
    pub(super) fn move_tab_at_to_new_window(&mut self, at: usize) {
        if self.tabs.len() < 2 || self.tabs.get(at).is_none_or(|t| self.holds_recording(t)) {
            return;
        }
        let stay_id = self.show_remaining_tab_instead_of(&[at]);
        let mut tab = self.take_tab(at);
        tab.group = None;
        self.active = stay_id.and_then(|id| self.tabs.iter().position(|t| t.id == id)).unwrap_or(0);
        self.pending_windows.push(NewWindow::Tab(tab));
        self.relayout();
        self.redraw();
    }

    /// Detaches `pane` from the active tab's floats or tiled layout, promoting a float if `pane`
    /// was the sole tiled pane. Returns `None` if `pane` is the tab's only pane (no floats), or
    /// `Some(touched_float)` when detached.
    fn detach_pane_for_move(&mut self, pane: PaneId, end_replay: bool) -> Option<bool> {
        let t = self.tabs.get(self.active)?;
        let is_float = t.floats.contains(pane);
        let sole_tiled = !is_float && t.layout.panes().len() < 2;
        if sole_tiled && t.floats.is_empty() {
            return None;
        }
        if !is_float && !sole_tiled && !t.layout.any_pane(&|p| p == pane) {
            return None;
        }
        if end_replay {
            self.end_replays(&[pane]);
        }
        let t = self.tabs.get_mut(self.active)?;
        if is_float {
            t.floats.remove(pane);
            let next = t.floats.list.last().map(|f| f.pane).unwrap_or_else(|| t.layout.panes()[0]);
            t.set_focused(next);
            return Some(true);
        }
        if sole_tiled {
            let promoted = t.floats.list.pop().expect("non-empty floats");
            t.layout = Layout::new(promoted.pane);
            t.zoomed = None;
            t.set_focused(promoted.pane);
            return Some(true);
        }
        if t.layout.remove(pane) {
            t.set_focused(t.layout.panes()[0]);
            t.zoomed = None;
            Some(false)
        } else {
            None
        }
    }

    /// Session > Move Session > Move Session to Window: the focused pane leaves its tab
    /// for a new window (a one-pane tab moves whole).
    pub(super) fn move_session_to_window(&mut self) {
        let Some(pane) = self.tabs.get(self.active).map(|t| t.focused()) else { return };
        // A loaded recording and a locked pane are not moved (`PT:13883-13893`; the menu item
        // is static here, so the refusal beeps), nor a hidden workgroup peer (seam S4).
        if self.pane_locked(pane) || self.member_refuses_move(pane) {
            return find_ui::beep();
        }
        if self.panes.get(&pane).is_some_and(|p| p.dvr.read_only) || self.tmux_break(pane, false, None, None) {
            return;
        }
        let Some(touched_float) = self.detach_pane_for_move(pane, true) else {
            if self.tabs.get(self.active).is_some_and(|t| t.layout.panes().len() < 2 && t.floats.is_empty()) {
                self.move_tab_to_new_window();
            }
            return;
        };
        let tab = Tab::new(self.next_tab_id, Layout::new(pane), pane);
        self.next_tab_id += 1;
        self.pending_windows.push(NewWindow::Tab(tab));
        if touched_float {
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            self.refresh_route();
        }
        self.relayout();
        self.redraw();
    }

    /// Session > Move Session > Move Session to Tab: the focused pane leaves its tab for a
    /// new tab of this window (only when the tab has other panes).
    pub(super) fn move_session_to_tab(&mut self) {
        let Some(pane) = self.tabs.get(self.active).map(|t| t.focused()) else { return };
        if self.pane_locked(pane) || self.member_refuses_move(pane) {
            return find_ui::beep();
        }
        if self.tmux_break(pane, true, None, None) {
            return;
        }
        let Some(touched_float) = self.detach_pane_for_move(pane, false) else {
            return;
        };
        let tab = Tab::new(self.next_tab_id, Layout::new(pane), pane);
        self.next_tab_id += 1;
        self.tabs.push(tab);
        self.active = self.tabs.len() - 1;
        self.clear_multi_selection();
        if touched_float {
            if let Some(g) = self.gpu.as_mut() {
                g.scene.invalidate();
            }
            self.refresh_route();
        }
        self.relayout();
        self.redraw();
    }

    /// A pane dragged by its title bar onto a window's tab bar (`window`, slot `index`): it leaves
    /// its tab (which keeps its other panes) and becomes a tab of that window
    /// (`PseudoTerminal.m:8648-8677`, `MovePaneController.m:113-124`). The slot keeps the pinned
    /// zone and a group's run (P12). A window under Lock Layout takes no tab; a loaded recording
    /// never moves. A tmux pane breaks out through tmux into the destination window, next to the
    /// tab the slot names (`PseudoTerminal.m:8651-8659`); a window with no tab of its session
    /// refuses the drop.
    pub(super) fn move_session_to_new_tab(&mut self, pane: PaneId, window: WindowId, index: usize, event_loop: &ActiveEventLoop) {
        let _ = event_loop;
        let Some(source) = self.current_window() else { return };
        let Some(from) = self.tabs.iter().position(|t| t.has_pane(pane)) else { return };
        if self.pane_locked(pane) || self.member_refuses_move(pane) || self.tabs[from].pane_count() < 2 || self.panes.get(&pane).is_some_and(|p| p.dvr.read_only) {
            return;
        }
        if window != source && self.windows.parked().any(|(_, s)| s.gpu.as_ref().is_some_and(|g| g.window.id() == window) && s.locks().forbids(crate::winmodel::LayoutOp::AddTab)) {
            return;
        }
        if self.tmux_of(pane).is_some() {
            // The tab goes into the DESTINATION window, next to the tab the drop slot names
            // (`PseudoTerminal.m:8651-8659`); a window with no tab of this tmux session has no
            // place to put it, so the drop is refused.
            let Some((gw, ..)) = self.tmux_of(pane) else { return };
            let ids: Vec<Option<(PaneId, u32)>> = if window == source {
                self.tabs.iter().map(|t| self.tmux_of(t.focused()).map(|(g, _, w)| (g, w))).collect()
            } else {
                self.windows.parked().find(|(_, s)| s.gpu.as_ref().is_some_and(|g| g.window.id() == window)).map(|(_, s)| s.tabs.iter().map(|t| self.tmux_of(t.focused()).map(|(g, _, w)| (g, w))).collect()).unwrap_or_default()
            };
            let Some(beside) = super::pane_move_ui::tmux_drop_sibling(&ids, index, gw) else {
                super::find_ui::beep();
                return;
            };
            self.tmux_break(pane, true, None, Some(beside));
            return;
        }
        self.end_replays(&[pane]);
        let super::pane_move_ui::Detached::Kept = super::pane_move_ui::detach(&mut self.tabs, pane) else { return };
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.broadcast.forget(&super::pane_move_ui::tab_drop_left(pane, window == source));
        let tab = Tab::new(self.next_tab_id, Layout::new(pane), pane);
        self.next_tab_id += 1;
        let id = tab.id;
        if window != source {
            self.relayout();
            self.redraw();
            if !self.enter(window) {
                // The window went: the session keeps a tab of its own here.
                self.tabs.push(tab);
                self.select_tab(self.tabs.len() - 1);
                self.relayout();
                return;
            }
        }
        let groups: Vec<Option<&str>> = self.tabs.iter().map(|t| t.group.as_ref().map(|g| g.id.as_str())).collect();
        let pinned: Vec<bool> = self.tabs.iter().map(|t| t.pinned).collect();
        let slot = super::pane_move_ui::new_tab_slot(&groups, &pinned, index);
        self.tabs.insert(slot, tab);
        self.settle_tabs();
        if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
            self.select_tab(i);
        }
        self.tmux_reorder();
        self.relayout();
        if window != source {
            self.focus_terminal_window(window);
        }
        self.redraw();
    }

    /// A pane dragged by its title bar outside every window (`MovePaneController.m:234-237`): it
    /// leaves its tab for a new window whose top left corner is `origin` (13d's torn-off
    /// placement). A loaded recording never moves; a tmux pane breaks out through tmux with that
    /// point (`MovePaneController.m:136-140`).
    pub(super) fn move_session_to_window_at(&mut self, pane: PaneId, origin: (i32, i32), event_loop: &ActiveEventLoop) {
        let Some(source) = self.current_window() else { return };
        let Some(from) = self.tabs.iter().position(|t| t.has_pane(pane)) else { return };
        if self.pane_locked(pane) || self.member_refuses_move(pane) || self.tabs[from].pane_count() < 2 || self.panes.get(&pane).is_some_and(|p| p.dvr.read_only) {
            return;
        }
        if self.tmux_break(pane, false, Some(origin), None) {
            return;
        }
        self.end_replays(&[pane]);
        let super::pane_move_ui::Detached::Kept = super::pane_move_ui::detach(&mut self.tabs, pane) else { return };
        if let Some(g) = self.gpu.as_mut() {
            g.scene.invalidate();
        }
        self.broadcast.forget(&[pane]);
        let tab = Tab::new(self.next_tab_id, Layout::new(pane), pane);
        self.next_tab_id += 1;
        // Opened now: a failed open puts the tab back here.
        self.open_pending(event_loop, NewWindow::TornOff(tab, origin));
        let Some(new) = self.current_window().filter(|w| *w != source) else {
            self.relayout();
            self.redraw();
            return;
        };
        if self.enter(source) {
            self.relayout();
            self.redraw();
        }
        self.focus_terminal_window(new);
    }

    /// The tab holds a loaded recording's pane, which is never moved to another window.
    pub(super) fn holds_recording(&self, t: &Tab) -> bool {
        t.layout.panes().iter().any(|id| self.panes.get(id).is_some_and(|p| p.dvr.read_only))
    }

    /// Window > Arrange Windows > Merge All Windows: every other window's tabs come here,
    /// in window-number order, and those windows close. A tab holding a loaded recording
    /// stays where it is, and so does its window.
    pub(super) fn merge_all_windows(&mut self) {
        let Some(k) = self.windows.current() else { return };
        for other in self.registry.merge_order(k) {
            let Some(mut slot) = self.windows.remove(other) else { continue };
            let tabs = std::mem::take(&mut slot.tabs);
            let (mut moved, mut kept, active) = split_for_merge(tabs, slot.active, |t| self.holds_recording(t));
            for t in &moved {
                leave_broadcast(&mut slot.broadcast, &mut slot.broadcast_tabs, t);
            }
            // The replays of the panes that move end; a panel stays only with its tab.
            let panes: Vec<PaneId> = moved.iter().flat_map(|t| t.layout.panes()).collect();
            for id in panes {
                if let Some(p) = self.panes.get_mut(&id).filter(|p| p.replay.is_some()) {
                    p.replay = None;
                    p.end_view();
                }
            }
            self.tabs.append(&mut moved);
            if !kept.is_empty() {
                // Its active tab moved: its panel goes, and `replay_seen` still names the
                // moved tab, so a replaying recording now in front opens its panel when
                // the window is next looked at (`replay_follow_focus`).
                if active.is_none() {
                    slot.replay_window = None;
                }
                slot.active = active.unwrap_or(0);
                // A new selection there may be hidden in a collapsed group.
                super::tab_groups_ui::expand_selected(&mut kept, slot.active);
                slot.tabs = kept;
                if let Some(g) = &slot.gpu {
                    g.redraw();
                }
                self.windows.park(other, slot);
                continue;
            }
            if let Some((guid, n)) = slot.win_slot.take() {
                self.slots.give(&guid, n);
            }
            self.forget_window(other);
            // Its slot is out of the window table already, so forget_window could not find its id.
            self.hdr_window_gone(slot.gpu.as_ref().map(|g| g.window.id()));
            let hwnd = slot.gpu.as_ref().and_then(|g| crate::platform::window::view_of(&g.window));
            if let Some(h) = hwnd {
                // Its browser views follow their panes into this window (final review I4) and its
                // tool views close, before the window is destroyed with the slot.
                self.window_slot_closing(&mut slot, h);
            }
            if let Some(g) = &slot.gpu {
                menu::window_gone(&g.window);
            }
            drop(slot);
        }
        self.clear_multi_selection();
        // Merged pinned tabs go to the front, and groups stay together.
        if self.settle_tabs() {
            self.tmux_reorder();
        }
        self.relayout();
        self.redraw();
    }

    /// Shell > Duplicate Window: the window saved as an arrangement (without contents) and
    /// opened again, with its splits, profiles, and folders.
    pub(super) fn duplicate_window(&mut self) {
        if self.tabs.is_empty() {
            return;
        }
        // A window of loaded recordings only has nothing to duplicate.
        let Some(snap) = self.snapshot_window_copy() else { return };
        self.pending_windows.push(NewWindow::Arrangement(snap, None));
        self.redraw();
    }
}

/// How often locked windows look at the monitors where no change event can be had (fallback only).
const LOCATION_LOOK: std::time::Duration = std::time::Duration::from_secs(2);

impl App {
    /// The monitors as Lock Location reads them.
    fn location_displays(g: &Gpu) -> Vec<crate::lock_location::Display> {
        use crate::lock_location::{Display, Rect};
        g.window
            .available_monitors()
            .map(|m| Display { key: m.name().unwrap_or_default(), rect: Rect::new(m.position().x, m.position().y, m.size().width, m.size().height) })
            .collect()
    }

    fn location_rect(g: &Gpu) -> crate::lock_location::Rect {
        let p = g.window.outer_position().unwrap_or_default();
        let s = g.window.outer_size();
        crate::lock_location::Rect::new(p.x, p.y, s.width, s.height)
    }

    fn location_mode(&self) -> crate::lock_location::Mode {
        let Some(g) = self.gpu.as_ref() else { return crate::lock_location::Mode::None };
        // A hotkey window's frame belongs to its slide in and out.
        if self.hotkey.is_some() {
            return crate::lock_location::Mode::None;
        }
        crate::lock_location::mode_for(self.win_style, g.window.is_maximized(), crate::platform::window::is_full_screen(&g.window))
    }

    /// Window > Lock Location can take a new lock here (the menu allows releasing one always).
    pub(super) fn location_can_lock(&self) -> bool {
        // A window that opens on the screen with the cursor has no place to pin.
        let follows_cursor = self.tabs.first().and_then(|t| self.panes.get(&t.focused())).and_then(|p| self.store.get(&p.profile)).is_some_and(|p| p.int("Screen") == -2);
        crate::lock_location::can_lock(self.location_mode(), follows_cursor)
    }

    /// Window > Lock Location: releases a lock, or pins the window to its display (and, for a
    /// window whose frame the person chose, to its frame).
    pub(super) fn toggle_location_lock(&mut self) {
        self.menus_dirty = true;
        if self.loc_lock.take().is_some() {
            return;
        }
        if let Some(why) = crate::lock_location::refusal(crate::platform::window_place::session()) {
            eprintln!("{why}");
            self.banners.set("window", why);
            return;
        }
        if !self.location_can_lock() {
            return;
        }
        let whole = self.location_mode() == crate::lock_location::Mode::Frame;
        let Some(g) = self.gpu.as_ref() else { return };
        self.loc_lock = crate::lock_location::LockLocation::take(Self::location_rect(g), &Self::location_displays(g), whole);
        if self.loc_lock.is_some() {
            self.location_listen();
        }
    }

    /// The frame, the monitors and the mode a lock acts on; None while something else owns the
    /// frame (minimized, full screen, a hotkey window).
    fn location_inputs(&self) -> Option<(crate::lock_location::Rect, Vec<crate::lock_location::Display>)> {
        let g = self.gpu.as_ref()?;
        if g.window.is_minimized() == Some(true) || self.location_mode() == crate::lock_location::Mode::None {
            return None;
        }
        Some((Self::location_rect(g), Self::location_displays(g)))
    }

    /// The window moved or was resized. Only a window with a lock does any work here.
    pub(super) fn location_frame_changed(&mut self) {
        use crate::lock_location::Action;
        if self.loc_lock.is_none() {
            return;
        }
        let Some((frame, displays)) = self.location_inputs() else { return };
        let Some(lock) = self.loc_lock.as_mut() else { return };
        let was_awake = !lock.is_dormant();
        let action = lock.on_frame(frame, &displays);
        if let Action::Restore(r) = action {
            // A move with the button down is the person dragging: that lets the lock go. Note
            // that on Unix winit delivers only Moved + primary_button_down() without a separate
            // title-bar drag hook, so any same-size move while button 1 is held releases here.
            let moved_only = lock.rel.is_none_or(|k| (k.w, k.h) == (frame.w, frame.h));
            if was_awake && moved_only && crate::platform::window_place::primary_button_down() && lock.on_user_drag() == crate::lock_location::Released {
                self.loc_lock = None;
                self.menus_dirty = true;
                return;
            }
            self.location_restore(r);
        }
    }

    /// Puts the window at `r`; a lock that holds only the display lets the style reshape it there.
    fn location_restore(&mut self, r: crate::lock_location::Rect) {
        let display_only = self.loc_lock.as_ref().is_some_and(|l| l.rel.is_none());
        let Some(g) = self.gpu.as_ref() else { return };
        let w = g.window.clone();
        let same_size = Self::location_rect(g).w == r.w && Self::location_rect(g).h == r.h;
        if display_only {
            let maximized = w.is_maximized();
            if maximized {
                w.set_maximized(false);
            }
            w.set_outer_position(PhysicalPosition::new(r.x, r.y));
            if maximized {
                w.set_maximized(true);
            }
            let style = self.win_style;
            if style != crate::frames::NORMAL {
                self.apply_window_style(style, false);
            }
        } else if same_size {
            w.set_outer_position(PhysicalPosition::new(r.x, r.y));
        } else {
            super::chrome_ui::set_outer_frame(&w, Rect { x: r.x as f32, y: r.y as f32, w: r.w as f32, h: r.h as f32 });
        }
    }

    /// The displays changed (the undelayed message): every lock stops trusting frames now, before
    /// anything acts on the change.
    pub(super) fn location_displays_changed(&mut self) {
        self.location_for_each_lock(|app| {
            if let Some(l) = app.loc_lock.as_mut() {
                l.on_displays_changed();
            }
        });
        let delay = crate::placement::display_delay(self.globals.number("UpdateScreenParamsDelay").unwrap_or(1.0));
        self.loc_due = Some(Instant::now() + delay);
    }

    /// The displays have settled: every lock puts its window back where it belongs.
    pub(super) fn location_enforce_all(&mut self) {
        self.location_for_each_lock(|app| {
            let Some((frame, displays)) = app.location_inputs() else { return };
            let Some(lock) = app.loc_lock.as_mut() else { return };
            if let crate::lock_location::Action::Restore(r) = lock.on_settled(frame, &displays) {
                app.location_restore(r);
            }
        });
    }

    /// Runs `f` with each window that holds a lock current.
    fn location_for_each_lock(&mut self, mut f: impl FnMut(&mut App)) {
        let back = self.current_window();
        let ids: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_id_of_key(k)).collect();
        for id in ids {
            if self.enter(id) && self.loc_lock.is_some() {
                f(self);
            }
        }
        if let Some(b) = back {
            self.enter(b);
        }
    }

    /// Starts hearing monitor changes when the first lock is taken (nothing listens before that).
    /// A session that cannot deliver them (no RandR) falls back to looking, logged once.
    fn location_listen(&mut self) {
        if self.loc_watch.is_none() {
            let heard = crate::platform::display::watch_changes();
            if !heard {
                eprintln!("Lock Location cannot hear monitor changes here; it looks every {} s while a lock is held", LOCATION_LOOK.as_secs());
            }
            self.loc_watch = Some(heard);
        }
    }

    /// Locked windows are put back when the displays change (an event). Only where the session
    /// cannot deliver that event do they look at the monitors every few seconds, and only while a
    /// lock is held. The next time it needs to run.
    pub(super) fn location_tick(&mut self) -> Option<Instant> {
        let now = Instant::now();
        if self.loc_due.is_some_and(|t| now >= t) {
            self.loc_due = None;
            self.location_enforce_all();
        }
        let any = self.loc_lock.is_some() || self.windows.parked().any(|(_, s)| s.loc_lock.is_some());
        if !any {
            self.loc_poll = None;
        } else if self.loc_watch == Some(false) {
            let due = *self.loc_poll.get_or_insert(now + LOCATION_LOOK);
            if now >= due {
                self.loc_poll = Some(now + LOCATION_LOOK);
                let displays = self.gpu.as_ref().map(Self::location_displays).or_else(|| self.windows.parked().find_map(|(_, s)| s.gpu.as_ref().map(Self::location_displays)));
                let changed = displays.is_some_and(|d| self.loc_lock.iter().chain(self.windows.parked().filter_map(|(_, s)| s.loc_lock.as_ref())).any(|l| l.displays_differ(&d)));
                if changed {
                    self.location_displays_changed();
                }
            }
        }
        [self.loc_due, self.loc_poll.filter(|_| self.loc_watch == Some(false))].into_iter().flatten().min()
    }

    /// A window restored from an arrangement takes its lock back, dormant, and gets its first
    /// enforcement once the window is on its display.
    pub(super) fn restore_location_lock(&mut self, window: &crate::arrangement::Value) {
        let Some(lock) = window.as_table().and_then(crate::lock_location::LockLocation::read) else { return };
        if let Some(why) = crate::lock_location::refusal(crate::platform::window_place::session()) {
            crate::rlog!("{}", why);
            return;
        }
        self.loc_lock = Some(lock);
        self.loc_due = Some(Instant::now() + std::time::Duration::from_millis(250));
        self.location_listen();
    }
}

impl App {
    /// The current window's monitor: its work area and whole area.
    pub(super) fn monitor_rects(&self) -> Option<(Rect, Rect)> {
        monitor_rects_of(self.view()?)
    }

    /// Applies an iTerm2 window style to the current window. The Window Style menu makes
    /// the edge styles span the whole edge (100 percent), as iTerm2's menu does.
    pub(super) fn apply_window_style(&mut self, style: i64, from_menu: bool) {
        use crate::frames::{self, Input};
        let Some((work, screen)) = self.monitor_rects() else {
            return self.banners.set("window", "Could not read this window's monitor.");
        };
        let profile = self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).and_then(|p| self.store.get(&p.profile)).unwrap_or_else(|| self.store.default_profile()).clone();
        // `measurements(profile:)`: an eligible type's explicit percentages, else cells.
        let percents = {
            let (w, h) = frames::profile_percents(&profile);
            frames::percents(style, w, h)
        };
        let mut percent = (percents.0.unwrap_or(-1.0), percents.1.unwrap_or(-1.0));
        let s = frames::unthemed(style);
        if from_menu {
            match s {
                frames::TOP_PERCENT | frames::BOTTOM_PERCENT => percent.0 = 100.0,
                frames::LEFT_PERCENT | frames::RIGHT_PERCENT => percent.1 = 100.0,
                _ => {}
            }
        }
        let had_focus = self.focused;
        let Some(g) = self.gpu.as_ref() else { return };
        let (outer, inner) = (g.window.outer_size(), g.window.inner_size());
        let pos = g.window.outer_position().unwrap_or_default();
        let browser = self.is_browser_profile(&profile);
        let (cw, ch) = if browser { (self.scale(), self.scale()) } else { self.cell() };
        let area = self.content_area();
        let (side, vert) = self.margins();
        let chrome = (2.0 * side + self.scroll_room(), inner.height as f32 - area.h + 2.0 * vert);
        let input = Input {
            style: s,
            percent,
            // A percentage is whole cells of that share of the work area (`WSH:223-233`).
            cells: if browser {
                crate::browser::window_cells(profile.int("Width in Points"), profile.int("Height in Points"))
            } else {
                (
                    percents.0.map_or(profile.int("Columns").clamp(1, 1000) as u16, |p| frames::percent_cells(p, cw, work.w)),
                    percents.1.map_or(profile.int("Rows").clamp(1, 1000) as u16, |p| frames::percent_cells(p, ch, work.h)),
                )
            },
            cell: (cw, ch),
            chrome,
            initial: Rect { x: pos.x as f32, y: pos.y as f32, w: outer.width as f32, h: outer.height as f32 },
            work,
            screen,
        };
        let f = frames::frame(&input);
        let w = &g.window;
        // Entering or leaving full screen runs the Use Transparency state machine (`PTWS:587-600`).
        if f.fullscreen != crate::platform::window::is_full_screen(w) {
            self.win_transparency.before_fullscreen_toggle(crate::platform::window::is_full_screen(w), self.globals.bool(crate::transparency::DISABLE_FULLSCREEN_KEY));
        }
        if f.fullscreen {
            crate::platform::window::set_full_screen(w, true, self.full_screen_native(s), w.current_monitor());
        } else {
            crate::platform::window::set_full_screen(w, false, false, None);
            w.set_decorations(f.decorations);
            w.set_maximized(f.maximized);
            if !f.maximized && !matches!(s, frames::NORMAL | frames::NO_TITLE_BAR | frames::ACCESSORY) {
                // The frame is the outer frame; the inner size leaves the borders out.
                let (dw, dh) = if f.decorations { (outer.width.saturating_sub(inner.width), outer.height.saturating_sub(inner.height)) } else { (0, 0) };
                w.set_outer_position(PhysicalPosition::new(f.rect.x.round() as i32, f.rect.y.round() as i32));
                let _ = crate::platform::caption::request_inner_size(w, PhysicalSize::new((f.rect.w as u32).saturating_sub(dw).max(1), (f.rect.h as u32).saturating_sub(dh).max(1)));
            }
        }
        // Accessory (iTerm2's floating panel) stays above other windows without a taskbar
        // button; leaving it gives both back. A hotkey window keeps its own.
        if self.hotkey.is_none() && (s == frames::ACCESSORY) != (self.win_style == frames::ACCESSORY) {
            let accessory = s == frames::ACCESSORY;
            w.set_window_level(if accessory { winit::window::WindowLevel::AlwaysOnTop } else { winit::window::WindowLevel::Normal });
            crate::platform::window_style::set_skip_taskbar(w, accessory);
        }
        self.win_style = s;
        // A window the person was typing in stays the key window when its title bar goes or comes.
        if let Some(g) = self.gpu.as_ref()
            && frames::refocus_after_style(had_focus, g.window.has_focus())
        {
            g.window.focus_window();
        }
        // The style may enter or leave full screen: the border follows at once.
        self.apply_border();
        self.redraw();
    }
}

const SAVED_FRAMES: &str = "SavedWindowFrames";

fn to_rect(t: (f64, f64, f64, f64)) -> Rect {
    Rect { x: t.0 as f32, y: t.1 as f32, w: t.2 as f32, h: t.3 as f32 }
}

impl App {
    pub(super) fn outer_rect(g: &Gpu) -> Rect {
        let p = g.window.outer_position().unwrap_or_default();
        let s = g.window.outer_size();
        Rect { x: p.x as f32, y: p.y as f32, w: s.width as f32, h: s.height as f32 }
    }

    /// Where a new window goes: New window placement, the profile's saved slot, and its
    /// Screen setting.
    /// Takes the window's profile slot (its frame is kept there when it closes).
    pub(super) fn claim_slot(&mut self) -> (String, u32) {
        let guid = self.tabs.first().and_then(|t| self.panes.get(&t.focused())).map(|p| self.store.shared_guid(&p.profile)).unwrap_or_else(|| self.store.default_guid.clone());
        let slot = self.slots.take(&guid);
        self.win_slot = Some((guid.clone(), slot));
        (guid, slot)
    }

    pub(super) fn place_window(&mut self) {
        use crate::placement::{self, Rect as R};
        let (guid, slot) = self.claim_slot();
        let mut monitors: Vec<R> = placement::primary_first(super::requests_ui::work_areas().into_iter().map(to_rect).collect());
        let Some(g) = self.gpu.as_ref() else { return };
        // Where the OS lists no work areas (Unix), the window's own monitors stand in.
        if monitors.is_empty() {
            monitors = placement::primary_first(g.window.available_monitors().map(|m| R { x: m.position().x as f32, y: m.position().y as f32, w: m.size().width as f32, h: m.size().height as f32 }).collect());
        }
        let current = Self::outer_rect(g);
        let others: Vec<R> = self.windows.parked().filter_map(|(_, s)| s.gpu.as_ref().map(Self::outer_rect)).collect();
        let inside = |r: &R, x: f32, y: f32| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        let window_monitor = monitors.iter().position(|m| inside(m, current.x + current.w / 2.0, current.y + current.h / 2.0)).unwrap_or(0);
        // Without the pointer's position, "Screen with Cursor" uses the window's monitor.
        let cursor_monitor = match crate::platform::window::cursor_pos() {
            Some(pt) => monitors.iter().position(|m| inside(m, pt.0 as f32, pt.1 as f32)).unwrap_or(window_monitor),
            None => window_monitor,
        };
        let profile = self.store.get(&guid).unwrap_or_else(|| self.store.default_profile());
        let pref = profile.get("Screen").and_then(|v| v.as_integer()).unwrap_or(-1);
        let work = placement::screen_for(pref, &monitors, window_monitor, cursor_monitor);
        self.win_anchor = placement::anchor(pref, monitors.len(), cursor_monitor);
        let saved = self.globals.table(SAVED_FRAMES).get(&placement::slot_key(&guid, slot)).and_then(|v| v.as_array()).and_then(|a| {
            let n: Vec<f32> = a.iter().filter_map(|x| x.as_float().or_else(|| x.as_integer().map(|i| i as f64))).map(|f| f as f32).collect();
            (n.len() == 4).then(|| R { x: n[0], y: n[1], w: n[2], h: n[3] })
        });
        let policy = self.globals.get("WindowPlacement").and_then(|v| v.as_integer()).unwrap_or(placement::POSITION);
        let count = self.registry.order().len();
        let target = placement::place(policy, saved, count, work, &others, current, &monitors).or_else(|| {
            // A Screen preference moves even a window Windows placed.
            (pref != -1).then(|| placement::move_to(current, monitors.get(window_monitor).copied().unwrap_or(work), work))
        });
        let Some(r) = target else { return };
        // Never exactly on top of a window that is already open (the parent of a tmux window).
        let r = placement::clear_of_siblings(r, &others, 22.0 * g.window.scale_factor() as f32, &monitors);
        let w = &g.window;
        w.set_outer_position(PhysicalPosition::new(r.x.round() as i32, r.y.round() as i32));
        if (r.w, r.h) != (current.w, current.h) {
            let (outer, inner) = (w.outer_size(), w.inner_size());
            let (dw, dh) = (outer.width.saturating_sub(inner.width), outer.height.saturating_sub(inner.height));
            let _ = crate::platform::caption::request_inner_size(w, PhysicalSize::new((r.w as u32).saturating_sub(dw).max(1), (r.h as u32).saturating_sub(dh).max(1)));
        }
    }

    /// The anchor of a window `place_window` did not place (hotkey, arrangement, torn-off): the
    /// monitor its profile's Screen names.
    pub(super) fn anchor_from_profile(&mut self, guid: Option<&str>) {
        use crate::placement::{self, Rect as R};
        let monitors: Vec<R> = placement::primary_first(super::requests_ui::work_areas().into_iter().map(to_rect).collect());
        let Some(g) = self.gpu.as_ref() else { return };
        let current = Self::outer_rect(g);
        let inside = |r: &R, x: f32, y: f32| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
        let window_monitor = monitors.iter().position(|m| inside(m, current.x + current.w / 2.0, current.y + current.h / 2.0)).unwrap_or(0);
        let cursor_monitor = match crate::platform::window::cursor_pos() {
            Some(pt) => monitors.iter().position(|m| inside(m, pt.0 as f32, pt.1 as f32)).unwrap_or(window_monitor),
            None => window_monitor,
        };
        let pref = guid.and_then(|g| self.store.get(g)).unwrap_or_else(|| self.store.default_profile()).get("Screen").and_then(|v| v.as_integer()).unwrap_or(-1);
        self.win_anchor = placement::anchor(pref, monitors.len(), cursor_monitor);
    }

    /// After a display change (`applicationDidChangeScreenParameters`, `AD:954-961`): every
    /// window refits by its style (`canonicalizeWindowFrame`, `PT:5126-5215`), then, with
    /// `ChaseAnchoredScreen`, an anchored window on another monitor goes back to its anchor.
    pub(super) fn refit_all_windows(&mut self) {
        use crate::frames::{self, Refit};
        use crate::placement::{self, Rect as R};
        let back = self.current_window();
        let ids: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_id_of_key(k)).collect();
        for id in ids {
            if !self.enter(id) {
                continue;
            }
            let Some(g) = self.gpu.as_ref() else { continue };
            if g.window.is_minimized() == Some(true) {
                continue;
            }
            if let Some(h) = self.hotkey.as_ref() {
                // A hotkey window is framed by its own style on its profile's screen.
                let guid = h.guid.clone();
                let moved = self.move_to_preferred_screen(&guid);
                // Staying on its screen, its screen may still have changed size.
                let style = self.win_style;
                if placement::reframe_hotkey(style, moved) {
                    self.reframe_hotkey_window(style);
                }
            } else {
                match frames::refit(self.win_style) {
                    Refit::Keep => {}
                    Refit::Recenter => {
                        if let Some((work, _)) = self.monitor_rects() {
                            let w = g.window.clone();
                            let r = frames::recenter(Self::outer_rect(g), work);
                            super::chrome_ui::set_outer_frame(&w, r);
                        }
                    }
                    Refit::Fit => {
                        let style = self.win_style;
                        self.apply_window_style(style, false);
                    }
                }
            }
            // The frame the old screens held no longer exists.
            self.zoom_restore = None;
            if self.globals.bool("ChaseAnchoredScreen") {
                let monitors: Vec<R> = placement::primary_first(super::requests_ui::work_areas().into_iter().map(to_rect).collect());
                if let Some(g) = self.gpu.as_ref() {
                    let outer = Self::outer_rect(g);
                    let inside = |r: &R, x: f32, y: f32| x >= r.x && x < r.x + r.w && y >= r.y && y < r.y + r.h;
                    let at = monitors.iter().position(|m| inside(m, outer.x + outer.w / 2.0, outer.y + outer.h / 2.0)).unwrap_or(0);
                    if let (Some(i), Some(from)) = (placement::chase(self.win_anchor, monitors.len(), at), monitors.get(at).copied()) {
                        let chased = placement::chase_frame(self.win_style, outer, from, monitors[i]);
                        let w = g.window.clone();
                        // A maximized window is not moved by position: restore it first, and
                        // maximize it again on the new monitor unless its style frames it.
                        let (restore, remaximize) = placement::chase_maximize(chased.refit, w.is_maximized());
                        if restore {
                            w.set_maximized(false);
                        }
                        w.set_outer_position(PhysicalPosition::new(chased.frame.x.round() as i32, chased.frame.y.round() as i32));
                        if remaximize {
                            w.set_maximized(true);
                        }
                        // The move canonicalizes again (`PT:5128`): the style frames it on the new screen.
                        if chased.refit {
                            let style = self.win_style;
                            self.apply_window_style(style, false);
                        }
                    }
                }
            }
        }
        if let Some(b) = back {
            self.enter(b);
        }
    }

    /// Keeps the current window's frame for its profile slot (when it closes, or at quit).
    pub(super) fn save_window_frame(&mut self) {
        let Some((guid, slot)) = self.win_slot.take() else { return };
        self.slots.give(&guid, slot);
        let Some(g) = self.gpu.as_ref() else { return };
        if g.window.is_minimized() == Some(true) || crate::platform::window::is_full_screen(&g.window) || g.window.is_maximized() {
            return;
        }
        let r = Self::outer_rect(g);
        let mut t = self.globals.table(SAVED_FRAMES);
        t.insert(crate::placement::slot_key(&guid, slot), toml::Value::Array([r.x, r.y, r.w, r.h].iter().map(|v| toml::Value::Float(*v as f64)).collect()));
        self.globals.set(SAVED_FRAMES, toml::Value::Table(t));
        self.save_globals();
    }

    /// Quit: every window keeps its frame.
    pub(super) fn save_all_window_frames(&mut self) {
        let ids: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_of_key(k)).collect();
        for id in ids {
            if self.enter(id) {
                self.save_window_frame();
            }
        }
    }
}

/// What Edit Window Title or Edit Tab Title names.
pub(super) enum TitleEdit {
    Window(WindowId),
    Tab(WindowId, u64),
}

/// What a confirmed title window does.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum TitleStep {
    /// Set the window's title.
    Window,
    /// Set the title of the tab at this index of the window.
    Tab(usize),
    /// Its window or tab closed while the window was open: nothing changes.
    Skip,
}

/// The index of the tab with id `tab` among the window's tabs `open` (their ids, in order).
pub(super) fn title_edit_tab(open: &[u64], tab: u64) -> Option<usize> {
    open.iter().position(|&t| t == tab)
}

/// What confirming `edit` does: `entered` says whether its window still exists, `open` is that
/// window's tabs now. A tab is found by its id (`PT renameTabContextualMenuAction:` checks the
/// clicked tab is still in the window); the current tab is never a stand-in for it.
pub(super) fn title_step(edit: &TitleEdit, entered: bool, open: &[u64]) -> TitleStep {
    match edit {
        _ if !entered => TitleStep::Skip,
        TitleEdit::Window(_) => TitleStep::Window,
        TitleEdit::Tab(_, tab) => title_edit_tab(open, *tab).map_or(TitleStep::Skip, TitleStep::Tab),
    }
}

impl App {
    /// The window settings a profile applies when its window opens: Hide After Opening and
    /// Lock Window Size Automatically.
    pub(super) fn apply_window_profile(&mut self, guid: Option<&str>) {
        let p = guid.and_then(|g| self.store.get(g)).unwrap_or_else(|| self.store.default_profile()).clone();
        if p.bool("Lock Window Size Automatically") {
            self.win_locks.size = true;
            self.win_locks.layout = false;
        }
        self.apply_resizable();
        if let Some(g) = self.gpu.as_ref().filter(|_| p.bool("Hide After Opening")) {
            g.minimize_window(true);
        }
    }

    /// False (with a beep) when Lock Layout forbids the change.
    pub(super) fn layout_allowed(&self, op: crate::winmodel::LayoutOp) -> bool {
        if !self.layout_allowed_quiet(op) {
            crate::platform::clock::beep();
            return false;
        }
        true
    }

    /// False, without a beep, when Lock Layout forbids the change (a tab drag that never
    /// begins, `PT:7610-7616`).
    pub(super) fn layout_allowed_quiet(&self, op: crate::winmodel::LayoutOp) -> bool {
        !self.win_locks.forbids(op)
    }

    pub(super) fn toggle_lock(&mut self, layout: bool) {
        if layout {
            self.win_locks.toggle_layout();
        } else {
            self.win_locks.toggle_size();
        }
        self.apply_resizable();
    }

    /// Window > Resize Window: one cell narrower, wider, shorter, or taller.
    pub(super) fn resize_window_by_cell(&mut self, r: crate::winmodel::Resize) {
        if self.win_locks.size {
            return;
        }
        let cell = self.focused_cell();
        let Some(g) = &self.gpu else { return };
        let inner = g.window.inner_size();
        let (w, h) = crate::winmodel::step_size((inner.width, inner.height), cell, r);
        let _ = crate::platform::caption::request_inner_size(&g.window, PhysicalSize::new(w, h));
    }

    /// Edit Window Title and Edit Tab Title: a one-line window; an empty title clears it. Edit
    /// Tab Title names the current tab.
    pub(super) fn open_title_prompt(&mut self, event_loop: &ActiveEventLoop, tab: bool) {
        let named = if tab {
            let Some(t) = self.tabs.get(self.active) else { return };
            Some(t.id)
        } else {
            None
        };
        self.open_title_prompt_for(event_loop, named);
    }

    /// The title window for the tab `tab` (its id) or, with None, for the window. The tab is
    /// named by id: a tab that closes while the window is open is skipped when it is confirmed
    /// (`title_step`), never replaced by the current one. One already open is brought forward.
    pub(super) fn open_title_prompt_for(&mut self, event_loop: &ActiveEventLoop, tab: Option<u64>) {
        if let Some((w, _)) = &self.title_prompt {
            return w.focus();
        }
        let Some(win) = self.current_window() else { return };
        let (label, target, now) = match tab {
            Some(id) => {
                let Some(t) = self.tabs.iter().find(|t| t.id == id) else { return };
                (crate::wintitle::TAB_TITLE_HELP, TitleEdit::Tab(win, t.id), t.title.clone().unwrap_or_default())
            }
            None => (crate::wintitle::WINDOW_TITLE_HELP, TitleEdit::Window(win), self.win_title.clone().unwrap_or_default()),
        };
        let Some(g) = self.gpu.as_ref() else { return };
        let title = if tab.is_some() { crate::wintitle::SET_TAB_TITLE } else { crate::wintitle::SET_WINDOW_TITLE };
        match crate::prompt_ui::PromptWindow::open(event_loop, &g.shared(), title, label, &now) {
            Ok(w) => self.title_prompt = Some((w, target)),
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// Edit Tab Title's text for a tab of the current window (None clears it): a tmux tab's
    /// names its tmux window. A tab that is gone is skipped.
    pub(super) fn apply_tab_title(&mut self, tab: u64, text: Option<String>) {
        let open: Vec<u64> = self.tabs.iter().map(|t| t.id).collect();
        let Some(at) = title_edit_tab(&open, tab) else { return };
        let first = self.tabs[at].focused();
        let renamed = match text.as_deref() {
            Some(name) => self.tmux_rename(first, name),
            None => false,
        };
        if !renamed {
            self.tabs[at].title = text;
        }
        super::tab::note_changed(first);
    }

    /// Events for the title window. False when `window` is not it.
    pub(super) fn title_prompt_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        use crate::prompt_ui::PromptResult;
        let Some((w, _)) = self.title_prompt.as_mut() else { return false };
        if w.id() != window {
            return false;
        }
        match event {
            WindowEvent::CloseRequested => self.title_prompt = None,
            WindowEvent::RedrawRequested => match w.redraw() {
                PromptResult::Open | PromptResult::Extra(_) => {}
                PromptResult::Cancel => self.title_prompt = None,
                PromptResult::Ok(text) => {
                    let Some((_, target)) = self.title_prompt.take() else { return true };
                    let text = Some(text.trim().to_string()).filter(|t| !t.is_empty());
                    // The window and the tab are looked up again now, by the ids the window
                    // was opened with: what closed meanwhile is skipped.
                    let id = match target {
                        TitleEdit::Window(id) | TitleEdit::Tab(id, _) => id,
                    };
                    let entered = self.enter(id);
                    let open: Vec<u64> = if entered { self.tabs.iter().map(|t| t.id).collect() } else { Vec::new() };
                    match title_step(&target, entered, &open) {
                        TitleStep::Window => self.win_title = text,
                        TitleStep::Tab(_) => {
                            if let TitleEdit::Tab(_, tab) = target {
                                self.apply_tab_title(tab, text);
                            }
                        }
                        TitleStep::Skip => {}
                    }
                    self.redraw();
                }
            },
            other => {
                w.event(other);
            }
        }
        true
    }
}

impl App {
    /// Window > Arrange Windows > Arrange Windows Horizontally, on the current window's
    /// monitor.
    pub(super) fn arrange_windows_horizontally(&mut self) {
        let Some((work, _)) = self.arrange_monitor() else { return };
        let ids: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_of_key(k)).collect();
        let mut frames = Vec::new();
        for id in &ids {
            if self.enter(*id) {
                // Only this monitor's windows that are showing (iTerm2 arranges per screen).
                let here = self.arrange_monitor().is_some_and(|(w, _)| w == work);
                if let Some(g) = self.gpu.as_ref().filter(|g| here && g.window.is_minimized() != Some(true)) {
                    frames.push((*id, Self::outer_rect(g)));
                }
            }
        }
        let placed = crate::placement::arrange_horizontally(work, &frames.iter().map(|f| f.1).collect::<Vec<_>>());
        for ((id, _), r) in frames.iter().zip(placed) {
            if self.enter(*id) {
                self.place_outer(r);
            }
        }
    }

    /// Moves the current window's outer frame to `r` (pixels).
    fn place_outer(&self, r: Rect) {
        let Some(g) = &self.gpu else { return };
        let (outer, inner) = (g.window.outer_size(), g.window.inner_size());
        let (dw, dh) = (outer.width.saturating_sub(inner.width), outer.height.saturating_sub(inner.height));
        g.window.set_outer_position(PhysicalPosition::new(r.x as i32, r.y as i32));
        let _ = crate::platform::caption::request_inner_size(&g.window, PhysicalSize::new((r.w as u32).saturating_sub(dw).max(1), (r.h as u32).saturating_sub(dh).max(1)));
    }

    /// The current window's monitor for the arrange commands, which also work where the
    /// platform gives no work area (Linux).
    fn arrange_monitor(&self) -> Option<(Rect, Rect)> {
        monitor_rects_for(&self.gpu.as_ref()?.window)
    }

    /// Whether Cascade Windows may move the window (`canCascade`), on the monitor with `work`.
    fn cascade_ok(g: &Gpu, work: Rect, style: i64, hotkey: bool, size_locked: bool, loc_locked: bool) -> bool {
        let here = monitor_rects_for(&g.window).is_some_and(|(w, _)| w == work);
        here && !g.window.is_maximized() && cascadable(style, crate::platform::window::is_full_screen(&g.window), hotkey, size_locked, loc_locked, g.window.is_minimized() == Some(true))
    }

    /// How many windows on the current window's monitor Cascade Windows would move.
    pub(super) fn cascadable_windows(&self) -> usize {
        if cascade_refusal(crate::platform::window_place::session()).is_some() {
            return 0;
        }
        let Some((work, _)) = self.arrange_monitor() else { return 0 };
        let current = self.gpu.iter().filter(|g| Self::cascade_ok(g, work, self.win_style, self.hotkey.is_some(), self.win_locks.size, self.loc_lock.is_some())).count();
        current + self.windows.parked().filter(|(_, s)| s.gpu.as_ref().is_some_and(|g| Self::cascade_ok(g, work, s.win_style, s.hotkey.is_some(), s.win_locks.size, s.loc_lock.is_some()))).count()
    }

    /// Window > Arrange Windows > Cascade Windows: the windows on the current window's monitor
    /// that may move take the front one's size and step down and right from the work area's top
    /// left, the current window last (in front). The current window stays current.
    pub(super) fn cascade_windows(&mut self) {
        // Wayland moves no window a program places: the windows would only change size.
        if let Some(why) = cascade_refusal(crate::platform::window_place::session()) {
            crate::rlog!("{}", why);
            return self.banners.set("window", why);
        }
        let Some((work, _)) = self.arrange_monitor() else { return };
        let front = self.current_window();
        let mut ids: Vec<WindowId> = self.registry.order().into_iter().filter_map(|k| self.window_of_key(k)).collect();
        if let Some(f) = front
            && let Some(at) = ids.iter().position(|i| *i == f)
        {
            let f = ids.remove(at);
            ids.push(f);
        }
        let mut frames = Vec::new();
        let mut scale = 1.0;
        for id in ids {
            if !self.enter(id) {
                continue;
            }
            let hotkey = self.hotkey.is_some();
            if let Some(g) = self.gpu.as_ref().filter(|g| Self::cascade_ok(g, work, self.win_style, hotkey, self.win_locks.size, self.loc_lock.is_some())) {
                scale = g.window.scale_factor() as f32;
                frames.push((id, Self::outer_rect(g)));
            }
        }
        if frames.len() >= 2 {
            // iTerm2's 28 point step, in this screen's pixels.
            let step = 28.0 * scale;
            let placed = crate::placement::cascade(work, &frames.iter().map(|f| f.1).collect::<Vec<_>>(), (step, step));
            for ((id, _), r) in frames.iter().zip(placed) {
                if self.enter(*id) {
                    self.place_outer(r);
                }
                // Each goes on top of the last, so the front window ends up in front.
                self.order_front(*id);
            }
        }
        if let Some(f) = front {
            self.order_front(f);
        }
    }
}

impl App {
    /// A window's tabs and the index of its selected tab, current or parked.
    pub(super) fn window_tabs(&self, k: u64) -> Option<(&[Tab], usize)> {
        if self.windows.current() == Some(k) {
            return Some((&self.tabs, self.active));
        }
        self.windows.parked().find(|(kk, _)| **kk == k).map(|(_, s)| (&s.tabs[..], s.active))
    }

    /// Every window's tabs, by window number: (window number, tab index, the tab's panes).
    pub(super) fn all_tab_panes(&self) -> Vec<(usize, usize, Vec<PaneId>)> {
        let mut out = Vec::new();
        for k in self.registry.order() {
            let n = self.registry.number(k).unwrap_or(0);
            let tabs: Vec<Vec<PaneId>> = if self.windows.current() == Some(k) {
                self.tabs.iter().map(|t| t.layout.panes()).collect()
            } else {
                self.windows.parked().find(|(kk, _)| **kk == k).map(|(_, s)| s.tabs.iter().map(|t| t.layout.panes()).collect()).unwrap_or_default()
            };
            out.extend(tabs.into_iter().enumerate().map(|(i, p)| (n, i, p)));
        }
        out
    }
}

/// The work area and the whole of the monitor a window is on (the nearest one), in pixels.
pub(super) fn monitor_rects_of(hwnd: isize) -> Option<(Rect, Rect)> {
    crate::platform::window::monitor_rects(hwnd)
}

/// A window's monitor: the platform's work area, or where it cannot say (Linux) the whole
/// monitor as the toolkit reports it.
pub(super) fn monitor_rects_for(window: &Window) -> Option<(Rect, Rect)> {
    if let Some(r) = crate::platform::window::view_of(window).and_then(monitor_rects_of) {
        return Some(r);
    }
    let m = window.current_monitor()?;
    let (p, z) = (m.position(), m.size());
    let r = Rect { x: p.x as f32, y: p.y as f32, w: z.width as f32, h: z.height as f32 };
    // X11 publishes the desktop's work area (panels and docks left out); it spans every monitor.
    let work = crate::platform::display::desktop_work_area().map(|(x, y, w, h)| Rect { x: x as f32, y: y as f32, w: w as f32, h: h as f32 });
    Some((clip_to_work(r, work), r))
}

/// A monitor's rectangle within the desktop's work area, when there is one that overlaps it.
fn clip_to_work(monitor: Rect, work: Option<Rect>) -> Rect {
    let Some(w) = work else { return monitor };
    let (x0, y0) = (monitor.x.max(w.x), monitor.y.max(w.y));
    let (x1, y1) = ((monitor.x + monitor.w).min(w.x + w.w), (monitor.y + monitor.h).min(w.y + w.h));
    if x1 <= x0 || y1 <= y0 {
        return monitor;
    }
    Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
}

pub const CASCADE_WAYLAND_REFUSAL: &str = "Cascade Windows is not available on Linux under Wayland yet: Wayland does not let a program place its windows.";

/// Whether Cascade Windows is enabled: with two windows to cascade, and always where it is refused
/// (`session`), so the click shows why. `cascadable` is asked only when it can matter.
pub(super) fn cascade_item_enabled(session: crate::lock_location::Session, cascadable: impl FnOnce() -> usize) -> bool {
    cascade_refusal(session).is_some() || cascadable() > 1
}

/// Why Cascade Windows cannot work here, or None when it can.
fn cascade_refusal(session: crate::lock_location::Session) -> Option<&'static str> {
    matches!(session, crate::lock_location::Session::Wayland).then_some(CASCADE_WAYLAND_REFUSAL)
}

/// Whether Cascade Windows may move a window. Full screen, hotkey, minimized, size and location locked
/// windows stay put, and so do the styles that frame themselves from the screen (maximized,
/// centered, edge-attached), which would be repositioned anyway (iTerm2 `canCascade`).
fn cascadable(style: i64, full_screen: bool, hotkey: bool, size_locked: bool, location_locked: bool, minimized: bool) -> bool {
    use crate::frames as f;
    !(full_screen || hotkey || size_locked || location_locked || minimized) && matches!(f::unthemed(style), f::NORMAL | f::NO_TITLE_BAR | f::ACCESSORY)
}

/// A merge's split of a window's tabs: the ones that move, the ones `stays` keeps, and the
/// index among the kept ones of the window's active tab (None when it moved).
fn split_for_merge(tabs: Vec<Tab>, active: usize, stays: impl Fn(&Tab) -> bool) -> (Vec<Tab>, Vec<Tab>, Option<usize>) {
    let (mut moved, mut kept, mut now) = (Vec::new(), Vec::new(), None);
    for (i, t) in tabs.into_iter().enumerate() {
        if stays(&t) {
            if i == active {
                now = Some(kept.len());
            }
            kept.push(t);
        } else {
            moved.push(t);
        }
    }
    (moved, kept, now)
}

fn side_bar_width_changed(seen: &mut Option<f32>, stored: f32) -> bool {
    seen.replace(stored) != Some(stored)
}

/// The width is kept as given (layout clamps what is drawn). A window with a side bar is
/// marked to be laid out again.
fn take_side_bar_width(width: f32, side: bool, preferred: &mut f32, laid_out: &mut Option<crate::statusbar_layout::Room>) {
    *preferred = width;
    if side {
        *laid_out = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascade_says_why_under_wayland_and_keeps_to_the_x11_work_area() {
        use crate::lock_location::Session;
        assert_eq!(cascade_refusal(Session::Wayland), Some(CASCADE_WAYLAND_REFUSAL));
        // M9: the same form as Lock Location's Wayland refusal (`lock_location::WAYLAND_REFUSAL`).
        assert_eq!(CASCADE_WAYLAND_REFUSAL.replacen("Cascade Windows", "Lock Location", 1), crate::lock_location::WAYLAND_REFUSAL);
        // M3: the item stays enabled under Wayland, so its click reaches the refusal.
        assert!(cascade_item_enabled(Session::Wayland, || 0));
        assert!(!cascade_item_enabled(Session::Places, || 1));
        assert!(cascade_item_enabled(Session::Places, || 2));
        assert_eq!(cascade_refusal(Session::Places), None);
        let monitor = Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 };
        // A top panel of 32 px across two monitors side by side.
        let work = Rect { x: 0.0, y: 32.0, w: 3840.0, h: 1048.0 };
        assert_eq!(clip_to_work(monitor, Some(work)), Rect { x: 0.0, y: 32.0, w: 1920.0, h: 1048.0 });
        assert_eq!(clip_to_work(monitor, None), monitor);
        let elsewhere = Rect { x: 5000.0, y: 0.0, w: 100.0, h: 100.0 };
        assert_eq!(clip_to_work(monitor, Some(elsewhere)), monitor, "no overlap: the whole monitor");
    }

    #[test]
    fn cascade_skips_fullscreen_locked_hotkey_and_edge_windows() {
        use crate::frames as f;
        let ok = |style, full, hotkey, locked, loc, minimized| cascadable(style, full, hotkey, locked, loc, minimized);
        for style in [f::NORMAL, f::NO_TITLE_BAR, f::COMPACT, f::ACCESSORY] {
            assert!(ok(style, false, false, false, false, false), "{style}");
        }
        assert!(!ok(f::NORMAL, true, false, false, false, false));
        assert!(!ok(f::NORMAL, false, true, false, false, false));
        assert!(!ok(f::NORMAL, false, false, true, false, false));
        assert!(!ok(f::NORMAL, false, false, false, true, false));
        assert!(!ok(f::NORMAL, false, false, false, false, true));
        for style in [f::CENTERED, f::COMPACT_CENTERED, f::CENTERED_NO_TITLE_BAR, f::MAXIMIZED, f::COMPACT_MAXIMIZED, f::TOP_PERCENT, f::BOTTOM_PERCENT, f::LEFT_PERCENT, f::RIGHT_PERCENT, f::TOP_CELLS, f::BOTTOM_CELLS, f::LEFT_CELLS, f::RIGHT_CELLS, f::FULL_SCREEN, f::LION_FULL_SCREEN] {
            assert!(!ok(style, false, false, false, false, false), "{style}");
        }
    }

    #[test]
    fn window_arm_is_per_window() {
        // Window 1 arms; entering window 2 swaps its slot in, and its own arm is off.
        assert_eq!(armed_windows(Some((1, true)), &[(2, false)]), vec![1]);
        assert_eq!(armed_windows(Some((2, false)), &[(1, true)]), vec![1]);
        // Entering window 1 again brings its arm back; the menu check reads the current slot.
        assert_eq!(armed_windows(Some((1, true)), &[(2, false)]), vec![1]);
        assert_eq!(armed_windows(Some((2, true)), &[(1, true), (3, false)]), vec![2, 1]);
        assert_eq!(armed_windows(None, &[(1, false)]), Vec::<u64>::new());
        // A new window starts unarmed.
        assert!(!WinSlot::new_empty().status_armed);
    }

    fn tab(id: u64, pane: PaneId) -> Tab {
        Tab::new(id, Layout::new(pane), pane)
    }

    /// f74abc16e: Rename Tab opens the title window for the clicked tab, and confirming it renames
    /// that tab by id. When the tab (or its window) closed while the window was open, nothing is
    /// renamed: the current tab, or whichever tab now sits at the old index, is never a stand-in.
    #[test]
    fn rename_tab_skips_a_closed_tab() {
        let window = WindowId::from(7);
        // The tab menu picks "rename-tab" for tab 2 of [1, 2, 3]; the dialog is opened for it.
        let (action, target) = crate::tab_menu::parse("tab-menu:rename-tab:2").unwrap();
        assert_eq!(action, "rename-tab");
        let edit = TitleEdit::Tab(window, target.parse().unwrap());
        // The tabs as the confirm sees them, with their titles; the current tab is tab 3.
        let confirm = |ids: &[u64], titles: &mut Vec<(u64, Option<String>)>, entered: bool, text: &str| {
            if let TitleStep::Tab(i) = title_step(&edit, entered, ids) {
                titles[i].1 = Some(text.to_string());
            }
        };
        // Still there: tab 2 is renamed.
        let mut titles = vec![(1, None), (2, None), (3, None)];
        confirm(&[1, 2, 3], &mut titles, true, "build");
        assert_eq!(titles, vec![(1, None), (2, Some("build".into())), (3, None)]);
        // Tab 2 closed: tab 3 (now at index 1, and the current tab) keeps its title.
        let mut titles = vec![(1, None), (3, None)];
        confirm(&[1, 3], &mut titles, true, "build");
        assert_eq!(titles, vec![(1, None), (3, None)]);
        // Its window closed: nothing, even though a tab with the id may exist.
        let mut titles = vec![(1, None), (2, None)];
        confirm(&[1, 2], &mut titles, false, "build");
        assert_eq!(titles, vec![(1, None), (2, None)]);
        // The window's own title edit needs only its window.
        assert_eq!(title_step(&TitleEdit::Window(window), true, &[]), TitleStep::Window);
        assert_eq!(title_step(&TitleEdit::Window(window), false, &[]), TitleStep::Skip);
        // The real paths: the menu's pick names the tab by id, the dialog keeps that id, and the
        // confirm looks it up again (never `self.active`).
        let menu = include_str!("tab_groups_ui.rs");
        let pick = &menu[menu.find("\"rename-tab\" =>").unwrap()..];
        let pick = &pick[..pick.find("\"new-tab\" =>").unwrap()];
        assert!(pick.contains("open_title_prompt_for(event_loop, Some(tab))"), "{pick}");
        let src = include_str!("windows_ui.rs").split("#[cfg(test)]").next().unwrap();
        let confirm_fn = &src[src.find("fn title_prompt_event(").unwrap()..];
        let confirm_fn = &confirm_fn[..confirm_fn.find("\n    }\n").unwrap()];
        assert!(confirm_fn.contains("title_step(&target, entered, &open)") && !confirm_fn.contains("self.active"));
        let apply = &src[src.find("fn apply_tab_title(").unwrap()..];
        assert!(apply[..apply.find("\n    }\n").unwrap()].contains("title_edit_tab(&open, tab)"));
    }

    #[test]
    fn a_merge_leaves_loaded_recordings_behind() {
        // Tabs 1 and 3 hold loaded recordings (panes 10 and 30) and stay; the active tab 2
        // moves, so the window's active tab becomes its first kept one.
        let stays = |t: &Tab| t.layout.panes().iter().any(|p| *p == 10 || *p == 30);
        let (moved, kept, active) = split_for_merge(vec![tab(1, 10), tab(2, 20), tab(3, 30)], 1, stays);
        assert_eq!(moved.iter().map(|t| t.id).collect::<Vec<_>>(), vec![2]);
        assert_eq!(kept.iter().map(|t| t.id).collect::<Vec<_>>(), vec![1, 3]);
        assert_eq!(active, None, "the active tab moved");
        let (_, kept, active) = split_for_merge(vec![tab(1, 10), tab(2, 20), tab(3, 30)], 2, stays);
        assert_eq!((kept.len(), active), (2, Some(1)), "tab 3 stays active, now at index 1");
    }

    #[test]
    fn move_session_to_tab_and_window_share_detach_helper_and_invalidate_scene() {
        let src = include_str!("windows_ui.rs").split("#[cfg(test)]").next().unwrap();
        let to_win = &src[src.find("fn move_session_to_window(").unwrap()..];
        let to_win = &to_win[..to_win.find("\n    }\n").unwrap()];
        let to_tab = &src[src.find("fn move_session_to_tab(").unwrap()..];
        let to_tab = &to_tab[..to_tab.find("\n    }\n").unwrap()];
        assert!(to_win.contains("self.detach_pane_for_move("));
        assert!(to_tab.contains("self.detach_pane_for_move("));
        assert!(to_tab.contains("g.scene.invalidate()"));
    }

    #[test]
    fn profile_menu_item_shows_its_shortcut() {
        if crate::platform::chrome::NATIVE_ACCELERATORS {
            // AppKit draws Ctrl+Cmd+Q from the key equivalent; the title is the name alone.
            assert_eq!(profile_menu_text("Work & Play", Some('Q')), "Work && Play");
            let want = crate::menus::accelerator(&crate::menus::Chord { key: crate::menus::ChordKey::Char('q'), cmd: true, alt: false, shift: false, ctrl: true });
            assert!(want.is_some());
            assert_eq!(profile_accelerator(Some('Q')), want);
        } else {
            assert_eq!(profile_menu_text("Work & Play", Some('Q')), "Work && Play\tCtrl+Alt+Q");
            assert_eq!(profile_accelerator(Some('Q')), None);
        }
        assert_eq!(profile_menu_text("Work", None), "Work");
        assert_eq!(profile_accelerator(None), None);
    }

    #[test]
    fn multi_selection_is_in_swap_live() {
        let slot = WinSlot::new_empty();
        assert!(slot.multi_selection.members.is_empty());
        assert_eq!(slot.pre_removal_tab_order, None);

        let win = include_str!("windows_ui.rs");
        let swap_fn = &win[win.find("pub(super) fn swap_live(").unwrap()..];
        let swap_fn = &swap_fn[..swap_fn.find("\n    }\n").unwrap()];
        for field in ["multi_selection", "pre_removal_tab_order"] {
            assert!(win.contains(&format!("pub(super) {field}:")), "WinSlot must declare {field}");
            assert!(win.matches(&format!("{field}: ")).count() >= 2, "WinSlot::new and new_empty must init {field}");
            assert!(swap_fn.contains(&format!("swap(&mut self.{field}, &mut s.{field});")), "swap_live must swap {field}");
        }
    }

    #[test]
    fn tab_bar_order_is_in_swap_live() {
        let slot = WinSlot::new_empty();
        assert_eq!(slot.tab_bar_order.mode, crate::tab_bar_order::TabGroupBy::None);
        assert!(slot.tab_bar_order.search_query.is_empty());
        assert!(!slot.tab_search_focused);

        let win = include_str!("windows_ui.rs");
        let swap_fn = &win[win.find("pub(super) fn swap_live(").unwrap()..];
        let swap_fn = &swap_fn[..swap_fn.find("\n    }\n").unwrap()];
        for field in ["tab_bar_order", "tab_search_focused"] {
            assert!(win.contains(&format!("pub(super) {field}:")), "WinSlot must declare {field}");
            assert!(win.matches(&format!("{field}: ")).count() >= 2, "WinSlot::new and new_empty must init {field}");
            assert!(swap_fn.contains(&format!("swap(&mut self.{field}, &mut s.{field});")), "swap_live must swap {field}");
        }
    }

    #[test]
    fn rich_tab_content_is_in_swap_live_and_survives_deleted_profile() {
        let slot = WinSlot::new_empty();
        assert!(!slot.tab_content_config.enabled);
        assert!(slot.tab_content_profile.followed_guid.is_none());

        let mut store = crate::store::Store::fresh(std::path::Path::new("unused.toml"));
        let mut prof = crate::profile::Profile::new("TempRich");
        prof.set("Guid", toml::Value::String("temp-rich-guid".into()));
        prof.set(crate::tab_content::KEY_SHOW_RICH_TAB_CONTENT, toml::Value::Boolean(true));
        store.profiles.push(prof.clone());
        let mut snap = crate::tab_content::TabContentProfileSnapshot::from_profile(&prof, Some("temp-rich-guid".into()));
        assert!(snap.show);
        // Deleting the profile keeps the captured snapshot intact on reload.
        store.profiles.retain(|p| p.guid() != "temp-rich-guid");
        assert!(!snap.reload_from_store(&store));
        assert!(snap.show);
        assert!(snap.to_config().enabled);

        let win = include_str!("windows_ui.rs");
        let swap_fn = &win[win.find("pub(super) fn swap_live(").unwrap()..];
        let swap_fn = &swap_fn[..swap_fn.find("\n    }\n").unwrap()];
        for field in ["tab_content_profile", "tab_content_config", "rich_tab_lines", "rich_chip_lines"] {
            assert!(win.contains(&format!("pub(super) {field}:")), "WinSlot must declare {field}");
            assert!(win.matches(&format!("{field}: ")).count() >= 2, "WinSlot::new and new_empty must init {field}");
            assert!(swap_fn.contains(&format!("swap(&mut self.{field}, &mut s.{field});")), "swap_live must swap {field}");
        }
    }

    fn room() -> crate::statusbar_layout::Room {
        crate::statusbar_layout::Room { area: crate::layout::Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }, panes: Vec::new(), rooms: Vec::new(), margins: (0.0, 0.0) }
    }

    #[test]
    fn left_tab_bar_width_reaches_open_windows() {
        let mut slots = [WinSlot::new_empty(), WinSlot::new_empty()];
        for s in &mut slots {
            s.laid_out = Some(room());
            take_side_bar_width(300.0, true, &mut s.side_bar_preferred, &mut s.laid_out);
            assert_eq!(s.side_bar_preferred, 300.0);
            assert!(s.laid_out.is_none(), "laid out again");
        }
        // A window too narrow keeps the width and draws the clamp.
        let s = &slots[0];
        assert_eq!(crate::tab_position::side_width(s.side_bar_preferred, 200.0, 4.0, 50.0), 182.0);
        assert_eq!(s.side_bar_preferred, 300.0);
        // A script's set applies even when the stored value is the last one seen.
        let mut seen = Some(150.0);
        assert!(!side_bar_width_changed(&mut seen, 150.0));
        assert!(side_bar_width_changed(&mut seen, 300.0));
        assert_eq!(seen, Some(300.0));
        let api = include_str!("api_requests.rs");
        assert!(api.contains("if key == \"LeftTabBarWidth\" {\n                                    self.side_bar_setting = None;"));
        let changed = include_str!("mod.rs");
        let changed = &changed[changed.find("pub(super) fn globals_changed(").unwrap()..];
        let changed = &changed[..changed.find("\n    }").unwrap()];
        assert!(changed.find("self.apply_side_bar_width();").unwrap() < changed.find("self.relayout_changed_windows();").unwrap());
        let apply = include_str!("windows_ui.rs");
        let apply = &apply[apply.find("pub(super) fn apply_side_bar_width(").unwrap()..];
        assert!(apply[..apply.find("\n    }").unwrap()].contains("self.windows.parked_mut()"));
    }

    #[test]
    fn top_tab_bar_only_stores_the_width() {
        let mut s = WinSlot::new_empty();
        s.laid_out = Some(room());
        take_side_bar_width(300.0, false, &mut s.side_bar_preferred, &mut s.laid_out);
        assert_eq!(s.side_bar_preferred, 300.0);
        assert!(s.laid_out.is_some(), "nothing to lay out again");
    }

    #[test]
    fn dragging_the_edge_changes_only_that_window() {
        // The drag's release records what it stored, so a later settings change does not
        // hand this window's width to the others.
        let src = include_str!("mod.rs");
        let release = &src[src.find("Drag::SideBar { .. } => {").unwrap()..];
        let release = &release[..release.find("Drag::Tab {").unwrap()];
        assert!(release.contains("self.side_bar_setting = Some(self.side_bar_preferred);"));
        assert!(!release.contains("globals_changed") && !release.contains("apply_side_bar_width"));
        let mut seen = Some(220.0);
        assert!(!side_bar_width_changed(&mut seen, 220.0));
        assert!(include_str!("mod.rs").contains("self.drag = Drag::SideBar { start_x: x, start_width: self.side_bar_width() / self.scale() };"), "from the drawn width");
    }
}
