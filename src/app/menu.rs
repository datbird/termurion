//! iTerm2's menu bar and right-click menu, and running its menu commands.

use std::collections::HashMap;

use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::vte::ansi::{CharsetIndex, Handler, StandardCharset};
use muda::{CheckMenuItem, Icon, IconMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use winit::event_loop::ActiveEventLoop;

use super::*;
use super::tmux_tabs_ui::LocalTab;
use crate::commands;
use crate::layout::{Dir, visible_rects};
use crate::marks::TOGGLES;
use crate::menus::{self, Chord, Item};

/// Session > Terminal State's key reporting radio group.
const KEY_MODES: [(&str, crate::keyproto::KeyMode); 5] = [
    ("Standard Key Reporting Mode", crate::keyproto::KeyMode::Standard),
    ("modifyOtherKeys Mode 1", crate::keyproto::KeyMode::Mok1),
    ("modifyOtherKeys Mode 2", crate::keyproto::KeyMode::Mok2),
    ("CSI u Mode", crate::keyproto::KeyMode::CsiU),
    ("Raw Key Reporting Mode", crate::keyproto::KeyMode::Raw),
];

/// Session > Terminal State's kitty keyboard flags.
const KITTY_FLAGS: [(&str, u8); 5] = [
    ("Disambiguate Escape", crate::keyproto::DISAMBIGUATE),
    ("Report All Event Types", crate::keyproto::EVENT_TYPES),
    ("Report Alternate Keys", crate::keyproto::ALTERNATE_KEYS),
    ("Report All Keys as Escape Codes", crate::keyproto::ALL_AS_ESCAPES),
    ("Report Associated Text", crate::keyproto::ASSOCIATED_TEXT),
];

/// Session > Terminal State > Emulation Level.
const LEVELS: [(&str, u16); 5] = [("VT100", 100), ("VT200", 200), ("VT300", 300), ("VT400", 400), ("VT500", 500)];

/// How far one Move Divider command moves a divider, as a share of its split.
const NUDGE: f32 = 0.05;

/// Windows shows "&" as a mnemonic marker, so a literal "&" is written "&&". Mac words read
/// as Windows ones ("Finder" is "Explorer").
pub(super) fn menu_text(item: &Item) -> String {
    let label = crate::menu_tips::split_hint(&item.selector, &menus::shown_label(item.label()), *SPLIT_HINTS.get().unwrap_or(&false)).replace('&', "&&");
    // AppKit draws the shortcut from the item's key equivalent, so the label stays plain there.
    if crate::platform::chrome::NATIVE_ACCELERATORS {
        return label;
    }
    match chord_text(item) {
        Some(c) => format!("{label}\t{c}"),
        None => label,
    }
}

/// The native key equivalent of an item's chord, when the OS draws shortcuts itself and the chord
/// reaches Termurion.
pub(super) fn item_accelerator(item: &Item) -> Option<muda::accelerator::Accelerator> {
    if !crate::platform::chrome::NATIVE_ACCELERATORS {
        return None;
    }
    let shortcut = crate::shortcut_key::mode();
    item.chord().filter(|c| shortcut.reaches(c)).and_then(|c| menus::accelerator(&c))
}

/// The accelerator text of an item: the real keys of its chord, or none when it has no chord
/// that reaches Termurion. Menus show it after a tab, so a changed shortcut key swaps only that part.
pub(super) fn chord_text(item: &Item) -> Option<String> {
    let shortcut = crate::shortcut_key::mode();
    let chord = item.chord().filter(|c| shortcut.reaches(c)).map(|c| shortcut.label(&c));
    // Full screen has F11 in every mode (the Windows convention) beside iTerm2's chord.
    if crate::shortcut_key::is_full_screen_command(&item.selector) {
        return Some(match chord {
            Some(c) => format!("{}, {c}", crate::shortcut_key::FULL_SCREEN_KEY),
            None => crate::shortcut_key::FULL_SCREEN_KEY.to_string(),
        });
    }
    // Paste has Ctrl+V in every mode (the Windows convention) beside iTerm2's chord.
    if crate::shortcut_key::is_paste_command(&item.id()) {
        return Some(match chord {
            Some(c) => format!("{c}, {}", crate::shortcut_key::PASTE_KEY),
            None => crate::shortcut_key::PASTE_KEY.to_string(),
        });
    }
    chord
}

/// Rewrites the accelerator text after the tab of every menu item that names a chord, for a
/// changed shortcut key. The label before the tab is kept as it stands now.
fn retext(items: Vec<muda::MenuItemKind>) {
    use muda::MenuItemKind as K;
    // Native shortcuts need no text; the key equivalent is set when the item is made.
    if crate::platform::chrome::NATIVE_ACCELERATORS {
        return;
    }
    for kind in items {
        let (id, text, set): (String, String, Box<dyn Fn(&str)>) = match kind {
            K::Submenu(s) => {
                retext(s.items());
                continue;
            }
            K::MenuItem(m) => (m.id().0.clone(), m.text(), Box::new(move |t| m.set_text(t))),
            K::Check(m) => (m.id().0.clone(), m.text(), Box::new(move |t| m.set_text(t))),
            _ => continue,
        };
        let Some(item) = menus::by_id(&id) else { continue };
        let base = text.split('\t').next().unwrap_or("").to_string();
        set(&match chord_text(item) {
            Some(c) => format!("{base}\t{c}"),
            None => base,
        });
    }
}

/// How long a burst of moves and resizes settles before Cascade Windows' item is checked.
const CASCADE_SYNC_WAIT: Duration = Duration::from_millis(250);

impl App {
    /// The Shortcut key changed: every menu item shows its chord with the new keys.
    pub(super) fn refresh_chord_text(&mut self) {
        if let Some(bar) = &self.menu_bar {
            retext(bar.menu.items());
        }
    }
}

/// `ShowHintsInSplitPaneMenuItems` as it was at launch: iTerm2 reads it once while it builds the
/// menus (`AD:394`), so a change needs a restart.
static SPLIT_HINTS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

/// Shell > Workgroups: the submenu as the menu file builds it (the separator and Exit Workgroup),
/// and what is listed above them now.
pub(super) struct WorkgroupsMenu {
    pub sub: Submenu,
    pub separator: Option<PredefinedMenuItem>,
    pub sep_shown: bool,
    pub exit: Option<MenuItem>,
    /// (menu id, label, enabled, checked) of the listed workgroups.
    pub shown: Vec<(String, String, bool, bool)>,
}

impl WorkgroupsMenu {
    fn new(sub: Submenu) -> WorkgroupsMenu {
        let items = sub.items();
        let separator = items.iter().find_map(|i| if let muda::MenuItemKind::Predefined(p) = i { Some(p.clone()) } else { None });
        let exit = items.iter().find_map(|i| i.as_menuitem().cloned());
        WorkgroupsMenu { sub, separator, sep_shown: true, exit, shown: Vec::new() }
    }
}

#[derive(Default)]
pub(super) struct FloatMenuItems {
    pub(super) new_float: Option<MenuItem>,
    pub(super) move_to_float: Option<MenuItem>,
    pub(super) bring_to_front: Option<MenuItem>,
    pub(super) send_to_back: Option<MenuItem>,
    pub(super) select_next: Option<MenuItem>,
    pub(super) dock: Option<MenuItem>,
    pub(super) move_up: Option<MenuItem>,
    pub(super) move_down: Option<MenuItem>,
    pub(super) move_left: Option<MenuItem>,
    pub(super) move_right: Option<MenuItem>,
    pub(super) splits: Vec<MenuItem>,
}

pub(super) struct MenuBar {
    /// The window's menu bar (hidden in full screen, `App::sync_menu_hidden`).
    pub(super) menu: Menu,
    /// Unique generation of this menu bar, so the Linux in-window bar cache detects rebuilds.
    pub(super) id: u64,
    checks: HashMap<String, CheckMenuItem>,
    /// Edit > Named Marks, rebuilt as marks change, and what it lists now.
    pub(super) named: Option<Submenu>,
    pub(super) named_items: Vec<(u32, String)>,
    /// A browser session's rows (guid, text) as the menu holds them.
    pub(super) named_browser: Vec<(String, String)>,
    /// The focused pane and its named marks when the menu was last built.
    pub(super) named_key: (Option<PaneId>, Vec<(u32, Option<String>)>),
    /// The Profiles menu, its fixed items, and the profiles listed after them.
    pub(super) profiles: Option<(Submenu, usize)>,
    pub(super) profile_items: Vec<crate::profile_menu::Node>,
    /// Builds the profile entries only when a shown profile changed.
    pub(super) profile_cache: crate::profile_menu::MenuCache,
    /// Window > Arrangements > Restore Window Arrangement and ... as Tabs, and what they list.
    pub(super) restore: Option<Submenu>,
    pub(super) restore_tabs: Option<Submenu>,
    /// Shell > Archives and the recent archives it lists after its separator.
    pub(super) archives: Option<Submenu>,
    pub(super) archive_items: Vec<String>,
    pub(super) arrangement_items: Vec<(String, bool)>,
    pub(super) arrangements_filled: bool,
    /// Session > Buried Sessions and what it lists: (menu id, label); an empty id is a line.
    pub(super) buried: Option<Submenu>,
    pub(super) buried_items: Vec<(String, String)>,
    /// Shell > Workgroups (13y1): its entries, the separator and Exit Workgroup.
    pub(super) workgroups: Option<WorkgroupsMenu>,
    /// Window > Split Pane > Select Split Pane > Previous Peer and Next Peer, enabled with more than
    /// one peer in the focused pane's group (`refresh_workgroups_menu`).
    pub(super) peer_items: Vec<MenuItem>,
    /// Window > Move Tab Left and Right with their offsets, enabled by `can_move_current_tab`.
    pub(super) move_tab_items: Vec<(i32, MenuItem)>,
    /// Window > Arrange Windows > Cascade Windows, enabled when two windows can cascade.
    pub(super) cascade_item: Option<MenuItem>,
    /// Edit > Snippets and Edit > Actions, and what they list.
    pub(super) snippets: Option<Submenu>,
    pub(super) snippet_items: Option<Vec<crate::snippets::MenuEntry>>,
    pub(super) actions: Option<Submenu>,
    pub(super) action_items: Vec<(String, String)>,
    /// View > Toolbelt and its fixed items, then its tool items (by tool name) after them.
    pub(super) toolbelt: Option<(Submenu, usize)>,
    pub(super) toolbelt_checks: Vec<(String, CheckMenuItem)>,
    /// Scripts > Manage > Install Python Runtime, retitled "Check for Updated Runtime" once uv
    /// is installed.
    pub(super) install_runtime: Option<MenuItem>,
    /// Edit > Engage Artificial Intelligence, enabled only while `GenerativeAIAllowed` is on
    /// (`PTA:169-171`; `sync_checks`).
    pub(super) engage_ai: Option<MenuItem>,
    /// Edit > Advanced Paste and Session > Open Command History with the state they were built
    /// in: both are disabled while the Cockpit has the keyboard (it has no session; F-377).
    pub(super) sessionless_items: Vec<(MenuItem, bool)>,
    /// Termurion > Make Termurion Default Term, enabled while Termurion is not the default terminal (`AD:481-482`).
    pub(super) make_default: Option<MenuItem>,
    /// Edit > Explain Output with AI, enabled with a selection or a command mark in the focused
    /// pane (`PTA:172-174`; `sync_checks`).
    pub(super) explain_ai: Option<MenuItem>,
    /// Termurion > Show Tip of the Day, disabled while a tip shows (`AD:523-524`; `sync_checks`).
    pub(super) tip_item: Option<MenuItem>,
    /// Session > Move Session > Move Session to Window and Move Session to Tab, enabled by
    /// iTerm2's rule (`move_session_enabled`; `sync_checks`).
    pub(super) move_to_window: Option<MenuItem>,
    pub(super) move_to_tab: Option<MenuItem>,
    /// Window > Tab > Move Tab > Move Selected Tabs to New Window (`sync_checks`).
    pub(super) move_selected_tabs_to_window: Option<MenuItem>,
    pub(super) float_items: FloatMenuItems,
    /// The items greyed while a browser pane has the focus (`browser_find::menu_enabled_on`).
    pub(super) browser_greyed: Vec<(String, MenuItem)>,
    /// Shell > ssh > Disconnect, retitled and enabled for the focused session (`refresh_ssh_menu`).
    pub(super) ssh_disconnect: Option<MenuItem>,
    /// Shell > ssh > Download Files, enabled while any host is connected (`refresh_download_files_menu`, P21).
    pub(super) ssh_download_files: Option<MenuItem>,
    /// Shell > ssh > Remote host can control Termurion, checked/enabled while focused conductor proxy is active.
    pub(super) ssh_remote_control: Option<CheckMenuItem>,
    /// Termurion > Install, Reinstall and Uninstall Claude Code Integration (`refresh_claude_menu`
    /// enables them by `claude_code::menu_enabled`; muda cannot hide an item).
    pub(super) claude_items: [Option<MenuItem>; 3],
    /// Whether LLM APIs were allowed when this bar was built (iTerm2 98339d24f).
    pub(super) llm: bool,
    /// Termurion > Suppressed Alerts, retitled with the count and time (`retitle_suppressed_menu`).
    pub(super) suppressed: Option<MenuItem>,
    /// The Scripts menu and its fixed items (Manage and the line), then the scripts after them.
    pub(super) scripts: Option<(Submenu, usize)>,
    pub(super) script_entries: Vec<super::scripts_app::MenuEntry>,
    /// The Window menu and its fixed items, then a line and the windows after them, and what
    /// it lists: (registry key, text, checked).
    pub(super) window_list: Option<(Submenu, usize)>,
    pub(super) window_items: Vec<(u64, String, bool)>,
    /// The Downloads and Uploads menus (added before Help at a kind's first transfer), and the
    /// rows each lists (`transfers_ui`).
    pub(super) transfer_menus: [Option<Submenu>; 2],
    /// Session > Triggers, its fixed items, and the per-trigger items listed after them
    /// (place in the stored list, title, on).
    pub(super) triggers: Option<(Submenu, usize)>,
    /// View > Current Tab Color and the swatches it lists.
    pub(super) tab_color: Option<Submenu>,
    pub(super) tab_color_swatches: Vec<crate::palette::Rgb>,
    pub(super) trigger_items: Vec<(usize, String, bool)>,
    pub(super) transfer_rows: [Vec<crate::transfers::Row>; 2],
    /// The Web submenu (`MainMenuMangler`): built once and inserted right after Session while a
    /// browser session is focused and `BrowserProfiles` is on.
    pub(super) web_menu: Option<Submenu>,
    pub(super) web_visible: bool,
    pub(super) session_pos: usize,
    pub(super) web_open_location: Option<MenuItem>,
    pub(super) web_back: Option<MenuItem>,
    pub(super) web_forward: Option<MenuItem>,
    pub(super) web_reload: Option<MenuItem>,
    pub(super) web_history: Option<MenuItem>,
    /// Drops any saved macOS key-equivalent conflict list when this `MenuBar` is dropped.
    web_conflicts_guard: WebConflictGuard,
}

struct WebConflictGuard(Menu);

impl Drop for WebConflictGuard {
    fn drop(&mut self) {
        crate::platform::chrome::forget_web_menu_conflicts(&self.0);
    }
}

fn next_bar_id() -> u64 {
    static NEXT_BAR_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT_BAR_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn want_web_menu(browser_profiles: bool, browser_available: bool, focused_is_browser: bool) -> bool {
    browser_profiles && browser_available && focused_is_browser
}

impl MenuBar {
    /// Inserts or removes the Web submenu right after Session, bumping `id` so Linux `BarUi`
    /// redraws its cached strip and updating macOS conflicting key equivalents.
    pub(super) fn set_web_visible(&mut self, visible: bool) {
        if self.web_visible == visible {
            return;
        }
        let Some(web) = &self.web_menu else {
            self.web_visible = false;
            return;
        };
        if visible {
            crate::platform::chrome::prepare_web_menu_show(&self.menu, web);
            let at = self.session_pos.min(self.menu.items().len());
            let _ = self.menu.insert(web, at);
        } else {
            let _ = self.menu.remove(web);
            crate::platform::chrome::restore_web_menu_conflicts(&self.menu);
        }
        self.web_visible = visible;
        self.id = next_bar_id();
    }

    /// A bar for tests. Its id is 0, which `next_bar_id` never hands out: a fixed id the counter
    /// could reach made "the id changed" checks depend on which tests ran first.
    #[cfg(all(test, not(target_os = "macos")))]
    pub(super) fn empty_for_test(menu: Menu, web_menu: Option<Submenu>, session_pos: usize) -> Self {
        let guard = WebConflictGuard(menu.clone());
        MenuBar {
            menu,
            id: 0,
            checks: HashMap::new(),
            named: None,
            named_items: Vec::new(),
            named_browser: Vec::new(),
            named_key: (None, vec![(0, None)]),
            profiles: None,
            profile_items: Vec::new(),
            profile_cache: Default::default(),
            restore: None,
            restore_tabs: None,
            archives: None,
            archive_items: Vec::new(),
            arrangement_items: Vec::new(),
            arrangements_filled: false,
            buried: None,
            buried_items: Vec::new(),
            workgroups: None,
            peer_items: Vec::new(),
            move_tab_items: Vec::new(),
            cascade_item: None,
            snippets: None,
            snippet_items: None,
            actions: None,
            action_items: Vec::new(),
            toolbelt: None,
            toolbelt_checks: Vec::new(),
            install_runtime: None,
            engage_ai: None,
            sessionless_items: Vec::new(),
            make_default: None,
            explain_ai: None,
            tip_item: None,
            move_to_window: None,
            move_to_tab: None,
            move_selected_tabs_to_window: None,
            browser_greyed: Vec::new(),
            float_items: FloatMenuItems::default(),
            ssh_disconnect: None,
            ssh_download_files: None,
            ssh_remote_control: None,
            claude_items: [None, None, None],
            llm: true,
            suppressed: None,
            scripts: None,
            script_entries: Vec::new(),
            window_list: None,
            window_items: Vec::new(),
            transfer_menus: [None, None],
            triggers: None,
            tab_color: None,
            tab_color_swatches: Vec::new(),
            trigger_items: Vec::new(),
            transfer_rows: [Vec::new(), Vec::new()],
            web_menu,
            web_visible: false,
            session_pos,
            web_open_location: None,
            web_back: None,
            web_forward: None,
            web_reload: None,
            web_history: None,
            web_conflicts_guard: guard,
        }
    }
}

/// Menu ids of the Profiles menu's profile entries.
pub(super) const PROFILE_ID: &str = "profile-open:";
/// A Profiles menu "Open All" item: the id continues with the folder's tag path.
pub(super) const PROFILE_ALL_ID: &str = "profile-all:";

/// A window's Win32 handle.
pub(super) fn hwnd_of(window: &Window) -> Option<isize> {
    crate::platform::window::hwnd_of(window)
}

/// A terminal window is going away (closed, merged, or replaced): everything keyed by its native
/// handle is dropped. The one place for it, so a new path cannot forget a part (the key claim's
/// view address can be reused by a window that is not a terminal).
pub(super) fn window_gone(window: &Window) {
    crate::platform::window::leave_simple_full_screen(window);
    if let Some(h) = hwnd_of(window) {
        crate::platform::keys::remove_window(h);
        crate::platform::input::first_mouse_forget(h);
    }
    if let Some(v) = crate::platform::window::view_of(window) {
        crate::platform::chrome::forget_key_equivalents(v);
        crate::platform::mac_input::forget(v);
        crate::platform::chrome::forget_window(v);
        crate::platform::hotkey::forget(v);
        crate::platform::display::forget_window(v);
    }
}

impl App {
    /// This window's Win32 handle.
    pub(super) fn hwnd(&self) -> Option<isize> {
        hwnd_of(&self.gpu.as_ref()?.window)
    }

    /// This window's native view handle: the HWND on Windows, the NSView on macOS (what menus and
    /// the hotkey window take).
    pub(super) fn view(&self) -> Option<isize> {
        crate::platform::window::view_of(&self.gpu.as_ref()?.window)
    }

    /// The handle a pop-up menu needs. Without one the menu is not shown; where the OS has no menus
    /// at all, a banner says so (the same text each time, so it is one banner).
    pub(super) fn popup_hwnd(&mut self) -> Option<isize> {
        if let Err(e) = crate::platform::chrome::available() {
            self.banners.set("menu", e.to_string());
            return None;
        }
        self.view()
    }

    /// Builds the menu bar from iTerm2's menus, the right-click menu, and the Win chord hook.
    /// `install_menus` after a new window's first tab, unless the in-window bar was already built
    /// for it when the window was sized (Linux): the menus, hotkeys and key hook are made once.
    pub(super) fn menus_once_per_window(&mut self) {
        if !(crate::platform::chrome::IN_WINDOW_BAR && self.menu_bar.is_some()) {
            self.install_menus();
        }
    }

    pub(super) fn install_menus(&mut self) {
        // The shortcut key, before any menu text or key reads it (also on an OS with no menu bar).
        crate::shortcut_key::set_mode(crate::shortcut_key::ShortcutKey::from_globals(&self.globals));
        // No menus on this OS: say so once in the log; a right-click shows the banner.
        if crate::platform::chrome::available().is_err() {
            static LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                crate::dlog!("The native menu bar is not available on this platform yet");
            }
            return;
        }
        let Some(view) = self.view() else { return };
        SPLIT_HINTS.get_or_init(|| self.globals.bool("ShowHintsInSplitPaneMenuItems"));
        let menu = Menu::new();
        let mut subs: HashMap<Vec<String>, Submenu> = HashMap::new();
        let mut checks = HashMap::new();
        let mut install_runtime = None;
        let mut engage_ai = None;
        let mut make_default = None;
        let default_now = crate::default_term::make_enabled(&crate::reg::HkcuRegistry);
        let mut explain_ai = None;
        let mut sessionless_items: Vec<(MenuItem, bool)> = Vec::new();
        let mut peer_items: Vec<MenuItem> = Vec::new();
        let mut move_tab_items: Vec<(i32, MenuItem)> = Vec::new();
        let mut cascade_item = None;
        let mut tip_item = None;
        let mut move_to_window = None;
        let mut move_to_tab = None;
        let mut move_selected_tabs_to_window = None;
        let mut float_items = FloatMenuItems::default();
        let mut ssh_disconnect = None;
        let mut ssh_download_files = None;
        let mut ssh_remote_control = None;
        let mut claude: [Option<MenuItem>; 3] = [None, None, None];
        let mut suppressed = None;
        let mut web_menu = None;
        let mut session_pos = 0usize;
        let mut web_open_location = None;
        let mut web_back = None;
        let mut web_forward = None;
        let mut web_reload = None;
        let mut web_history = None;
        let mut browser_greyed = Vec::new();
        let llm = crate::ai_gate::llm_allowed(&self.globals);
        self.llm_seen = Some(llm);
        for item in menus::shown_items_llm(llm) {
            // With the recents off at launch the item is removed (`AD:1340-1342`).
            if item.selector == "removeRecentProfilesFromDockMenu:" && !self.globals.bool(super::jumplist_ui::KEY) {
                continue;
            }
            let (parent, entry): (&[String], Box<dyn IsMenuItem>) = if item.separator {
                (&item.path[..], Box::new(PredefinedMenuItem::separator()))
            } else if item.submenu && item.path == ["Termurion", "Services"] && let Some(services) = crate::platform::chrome::services_item() {
                // The system's own Services submenu (macOS) stands where the schema has the empty one.
                (&item.path[..item.path.len() - 1], Box::new(services))
            } else if item.submenu {
                let s = Submenu::new(item.label().replace('&', "&&"), true);
                subs.insert(item.path.clone(), s.clone());
                // Build the Web submenu without inserting it into the bar; `sync_web_menu` inserts it after Session for browser panes.
                if item.path == ["Web"] {
                    web_menu = Some(s);
                    continue;
                }
                (&item.path[..item.path.len() - 1], Box::new(s))
            } else {
                // Disconnect is enabled by `refresh_ssh_menu`, for a session that has a conductor.
                let enabled = Self::menu_enabled(item) && item.selector != "sshDisconnect:" && item.selector != "toggleRemoteHostCanControlIterm2:" && item.selector != "explainOutputWithAI:" && (item.selector != "downloadFiles:" || self.download_files_enabled()) && (item.selector != "performNaturalLanguageQuery:" || self.globals.bool(crate::ai_settings::ADMIN)) && (item.selector != "makeDefaultTerminal:" || default_now) && !matches!(item.selector.as_str(), "previousWorkgroupPeer:" | "nextWorkgroupPeer:");
                let parent = &item.path[..item.path.len() - 1];
                let alert_check = super::marks_ui::CHECKS.iter().any(|(s, _)| *s == item.selector) || super::seltools_ui::CHECKED.contains(&item.selector.as_str()) || matches!(item.selector.as_str(), "toggleMultiLinePasteWarning:" | "promptToConvertTabsToSpacesWhenPasting:" | "toggleSizeChangesAffectProfile:" | "startStopLogging:" | "toggleRemoteHostCanControlIterm2:");
                let state_check = parent.iter().any(|p| p == "Terminal State") && item.label() != "Reset";
                if alert_check || state_check {
                    let c = CheckMenuItem::with_id(item.id(), menu_text(item), enabled, false, item_accelerator(item));
                    if item.selector == "toggleRemoteHostCanControlIterm2:" {
                        ssh_remote_control = Some(c.clone());
                    }
                    checks.insert(item.label().to_string(), c.clone());
                    (parent, Box::new(c))
                } else {
                    let m = MenuItem::with_id(item.id(), menu_text(item), enabled, item_accelerator(item));
                    if !crate::browser_find::menu_enabled_on(&item.selector, true) {
                        browser_greyed.push((item.selector.clone(), m.clone()));
                    }
                    if item.selector == "installPythonRuntime:" {
                        install_runtime = Some(m.clone());
                    }
                    if item.selector == "performNaturalLanguageQuery:" {
                        engage_ai = Some(m.clone());
                    }
                    if matches!(item.selector.as_str(), "pasteOptions:" | "openCommandHistory:") {
                        sessionless_items.push((m.clone(), enabled));
                    }
                    if item.selector == "makeDefaultTerminal:" {
                        make_default = Some(m.clone());
                    }
                    if item.selector == "explainOutputWithAI:" {
                        explain_ai = Some(m.clone());
                    }
                    if item.selector == "showTipOfTheDay:" {
                        tip_item = Some(m.clone());
                    }
                    if item.selector == "moveSessionToWindow:" {
                        move_to_window = Some(m.clone());
                    }
                    if item.selector == "moveSessionToTab:" {
                        move_to_tab = Some(m.clone());
                    }
                    if item.selector == "moveSelectedTabsToNewWindow:" {
                        move_selected_tabs_to_window = Some(m.clone());
                    }
                    match item.selector.as_str() {
                        "newFloatingPaneWithCurrentProfile:" => float_items.new_float = Some(m.clone()),
                        "moveSessionToFloatingPane:" => float_items.move_to_float = Some(m.clone()),
                        "bringFloatingPaneToFront:" => float_items.bring_to_front = Some(m.clone()),
                        "sendFloatingPaneToBack:" => float_items.send_to_back = Some(m.clone()),
                        "selectNextFloatingPane:" => float_items.select_next = Some(m.clone()),
                        "dockFloatingPane:" => float_items.dock = Some(m.clone()),
                        "moveFloatingPaneUp:" => float_items.move_up = Some(m.clone()),
                        "moveFloatingPaneDown:" => float_items.move_down = Some(m.clone()),
                        "moveFloatingPaneLeft:" => float_items.move_left = Some(m.clone()),
                        "moveFloatingPaneRight:" => float_items.move_right = Some(m.clone()),
                        "splitVertically:" | "splitHorizontally:" | "openSplitHorizontallySheet:" | "openSplitVerticallySheet:" => float_items.splits.push(m.clone()),
                        _ => {}
                    }
                    if matches!(item.selector.as_str(), "previousWorkgroupPeer:" | "nextWorkgroupPeer:") {
                        peer_items.push(m.clone());
                    }
                    match item.selector.as_str() {
                        "moveTabLeft:" => move_tab_items.push((-1, m.clone())),
                        "moveTabRight:" => move_tab_items.push((1, m.clone())),
                        "cascadeWindows:" => cascade_item = Some(m.clone()),
                        _ => {}
                    }
                    if item.selector == "sshDisconnect:" {
                        ssh_disconnect = Some(m.clone());
                    }
                    if item.selector == "downloadFiles:" {
                        ssh_download_files = Some(m.clone());
                    }
                    if let Some(i) = ["installClaudeCodeIntegration:", "reinstallClaudeCodeIntegration:", "uninstallClaudeCodeIntegration:"].iter().position(|s| *s == item.selector) {
                        claude[i] = Some(m.clone());
                    }
                    if item.selector == "showSuppressedAlerts:" {
                        suppressed = Some(m.clone());
                    }
                    match item.selector.as_str() {
                        "browserOpenLocation:" => web_open_location = Some(m.clone()),
                        "browserBack:" => web_back = Some(m.clone()),
                        "browserForward:" => web_forward = Some(m.clone()),
                        "browserReload:" => web_reload = Some(m.clone()),
                        "browserHistory:" => web_history = Some(m.clone()),
                        _ => {}
                    }
                    (parent, Box::new(m))
                }
            };
            let appended = if parent.is_empty() {
                let r = menu.append(entry.as_ref());
                if item.submenu && item.path == ["Session"] {
                    session_pos = menu.items().len();
                }
                r
            } else if let Some(s) = subs.get(parent) {
                s.append(entry.as_ref())
            } else {
                continue;
            };
            if let Err(e) = appended {
                self.banners.set("menu", format!("Menu item {}: {e}", item.id()));
            }
        }
        // View ends with a line and Current Tab Color (`AD:380-386`): iTerm2's row of color cells is
        // a submenu of the Tab Color picker's entries here, filled by `refresh_tab_color_menu`.
        let tab_color = subs.get(&vec!["View".to_string()]).cloned().and_then(|view| {
            let _ = view.append(&PredefinedMenuItem::separator());
            let s = Submenu::new(menus::shown_label(VIEW_TAB_COLOR), true);
            view.append(&s).ok()?;
            Some(s)
        });
        // The window's earlier bar (a resident window woken, a rebuild) comes off first: dropped
        // after the new one is attached, muda takes the window's menu away, the new bar with it.
        let earlier = self.menu_bar.take().map(|b| b.menu);
        self.menu_refused = None;
        // A window that draws its own bar keeps the system's hidden (`native_bar_hidden`).
        if let Err(e) = crate::platform::chrome::replace_menu_bar(earlier, &menu, view, self.want_menu_hidden() || self.in_window_bar()) {
            self.banners.set("menu", format!("Could not attach the menu bar: {e}"));
        }
        // Linux draws the bar in the window, so a pop-up needs the window to ask for its frame.
        if let Some(g) = self.gpu.as_ref() {
            crate::platform::chrome::bind_window(view, g.window.clone());
        }
        // The bar is the app's now, so AppKit can take the Help menu; the terminal view then takes
        // Cmd keys before the menu does, so key mappings win (macOS; no-ops elsewhere).
        if let Some(help) = subs.get(&vec!["Help".to_string()]) {
            crate::platform::chrome::adopt_help_menu(help);
        }
        if let Err(e) = crate::platform::chrome::claim_key_equivalents(view, self.route_snapshot.clone()) {
            self.banners.set_standing("keyclaim", format!("Key mappings may lose to menu shortcuts: {e}"), "the system refused the key claim for this run");
        }
        self.install_mac_input(view);
        // Tips beside highlighted items, after the delay `MenuTipDelay` sets (iTerm2 reads it per tip).
        crate::platform::chrome::install_menu_tips(view, crate::menu_tips::delay_of(self.globals.number("MenuTipDelay").unwrap_or(1.0)));

        // Cmd-, Cmd-N and Cmd-Q with no window open run as the menu items do (macOS).
        let keys = self.proxy.clone();
        crate::platform::chrome::claim_no_window_keys(Box::new(move |id| {
            let _ = keys.lock().map(|p| p.send_event(UserEvent::Menu(id)));
        }));
        let proxy = self.proxy.clone();
        muda::MenuEvent::set_event_handler(Some(move |e: muda::MenuEvent| {
            let _ = proxy.lock().unwrap().send_event(UserEvent::Menu(e.id.0));
        }));
        // These closures run on the hook thread inside every key: a poisoned lock is read through.
        let exempt_map = self.exempt_map.clone();
        let exempt = Box::new(move |vk: u16, m: crate::mouse::Mods| {
            let Some(key) = crate::platform::keys::vk_to_key(vk) else { return false };
            let chord = Chord { key, cmd: m.cmd, alt: m.alt, shift: m.shift, ctrl: m.ctrl };
            crate::keyroute::press_from_chord(&chord).stroke.find(&exempt_map.read().unwrap_or_else(|e| e.into_inner()), false).is_some()
        });
        self.refresh_route();
        let hotkeys = self.proxy.clone();
        crate::platform::keys::set_hotkey_sink(Box::new(move |ids| {
            let _ = hotkeys.lock().unwrap_or_else(|e| e.into_inner()).send_event(UserEvent::Hotkey(ids));
        }));
        // Remap modifiers globally, before the hook sees its first key.
        crate::platform::keys::set_remap_global(self.globals.bool("RemapModifiersGlobally"));
        match crate::platform::keys::install(view, self.remap_tags.clone(), exempt) {
            Err(e) => self.banners.set_standing("keys", format!("Modifier remapping and system-wide hotkeys are unavailable: {e}"), "the system refused the hook for this run"),
            Ok(()) if !self.hotkeys_registered => {
                self.hotkeys_registered = true;
                // The launch may not have made its hotkey window yet: then it is dealt with when it has.
                if !self.register_hotkeys() {
                    self.hotkeys_failed_at_launch = true;
                }
            }
            Ok(()) => {}
        }
        let toolbelt = subs.get(&["View", "Toolbelt"].map(str::to_string)[..]).cloned().map(|s| {
            let fixed = s.items().len();
            (s, fixed)
        });
        let toolbelt_checks = toolbelt.clone().map(|(s, _)| self.append_toolbelt_menu(&s)).unwrap_or_default();
        let named = subs.get(&vec!["Edit".to_string(), "Named Marks".to_string()]).cloned();
        let profiles = subs.get(&vec!["Profiles".to_string()]).cloned().map(|s| {
            let fixed = s.items().len();
            (s, fixed)
        });
        let scripts = subs.get(&vec!["Scripts".to_string()]).cloned().map(|s| {
            let fixed = s.items().len();
            (s, fixed)
        });
        let window_list = subs.get(&vec!["Window".to_string()]).cloned().map(|s| {
            let fixed = s.items().len();
            (s, fixed)
        });
        let id = next_bar_id();
        let web_conflicts_guard = WebConflictGuard(menu.clone());
        self.menu_bar = Some(MenuBar { menu, id, checks, named, named_items: Vec::new(), named_browser: Vec::new(), named_key: (None, vec![(0, None)]), profiles, profile_items: Vec::new(), profile_cache: Default::default(), restore: subs.get(&["Window", "Arrangements", "Restore Window Arrangement"].map(str::to_string)[..]).cloned(), restore_tabs: subs.get(&["Window", "Arrangements", "Restore Window Arrangement as Tabs"].map(str::to_string)[..]).cloned(), arrangement_items: Vec::new(), arrangements_filled: false, archives: subs.get(&["Shell", "Archives"].map(str::to_string)[..]).cloned(), archive_items: Vec::new(), buried: subs.get(&["Session", "Buried Sessions"].map(str::to_string)[..]).cloned(), buried_items: vec![(String::from("-"), String::new())], workgroups: subs.get(&["Shell", "Workgroups"].map(str::to_string)[..]).cloned().map(WorkgroupsMenu::new), peer_items, move_tab_items, cascade_item, snippets: subs.get(&["Edit", "Snippets"].map(str::to_string)[..]).cloned(), snippet_items: None, actions: subs.get(&["Edit", "Actions"].map(str::to_string)[..]).cloned(), action_items: vec![(String::from("-"), String::from("-"))], toolbelt, toolbelt_checks, install_runtime, engage_ai, sessionless_items, make_default, explain_ai, tip_item, move_to_window, move_to_tab, move_selected_tabs_to_window, float_items, browser_greyed, ssh_disconnect, ssh_download_files, ssh_remote_control, claude_items: claude, llm, suppressed, scripts, script_entries: Vec::new(), window_list, window_items: Vec::new(), tab_color, tab_color_swatches: Vec::new(), triggers: subs.get(&["Session", "Triggers"].map(str::to_string)[..]).cloned().map(|s| { let fixed = s.items().len(); (s, fixed) }), trigger_items: Vec::new(), transfer_menus: [None, None], transfer_rows: [Vec::new(), Vec::new()], web_menu, web_visible: false, session_pos, web_open_location, web_back, web_forward, web_reload, web_history, web_conflicts_guard });
        self.runtime_menu_title();
        self.refresh_claude_menu();
        self.retitle_suppressed_menu();
        // A new bar shows what the menu file says, so the Disconnect title is applied again.
        self.ssh_menu_shown = None;
        self.download_files_shown = None;
        self.sync_checks();
        // The bar was attached with `Auto`; `apply_theme` gives it the menu mode (a fixed Theme's or Windows').
        self.apply_theme();
    }

    /// A copy of the main menu built from `menus::shown_items()` by the rule `install_menus` uses
    /// (check marks are not copied): the notification area icon's Main Menu submenu.
    pub(super) fn main_menu_tree(&self) -> Submenu {
        let root = Submenu::new("Main Menu", true);
        let mut subs: HashMap<Vec<String>, Submenu> = HashMap::new();
        for item in menus::shown_items() {
            let (parent, entry): (&[String], Box<dyn IsMenuItem>) = if item.separator {
                (&item.path[..], Box::new(PredefinedMenuItem::separator()))
            } else if item.submenu {
                let s = Submenu::new(item.label().replace('&', "&&"), true);
                subs.insert(item.path.clone(), s.clone());
                (&item.path[..item.path.len() - 1], Box::new(s))
            } else {
                (&item.path[..item.path.len() - 1], Box::new(MenuItem::with_id(item.id(), menu_text(item), Self::menu_enabled(item), item_accelerator(item))))
            };
            let _ = if parent.is_empty() { root.append(entry.as_ref()) } else if let Some(s) = subs.get(parent) { s.append(entry.as_ref()) } else { continue };
        }
        root
    }

    /// The right-click menu's rows as a popup at the pointer (`ctx_menu::build`): a command row is greyed
    /// when its main menu item is not built yet, a check row has a check, a swatch row an icon. A label's
    /// "&" is doubled so Windows shows it. The menu lives until the next one: the pick arrives after it closes.
    pub(super) fn show_context_rows(&mut self, rows: &[crate::ctx_menu::Row]) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let (context, failed) = pop_up_rows(rows, hwnd);
        if let Some(e) = failed {
            self.banners.set("menu", format!("Context menu: {e}"));
        }
        self.popup_menu = Some(context);
    }

    /// The titles checked in the Terminal State submenu of `pane`'s right-click menu: what the menu bar's
    /// checks show for the focused pane (`sync_checks`), for the pane the menu is for.
    pub(super) fn terminal_state_on(&self, pane: PaneId) -> Vec<String> {
        let Some(p) = self.panes.get(&pane) else { return Vec::new() };
        let mode = *p.screen().term().mode();
        let screen = p.own();
        let kb = screen.keyboard();
        let mut on: Vec<String> = TOGGLES.iter().filter(|(_, _, _, flag)| mode.intersects(*flag)).map(|(label, ..)| (*label).to_string()).collect();
        on.extend(KEY_MODES.iter().filter(|(_, m)| kb.mode == *m).map(|(l, _)| (*l).to_string()));
        on.extend(KITTY_FLAGS.iter().filter(|(_, bit)| kb.kitty & bit != 0).map(|(l, _)| (*l).to_string()));
        on.extend(LEVELS.iter().filter(|(_, level)| screen.level() == *level).map(|(l, _)| (*l).to_string()));
        if screen.keys.literal {
            on.push("Literal Controls".to_string());
        }
        on
    }

    /// The Window menu's window list, in every window's menu bar: a line after the fixed
    /// items, then each terminal window by number, the focused one checked (`PT:3069-3084`,
    /// `:6480-6485`).
    pub(super) fn refresh_window_list(&mut self) {
        let focused = self.last_window.map(super::windows_ui::key);
        let items = window_list(&self.window_menu_entries(), focused, self.globals.bool("IncludeShortcutInWindowsMenu"), self.globals.int("SwitchWindowModifier"));
        let mut failed = None;
        for bar in self.menu_bars_mut() {
            if bar.window_items == items {
                continue;
            }
            let Some((sub, fixed)) = &bar.window_list else { continue };
            while sub.remove_at(*fixed).is_some() {}
            if !items.is_empty() {
                let _ = sub.append(&PredefinedMenuItem::separator());
            }
            for (k, text, checked) in &items {
                let entry = CheckMenuItem::with_id(format!("{}{k}", crate::wintitle::LIST_PREFIX), text.replace('&', "&&"), true, *checked, None);
                if let Err(e) = sub.append(&entry) {
                    failed = Some(e);
                }
            }
            bar.window_items = items.clone();
        }
        if let Some(e) = failed {
            self.banners.set("menu", format!("Window menu: {e}"));
        }
    }

    /// A window picked from the Window menu comes forward (un-minimized; a hidden hotkey
    /// window shows as its hotkey shows it). False for other ids.
    fn window_list_picked(&mut self, id: &str) -> bool {
        let Some(k) = id.strip_prefix(crate::wintitle::LIST_PREFIX).and_then(|k| k.parse::<u64>().ok()) else { return false };
        if let Some(w) = self.window_id_of_key(k) {
            self.focus_terminal_window(w);
        }
        // The pick toggled its item's check: every list is rebuilt from the windows.
        for bar in self.menu_bars_mut() {
            bar.window_items.clear();
        }
        self.refresh_window_list();
        true
    }

    /// Edit Session for the session `pane` (`PT editSession:makeKey:`): Settings opened at the
    /// profile it uses; Settings alone without a session.
    pub(super) fn edit_session(&mut self, pane: Option<PaneId>, event_loop: &ActiveEventLoop) {
        self.open_settings(event_loop, Mode::Settings);
        // iTerm2 divorces the session first (`PseudoTerminal.m:7183-7198`), here and nowhere else:
        // following the focus must not copy every pane it passes.
        if let Some(id) = pane {
            self.divorce(id);
        }
        self.point_edit_session(pane);
    }

    /// A context menu built from `entries` (`tab_menu::Entry`) as a popup at the pointer;
    /// `what` names it in an error banner. A label's "&" is doubled so Windows shows it.
    pub(super) fn show_entries(&mut self, entries: &[crate::tab_menu::Entry], what: &str) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let menu = Menu::new();
        let mut results = Vec::new();
        for e in entries {
            let item = entry_item(e, &mut results);
            results.push(menu.append(item.as_ref()));
        }
        if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
            self.banners.set("menu", format!("{what}: {e}"));
        }
        crate::platform::chrome::popup(&menu, hwnd, None);
        self.popup_menu = Some(menu);
    }

    /// A porthole's language list as a popup: `items` in order, None for a separator. The
    /// picks come back as `porthole-lang:<index>`.
    pub(super) fn show_porthole_languages(&mut self, items: &[Option<String>]) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let menu = Menu::new();
        let mut index = 0;
        let mut results = Vec::new();
        for item in items {
            results.push(match item {
                Some(name) => {
                    let r = menu.append(&MenuItem::with_id(format!("porthole-lang:{index}"), name.replace('&', "&&"), true, None));
                    index += 1;
                    r
                }
                None => menu.append(&PredefinedMenuItem::separator()),
            });
        }
        if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
            self.banners.set("menu", format!("Language menu: {e}"));
        }
        crate::platform::chrome::popup(&menu, hwnd, None);
        self.popup_menu = Some(menu);
    }

    /// The tabs that do not fit the bar, as a popup from its overflow button: each tab's title
    /// as plain text with its number, the selected tab checked (`PSM _setupCells:`). The picks
    /// come back as `tab-overflow:<index>`.
    pub(super) fn show_tab_overflow(&mut self) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let html = self.globals.bool("HTMLTabTitles");
        let menu = Menu::new();
        let mut results = Vec::new();
        for &i in &self.tab_bar.hidden {
            let Some(t) = self.tabs.get(i) else { continue };
            let look = self.tab_look(t);
            let mut title = crate::tab_layout::plain_title(&crate::tab_layout::limit_title(&look.title), html);
            // The number is 0 with `HideTabNumber` (`TAB:1303-1305`).
            if look.number > 0 && !self.globals.bool("HideTabNumber") {
                title.push_str(&format!(" ({})", look.number));
            }
            results.push(menu.append(&CheckMenuItem::with_id(format!("tab-overflow:{i}"), title.replace('&', "&&"), true, i == self.active, None)));
        }
        if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
            self.banners.set("menu", format!("Tab menu: {e}"));
        }
        crate::platform::chrome::popup(&menu, hwnd, None);
        self.popup_menu = Some(menu);
    }

    /// The Tab Color picker as a popup at the pointer: for a tab "Default" (no color) first,
    /// then a 16 by 16 swatch per color labeled "#rrggbb", then "Choose Color\u{2026}"; a group
    /// always has a color, so it has no "Default". The picks come back as `color-pick:<n>`.
    /// 13d's tab and tab group menus open it.
    pub(super) fn open_color_picker(&mut self, target: ColorTarget, swatches: Vec<crate::palette::Rgb>) {
        let Some(hwnd) = self.popup_hwnd() else { return };
        let menu = Menu::new();
        let mut results = Vec::new();
        for (n, (label, color, _)) in picker_items(&swatches, matches!(target, ColorTarget::Tab(_) | ColorTarget::Tabs(_))).into_iter().enumerate() {
            let id = format!("color-pick:{n}");
            results.push(match color {
                Some(c) => menu.append(&IconMenuItem::with_id(id, label, true, swatch_icon(c), None)),
                None => menu.append(&MenuItem::with_id(id, label, true, None)),
            });
        }
        if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
            self.banners.set("menu", format!("Tab Color menu: {e}"));
        }
        self.color_pick = Some((target, swatches));
        crate::platform::chrome::popup(&menu, hwnd, None);
        self.popup_menu = Some(menu);
    }

    /// View > Current Tab Color (`ViewMenu.CurrentTabColor`, `AD:386`): the Tab Color picker's
    /// entries for the current tab, enabled while there is one. Rebuilt when the swatches change.
    pub(super) fn refresh_tab_color_menu(&mut self) {
        let swatches = tab_layout::tab_colors(&self.globals.string("TabColorMenuOptions"));
        let has_tab = !self.tabs.is_empty();
        for bar in self.menu_bars_mut() {
            let Some(sub) = &bar.tab_color else { continue };
            sub.set_enabled(has_tab);
            if bar.tab_color_swatches == swatches {
                continue;
            }
            while sub.remove_at(0).is_some() {}
            for (n, (label, color, _)) in picker_items(&swatches, true).into_iter().enumerate() {
                let id = format!("{VIEW_COLOR_ID}{n}");
                let _ = match color {
                    Some(c) => sub.append(&IconMenuItem::with_id(id, label, true, swatch_icon(c), None)),
                    None => sub.append(&MenuItem::with_id(id, label, true, None)),
                };
            }
            bar.tab_color_swatches = swatches.clone();
        }
    }

    /// A pick from View > Current Tab Color: the Tab Color picker's pick for the current tab.
    fn view_tab_color_picked(&mut self, id: &str) -> bool {
        let Some(n) = id.strip_prefix(VIEW_COLOR_ID) else { return false };
        let Some(tab) = self.tabs.get(self.active).map(|t| t.id) else { return true };
        let swatches = tab_layout::tab_colors(&self.globals.string("TabColorMenuOptions"));
        self.color_pick = Some((ColorTarget::Tab(tab), swatches));
        self.color_picked(&format!("color-pick:{n}"));
        true
    }

    /// A pick from the Tab Color picker: "Default" clears the color, a swatch sets it, and
    /// "Choose Color\u{2026}" asks Windows' color dialog (the swatches as its custom colors;
    /// Cancel changes nothing).
    fn color_picked(&mut self, id: &str) -> bool {
        let Some(n) = id.strip_prefix("color-pick:").and_then(|n| n.parse::<usize>().ok()) else { return false };
        let Some((target, swatches)) = self.color_pick.take() else { return true };
        let Some((_, color, kind)) = picker_items(&swatches, matches!(target, ColorTarget::Tab(_) | ColorTarget::Tabs(_))).into_iter().nth(n) else { return true };
        match kind {
            PickKind::Default | PickKind::Swatch => self.apply_picked_color(target, color),
            PickKind::Choose => {
                let current = match &target {
                    ColorTarget::Tab(id) => self.tabs.iter().find(|t| t.id == *id).and_then(|t| self.tab_look(t).color),
                    ColorTarget::Tabs(ids) => ids
                        .iter()
                        .find_map(|id| self.tabs.iter().find(|t| t.id == *id))
                        .and_then(|t| self.tab_look(t).color),
                    ColorTarget::Group(g) => self.tabs.iter().find_map(|t| t.group.as_ref().and_then(|x| x.color_of(g))),
                };
                if let Some(h) = self.hwnd() {
                    match crate::platform::dialog::choose_color(h, current, &swatches) {
                        Ok(Some(c)) => self.apply_picked_color(target, Some(c)),
                        Ok(None) => {}
                        Err(e) => self.banners.set("menu", e.to_string()),
                    }
                }
            }
        }
        true
    }

    /// Colors what the picker was opened for: a tab (nothing when it has closed since), or a
    /// tab group.
    pub(super) fn apply_picked_color(&mut self, target: ColorTarget, color: Option<crate::palette::Rgb>) {
        match target {
            ColorTarget::Tab(id) => {
                if let Some(tab) = self.tabs.iter().position(|t| t.id == id) {
                    self.set_tab_color_for(tab, color);
                }
            }
            // Selected tabs still in this window (skipping closed ones; nothing if none remain).
            ColorTarget::Tabs(ids) => {
                let indices: Vec<usize> = self
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| ids.contains(&t.id))
                    .map(|(i, _)| i)
                    .collect();
                for tab in indices {
                    self.set_tab_color_for(tab, color);
                }
            }
            // A group always has a color: the picker offers no "Default" for it.
            ColorTarget::Group(g) => {
                if let Some(c) = color {
                    self.set_group_color(&g, c);
                }
            }
        }
    }

    /// A tab picked from the overflow popup is selected.
    fn tab_overflow_picked(&mut self, id: &str) -> bool {
        let Some(i) = id.strip_prefix("tab-overflow:").and_then(|i| i.parse::<usize>().ok()) else { return false };
        if i < self.tabs.len() {
            self.select_tab(i);
            self.redraw();
        }
        true
    }

    /// Whether the menu bar's check item for this label is checked (false when the item has
    /// no check mark).
    pub(super) fn menu_checked(&self, label: &str) -> bool {
        self.menu_bar.as_ref().and_then(|b| b.checks.get(label)).is_some_and(|c| c.is_checked())
    }

    /// Whether a menu bar item is enabled: the rule `install_menus` builds the bar with.
    pub(super) fn menu_enabled(item: &Item) -> bool {
        let sel = item.selector.as_str();
        !commands::status(item).unavailable() && !commands::DISABLED_IN_SESSION.contains(&sel) && !commands::DISABLED_UNDER_UV.contains(&sel)
    }

    pub(super) fn focused_is_browser(&self) -> bool {
        self.focused_id().is_some_and(|id| self.is_browser_pane(id))
    }

    /// Shows or hides the Web menu for the focused session (`MainMenuMangler`). Does nothing
    /// when visibility already matches so hot paths pay one bool comparison.
    pub(super) fn sync_web_menu(&mut self) {
        let want = want_web_menu(
            self.globals.bool("BrowserProfiles"),
            crate::commands::browser_refusal().is_none(),
            self.focused_is_browser(),
        );
        let Some(bar) = self.menu_bar.as_mut() else { return };
        if bar.web_visible == want {
            return;
        }
        bar.set_web_visible(want);
        self.redraw();
    }

    /// Cascade Windows is disabled with fewer than two windows to cascade (`canCascadeWindows`).
    /// Under Wayland it stays enabled, so a click says why it cannot work there.
    pub(super) fn sync_cascade_item(&self) {
        let Some(item) = self.menu_bar.as_ref().and_then(|b| b.cascade_item.as_ref()) else { return };
        item.set_enabled(windows_ui::cascade_item_enabled(crate::platform::window_place::session(), || self.cascadable_windows()));
    }

    /// The Maximize Active Pane check mark, after tmux's own change.
    pub(super) fn sync_maximize_check(&self) {
        let Some(bar) = &self.menu_bar else { return };
        if let Some(item) = crate::menus::items().iter().find(|i| i.selector == "maximizePane:")
            && let Some(c) = bar.checks.get(item.label())
        {
            c.set_checked(self.is_checked("maximizePane:"));
        }
    }

    /// A window moved or resized: the item is checked once the burst settles.
    pub(super) fn cascade_sync_soon(&mut self) {
        self.cascade_sync_due.get_or_insert_with(|| Instant::now() + CASCADE_SYNC_WAIT);
    }

    /// Checks the item when it is due; the next deadline otherwise.
    pub(super) fn cascade_sync_tick(&mut self) -> Option<Instant> {
        let due = self.cascade_sync_due?;
        if Instant::now() < due {
            return Some(due);
        }
        self.cascade_sync_due = None;
        self.sync_cascade_item();
        None
    }

    /// Move Tab Left and Right are disabled when no tab can trade places with the current one
    /// (`canMoveCurrentTabByOffset:`).
    fn sync_move_tab_items(&self) {
        let Some(bar) = &self.menu_bar else { return };
        for (offset, item) in &bar.move_tab_items {
            item.set_enabled(self.can_move_current_tab(*offset));
        }
    }

    /// Check marks follow the focused pane's terminal modes. The key they were synced under is
    /// kept, so `after_output` can tell when output moved something.
    pub(super) fn sync_checks(&mut self) {
        self.sync_check_marks();
        self.menu_key = Some(self.output_menu_key());
    }

    fn sync_check_marks(&mut self) {
        self.sync_web_menu();
        // Engage AI follows the administrator's switch in every window's bar (`PTA:169-171`).
        let ai_allowed = self.globals.bool(crate::ai_settings::ADMIN);
        // Explain Output follows the focused pane's selection and command marks, not the gate.
        let can_explain = self.can_explain();
        self.explain_shown = Some(can_explain);
        let tip_showing = self.tip_window.is_some();
        let cockpit_key = self.cockpit_is_key();
        self.sync_move_session_items();
        self.sync_move_tab_items();
        self.sync_cascade_item();
        let can_new_float = self.can_create_floating_pane();
        let focused = self.focused_id();
        let active_is_float = self.tabs.get(self.active).is_some_and(|t| t.floats.contains(t.focused()));
        let active_tmux = focused.is_some_and(|id| self.tmux_of(id).is_some() || self.tmux.contains_key(&id)) || !self.native_split_allowed();
        let tmux_allows_float = focused.is_some_and(|id| self.tmux_allows_float_ops(id));
        let can_float_tiled = focused.is_some_and(|id| self.can_float_tiled_pane(id));
        let can_dock = focused.is_some_and(|id| self.can_dock_floating_pane(id));
        let can_select_next = self.next_floating_pane().is_some();
        let can_move_float = active_is_float && focused.is_some_and(|id| self.float_can_move_or_resize(id));
        let has_floats = self.tabs.get(self.active).is_some_and(|t| !t.floats.is_empty());
        let moving_ids = self.plan_moving_selected_tabs_to_new_window();
        let move_selected_count = (moving_ids.len() >= 2).then_some(moving_ids.len());
        for bar in self.menu_bars_mut() {
            if let Some(item) = &bar.move_selected_tabs_to_window {
                match move_selected_count {
                    Some(n) => {
                        item.set_text(format!("Move {n} Tabs to New Window"));
                        item.set_enabled(true);
                    }
                    None => {
                        item.set_text("Move Selected Tabs to New Window");
                        item.set_enabled(false);
                    }
                }
            }
            if let Some(item) = &bar.engage_ai {
                item.set_enabled(ai_allowed && !cockpit_key);
            }
            for (item, built) in &bar.sessionless_items {
                item.set_enabled(*built && !cockpit_key);
            }
            if let Some(item) = &bar.explain_ai {
                item.set_enabled(can_explain);
            }
            if let Some(item) = &bar.tip_item {
                item.set_enabled(!tip_showing);
            }
        }
        let mode = self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).map(|p| *p.screen().term().mode());
        let Some(bar) = &self.menu_bar else { return };
        for (label, _, _, flag) in TOGGLES {
            if let Some(c) = bar.checks.get(label) {
                c.set_checked(mode.is_some_and(|m| m.intersects(flag)));
            }
        }
        let screen = self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).map(|p| p.own());
        let kb = screen.as_ref().map(|s| s.keyboard());
        let check = |label: &str, on: bool| {
            if let Some(c) = bar.checks.get(label) {
                c.set_checked(on);
            }
        };
        for (label, m) in KEY_MODES {
            check(label, kb.is_some_and(|k| k.mode == m));
        }
        for (label, bit) in KITTY_FLAGS {
            check(label, kb.is_some_and(|k| k.kitty & bit != 0));
        }
        for (label, level) in LEVELS {
            check(label, screen.as_ref().is_some_and(|s| s.level() == level));
        }
        check("Literal Controls", screen.as_ref().is_some_and(|s| s.keys.literal));
        drop(screen);
        check("Size Changes Update Profile", self.globals.bool(fonts_ui::SIZE_CHANGES_AFFECT_PROFILE));
        // Log to File: disabled with no session or an ended one, checked while logging.
        let (log_enabled, log_on) = super::log_ui::log_menu_state(self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).map(|p| (p.ended || p.exited.is_some(), p.state().log.is_some())));
        if let Some(c) = bar.checks.get("Log to File") {
            c.set_enabled(log_enabled);
        }
        check("Log to File", log_on);
        let alert_next = self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).is_some_and(|p| p.own().marks.alert_next);
        let action = self.globals.string("Mark Alert Action");
        self.refresh_named_marks();
        self.refresh_profiles_menu();
        self.refresh_scripts_menu();
        self.refresh_arrangement_menus();
        self.refresh_buried_menu();
        self.refresh_workgroups_menu();
        self.refresh_archives_menu();
        self.refresh_snippet_menus();
        self.sync_toolbelt_checks();
        self.refresh_window_list();
        self.refresh_transfer_menus();
        self.refresh_triggers_menu();
        self.refresh_tab_color_menu();
        self.menus_dirty = false;
        let browser_ok = crate::commands::browser_refusal().is_none() && self.globals.bool("BrowserProfiles");
        let focused_io = browser_ok.then(|| self.focused_id().and_then(|id| self.panes.get(&id)).and_then(|p| p.browser_io())).flatten();
        let is_browser = focused_io.is_some();
        let can_back = focused_io.is_some_and(|io| io.can_back);
        let can_forward = focused_io.is_some_and(|io| io.can_forward);
        if let Some(bar) = &self.menu_bar {
            if let Some(item) = &bar.web_open_location {
                item.set_enabled(is_browser);
            }
            if let Some(item) = &bar.web_back {
                item.set_enabled(can_back);
            }
            if let Some(item) = &bar.web_forward {
                item.set_enabled(can_forward);
            }
            if let Some(item) = &bar.web_reload {
                item.set_enabled(is_browser);
            }
            if let Some(item) = &bar.web_history {
                item.set_enabled(is_browser);
            }
        }
        let in_browser = self.focused_is_browser();
        let Some(bar) = &self.menu_bar else { return };
        for (selector, item) in &bar.browser_greyed {
            item.set_enabled(crate::browser_find::menu_enabled_on(selector, in_browser));
        }
        if let Some(item) = &bar.float_items.new_float {
            item.set_enabled(can_new_float);
        }
        if let Some(item) = &bar.float_items.move_to_float {
            item.set_enabled(can_float_tiled);
        }
        let can_zorder = active_is_float && (!active_tmux || tmux_allows_float);
        if let Some(item) = &bar.float_items.bring_to_front {
            item.set_enabled(can_zorder);
        }
        if let Some(item) = &bar.float_items.send_to_back {
            item.set_enabled(can_zorder);
        }
        if let Some(item) = &bar.float_items.select_next {
            item.set_enabled(can_select_next);
        }
        if let Some(item) = &bar.float_items.dock {
            item.set_enabled(can_dock);
        }
        for item in [&bar.float_items.move_up, &bar.float_items.move_down, &bar.float_items.move_left, &bar.float_items.move_right].into_iter().flatten() {
            item.set_enabled(can_move_float);
        }
        for item in &bar.float_items.splits {
            item.set_enabled(!active_is_float);
        }
        for selector in super::seltools_ui::CHECKED {
            let Some(item) = menus::items().iter().find(|i| i.selector == *selector) else { continue };
            if let Some(c) = bar.checks.get(item.label()) {
                c.set_checked(self.is_checked(selector));
                if *selector == "toggleFloatingPanesHidden:" {
                    c.set_enabled(has_floats);
                }
                // A web page's copy mode needs the isolated world (13x3 Task 8).
                if *selector == "toggleCopyMode:" {
                    c.set_enabled(self.copy_mode_offered());
                }
                // Show Toolbar belongs to a browser session: it is off for a terminal.
                if *selector == "browserToggleToolbar:" && crate::commands::browser_refusal().is_none() {
                    c.set_enabled(self.focused_id().is_some_and(|id| self.is_browser_pane(id)));
                }
                // Releasing a lock is always possible; taking one needs a place to pin (Wayland keeps its refusal).
                if *selector == "toggleLocationLocked:" && crate::lock_location::refusal(crate::platform::window_place::session()).is_none() {
                    c.set_enabled(self.loc_lock.is_some() || self.location_can_lock());
                }
                if *selector == "showHideNotes:" {
                    let (has_any, any_visible) = self.focused_id().and_then(|id| self.panes.get(&id)).map_or((false, false), |p| {
                        let notes = &p.own().notes.by_id;
                        (!notes.is_empty(), notes.values().any(|n| !n.hidden))
                    });
                    let (enabled, checked) = super::annotations_ui::show_annotations_state(has_any, any_visible);
                    c.set_enabled(enabled);
                    c.set_checked(checked);
                }
            }
        }
        for item in menus::shown_items().filter(|i| matches!(i.selector.as_str(), "toggleMultiLinePasteWarning:" | "promptToConvertTabsToSpacesWhenPasting:")) {
            if let (Some(c), Some(on)) = (bar.checks.get(item.label()), self.paste_checked(item.label())) {
                c.set_checked(on);
            }
        }
        for (selector, value) in super::marks_ui::CHECKS {
            let Some(item) = menus::items().iter().find(|i| i.selector == selector) else { continue };
            let on = match selector {
                "toggleAlertOnNextMark:" => alert_next,
                "toggleAlertOnMarksInOffscreenSessions:" => self.globals.bool("Alert On Marks in Offscreen Sessions"),
                _ => action == value,
            };
            if let Some(c) = bar.checks.get(item.label()) {
                c.set_checked(on);
            }
        }
    }

    /// A Win chord the hook took: key routing first (a mapping beats a menu command).
    pub(super) fn run_chord(&mut self, chord: &Chord, event_loop: &ActiveEventLoop) {
        // Win+Z undoes in the Snippets or Actions tool while it has the keyboard.
        if self.toolbelt_chord(chord) {
            return;
        }
        // A composer's own Win chords (Win+W closes a dropdown; Win+Y, Win+Alt+V, the marks,
        // the history).
        if self.composer_chord(chord) {
            return;
        }
        if self.banners.input() {
            self.redraw();
        }
        self.dispatch(crate::keyroute::press_from_chord(chord), None, None, Some(chord), event_loop);
    }

    pub(super) fn run_menu_id(&mut self, id: &str, event_loop: &ActiveEventLoop) {
        if self.tab_menu_picked(id, event_loop) {
            return;
        }
        if self.tray_picked(id) || self.view_tab_color_picked(id) || self.transfer_picked(id) || self.trigger_item_picked(id) || self.buried_picked(id) || self.script_picked(id) || self.workgroup_picked(id) || self.workgroup_file_picked(id) || self.workgroup_model_picked(id) {
            return;
        }
        if self.review_menu_picked(id, event_loop) {
            return;
        }
        if self.arrangement_picked(id) || self.window_list_picked(id) || self.archive_picked(id) {
            return;
        }
        if let Some(guid) = id.strip_prefix(PROFILE_ID) {
            return self.open_profile_from_menu(guid);
        }
        if let Some(path) = id.strip_prefix(PROFILE_ALL_ID) {
            let alt = crate::platform::input::alt_down();
            return self.open_all_from_menu(path, alt);
        }
        if self.snippet_or_action_picked(id, event_loop) || self.toolbelt_picked(id, event_loop) {
            return;
        }
        if self.tab_bar_order_picked(id) || self.chat_list_picked(id, event_loop) || self.chat_menu_picked(id, event_loop) || self.cmd_button_picked(id, event_loop) || self.inline_menu_picked(id) || self.browser_menu_picked(id, event_loop) || self.find_mode_picked(id) || self.context_picked(id, event_loop) || self.named_mark_picked(id) || self.porthole_language_picked(id) || self.tab_overflow_picked(id) || self.color_picked(id) || self.status_bar_picked(id, event_loop) {
            return;
        }
        if let Some(item) = menus::by_id(id) {
            self.run_command(item, event_loop);
        }
    }

    /// The focused pane's saved profile (a session copy's original): what new tabs,
    /// splits, and Edit Session use.
    pub(super) fn focused_guid(&self) -> Option<String> {
        let t = self.tabs.get(self.active)?;
        self.panes.get(&t.focused()).map(|p| self.store.shared_guid(&p.profile))
    }

    pub(super) fn focused_id(&self) -> Option<PaneId> {
        self.tabs.get(self.active).map(|t| t.focused())
    }

    /// Runs one iTerm2 menu command. Commands owned by a later milestone do nothing.
    pub(super) fn run_command(&mut self, item: &'static Item, event_loop: &ActiveEventLoop) {
        if item.path.first().is_some_and(|p| p == "Web") && !self.globals.bool("BrowserProfiles") {
            return;
        }
        // A key, the palette or a binding never reaches an AI item the menu hides (iTerm2 98339d24f).
        if crate::ai_gate::hidden_when_llm_off(&item.selector) && !crate::ai_gate::llm_allowed(&self.globals) {
            return;
        }
        if commands::status(item).unavailable() {
            // A missing piece of this OS (the browser engine, Lock Location under Wayland) says so, shown
            // and logged, so a key binding or the palette never fails in silence.
            if let commands::Status::NotApplicable(why) = commands::status(item) && why.contains(" is not available on ") {
                crate::rlog!("{}", why);
                self.banners.set("menu", why.to_string());
            }
            return;
        }
        crate::dlog!("menu command {}", crate::dlog::name(&item.selector));
        // Find in front of Settings is Settings' own (its search field), never the terminal behind it.
        let settings_key = self.settings.as_ref().is_some_and(|w| Some(w.id()) == self.key_aux);
        match crate::settings_search::find_route(&item.selector, item.label(), settings_key) {
            crate::settings_search::FindRoute::Terminal => {}
            crate::settings_search::FindRoute::FocusSearch => {
                if let Some(w) = self.settings.as_mut() {
                    w.focus_search();
                }
                return;
            }
            crate::settings_search::FindRoute::Nothing => return,
        }
        // Cmd-W in Settings or another panel closes that window, never the terminal behind it.
        if let Some(id) = super::key_window_close(&item.selector, self.key_aux, crate::platform::keys::CMD_IS_A_KEY) {
            self.key_aux = None;
            return <App as winit::application::ApplicationHandler<UserEvent>>::window_event(self, event_loop, id, winit::event::WindowEvent::CloseRequested);
        }
        let label = item.label();
        let window = self.gpu.as_ref().map(|g| g.window.clone());
        if self.paste_command(&item.selector, label) {
            return self.sync_checks();
        }
        if self.run_find_command(&item.selector, label) || self.run_seltools_command(&item.selector) || self.run_copymode_command(&item.selector) || self.run_fold_command(&item.selector) || self.run_view_command(&item.selector) || self.run_note_command(&item.selector, event_loop) {
            return self.relayout();
        }
        let sel = item.selector.as_str();
        // The Cockpit's command bar has no session behind it: Engage AI, Advanced Paste and
        // Command History would act on whichever terminal is focused elsewhere (iTerm2 F-370, F-377).
        if crate::cockpit::sessionless_refused(sel) && self.cockpit_is_key() {
            return;
        }
        // Make Text Bigger, Smaller, Normal Size, Copy and Paste reach a browser pane's page.
        if self.browser_command(sel) {
            return;
        }
        // Commands that change the terminal itself act on the pane's own screen, and do
        // nothing on a replaying pane (iTerm2 sends them to the shell-less replay view).
        if crate::replay::blocks_command(sel)
            && let Some(id) = self.focused_id() {
                if self.panes.get(&id).is_some_and(|p| p.replay.is_some()) {
                    return;
                }
                self.end_view(id);
            }
        if self.run_trigger_command_menu(&item.selector, event_loop) {
            return self.relayout();
        }
        if self.run_mark_command(&item.selector, event_loop) {
            self.sync_checks();
            return self.relayout();
        }
        match item.selector.as_str() {
            "showAbout:" => self.show_about(event_loop),
            "showPrefWindow:" => self.open_settings(event_loop, Mode::Settings),
            "checkForUpdatesFromMenu:" => self.check_for_updates(true),
            // Help pages and the license file: fixed targets, the page through the one guard.
            "copyModeShortcuts:" => self.open_help_page(crate::menu_tips::COPY_MODE_URL),
            "openSourceLicenses:" => {
                let dir = crate::platform::paths::local_dir();
                // The folder goes through the one path judge (a redirected LocalAppData on a share is refused).
                match crate::localfs::judge_io(&dir).and_then(|d| crate::licenses::write_to(&d, crate::licenses::text())) {
                    Ok(path) => {
                        if let Err(e) = crate::localfs::open_with_shell(&path, None, false) {
                            self.banners.set("action", format!("Could not open the license list: {e}"));
                        }
                    }
                    Err(e) => self.banners.set("action", format!("Could not write the license list: {e}")),
                }
            }
            "showTipOfTheDay:" => self.show_tip_from_menu(event_loop),
            "makeScreenshot:" => self.make_screenshot(event_loop),
            "renderSelection:" => self.render_selection(),
            "findGlobally:" => self.open_global_find(event_loop),
            "openQuickly:" => self.open_quickly(event_loop),
            "installPythonRuntime:" => self.install_python_runtime(),
            "sshDisconnect:" => {
                if let Some(id) = self.focused_id() {
                    self.ssh_disconnect(id);
                }
            }
            "downloadFiles:" => self.download_files(event_loop),
            "toggleRemoteHostCanControlIterm2:" => self.toggle_remote_host_control(),
            "installClaudeCodeIntegration:" | "reinstallClaudeCodeIntegration:" => self.install_claude_code(event_loop),
            "uninstallClaudeCodeIntegration:" => self.uninstall_claude_code(),
            "revealScriptsInFinder:" => self.reveal_scripts_folder(),
            "newPythonScript:" => self.new_python_script(event_loop),
            "openREPL:" => self.open_repl(),
            "importScript:" => self.import_scripts(),
            "exportScript:" => self.export_scripts(event_loop),
            "openDependencyEditor:" => self.open_dependency_editor(event_loop),
            "openScriptConsole:" => self.open_script_console(event_loop),
            "showSuppressedAlerts:" => self.show_suppressed_alerts(event_loop),
            "editCurrentSession:" => self.edit_session(self.focused_id(), event_loop),
            "showBookmarkWindow:" => self.open_settings(event_loop, Mode::Profiles),
            "openSplitHorizontallySheet:" => self.open_split_panel(event_loop, false),
            "openSplitVerticallySheet:" => self.open_split_panel(event_loop, true),
            "terminate:" => self.quit(event_loop),
            "moveTabToNewWindow:" if self.layout_allowed(crate::winmodel::LayoutOp::MoveTab) => self.move_tab_to_new_window(),
            "moveSelectedTabsToNewWindow:" if self.layout_allowed(crate::winmodel::LayoutOp::MoveTab) => {
                let ids = self.multi_selected_tab_ids();
                self.move_tabs_to_new_window(&ids, None, event_loop);
            }
            // Disabled while a pick is on (`PTYTextView.m:587-591`).
            "movePane:" => {
                if self.pane_move.is_none()
                    && let Some(pane) = self.tabs.get(self.active).map(|t| t.focused()) {
                        self.start_pane_move(pane, true, event_loop);
                    }
            }
            "moveSessionToWindow:" if self.layout_allowed(crate::winmodel::LayoutOp::MovePane) => self.move_session_to_window(),
            "moveSessionToTab:" if self.layout_allowed(crate::winmodel::LayoutOp::MovePane) => self.move_session_to_tab(),
            "moveSessionToFloatingPane:" => self.float_active_tiled_pane(),
            "bringFloatingPaneToFront:" => self.raise_active_float(true),
            "sendFloatingPaneToBack:" => self.raise_active_float(false),
            "selectNextFloatingPane:" => self.select_next_floating_pane(),
            "dockFloatingPane:" => self.dock_active_float(),
            "toggleFloatingPanesHidden:" => self.toggle_floating_panes_hidden(),
            "moveFloatingPaneUp:" => self.move_active_float(0, -1),
            "moveFloatingPaneDown:" => self.move_active_float(0, 1),
            "moveFloatingPaneLeft:" => self.move_active_float(-1, 0),
            "moveFloatingPaneRight:" => self.move_active_float(1, 0),
            "mergeAllWindows:" if self.layout_allowed(crate::winmodel::LayoutOp::MoveTab) => self.merge_all_windows(),
            "moveTabToNewWindow:" | "moveSelectedTabsToNewWindow:" | "moveSessionToWindow:" | "mergeAllWindows:" => {}
            "arrangeHorizontally:" => self.arrange_windows_horizontally(),
            "cascadeWindows:" => self.cascade_windows(),
            s if self.broadcast_command(s) => {}
            "togglePinHotkeyWindow:" => {
                if let Some(g) = self.hotkey.as_ref().map(|h| h.guid.clone()) {
                    self.toggle_pin_hotkey(&g);
                }
            }
            "toggleSizeLocked:" => self.toggle_lock(false),
            "toggleLockSplitPaneWidth:" => self.toggle_width_lock(),
            "toggleLayoutLocked:" => self.toggle_lock(true),
            "toggleLocationLocked:" => self.toggle_location_lock(),
            "browserToggleToolbar:" => self.browser_toggle_toolbar(),
            "decreaseHeight:" => self.resize_window_by_cell(crate::winmodel::Resize::Height(-1)),
            "increaseHeight:" => self.resize_window_by_cell(crate::winmodel::Resize::Height(1)),
            "decreaseWidth:" => self.resize_window_by_cell(crate::winmodel::Resize::Width(-1)),
            "increaseWidth:" => self.resize_window_by_cell(crate::winmodel::Resize::Width(1)),
            "editWindowTitle:" => self.open_title_prompt(event_loop, false),
            "editTabTitle:" => self.open_title_prompt(event_loop, true),
            "duplicateWindow:" => self.duplicate_window(),
            "closeTerminalWindow:" => {
                if let Some(id) = self.current_window() {
                    self.close_window(id, event_loop);
                }
            }
            "hideOtherApplications:" => {
                crate::platform::app_events::hide_others();
            }
            "unhideAllApplications:" => {
                crate::platform::app_events::show_all();
            }
            "hide:" | "performMiniaturize:" => {
                if item.selector == "hide:" && crate::platform::app_events::hide_app() {
                    // The whole app is hidden.
                } else if let Some(g) = self.gpu.as_ref().filter(|_| window.is_some()) {
                    g.minimize_window(true);
                }
            }
            "performZoom:" => self.zoom_window(),
            "toggleFullScreenMode:" => {
                let entering = window.as_ref().is_some_and(|w| !crate::platform::window::is_full_screen(w));
                // The border goes in full screen and comes back after it, size change or not.
                self.toggle_fullscreen();
                // Entering full screen flashes the tab bar (`PseudoTerminal+WindowStyle.m:857`).
                if entering {
                    self.flash_tab_bar();
                }
            }
            "toggleFullScreenTabBar:" => self.toggle_full_screen_tab_bar(),
            "toggleUseTransparency:" => self.toggle_use_transparency(),
            "toggleDisableTransparencyForActiveWindow:" => self.toggle_disable_for_key_window(),
            "setWindowStyle:" => {
                if let Some((id, _)) = crate::frames::MENU.iter().find(|(_, n)| *n == label) {
                    self.apply_window_style(*id, true);
                }
            }
            "arrangeInFront:" => {
                if let Some(w) = &window {
                    w.focus_window();
                }
            }
            // New Tab appends; from a group's last tab it joins that group (`AD newTabAtIndex:`).
            "newSession:" => {
                // From a tmux window iTerm2 asks what kind of tab (`AD newTabAtIndex:didMakeSession:`).
                if self.tmux_new(false, true).is_none() {
                    self.new_tab_local(self.active);
                }
            }
            "newWindow:" => {
                self.pane_move_event(pane_move_ui::PickEvent::NewSession { by_person: true });
                if self.tmux_new(true, true).is_none() {
                    self.new_window(event_loop, None);
                }
            }
            "detachTmux:" => self.tmux_request_detach(),
            "newPsmuxSession:" => self.start_tmux_session(crate::tmux_launch::Kind::Psmux, event_loop),
            "newWslTmuxSession:" => self.start_tmux_session(crate::tmux_launch::Kind::WslTmux, event_loop),
            // A replay view cannot be buried (`textViewCanBury`, `PS:14820-14822`): refused
            // while the tab holds a replaying pane or the focused pane is a loaded recording.
            "bury:" => {
                if let Some(id) = self.focused_id().filter(|id| !self.bury_refused(*id)) {
                    self.bury_pane(id);
                }
            }
            "previousWorkgroupPeer:" | "nextWorkgroupPeer:" => {
                if let Some(id) = self.focused_id() {
                    self.peer_offset(id, if item.selector == "nextWorkgroupPeer:" { 1 } else { -1 });
                }
            }
            "exitWorkgroup:" => {
                if let Some(id) = self.focused_id() {
                    self.exit_workgroup(id);
                }
            }
            "openDashboard:" => self.open_tmux_dashboard(event_loop),
            "performNaturalLanguageQuery:" => self.engage_ai(event_loop),
            "makeDefaultTerminal:" => self.make_default_terminal(),
            "unmakeDefaultTerminal:" => self.unmake_default_terminal(),
            "removeRecentProfilesFromDockMenu:" => self.remove_recent_profiles(),
            "explainOutputWithAI:" => self.explain_output(event_loop),
            "revealCockpit:" => self.reveal_cockpit(event_loop),
            "openAIChats:" => self.open_ai_chats(event_loop),
            "openAIChat:" => self.open_ai_chat(event_loop),
            "toggleTmuxPausePane:" => self.tmux_toggle_pause(),
            "forceDetachTmux:" => self.tmux_force_detach(),
            "newTmuxWindow:" => {
                self.tmux_new(true, false);
            }
            "newTmuxTab:" => {
                self.tmux_new(false, false);
            }
            "newSessionAlternate:" => {
                // The same question; Use Default Profile opens where this would.
                if self.tmux_new_as(false, true, LocalTab::After).is_none() {
                    self.new_tab_after(self.active);
                }
            }
            // From a tmux session both make a tmux window or tab, no question (`IC:332-343`).
            "newWindowWithSameProfile:" => {
                if self.tmux_new(true, false).is_none() {
                    let g = self.focused_guid();
                    self.new_window(event_loop, g.as_deref());
                }
            }
            "duplicateTab:" => self.duplicate_tab(self.active),
            "duplicateSession:" => self.duplicate_session(),
            "newSessionWithSameProfile:" => {
                if self.tmux_new(false, false).is_none() {
                    let g = self.focused_guid();
                    self.new_tab(g.as_deref());
                }
            }
            "splitVertically:" => self.split_current(Axis::Row),
            "splitHorizontally:" => self.split_current(Axis::Column),
            "newFloatingPaneWithCurrentProfile:" => self.new_floating_pane_with_current_profile(),
            "runCoprocess:" => self.open_coprocess_prompt(event_loop),
            "stopCoprocess:" => {
                if let Some(id) = self.focused_id() {
                    self.stop_coprocess(id);
                }
            }
            "closeCurrentSession:" => {
                // Close counts as using Termurion (`AD:2728`): no grace period after it.
                self.note_interaction();
                if let Some(id) = self.focused_id().filter(|_| self.layout_allowed(crate::winmodel::LayoutOp::ClosePane)).filter(|id| self.confirm_close(close_ui::Closing::Session(*id))) {
                    self.close_session_undoable(id, event_loop);
                }
            }
            "closeCurrentTab:" => self.close_tab_at(self.active, event_loop),
            "undoCloseSession:" => self.undo_close(),
            "saveWindowArrangement:" => self.open_save_arrangement(event_loop, true),
            "saveCurrentWindowAsArrangement:" => self.open_save_arrangement(event_loop, false),
            "importWindowArrangement:" => self.load_arrangement_file(),
            "changeProfileInArrangement:" => self.open_settings_page(event_loop, crate::settings_ui::Page::Arrangements),
            // A session whose shell has exited restarts at once (asking first when it left programs
            // running; `restart_step`); a running one asks first
            // (`restartSessionWithConfirmation:`), once: iTerm2's question is modal, so a
            // second pick while the pane's question waits does nothing. The API's
            // RestartSession never asks.
            "restartSession:" => {
                if let Some(id) = self.focused_id() {
                    if self.restart_via(id, crate::session_end::Via::Menu) == crate::session_end::RestartStep::Now {
                        self.explain_refused_member(id);
                    }
                }
            }
            "copy:" => {
                if self.composer_copy_menu() {
                    return;
                }
                if let Some(id) = self.focused_id() {
                    self.copy_selection(id);
                    // Copy after a drag a program took as mouse reports (iTerm2's Cmd-C).
                    self.frustration_copy(id);
                }
            }
            "print:" => {
                let what = match label {
                    "Selection" => crate::print::What::Selection,
                    "Buffer" => crate::print::What::Buffer,
                    _ => crate::print::What::Screen,
                };
                if let Some(id) = self.focused_id() {
                    self.print(id, what);
                }
            }
            "paste:" => {
                if !self.composer_paste_menu() {
                    self.paste();
                }
            }
            "pasteOptions:" => {
                if self.composer_advanced_paste_menu() {
                    return;
                }
                if let Some(id) = self.focused_id() {
                    self.open_advanced_paste(event_loop, id, None);
                }
            }
            "openPasteHistory:" => self.open_paste_history(event_loop),
            "openCommandHistory:" => self.open_command_history(event_loop),
            // View > Show Composer: disabled (does nothing) while the session wants an Auto
            // Composer (`PT:14153`).
            "compose:" => {
                if let Some(id) = self.focused_id().filter(|id| !self.should_show_auto_composer(*id)) {
                    self.compose(id);
                }
            }
            "toggleAutoComposer:" => self.toggle_auto_composer(),
            "startStopLogging:" => self.start_stop_logging(),
            "debugLogging:" => self.toggle_debug_logging(),
            "toggleSecureInput:" => self.toggle_secure_keyboard(),
            "saveRetrospectiveDebugLogs:" => self.save_retrospective_logs(),
            #[cfg(debug_assertions)]
            "captureNextMetalFrame:" => super::gpu_capture::arm(),
            "saveArchive:" => self.save_archive_menu(),
            "restoreArchive:" => self.restore_archive(None),
            "openDirectories:" => self.open_recent_dirs(event_loop),
            "openAutocomplete:" => match self.focused_id().filter(|p| self.is_browser_pane(*p)) {
                Some(pane) => self.browser_fill_all(pane),
                None => self.open_autocomplete(),
            },
            "toggleShowClippings:" => self.toggle_clippings(),
            "toggleShowInlineChat:" => self.toggle_inline_chat(),
            "toggleToolbeltVisibility:" => self.toggle_toolbelt(),
            "setDefaultToolbeltWidth:" => self.set_default_toolbelt_width(),
            "toggleAutoCommandHistory:" => {
                let on = !self.globals.bool("AutoCommandHistory");
                self.globals.set("AutoCommandHistory", toml::Value::Boolean(on));
                self.save_globals();
                if !on {
                    self.completion = None;
                }
                self.menus_dirty = true;
            }
            "pasteSelection:" => {
                let text = self.tabs.get(self.active).and_then(|t| self.panes.get(&t.focused())).and_then(|p| p.screen().selection_text());
                if let (Some(text), Some(id)) = (text, self.focused_id()) {
                    self.user_paste(id, &text, crate::broadcast::Write::Paste);
                }
            }
            "selectAll:" => {
                if let Some(p) = self.focused_pane() {
                    // A selected command restricts Select All to its rows (`TV:3793-3814`).
                    let region = if p.state().live.is_none() { p.search_region() } else { None };
                    let (history, lines, cols) = {
                        let screen = p.screen();
                        let term = screen.term();
                        (term.grid().history_size(), term.screen_lines(), term.columns())
                    };
                    let (first, last) = crate::cmdsel::select_all_lines(region, history, lines);
                    let top = Point::new(Line(first), Column(0));
                    let bottom = Point::new(Line(last), Column(cols - 1));
                    let mut sel = Selection::new(SelectionType::Lines, top, Side::Left);
                    sel.update(bottom, Side::Right);
                    p.set_selection(Some(sel), crate::seltext::Mode::Line);
                }
                // iTerm2 copies after Select All as it does after any selection (`TV:3811`).
                if let Some(id) = self.focused_id() {
                    self.copy_on_selection(id);
                }
            }
            "clearBuffer:" => self.clear_or_reset(true),
            "copyPerformanceStats:" => self.copy_performance_stats(),
            "gpuRendererAvailability:" => self.gpu_renderer_availability(),
            "clearInstantReplay:" => self.clear_instant_replay(),
            "exportRecording:" => self.export_recording_menu(),
            "loadRecording:" => self.import_recording_dialog(),
            // Window > Password Manager: no account, the window's current session
            // (`openPasswordManager:`, `AD:2815-2819`).
            "openPasswordManager:" => self.open_password_manager(None, None),
            // Disabled while the focused pane replays (`PT:13940-13941`).
            "irPrev:" => {
                if self.focused_id().and_then(|id| self.panes.get(&id)).is_some_and(|p| p.replay.is_none()) {
                    self.ir_advance(-1, event_loop);
                }
            }
            "clearScrollbackBuffer:" => {
                if let Some(id) = self.focused_id()
                    && let Some(p) = self.panes.get_mut(&id)
                {
                    p.screen().clear(true);
                    self.tmux_clear_history(id);
                }
            }
            "reset:" => self.clear_or_reset(false),
            "terminalStateReset:" => self.focused_pane().map_or((), |p| p.screen().soft_reset()),
            "resetCharset:" => {
                if let Some(p) = self.focused_pane() {
                    let mut screen = p.screen();
                    let term = screen.term_mut();
                    term.configure_charset(CharsetIndex::G0, StandardCharset::Ascii);
                    term.set_active_charset(CharsetIndex::G0);
                }
            }
            "terminalStateToggleLiteralMode:" => {
                if let Some(p) = self.focused_pane() {
                    let mut screen = p.screen();
                    screen.keys.literal = !screen.keys.literal;
                }
            }
            "terminalStateSetEmulationLevel:" => {
                if let (Some((_, level)), Some(p)) = (LEVELS.iter().find(|l| l.0 == label), self.focused_pane()) {
                    p.screen().set_level(*level);
                }
            }
            s if s.starts_with("terminalStateToggle") && KEY_MODES.iter().any(|m| m.0 == label) => {
                if let (Some((_, mode)), Some(p)) = (KEY_MODES.iter().find(|m| m.0 == label), self.focused_pane()) {
                    p.screen().set_key_mode(*mode);
                }
            }
            s if s.starts_with("terminalStateToggle") && KITTY_FLAGS.iter().any(|m| m.0 == label) => {
                if let (Some((_, bit)), Some(p)) = (KITTY_FLAGS.iter().find(|m| m.0 == label), self.focused_pane()) {
                    p.screen().toggle_kitty_flag(*bit);
                }
            }
            s if s.starts_with("terminalStateToggle") => {
                if let Some((_, on, off, flag)) = TOGGLES.iter().find(|t| t.0 == label)
                    && let Some(p) = self.focused_pane() {
                        let now = p.screen().term().mode().intersects(*flag);
                        p.screen().feed(if now { off.as_bytes() } else { on.as_bytes() });
                    }
            }
            "biggerFont:" => self.adjust_font_size(1),
            "smallerFont:" => self.adjust_font_size(-1),
            "returnToDefaultSize:" => self.return_to_default_size(),
            "toggleSizeChangesAffectProfile:" => {
                let on = !self.globals.bool(fonts_ui::SIZE_CHANGES_AFFECT_PROFILE);
                self.globals.set(fonts_ui::SIZE_CHANGES_AFFECT_PROFILE, toml::Value::Boolean(on));
                self.save_globals();
                self.menus_dirty = true;
            }
            "maximizePane:" => self.toggle_maximize(),
            "nextTab:" => self.step_tab(true),
            "previousTab:" => self.step_tab(false),
            "moveTabLeft:" => self.move_active_tab(-1),
            "moveTabRight:" => self.move_active_tab(1),
            "nextTabGroup:" => self.select_tab_group(1),
            "previousTabGroup:" => self.select_tab_group(-1),
            "addTabToNewGroupAction:" => {
                if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
                    self.add_tab_to_new_group(event_loop, id);
                }
            }
            "addTabToNewSubgroupAction:" => {
                if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
                    self.add_tab_to_new_subgroup(event_loop, id);
                }
            }
            "removeTabFromGroupAction:" => {
                if let Some(id) = self.tabs.get(self.active).map(|t| t.id) {
                    self.remove_tab_from_group(id);
                }
            }
            "selectPaneUp:" | "selectPaneDown:" | "selectPaneLeft:" | "selectPaneRight:" => {
                let dir = match item.selector.as_str() {
                    "selectPaneUp:" => Dir::Up,
                    "selectPaneDown:" => Dir::Down,
                    "selectPaneLeft:" => Dir::Left,
                    _ => Dir::Right,
                };
                self.select_pane_dir(dir);
            }
            "nextPane:" | "previousPane:" => {
                self.step_pane(item.selector == "nextPane:");
            }
            "movePaneDividerUp:" | "movePaneDividerDown:" | "movePaneDividerLeft:" | "movePaneDividerRight:" => {
                let dir = match item.selector.as_str() {
                    "movePaneDividerUp:" => Dir::Up,
                    "movePaneDividerDown:" => Dir::Down,
                    "movePaneDividerLeft:" => Dir::Left,
                    _ => Dir::Right,
                };
                if let Some(t) = self.tabs.get_mut(self.active) {
                    let focused = t.focused();
                    // iTerm2 moves the divider on that side; failing that, the one on the other side.
                    let opposite = match dir {
                        Dir::Up => Dir::Down,
                        Dir::Down => Dir::Up,
                        Dir::Left => Dir::Right,
                        Dir::Right => Dir::Left,
                    };
                    if !t.layout.nudge(focused, dir, NUDGE) {
                        let _ = t.layout.nudge(focused, opposite, -NUDGE);
                    }
                }
            }
            "arrangeSplitPanesEvenly:" => {
                if let Some(t) = self.tabs.get_mut(self.active) {
                    t.layout.even();
                }
            }
            "saveContents:" | "saveDocumentAs:" => self.save_text(item.selector == "saveDocumentAs:"),
            "installShellIntegration:" => self.install_shell_integration(),
            "showHelp:" => self.open_help_page(crate::links::REPO),
            _ => {}
        }
        self.apply_fonts();
        self.sync_checks();
        self.relayout();
    }

    /// Opens a fixed help page through the one guard; a refusal or failure shows in the banner.
    fn open_help_page(&mut self, target: &str) {
        match crate::semantic::guard_open(target, false) {
            crate::semantic::Run::Open(url) => {
                if let Err(e) = super::semantic_ui::shell_open(&url, false) {
                    self.banners.set("action", format!("Could not open {url}: {e}"));
                }
            }
            crate::semantic::Run::Blocked(why) => self.banners.set("action", why),
            _ => {}
        }
    }

    /// Shell > Save Contents (`PseudoTerminal.m:13752`) and Save Selected Text (`PTYTextView.m:4382`):
    /// the dialog has iTerm2's "Include timestamps" check box, remembered; Save Contents also
    /// offers Rich Text. Saving the selected text with nothing selected saves the contents.
    fn save_text(&mut self, selection_only: bool) {
        use crate::save_panel::{self as sp, Format};
        let Some(id) = self.tabs.get(self.active).map(|t| t.focused()) else { return };
        let Some(p) = self.panes.get(&id) else { return };
        let selected = if selection_only { p.screen().selection_text().filter(|t| !t.is_empty()) } else { None };
        if selected.is_none() && p.screen().all_text().trim().is_empty() {
            return;
        }
        let now = crate::stamps::local(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()));
        let (name, formats): (String, &[Format]) = if selection_only { (sp::log_filename(&now), &[Format::Text]) } else { (sp::session_filename(&now), &[Format::Text, Format::Rtf]) };
        let initial_dir = sp::remembered_directory(&self.globals);
        let Some(pick) = sp::pick(self.hwnd(), &name, formats, self.globals.bool(sp::TIMESTAMPS_KEY), initial_dir.as_ref()) else { return };
        self.globals.set(sp::TIMESTAMPS_KEY, toml::Value::Boolean(pick.timestamps));
        sp::remember_directory(&mut self.globals, true, pick.path.path());
        self.save_globals();
        let Some(p) = self.panes.get(&id) else { return };
        let bytes = match (pick.format, selected) {
            (Format::Rtf, _) => {
                let screen = p.screen();
                let grid = screen.term().grid();
                let (top, last) = (-(grid.history_size() as i32), grid.screen_lines() as i32 - 1);
                let mut rows = crate::styled_copy::runs_of_lines(&screen, top, last);
                rows.truncate(screen.all_text().lines().count());
                if pick.timestamps {
                    sp::stamp_rows(&mut rows, &sp::all_text_times(&screen), screen.palette.fg, screen.palette.bg);
                }
                drop(screen);
                let font = self.profile_of(id).map(|pr| pr.font("Normal Font")).unwrap_or(crate::profile::FontSpec { family: "Cascadia Mono".into(), size_pt: 12.0, features: Default::default() });
                crate::styled_copy::rtf(&rows, &font.family, font.size_pt, crate::styled_copy::StyleOptions::from_globals(&self.globals)).into_bytes()
            }
            (Format::Text, Some(text)) if pick.timestamps => sp::stamp_lines(&text, &crate::styled_copy::selection_line_times(&*p.screen())).into_bytes(),
            (Format::Text, Some(text)) => text.into_bytes(),
            (Format::Text, None) if pick.timestamps => {
                let screen = p.screen();
                sp::stamp_lines(&screen.all_text(), &sp::all_text_times(&screen)).into_bytes()
            }
            (Format::Text, None) => p.screen().all_text().into_bytes(),
        };
        match crate::localfs::write(&pick.path, bytes) {
            Ok(()) => self.banners.clear("save-text"),
            Err(e) => self.banners.set_clearing("save-text", format!("Could not save {}: {e}", pick.path.path().display())),
        }
    }

    pub(super) fn quit(&mut self, event_loop: &ActiveEventLoop) {
        // The question is modal, so a second system quit can arrive while it shows: the one
        // question and the one reply stand for both.
        if self.quit_asking {
            return;
        }
        let pending = self.prefs_exit_pending;
        self.quit_asking = true;
        let ok = !pending && self.confirm_close(close_ui::Closing::App);
        self.quit_asking = false;
        crate::host_base::log(&format!("quit: settings question pending {pending}, confirmed {ok}"));
        if ok {
            self.quit_confirmed(event_loop);
        } else if !pending {
            // Refused: the system's quit stops waiting. A pending settings question answers later.
            crate::platform::app_events::answer_terminate(false);
        }
    }

    /// What a quit writes and what it does with the shells, asking nothing: Quit after its
    /// question, and a signal.
    fn quit_write_out(&mut self) {
        crate::host_client::after_goodbye(self.host.clone(), || {
            self.save_pending_settings();
            // Before any window closes, so the saved state holds every window.
            self.save_state_for_quit();
            self.flush_notes();
        });
        let keep = self.keep_jobs_on_quit();
        self.save_all_window_frames();
        self.clear_undo();
        if let Some(h) = self.hwnd() {
            crate::platform::notify::remove(h);
        }
        if self.save_due.is_some() {
            self.save_now();
        }
        // Logs are written out while the panes still hold them: `leave_host` empties the panes.
        self.finish_archives(!keep, std::time::Duration::from_secs(5));
        self.close_all_logs();
        self.leave_host(keep);
        self.give_back_all();
        self.panes.clear();
        self.focus_order.clear();
    }

    /// A signal asked Termurion to end (`UserEvent::SignalQuit`): what a confirmed Quit does, with
    /// no question. The signal's thread gives it longer once `started` is set, and ends the process
    /// once `done` is.
    pub(super) fn signal_quit(&mut self, progress: &crate::host_client::QuitProgress) {
        progress.started.store(true, std::sync::atomic::Ordering::Release);
        // A quit that waits for the settings folder's question has written out already.
        if !self.prefs_exit_pending {
            // Before the first window nothing is restored yet: a write would empty the saved state.
            if self.gpu.is_some() {
                self.quit_write_out();
                self.prefs_before_exit(false);
                self.catalog_flush();
            } else if let Some(host) = self.host.take() {
                host.close();
            }
        }
        self.quitting = true;
        super::teardown_process();
        progress.done.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Keeps what a signal's time limit falls back on in step with the settings.
    pub(super) fn tick_signal_quit(&self) {
        if self.host.is_some() {
            SIGNAL_KEEPS_JOBS.store(self.keep_jobs_on_quit(), std::sync::atomic::Ordering::Release);
        }
    }

    /// Quit once confirmed (the restart after Import All asks nothing).
    pub(super) fn quit_confirmed(&mut self, event_loop: &ActiveEventLoop) {
        // Already ending, waiting for the settings folder's quit question.
        if self.prefs_exit_pending {
            return;
        }
        crate::rlog!("quit confirmed with {} windows", self.registry.order().len());
        self.quit_write_out();
        let exits = self.prefs_before_exit(true);
        crate::host_base::log(&format!("quit: exits now {exits}"));
        if exits {
            self.catalog_flush();
            self.quitting = true;
            crate::platform::app_events::answer_terminate(true);
            event_loop.exit();
            start_quit_backstop();
        }
    }

    /// The rectangles the active tab shows (only the zoomed pane when one is zoomed).
    /// Each shown pane's terminal rectangle (Clippings and the inline chat take the right of it).
    pub(super) fn visible(&self, tab: &Tab) -> Vec<(PaneId, Rect)> {
        let area = self.pane_area_for(tab);
        let mut out: Vec<(PaneId, Rect)> = if tab.tmux_floats_only() {
            Vec::new()
        } else {
            crate::layout::only_live(visible_rects(&tab.layout, tab.zoomed, area, self.gap()), |id| self.panes.contains_key(&id))
                .into_iter()
                .map(|(id, r)| (id, self.gutter_split(id, self.pane_bar_split(tab, id, r).0).0))
                .collect()
        };
        if self.floats_visible(tab) {
            for f in &tab.floats.list {
                if !f.hidden_by_tmux && self.panes.contains_key(&f.pane) {
                    let full = self.float_rect(tab, f, area);
                    let inner = self.float_inner_rect(full);
                    let rect = self.gutter_split(f.pane, self.pane_bar_split(tab, f.pane, inner).0).0;
                    out.push((f.pane, rect));
                }
            }
        }
        out
    }
}

/// `keep_jobs_on_quit` as the app last saw it (`tick_signal_quit`).
pub(super) static SIGNAL_KEEPS_JOBS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// How long a confirmed quit waits for the event loop to return.
const QUIT_BACKSTOP: std::time::Duration = std::time::Duration::from_secs(5);

/// A confirmed quit always ends the process: a loop that never returns (seen on macOS with a
/// panel still open) is ended after a while, with a line in the log. Called right after
/// `event_loop.exit()`, from the menu's Quit and from the settings folder question's answer.
pub(super) fn start_quit_backstop() {
    quit_backstop(QUIT_BACKSTOP, &super::LOOP_ENDED, || {
        crate::host_base::log("quit: the event loop did not end; ending the process");
        // Off the UI thread: what needs that thread fails quietly, and the process end undoes it.
        super::teardown_process();
        std::process::exit(0);
    });
}

/// Runs `end` after `after` unless `ended` is set by then (the event loop returned).
fn quit_backstop(after: std::time::Duration, ended: &'static std::sync::atomic::AtomicBool, end: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(after);
        // Claimed with a swap: the UI thread and this one never both run the teardown.
        if !ended.swap(true, std::sync::atomic::Ordering::SeqCst) {
            end();
        }
    });
}

/// View > Current Tab Color: its title (`ViewMenu.CurrentTabColor`) and the ids of its entries.
pub(super) const VIEW_TAB_COLOR: &str = "Current Tab Color";
const VIEW_COLOR_ID: &str = "view-tab-color:";

/// What the Tab Color picker colors: a tab by its stable `Tab.id`, or a tab group by its id.
/// 13d's menus build them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ColorTarget {
    Tab(u64),
    Tabs(Vec<u64>),
    Group(String),
}

/// The right click's pop-up for `rows` on window `view`: built and handed to the platform (on
/// Linux it is queued for that window's overlay). The menu is kept by the caller while it shows.
pub(super) fn pop_up_rows(rows: &[crate::ctx_menu::Row], view: isize) -> (Menu, Option<muda::Error>) {
    let (context, failed) = context_menu(rows);
    crate::platform::chrome::popup(&context, view, None);
    (context, failed)
}

/// The right-click menu's rows as a muda menu, and the first refusal the menu library gave.
pub(super) fn context_menu(rows: &[crate::ctx_menu::Row]) -> (Menu, Option<muda::Error>) {
    let context = Menu::new();
    let mut results = Vec::new();
    for row in rows {
        let entry = context_row_item(row, &mut results);
        results.push(context.append(entry.as_ref()));
    }
    let failed = results.into_iter().find_map(Result::err);
    (context, failed)
}

/// One row of the right-click menu as a muda item (a submenu's rows are appended to it).
fn context_row_item(row: &crate::ctx_menu::Row, results: &mut Vec<muda::Result<()>>) -> Box<dyn IsMenuItem> {
    use crate::ctx_menu::{Row, CTX_ID};
    match row {
        Row::Sep => Box::new(PredefinedMenuItem::separator()),
        Row::Sub { label, rows } => {
            let sub = Submenu::new(label.replace('&', "&&"), true);
            for child in rows {
                let item = context_row_item(child, results);
                results.push(sub.append(item.as_ref()));
            }
            Box::new(sub)
        }
        Row::Item { id, label, enabled, checked, swatch } => {
            // A menu command that is not built yet shows greyed (`commands::status`).
            let available = id.strip_prefix(CTX_ID).and_then(|a| a.strip_prefix("cmd.")).is_none_or(|menu| crate::menus::by_id(menu).is_some_and(|i| !commands::status(i).unavailable()));
            let enabled = *enabled && available;
            let text = label.replace('&', "&&");
            match (checked, swatch) {
                (Some(on), _) => Box::new(CheckMenuItem::with_id(id.as_str(), text, enabled, *on, None)),
                (None, Some((r, g, b))) => Box::new(IconMenuItem::with_id(id.as_str(), text, enabled, swatch_icon(crate::palette::rgb(*r, *g, *b)), None)),
                (None, None) => Box::new(MenuItem::with_id(id.as_str(), text, enabled, None)),
            }
        }
    }
}

/// The mixed state's dash (muda has no third check state): a 16 by 16 bar in the menu's ink.
pub(super) fn dash_icon() -> Option<Icon> {
    let mut px = vec![0u8; 16 * 16 * 4];
    for y in 7..9 {
        for x in 3..13 {
            let i = (y * 16 + x) * 4;
            px[i..i + 4].copy_from_slice(&[0x60, 0x60, 0x60, 0xff]);
        }
    }
    Icon::from_rgba(px, 16, 16).ok()
}

/// A context menu entry as a muda item: a check item when it has a check mark (or a dash icon
/// for mixed state), a submenu with its entries (their append results go to `results`), or a
/// separator.
fn entry_item(e: &crate::tab_menu::Entry, results: &mut Vec<muda::Result<()>>) -> Box<dyn IsMenuItem> {
    use crate::tab_menu::{Check, Entry};
    match e {
        Entry::Item { id, label, enabled, checked: Some(Check::On) } => Box::new(CheckMenuItem::with_id(id.as_str(), label.replace('&', "&&"), *enabled, true, None)),
        Entry::Item { id, label, enabled, checked: Some(Check::Off) } => Box::new(CheckMenuItem::with_id(id.as_str(), label.replace('&', "&&"), *enabled, false, None)),
        Entry::Item { id, label, enabled, checked: Some(Check::Mixed) } => Box::new(IconMenuItem::with_id(id.as_str(), label.replace('&', "&&"), *enabled, dash_icon(), None)),
        Entry::Item { id, label, enabled, checked: None } => Box::new(MenuItem::with_id(id.as_str(), label.replace('&', "&&"), *enabled, None)),
        Entry::Submenu { label, entries } => {
            let sub = Submenu::new(label.replace('&', "&&"), true);
            for child in entries {
                let item = entry_item(child, results);
                results.push(sub.append(item.as_ref()));
            }
            Box::new(sub)
        }
        Entry::Separator => Box::new(PredefinedMenuItem::separator()),
    }
}

/// What a Tab Color picker entry does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickKind {
    /// No color.
    Default,
    /// Its color.
    Swatch,
    /// Windows' color dialog.
    Choose,
}

/// The Tab Color picker's entries in order, as (label, color, kind): "Default" first when
/// `with_default`, a "#rrggbb" entry per swatch, then "Choose Color\u{2026}".
pub(super) fn picker_items(swatches: &[crate::palette::Rgb], with_default: bool) -> Vec<(String, Option<crate::palette::Rgb>, PickKind)> {
    let mut items = Vec::new();
    if with_default {
        items.push((requests_ui::NO_COLOR.to_string(), None, PickKind::Default));
    }
    items.extend(swatches.iter().map(|c| (format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b), Some(*c), PickKind::Swatch)));
    items.push((requests_ui::CHOOSE_COLOR.to_string(), None, PickKind::Choose));
    items
}

/// A 16 by 16 square of the color, for a picker entry.
fn swatch_icon(c: crate::palette::Rgb) -> Option<Icon> {
    Icon::from_rgba([c.r, c.g, c.b, 0xff].repeat(16 * 16), 16, 16).ok()
}



#[cfg(test)]
mod color_picker_tests {
    use super::*;
    use crate::palette::rgb;
    use crate::tab_layout::DEFAULT_COLORS;

    #[test]
    fn picker_follows_iterm2() {
        let swatches = [
            ("#fb6b62", rgb(0xfb, 0x6b, 0x62)),
            ("#f6ac47", rgb(0xf6, 0xac, 0x47)),
            ("#f0dc4f", rgb(0xf0, 0xdc, 0x4f)),
            ("#b5d749", rgb(0xb5, 0xd7, 0x49)),
            ("#5fa3f8", rgb(0x5f, 0xa3, 0xf8)),
            ("#c18ed9", rgb(0xc1, 0x8e, 0xd9)),
            ("#787878", rgb(0x78, 0x78, 0x78)),
        ];
        let rows: Vec<(String, Option<crate::palette::Rgb>, PickKind)> = swatches.iter().map(|(l, c)| (l.to_string(), Some(*c), PickKind::Swatch)).collect();
        // A tab: "Default" (no color) first, the swatches, then "Choose Color...".
        let mut want = vec![("Default".to_string(), None, PickKind::Default)];
        want.extend(rows.iter().cloned());
        want.push(("Choose Color\u{2026}".to_string(), None, PickKind::Choose));
        assert_eq!(picker_items(&DEFAULT_COLORS, true), want);
        // A group always has a color: no "Default".
        let mut want = rows.clone();
        want.push(("Choose Color\u{2026}".to_string(), None, PickKind::Choose));
        assert_eq!(picker_items(&DEFAULT_COLORS, false), want);
    }
}

#[cfg(test)]
mod install_tests {
    use super::*;
    use crate::test_tmp::TempDir;

    #[test]
    fn the_pwsh_install_command_allows_scripts_and_quotes_the_path() {
        let c = pwsh_install_command(std::path::Path::new(r"C:\Users\o'brien\$x\termurion_shell_integration.ps1"));
        assert!(c.contains("(Get-ExecutionPolicy) -in 'Restricted','AllSigned'"), "{c}");
        assert!(c.contains("Set-ExecutionPolicy -Scope CurrentUser RemoteSigned -Force"), "{c}");
        assert!(c.contains(r"Add-Content $PROFILE '. ''C:\Users\o''''brien\$x\termurion_shell_integration.ps1'''"), "{c}");
        assert!(c.ends_with('\r'));
    }

    #[test]
    fn the_pwsh_install_command_adds_one_line_to_the_profile() {
        let _td = TempDir::new("install");
        let dir = _td.to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("termurion_shell_integration.ps1");
        std::fs::write(&script, "$global:TermurionLoaded = 1").unwrap();
        let profile = dir.join("profile.ps1");
        let cmd = pwsh_install_command(&script).trim_end().to_string();
        let run = format!("$PROFILE = '{}'; {cmd}; {cmd}; if ($global:TermurionLoaded) {{ 'loaded' }}", profile.display());
        // Windows PowerShell on Windows; PowerShell 7 (pwsh) elsewhere, and no pwsh means nothing to run.
        let program = crate::platform::by_os("powershell.exe", "pwsh");
        let out = match std::process::Command::new(program).args(["-NoProfile", "-NoLogo", "-Command", &run]).output() {
            Ok(out) => out,
            Err(e) if !crate::platform::IS_WINDOWS && e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => panic!("{program}: {e}"),
        };
        assert!(String::from_utf8_lossy(&out.stdout).contains("loaded"), "{}", String::from_utf8_lossy(&out.stderr));
        let text = std::fs::read_to_string(&profile).unwrap();
        assert_eq!(text.matches("termurion_shell_integration.ps1").count(), 1, "{text}");
    }

    #[test]
    fn install_command_follows_iterm2() {
        assert_eq!(INSTALL_UTILITIES_KEY, "NoSyncInstallUtilities");
    }

    #[test]
    fn install_command_depends_on_the_shell() {
        assert_eq!(install_plan("pwsh.exe -NoLogo"), Plan::Pwsh);
        assert_eq!(install_plan("C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"), Plan::Pwsh);
        assert_eq!(install_plan("wsl.exe -d Ubuntu"), Plan::Curl);
        assert_eq!(install_plan("C:\\Program Files\\Git\\bin\\bash.exe --login"), Plan::Curl);
        assert_eq!(install_plan("nu"), Plan::Curl);
        assert_eq!(install_plan("/opt/homebrew/bin/nu --interactive"), Plan::Curl);
        assert_eq!(install_plan(r#""C:\Program Files\nu\bin\nu.exe" --login"#), Plan::Curl);
        assert_eq!(install_plan("'/opt/my shell/xonsh'"), Plan::Curl);
        assert_eq!(install_plan("cmd.exe"), Plan::Unsupported);
    }
}

/// How Install Shell Integration sets up a shell.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// Termurion's PowerShell script, loaded from $PROFILE.
    Pwsh,
    /// iTerm2's own installer, for bash, zsh, and fish (WSL, Git Bash, ssh).
    Curl,
    /// cmd.exe and others have no prompt hooks.
    Unsupported,
}

/// Where "Also install iTerm2 Utilities" is remembered (`iTermShellIntegrationFirstPageViewController.m:19`).
pub(super) const INSTALL_UTILITIES_KEY: &str = "NoSyncInstallUtilities";

pub(super) fn install_plan(cmdline: &str) -> Plan {
    let c = cmdline.to_lowercase();
    let first = crate::posix_words::split(&c)
        .ok()
        .and_then(|v| v.into_iter().next())
        .unwrap_or_else(|| c.split_whitespace().next().unwrap_or("").trim_matches(['"', '\'']).to_string());
    let stem = first.rsplit(['\\', '/']).next().unwrap_or("");
    let stem = stem.strip_suffix(".exe").unwrap_or(stem);
    if c.contains("pwsh") || c.contains("powershell") {
        Plan::Pwsh
    } else if ["wsl", "bash", "zsh", "fish", "ssh"].iter().any(|s| c.contains(s)) || matches!(stem, "nu" | "xonsh" | "tcsh" | "csh") {
        Plan::Curl
    } else {
        Plan::Unsupported
    }
}

/// The command typed into PowerShell: allow local scripts for this user if the policy
/// blocks them, add one line that loads the script to $PROFILE, and load it now. Paths
/// go in single quotes, so nothing in them is expanded.
pub(super) fn pwsh_install_command(script: &std::path::Path) -> String {
    let q = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let path = q(&script.display().to_string());
    let line = q(&format!(". {path}"));
    format!(
        "if ((Get-ExecutionPolicy) -in 'Restricted','AllSigned') {{ Set-ExecutionPolicy -Scope CurrentUser RemoteSigned -Force }}; if (!(Test-Path $PROFILE)) {{ New-Item -ItemType File -Force $PROFILE | Out-Null }}; if (!(Select-String -Quiet -SimpleMatch 'termurion_shell_integration.ps1' $PROFILE)) {{ Add-Content $PROFILE {line} }}; . {path}\r"
    )
}

pub(super) const PWSH_SCRIPT: &str = include_str!("../../resources/shell_integration/termurion_shell_integration.ps1");

impl App {
    /// The PowerShell integration script on disk for the automatic injection: written when
    /// the file is missing or differs (so one another process changed is repaired before
    /// `-Command` reads it), at every session start. A `%APPDATA%` that is a network path is
    /// never touched (None, nothing is injected); a write error sets the "install" banner.
    pub(super) fn ensure_pwsh_script(&mut self) -> Option<std::path::PathBuf> {
        let appdata = crate::session_env::appdata_local()?;
        let path = crate::shell_inject::script_path_in(&crate::suite::app_dir(&appdata));
        if std::fs::read(&path).is_ok_and(|b| b == PWSH_SCRIPT.as_bytes()) {
            return Some(path);
        }
        match path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, PWSH_SCRIPT)) {
            Ok(()) => {
                self.banners.clear("install");
                Some(path)
            }
            Err(e) => {
                self.banners.set_clearing("install", format!("Could not save {}: {e}", path.display()));
                None
            }
        }
    }

    /// Termurion > Install Shell Integration, for the focused pane's shell.
    pub(super) fn install_shell_integration(&mut self) {
        if let Some(pane) = self.focused_id() {
            self.install_shell_integration_in(pane);
        }
    }

    /// Install Shell Integration for `pane`: the installer window opens for its profile's shell
    /// (`iTermShellIntegrationWindowController`); it opens on the next pass, which has the event loop.
    pub(super) fn install_shell_integration_in(&mut self, pane: PaneId) {
        self.shell_wizard_due = Some(pane);
    }

    /// Opens the installer window for `pane`, or says the shell has no prompt hooks.
    pub(super) fn open_shell_wizard(&mut self, event_loop: &ActiveEventLoop, pane: PaneId) {
        let Some(guid) = self.panes.get(&pane).map(|p| self.store.shared_guid(&p.profile)) else { return };
        let cmdline = crate::profile::command_line(&self.profile(Some(&guid)), &self.shell, None);
        let plan = match install_plan(&cmdline) {
            Plan::Unsupported => {
                return info_box("This shell has no prompt hooks, so it cannot have shell integration. Use PowerShell (pwsh), or bash, zsh, or fish in WSL.");
            }
            Plan::Curl => crate::shell_wizard::Plan::Unix,
            Plan::Pwsh => crate::shell_wizard::Plan::Pwsh,
        };
        let utilities = self.globals.get(INSTALL_UTILITIES_KEY).and_then(|v| v.as_bool()).unwrap_or(true);
        let path = crate::shell_inject::script_path_in(&crate::platform::paths::config_dir());
        let view = crate::shell_wizard::WizardView::new(plan, utilities, &path.display().to_string());
        self.open_panel(event_loop, crate::panel_ui::Kind::ShellIntegration, Some(pane), Box::new(view));
    }

    /// The PowerShell plan's work (the installer's Continue): saves Termurion's script and answers the
    /// command that loads it from `$PROFILE`.
    pub(super) fn write_pwsh_script(&mut self) -> Option<String> {
        let path = crate::shell_inject::script_path_in(&crate::platform::paths::config_dir());
        let dir = path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::write(&path, PWSH_SCRIPT)) {
            self.banners.set_clearing("install", format!("Could not save {}: {e}", path.display()));
            return None;
        }
        if self.banners.has("install") {
            self.banners.clear("install");
            self.redraw();
        }
        Some(pwsh_install_command(&path))
    }
}

/// Whether Move Session to Window and Move Session to Tab are enabled (`PseudoTerminal.m`
/// `validateMenuItem:`): never for a locked session; to a window when the window holds more than one
/// session, to a tab when the session's tab does. Otherwise the commands have nothing to move.
pub(super) fn move_session_enabled(locked: bool, window_sessions: usize, tab_sessions: usize) -> (bool, bool) {
    (!locked && window_sessions > 1, !locked && tab_sessions > 1)
}

/// The two Move Session items of one window's bar, from that window's tabs.
pub(super) fn set_move_session_items(bar: &MenuBar, tabs: &[super::Tab], active: usize, panes: &std::collections::HashMap<crate::layout::PaneId, crate::pane::Pane>) {
    let (to_window, to_tab) = tabs.get(active).map_or((false, false), |t| {
        let window_sessions: usize = tabs.iter().map(|t| t.pane_count()).sum();
        move_session_enabled(panes.get(&t.focused()).is_some_and(|p| p.locked), window_sessions, t.pane_count())
    });
    if let Some(item) = &bar.move_to_window {
        item.set_enabled(to_window);
    }
    if let Some(item) = &bar.move_to_tab {
        item.set_enabled(to_tab);
    }
}

pub(super) fn info_box(text: &str) {
    crate::platform::dialog::message(None, "Termurion", text, crate::platform::dialog::Kind::Info);
}

/// The Window menu's window list (`PT:3069-3084`): (registry key, text, checked) for each
/// window by number. `entries` are (registry key, window number, the window's title as the
/// OS shows it without the label, its title without the number); `focused` is checked.
pub(super) fn window_list(entries: &[(u64, usize, String, String)], focused: Option<u64>, include: bool, tag: i64) -> Vec<(u64, String, bool)> {
    let mut sorted: Vec<&(u64, usize, String, String)> = entries.iter().collect();
    sorted.sort_by_key(|e| e.1);
    sorted.into_iter().map(|(k, n, text, title)| (*k, crate::wintitle::menu_entry(text, title, include, tag, *n), focused == Some(*k))).collect()
}

/// The notification area icon's window list: (menu id, text) for every window, the same ids the
/// Window menu uses so a pick runs `window_list_picked`.
pub(super) fn tray_window_items(entries: &[(u64, usize, String, String)], focused: Option<u64>, include: bool, tag: i64) -> Vec<(String, String)> {
    window_list(entries, focused, include, tag).into_iter().map(|(k, text, _)| (format!("{}{k}", crate::wintitle::LIST_PREFIX), text)).collect()
}

/// "Restart session?" (`PT:2855-2866`): the object API with no cancel label, so Cancel may be
/// remembered, as in iTerm2.
pub(super) fn restart_spec() -> crate::warnings::Spec {
    use crate::api_auth::{CANCEL, OK};
    crate::warnings::Spec {
        id: Some("NoSyncSuppressRestartSessionConfirmationAlert".to_string()),
        kind: crate::warnings::Kind::Permanent,
        heading: "Restart session?".to_string(),
        text: "Running jobs will be killed.".to_string(),
        labels: vec![OK.to_string(), CANCEL.to_string()],
        cancel: None,
        never_remember: Vec::new(),
        link: None,
    }
}

#[cfg(test)]
mod tests {
    use crate::menus;

    /// The source of one menu arm, up to its closing brace.
    fn arm(selector: &str) -> &'static str {
        let src = include_str!("menu.rs").split("#[cfg(test)]").next().unwrap();
        let from = src.find(&format!("\"{selector}\" => {{")).unwrap_or_else(|| panic!("{selector}"));
        let rest = &src[from..];
        &rest[..rest.find("\n            }\n").unwrap()]
    }

    /// New Tab (Cmd-T, Ctrl+Shift+T) from a tmux window asks what kind of tab, as iTerm2's
    /// does by default (`AD newTabAtIndex:didMakeSession:`, `possiblyTmuxValueForWindow:`);
    /// its alternate goes the same way.
    /// New Tab and New Window with Same Profile from a tmux session make a tmux tab or window,
    /// with no question (`iTermController.m:332-343`).
    #[test]
    fn same_profile_from_a_tmux_window_makes_tmux_ones() {
        assert!(arm("newSessionWithSameProfile:").contains("if self.tmux_new(false, false).is_none() {"), "{}", arm("newSessionWithSameProfile:"));
        assert!(arm("newWindowWithSameProfile:").contains("if self.tmux_new(true, false).is_none() {"), "{}", arm("newWindowWithSameProfile:"));
    }

    #[test]
    fn new_tab_in_a_tmux_window_asks_what_kind() {
        use crate::menus::{Chord, ChordKey::Char};
        let chord = Chord { key: Char('t'), cmd: true, alt: false, shift: false, ctrl: false };
        assert_eq!(crate::commands::command_for_chord(&chord).unwrap().selector, "newSession:");
        assert!(arm("newSession:").contains("if self.tmux_new(false, true).is_none() {"), "{}", arm("newSession:"));
        assert!(arm("newSessionAlternate:").contains("if self.tmux_new_as(false, true, LocalTab::After).is_none() {"), "{}", arm("newSessionAlternate:"));
    }

    /// Round 6c: a confirmed quit ends the process even when the event loop does not return,
    /// and does nothing more when it does.
    #[test]
    fn a_confirmed_quit_always_ends() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        static STUCK: AtomicBool = AtomicBool::new(false);
        static RETURNED: AtomicBool = AtomicBool::new(false);
        let (a, b) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (a2, b2) = (a.clone(), b.clone());
        super::quit_backstop(std::time::Duration::from_millis(20), &STUCK, move || a2.store(true, Ordering::SeqCst));
        RETURNED.store(true, Ordering::SeqCst);
        super::quit_backstop(std::time::Duration::from_millis(20), &RETURNED, move || b2.store(true, Ordering::SeqCst));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(a.load(Ordering::SeqCst), "a stuck loop is ended");
        assert!(!b.load(Ordering::SeqCst), "a loop that returned is left alone");
        assert!(STUCK.load(Ordering::SeqCst), "the backstop claims the end, so a late loop return waits");
        let own = include_str!("menu.rs");
        let body = &own[own.find("pub(super) fn quit_confirmed(").unwrap()..];
        let body = &body[..body.find("\n    }\n").unwrap()];
        assert!(body.find("event_loop.exit();").unwrap() < body.find("start_quit_backstop();").unwrap());
        // The settings folder question's later exit has the backstop too (6d Minor 2).
        let prefs = include_str!("prefs_ui.rs");
        let tick = &prefs[prefs.find("if self.prefs_exit_pending && !self.prefs_quit_question_open() {").unwrap()..];
        let tick = &tick[..tick.find("\n        }\n").unwrap()];
        assert!(tick.find("event_loop.exit();").unwrap() < tick.find("super::menu::start_quit_backstop();").unwrap(), "{tick}");
        let run = include_str!("mod.rs");
        // The loop counts as ended before the error dialog, so the backstop never kills it (6d Minor 1).
        let ended = run.find("    if loop_end_claimed() {").unwrap();
        assert!(ended < run.find("message_box(&format!(\"Termurion stopped: {e}\"));").unwrap(), "the dialog comes after");
    }

    /// Not a check: prints where the bar's titles and the Shell items sit in a 1000 by 650 window,
    /// for `scripts/unix-gui-check menubar` to click. `cargo test --lib print_bar_layout -- --ignored --nocapture`.
    #[test]
    #[ignore]
    #[cfg(not(target_os = "macos"))] // test: muda menus are the main thread's on macOS
    fn print_bar_layout() {
        use crate::menu_overlay::Overlay;
        use winit::event::{ElementState, MouseButton, WindowEvent};
        let bar = muda::Menu::new();
        let mut subs: std::collections::HashMap<Vec<String>, muda::Submenu> = Default::default();
        for item in menus::shown_items() {
            let parent = &item.path[..item.path.len() - 1];
            let kind: Box<dyn muda::IsMenuItem> = if item.separator {
                Box::new(muda::PredefinedMenuItem::separator())
            } else if item.submenu {
                let s = muda::Submenu::new(item.label().replace('&', "&&"), true);
                subs.insert(item.path.clone(), s.clone());
                Box::new(s)
            } else {
                Box::new(muda::MenuItem::with_id(item.id(), super::menu_text(item), true, None))
            };
            if parent.is_empty() {
                bar.append(kind.as_ref()).unwrap();
            } else if let Some(s) = subs.get(parent) {
                s.append(kind.as_ref()).unwrap();
            }
        }
        let ctx = egui::Context::default();
        crate::egui_host::install_menu_fonts(&ctx);
        let mut o = Overlay::new();
        o.set_screen(1000.0, 650.0, 1.0);
        o.paint(&ctx, Some(&bar));
        o.paint(&ctx, Some(&bar));
        let click = |o: &mut Overlay, ctx: &egui::Context, p: egui::Pos2| {
            let id = winit::event::DeviceId::dummy();
            o.event(ctx, &WindowEvent::CursorMoved { device_id: id, position: winit::dpi::PhysicalPosition::new(p.x as f64, p.y as f64) });
            o.event(ctx, &WindowEvent::MouseInput { device_id: id, state: ElementState::Pressed, button: MouseButton::Left });
            o.paint(ctx, Some(&bar));
            o.event(ctx, &WindowEvent::MouseInput { device_id: id, state: ElementState::Released, button: MouseButton::Left });
            o.paint(ctx, Some(&bar));
        };
        for name in ["Shell", "View"] {
            let r = o.title_rect(name).expect("title");
            println!("LAYOUT title {name} {} {}", r.center().x.round(), r.center().y.round());
        }
        let shell = o.title_rect("Shell").unwrap();
        click(&mut o, &ctx, shell.center());
        for name in ["New Tab", "Split Vertically with Current Profile"] {
            let r = o.row_rect(0, name).expect("row");
            println!("LAYOUT row {name} {} {}", (r.min.x + 30.0).round(), r.center().y.round());
        }
    }

    /// Not a check: prints where the Copy row of a pane's pop-up sits, for `scripts/unix-gui-check popup`
    /// to click. The pop-up opens at PX,PY (points) in a window W by H; the menu is the one a selected
    /// word gets. `W=.. H=.. PX=.. PY=.. cargo test --lib print_popup_layout -- --ignored --nocapture`.
    #[test]
    #[ignore]
    #[cfg(target_os = "linux")] // test: the pop-up overlay is Linux's
    fn print_popup_layout() {
        use crate::menu_overlay::Overlay;
        let env = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or_else(|| panic!("{k}"));
        let word = std::env::var("WORD").expect("WORD");
        let groups = crate::ctx_help::groups(Some(&word), Some((&word, &word)));
        let c = crate::ctx_menu::Ctx {
            at_point: true,
            has_selection: true,
            reasonable: true,
            short: Some(word.clone()),
            helpers: groups.map(|h| super::super::ctx_menu_app::helper_row(&h)),
            scp_title: "Download with scp".into(),
            pasteable: true,
            new_window: vec![crate::ctx_menu::item("newwin:0", "Default", true)],
            new_tab: vec![crate::ctx_menu::item("newtab:0", "Default", true)],
            replacements: vec![crate::ctx_menu::Replace::Base64Encode],
            move_to_tab_ok: false,
            ..Default::default()
        };
        let (context, failed) = super::context_menu(&crate::ctx_menu::build(&c));
        assert!(failed.is_none());
        let ctx = egui::Context::default();
        crate::egui_host::install_menu_fonts(&ctx);
        let mut o = Overlay::new();
        o.set_screen(env("W"), env("H"), 1.0);
        o.open_popup(context.items(), egui::pos2(env("PX"), env("PY")));
        // The window shows its bar, which the pop-up keeps clear of.
        let bar = muda::Menu::new();
        o.paint(&ctx, Some(&bar));
        o.paint(&ctx, Some(&bar));
        let r = o.row_rect(0, "Copy").expect("a Copy row");
        println!("LAYOUT popup Copy {} {}", (r.min.x + 20.0).round(), r.center().y.round());
    }

    #[test]
    #[cfg(target_os = "linux")] // test: only Linux draws its bar in the window
    fn linux_attaches_a_bar() {
        assert!(crate::platform::chrome::available().is_ok(), "Linux draws its own menus");
        assert!(crate::platform::chrome::IN_WINDOW_BAR);
        // The window token is the X window id or the winit id, and hide/show are kept per token.
        let bar = muda::Menu::new();
        crate::platform::chrome::replace_menu_bar(None, &bar, 42, false).unwrap();
        assert!(crate::platform::chrome::menu_attached(42));
        crate::platform::chrome::hide_menu(&bar, 42).unwrap();
        assert!(!crate::platform::chrome::menu_attached(42));
        crate::platform::chrome::show_menu(&bar, 42).unwrap();
        assert!(crate::platform::chrome::menu_attached(42));
        assert!(crate::platform::chrome::hide_menu(&bar, 43).is_err(), "a window with no bar says so");
        crate::platform::chrome::forget_window(42);
        assert!(!crate::platform::chrome::menu_attached(42));
    }
    use crate::platform::chrome::NATIVE_ACCELERATORS;

    /// With the OS drawing the shortcuts, the label has no tab and chord text of its own.
    #[test]
    fn macos_menus_have_no_chord_column() {
        let item = menus::by_id("Shell > New Tab").unwrap();
        assert_eq!(super::menu_text(item).contains('\t'), !NATIVE_ACCELERATORS);
    }

    /// The system's quit waits for an answer on every way out of `quit`.
    #[test]
    fn every_quit_path_answers_the_system() {
        let src = include_str!("menu.rs");
        let body = |name: &str| src.split(name).nth(1).unwrap().split("\n    }\n").next().unwrap();
        assert!(body("    pub(super) fn quit(&mut self").contains("answer_terminate(false)"), "a refused quit says no");
        let confirmed = body("fn quit_confirmed(&mut self");
        let (answer, exit) = (confirmed.find("answer_terminate(true)"), confirmed.find("event_loop.exit()"));
        assert!(answer.is_some() && answer < exit, "an accepted quit says yes before the loop exits");
        let quit = body("    pub(super) fn quit(&mut self");
        assert!(quit.contains("if self.quit_asking {") && quit.find("if self.quit_asking {") < quit.find("confirm_close("), "a second system quit while the question shows asks nothing");
        assert!(include_str!("prefs_ui.rs").contains("answer_terminate(true)"), "the settings question's exit says yes too");
    }

    /// A signal's quit is Quit's own write-out (the app cannot be built in a test).
    #[test]
    fn a_signal_quits_through_quits_write_out() {
        let src = include_str!("menu.rs");
        for name in ["    pub(super) fn signal_quit(", "    pub(super) fn quit_confirmed("] {
            let body = src.split(name).nth(1).unwrap().split("\n    }\n").next().unwrap();
            assert!(body.contains("self.quit_write_out("), "{name}");
        }
    }

    /// Every path that destroys a terminal window goes through `window_gone`, which drops the
    /// per-handle state and the key claim; nothing else in the app calls `keys::remove_window`.
    #[test]
    fn every_window_drop_goes_through_window_gone() {
        let gone = include_str!("menu.rs").split("fn window_gone").nth(1).unwrap().split("\n}\n").next().unwrap();
        for part in ["keys::remove_window(", "first_mouse_forget(", "forget_key_equivalents(", "hotkey::forget("] {
            assert!(gone.contains(part), "window_gone does {part}");
        }
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
        let raw = ["keys::remove_", "window("].concat();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "rs") && !p.ends_with("menu.rs") {
                let text = std::fs::read_to_string(&p).unwrap();
                assert!(!text.lines().filter(|l| !l.trim_start().starts_with("//")).any(|l| l.contains(raw.as_str())), "{} calls the per-handle removal itself", p.display());
            }
        }
        let body = |src: &'static str, name: &str| -> &'static str { src.split(name).nth(1).unwrap().split("\n    }\n").next().unwrap() };
        for (src, name) in [(include_str!("windows_ui.rs"), "fn drop_current_window"), (include_str!("windows_ui.rs"), "fn merge_all_windows"), (include_str!("transparency_ui.rs"), "fn recreate_window_for_alpha"), (include_str!("windows_ui.rs"), "fn drop_resident_window")] {
            assert!(body(src, name).contains("window_gone("), "{name} forgets the window it drops");
        }
    }

    /// Menus and the hotkey window take the view (the NSView on macOS, the HWND on Windows), never
    /// the Windows-only `hwnd()`.
    #[test]
    fn menus_and_hotkeys_take_the_view() {
        // Built from pieces so this test does not find itself.
        let takes = [["platform::chrome::", "popup("].concat(), ["chrome::replace_", "menu_bar("].concat(), ["platform::hot", "key::"].concat()];
        let own = ["self.", "hwnd()"].concat();
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/app");
        let mut bad = Vec::new();
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            // A body runs from one fn line to the next; comment lines are not code.
            let is_fn = |l: &str| {
                let t = l.trim_start();
                let t = t.strip_prefix("pub").map_or(t, |r| r.trim_start_matches(|c: char| c != ' ').trim_start());
                t.starts_with("fn ") || t.starts_with("async fn ")
            };
            let mut bodies: Vec<(String, String)> = Vec::new();
            for line in text.lines() {
                if is_fn(line) {
                    bodies.push((line.trim().to_string(), String::new()));
                }
                if let Some((_, body)) = bodies.last_mut() && !line.trim_start().starts_with("//") {
                    body.push_str(line);
                    body.push('\n');
                }
            }
            for (head, body) in bodies {
                if takes.iter().any(|n| body.contains(n.as_str())) && body.contains(own.as_str()) {
                    bad.push(format!("{}: {head}", p.file_name().unwrap().to_string_lossy()));
                }
            }
        }
        assert!(bad.is_empty(), "these take the window handle beside a menu or hotkey call: {bad:#?}");
    }

    /// FIXES 1: the Move Session items follow iTerm2's rule, so a one-session window greys them out.
    #[test]
    fn move_session_items_follow_iterm2() {
        assert_eq!(super::move_session_enabled(false, 1, 1), (false, false));
        assert_eq!(super::move_session_enabled(false, 2, 1), (true, false));
        assert_eq!(super::move_session_enabled(false, 2, 2), (true, true));
        assert_eq!(super::move_session_enabled(true, 3, 2), (false, false));
    }

    /// Help opens the project repository, and the guard lets it through.
    #[test]
    fn help_page_is_the_repo_and_passes_the_guard() {
        assert_eq!(crate::links::REPO, "https://github.com/datbird/termurion");
        assert!(matches!(crate::semantic::guard_open(crate::links::REPO, false), crate::semantic::Run::Open(_)));
    }

    /// The notification area icon lists every window, minimized or hidden or excluded from the
    /// taskbar, so none is without a way back (Task 8 review).
    #[test]
    fn tray_lists_every_window() {
        let entries = vec![(7, 1, "one".to_string(), "one".to_string()), (9, 2, "two".to_string(), "two".to_string()), (4, 3, "three".to_string(), "three".to_string())];
        let items = super::tray_window_items(&entries, Some(9), false, 0);
        assert_eq!(items.len(), 3);
        for (k, _, _, _) in &entries {
            assert!(items.iter().any(|(id, _)| id == &format!("{}{k}", crate::wintitle::LIST_PREFIX)), "{k}");
        }
        assert!(super::tray_window_items(&[], None, false, 0).is_empty());
    }
    /// `AD:402-419`: release builds remove Capture GPU Frame; builds without `ITERM_DEBUG` (every
    /// Termurion build) remove Check Settings Control Truncation.
    #[test]
    fn debug_items_follow_iterm2() {
        assert!(crate::menus::hidden_in_menu("captureNextMetalFrame:", false));
        assert!(!crate::menus::hidden_in_menu("captureNextMetalFrame:", true));
        assert!(crate::menus::hidden_in_menu("debugCheckSettingsControlTruncation:", false));
        assert!(crate::menus::hidden_in_menu("debugCheckSettingsControlTruncation:", true));
        assert!(!crate::menus::hidden_in_menu("debugLogging:", false));
        assert!(!crate::menus::hidden_in_menu("copyPerformanceStats:", true));
    }

    use crate::warnings::{Kind, checkbox_label};

    /// `restartSessionWithConfirmation:` (`PT:2848-2870`): built with the object API, which
    /// sets no cancel label, so Cancel may be remembered and two buttons count (Review Focus 2).
    #[test]
    fn restart_confirmation_follows_iterm2() {
        let s = super::restart_spec();
        assert_eq!((s.heading.as_str(), s.text.as_str()), ("Restart session?", "Running jobs will be killed."));
        assert_eq!(s.labels, ["OK", "Cancel"]);
        assert_eq!(s.id.as_deref(), Some("NoSyncSuppressRestartSessionConfirmationAlert"));
        assert_eq!((s.kind, s.cancel), (Kind::Permanent, None));
        assert!(s.never_remember.is_empty());
        assert!(s.rememberable(1), "Cancel may be remembered");
        assert_eq!(checkbox_label(&s), Some("Remember my choice"));
    }

    /// The Window menu's window list (`PT:3069-3084`): by window number, the current one
    /// checked.
    #[test]
    fn window_list_entries() {
        let entries = [(7, 1, "b".to_string(), "b".to_string()), (3, 0, "a".to_string(), "a".to_string())];
        let list = super::window_list(&entries, Some(3), true, 6);
        // Cmd glyphs on a Mac; the Windows words elsewhere.
        let mode = crate::shortcut_key::mode();
        let key = |n: u8| if cfg!(target_os = "macos") { mode.show(&format!("Alt+Win+{n}")) } else { format!("Alt+Shift+{n}") };
        assert_eq!(list, [(3, format!("a \u{2014} {}", key(1)), true), (7, format!("b \u{2014} {}", key(2)), false)]);
        let list = super::window_list(&entries, Some(7), false, 6);
        assert_eq!(list, [(3, "a".to_string(), false), (7, "b".to_string(), true)]);
    }

    #[test]
    fn web_menu_visibility_predicate() {
        assert!(!super::want_web_menu(false, false, false));
        assert!(!super::want_web_menu(false, true, true));
        assert!(!super::want_web_menu(true, false, true));
        assert!(!super::want_web_menu(true, true, false));
        assert!(super::want_web_menu(true, true, true));
    }

    #[test]
    #[cfg(not(target_os = "macos"))] // test: muda menus are the main thread's on macOS
    fn web_menu_visibility_follows_focused_session() {
        use muda::{Menu, Submenu};
        let menu = Menu::new();
        for name in ["Termurion", "Shell", "Edit", "View", "Session"] {
            menu.append(&Submenu::new(name, true)).unwrap();
        }
        let session_pos = menu.items().len();
        for name in ["Scripts", "Profiles", "Window", "Help"] {
            menu.append(&Submenu::new(name, true)).unwrap();
        }
        let web = Submenu::new("Web", true);
        let mut bar = super::MenuBar::empty_for_test(menu, Some(web), session_pos);
        let titles = |b: &super::MenuBar| -> Vec<String> {
            b.menu.items().into_iter().filter_map(|k| k.as_submenu().map(|s| s.text())).collect()
        };
        assert_eq!(titles(&bar), ["Termurion", "Shell", "Edit", "View", "Session", "Scripts", "Profiles", "Window", "Help"]);
        assert!(!bar.web_visible);

        // No-op when already hidden does not bump id.
        bar.set_web_visible(false);
        assert_eq!(bar.id, 0);

        // Focusing a browser pane inserts Web directly after Session and bumps id.
        bar.set_web_visible(true);
        assert!(bar.web_visible);
        assert_ne!(bar.id, 0);
        let showed_id = bar.id;
        assert_eq!(titles(&bar), ["Termurion", "Shell", "Edit", "View", "Session", "Web", "Scripts", "Profiles", "Window", "Help"]);

        // No-op when already visible does not bump id.
        bar.set_web_visible(true);
        assert_eq!(bar.id, showed_id);

        // Focusing a terminal pane removes Web and bumps id again.
        bar.set_web_visible(false);
        assert!(!bar.web_visible);
        assert_ne!(bar.id, showed_id);
        assert_eq!(titles(&bar), ["Termurion", "Shell", "Edit", "View", "Session", "Scripts", "Profiles", "Window", "Help"]);
    }

    #[test]
    fn floating_menus_follow_iterm2() {
        use crate::commands::{command_for_chord, status, Status};
        use crate::menus::{by_id, by_identifier, items, Chord, ChordKey::Char};

        let new_float = by_id("Shell > New Floating Pane with Current Profile").unwrap();
        assert_eq!(new_float.selector, "newFloatingPaneWithCurrentProfile:");
        assert_eq!(new_float.identifier, "New Floating Pane with Current Profile");
        assert_eq!(status(new_float), Status::Done);
        let chord = Chord { key: Char('n'), cmd: true, alt: true, shift: false, ctrl: false };
        assert_eq!(new_float.chord(), Some(chord.clone()));
        assert_eq!(command_for_chord(&chord).map(|i| i.selector.as_str()), Some("newFloatingPaneWithCurrentProfile:"));
        assert_eq!(by_identifier("New Floating Pane with Current Profile").map(|i| i.selector.as_str()), Some("newFloatingPaneWithCurrentProfile:"));

        let move_float = by_id("Session > Move Session > Move Session to Floating Pane").unwrap();
        assert_eq!(move_float.selector, "moveSessionToFloatingPane:");
        assert_eq!(move_float.identifier, "Move Session to Floating Pane");
        assert_eq!(status(move_float), Status::Done);
        assert_eq!(by_identifier("Move Session to Floating Pane").map(|i| i.selector.as_str()), Some("moveSessionToFloatingPane:"));

        let expected = [
            ("Bring to Front", "bringFloatingPaneToFront:", "Floating Panes.Bring to Front"),
            ("Send to Back", "sendFloatingPaneToBack:", "Floating Panes.Send to Back"),
            ("Select Next Floating Pane", "selectNextFloatingPane:", "Floating Panes.Select Next Floating Pane"),
            ("Dock Floating Pane", "dockFloatingPane:", "Floating Panes.Dock Floating Pane"),
            ("Hide Floating Panes", "toggleFloatingPanesHidden:", "Floating Panes.Hide Floating Panes"),
            ("Move Floating Pane Up", "moveFloatingPaneUp:", "Floating Panes.Move Floating Pane Up"),
            ("Move Floating Pane Down", "moveFloatingPaneDown:", "Floating Panes.Move Floating Pane Down"),
            ("Move Floating Pane Left", "moveFloatingPaneLeft:", "Floating Panes.Move Floating Pane Left"),
            ("Move Floating Pane Right", "moveFloatingPaneRight:", "Floating Panes.Move Floating Pane Right"),
        ];
        for (title, sel, ident) in expected {
            let item = by_id(&format!("Window > Split Pane > Floating Panes > {title}")).unwrap_or_else(|| panic!("{title}"));
            assert_eq!(item.selector, sel);
            assert_eq!(item.identifier, ident);
            assert_eq!(status(item), Status::Done);
            assert_eq!(by_identifier(ident).map(|i| i.selector.as_str()), Some(sel));
        }
        let sub_items: Vec<_> = items()
            .iter()
            .filter(|i| i.path.as_slice() == ["Window", "Split Pane", "Floating Panes"])
            .collect();
        assert!(sub_items.iter().any(|i| i.separator), "Floating Panes submenu separates movement items");
        assert!(crate::app::seltools_ui::CHECKED.contains(&"toggleFloatingPanesHidden:"));
        // Secure Keyboard Entry is made a check item (E1).
        assert!(crate::app::seltools_ui::CHECKED.contains(&"toggleSecureInput:"));
    }

    #[test]
    fn triggers_menu_toggles_the_right_trigger_past_a_malformed_one() {
        let row = |action: &str, regex: &str, disabled: bool| {
            let mut t = toml::Table::new();
            t.insert("action".into(), toml::Value::String(action.into()));
            t.insert("regex".into(), toml::Value::String(regex.into()));
            if disabled {
                t.insert("disabled".into(), toml::Value::Boolean(true));
            }
            toml::Value::Table(t)
        };
        let stored = toml::Value::Array(vec![row("BellTrigger", "ok0", false), row("NoSuchTrigger", "malformed", false), row("BellTrigger", "ok2", true)]);
        let indexed = crate::triggers::parse_indexed(&stored);
        let items = super::super::statusbar_content::trigger_items(&indexed);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0], (0, "Ring Bell \u{2014} ok0".to_string(), true));
        assert_eq!(items[1], (2, "Ring Bell \u{2014} ok2".to_string(), false));

        let toggled = crate::triggers::toggle_disabled_at(&stored, items[1].0).expect("toggles ok2 at index 2");
        let after = super::super::statusbar_content::trigger_items(&crate::triggers::parse_indexed(&toggled));
        assert_eq!(after, vec![(0, "Ring Bell \u{2014} ok0".to_string(), true), (2, "Ring Bell \u{2014} ok2".to_string(), true)]);
    }
}

// Last in the file: tests that read the live source stop at the first test marker.
/// Every text the menu bar draws, labels and shortcut text as the menu would hold them, for the
/// font's glyph test (`egui_host`).
#[cfg(test)]
pub(crate) fn all_texts() -> Vec<String> {
    let mut out = Vec::new();
    for item in menus::shown_items() {
        out.push(menus::shown_label(item.label()));
        out.push(menu_text(item));
    }
    out
}
