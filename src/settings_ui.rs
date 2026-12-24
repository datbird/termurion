//! The settings window, laid out like iTerm2's profile editor: a profile list on the
//! left, the eight tabs across the top, and one control per schema setting.

use toml::Value;
use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use crate::chrome;
use crate::globals::Globals;
use crate::layout::PaneId;
use crate::mouse::Mods;
use crate::profile::{self, Profile};
use crate::schema::{self, Kind, Setting};
use crate::settings_keys::{self, KeysState};
use crate::settings_profile_actions as pa;
use crate::store::Store;

/// A settings plist's global keys and legacy keys, next to its profiles.
type Imported = (Vec<(String, toml::Value)>, crate::import::Legacy);

/// A profile tab's rows, in the order iTerm2's xib draws them (`scripts/order-schema.py`; the order is held
/// by `ui_labels`). iTerm2's profile panes have no section headings, so the tab is one group with no name.
pub fn sections(tab: &str) -> Vec<(String, Vec<&'static Setting>)> {
    let rows: Vec<&'static Setting> = schema::profile().iter().filter(|s| s.tab == tab).collect();
    if rows.is_empty() { Vec::new() } else { vec![(String::new(), rows)] }
}

pub fn rgb_of(v: &Value) -> [u8; 3] {
    let t = v.as_table();
    let c = |k: &str| {
        let f = t.and_then(|t| t.get(k)).and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))).unwrap_or(0.0);
        (f.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    [c("r"), c("g"), c("b")]
}

pub fn value_of_rgb(c: [u8; 3]) -> Value {
    profile::color_value(crate::palette::rgb(c[0], c[1], c[2]))
}

/// The Profiles window's remembered tag sidebar state (`iTermProfilesWindowController.m:42`).
const PROFILES_TAGS_OPEN: &str = "NoSyncProfilesWindowTagsOpen";
/// "Close this window after opening a profile." (`kCloseBookmarksWindowAfterOpening`).
pub const CLOSE_AFTER_OPENING: &str = "CloseBookmarksWindowAfterOpening";

/// The side of the Colors tab's hue and chroma wheel.
const HUE_WHEEL_SIZE: f32 = 180.0;

pub enum Edit {
    None,
    Changed(String),
    /// The Session Hotkey row set (or cleared) the hotkey of this session; only the person's own
    /// edit gets here, and the app registers it.
    SessionHotkey(crate::layout::PaneId, Option<crate::hotkey::Shortcut>),
    /// Edit Session on a pane with no copy yet changed these values: the app divorces the pane
    /// and sets them on the copy (the saved profile stays as it was).
    SessionEdit(crate::layout::PaneId, Vec<(String, Option<Value>)>),
    Imported(usize),
    /// The JSON files picked for Import JSON Profiles; the app imports them (an alert may stop it).
    ImportJson(Vec<crate::localfs::LocalPath>),
    Error(String),
    /// An OK-only alert the person's own action raised (a trigger file that did not import or
    /// export, `TriggerController.m:1155-1163`); the App shows it through `ask_scripts`.
    Alert { heading: String, text: String },
    /// Open these profiles (the Profiles window's selection, in list order) as `How`.
    OpenMany(Vec<String>, How),
    /// "Edit Profiles\u{2026}": Settings on this profile's General tab, or on the Profiles page.
    EditProfiles(Option<String>),
    /// A global setting changed (Keys or Pointer).
    GlobalsChanged,
    /// The snippets changed (Settings > Shortcuts).
    SnippetsChanged,
    /// A settings folder was just picked with "Load settings from a custom folder or URL"
    /// turned on: the settings changed, and "Copy local settings to custom folder now?" asks.
    PrefsCopyNow,
    /// General > Settings' Save Now.
    PrefsSaveNow,
    /// A pick from the unsaved settings notice's menu (`UserDefaultsUnsavedController.swift`).
    Unsaved(crate::remote_prefs::UnsavedAction),
    /// General > Settings' Export All Settings and Data button.
    ExportAll,
    /// General > Settings' Import All Settings and Data button.
    ImportAll,
    /// General > Settings' Erase All Settings and Data button.
    EraseAll,
    /// General > Magic > Manage Permissions revoked these always-allowed SSH hosts.
    RevokeIt2Grants(Vec<String>),
    /// A color preset is being previewed (or the preview was put back): the panes redraw, and
    /// nothing is saved (B2).
    Preview,
}

/// What `App::apply_edit` does first with an edit (B2): false when nothing more is applied (no edit,
/// or a preview, which only redraws). Any other edit first puts a stale preview back through
/// `restore`, so the previewed colors are never in the store when it is saved.
pub fn gate_edit(edit: &Edit, restore: &mut dyn FnMut()) -> bool {
    if !edit_arms_save(edit) {
        return false;
    }
    restore();
    true
}

/// The one save of the profile store (`App::save_store`): a live color preview is put back first
/// (through `restore`, which says whether a profile changed), so no save path writes previewed
/// colors, whether or not an edit led to it. Whether the colors were put back, and the save's result.
pub fn save_restored(store: &mut Store, restore: &mut dyn FnMut(&mut Store) -> bool) -> (bool, Result<(), String>) {
    let restored = restore(store);
    (restored, store.save())
}

/// Whether an edit starts the pause before the profiles are saved: a preview never does.
pub fn edit_arms_save(edit: &Edit) -> bool {
    !matches!(edit, Edit::Preview | Edit::None)
}

/// The settings window's panes, as iTerm2's toolbar lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Profiles,
    General,
    Keys,
    Shortcuts,
    Pointer,
    FxProfiles,
    Advanced,
    Appearance,
    Arrangements,
}

/// The page bar's options menu item (`PP:1096-1107`), bound to `NoSyncHideDefaultValuedSettings`.
pub const SHOW_INDICATORS: &str = "Show indicators for non-default values";
/// The options menu's name (iTerm2's search field menu, `PP:1096`), shown on hover.
pub const SEARCH_OPTIONS: &str = "Search Options";
/// The options menu button's glyph: Segoe Fluent Icons' Search.
const SEARCH_GLYPH: char = '\u{E721}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Tab,
    Window,
    SplitRight,
    SplitDown,
    FloatingPane,
    /// The first profile in a new window and the rest as its tabs ("New Tabs in New Window").
    TabsInNewWindow,
    /// The first profile in a new window and the rest split into it (Alt on a split button); the
    /// flag is true for side by side.
    SplitsInNewWindow(bool),
}

/// The Profiles window's buttons (`profileTableSelectionDidChange:`, `PWC:359-400`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Buttons {
    pub new_tab: bool,
    pub new_window: bool,
    pub new_window_title: &'static str,
    pub new_tabs_in_new_window: bool,
    pub splits: bool,
    pub floating_pane: bool,
}

/// Which buttons are enabled for `selected` profiles; `window_exists` is whether a terminal window is open.
pub fn profiles_buttons(selected: usize, window_exists: bool, any_prevents_tabs: bool) -> Buttons {
    if selected == 0 {
        return Buttons { new_tab: false, new_window: false, new_window_title: "New Window", new_tabs_in_new_window: false, splits: false, floating_pane: false };
    }
    // New Tab stays enabled with no window: its shortcut is Enter (`PWC:372-374`).
    Buttons {
        new_tab: !any_prevents_tabs,
        new_window: true,
        new_window_title: if selected > 1 { "New Windows" } else { "New Window" },
        new_tabs_in_new_window: selected > 1 && !any_prevents_tabs,
        splits: selected > 1 || window_exists,
        floating_pane: window_exists,
    }
}

/// The Profiles window's context menu for `selected` rows (`profileTable:menuForEvent:`).
pub fn profiles_context_menu(selected: usize) -> Vec<&'static str> {
    match selected {
        0 => Vec::new(),
        1 => vec!["Edit Profile\u{2026}", "Open in New Tab", "Open in New Window"],
        _ => vec!["Open in New Tabs", "Open in New Windows"],
    }
}

/// Whether "Close this window after opening a profile." closes the window after `how`
/// (`PWC:285-340`): after every kind of opening, splits into the current window included
/// (`openBookmarkInVerticalPane:` and `openBookmarkInHorizontalPane:` close it too, `PWC:298-301`, `:311-314`).
/// Only the Profiles window reads its box (`PWC` is the only reader of
/// CloseBookmarksWindowAfterOpening); an Open All from the Profiles menu never closes it.
pub fn closes_after(key: bool, _how: How, from: Opener) -> bool {
    key && from == Opener::ProfilesWindow
}

/// Where several profiles were opened from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opener {
    ProfilesWindow,
    /// The Profiles menu's Open All.
    Menu,
}

/// The General tab's Shortcut popup (`PGP:1329-1418`): "none", A-Z and 0-9, each titled
/// "Ctrl+Win+A", and "Ctrl+Win+A (Name)" for a key a profile holds. Answers the new key
/// (None clears) when one was picked; the profile's own value is set here.
fn shortcut_row(ui: &mut egui::Ui, s: &Setting, profile: &mut Profile, rows: &[(String, String, Option<char>)]) -> Option<Option<char>> {
    let titles = crate::profile_menu::shortcut_titles(rows);
    let current = crate::profile_menu::shortcut_tag(crate::profile_menu::stored_key(&profile.string("Shortcut")).unwrap_or(' '));
    let shown = |title: &str| if title.is_empty() { "None".to_string() } else { title.to_string() };
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.label(&s.label).on_hover_text(&s.help);
        let text = titles.iter().find(|(t, _)| *t == current).map(|(_, t)| shown(t)).unwrap_or_default();
        egui::ComboBox::from_id_salt("profile_shortcut").selected_text(text).show_ui(ui, |ui| {
            for (tag, title) in &titles {
                if ui.selectable_label(*tag == current, shown(title)).clicked() && *tag != current {
                    picked = Some(crate::profile_menu::shortcut_key(*tag));
                }
            }
        });
    });
    if let Some(key) = picked {
        match key {
            Some(k) => profile.set("Shortcut", Value::String(k.to_string())),
            None => {
                profile.values.remove("Shortcut");
            }
        }
    }
    picked
}

/// Copy to Profile's button text (`PreferencePanel.xib:10840-10850`).
pub const COPY_TO_PROFILE: &str = "Copy Current Settings to Selected Profile";

/// Whether the Edit Session window follows the active session (`PseudoTerminal.m:5047-5049`):
/// unless Advanced "Pin Edit Session" is on, while the window is open for a session.
pub fn follows(pin: bool, open_for_session: bool) -> bool {
    !pin && open_for_session
}

/// Whether typing a session name locks the title (`ProfilesGeneralPreferencesViewController.m:1617-1623`):
/// "Allow Title Setting" is on and "Auto-lock session name after editing it" (`key`) is set.
pub fn lock_after_name_edit(allow_title: bool, key: bool) -> bool {
    allow_title && key
}

/// The pane Edit Session moves to when the active pane changed from `seen` to `now`.
pub fn follow_target(seen: Option<PaneId>, now: Option<PaneId>, pin: bool, editing: Option<PaneId>) -> Option<PaneId> {
    let now = now?;
    (seen != Some(now) && editing.is_some_and(|e| e != now) && follows(pin, editing.is_some())).then_some(now)
}

/// The Edit Session pane after `closed` closed.
/// What `now` changed from `base`, as session values (None removes a key).
pub fn session_diff(base: &Profile, now: &Profile) -> Vec<(String, Option<Value>)> {
    let mut out: Vec<(String, Option<Value>)> = now.values.iter().filter(|(k, v)| base.values.get(*k) != Some(*v)).map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
    out.extend(base.values.keys().filter(|k| !now.values.contains_key(*k)).map(|k| (k.clone(), None)));
    out
}

/// 13y2 review 9c I1: the profile Copy Current Settings writes to: the person's pick when it is
/// still a profile, else the list's selection (the session's original saved profile, iTerm2's
/// preselection `PGP:459-462`), never the session copy's own Guid.
pub fn copy_destination(chosen: Option<&str>, profiles: &[(String, String)], list_selected: &str) -> String {
    chosen.filter(|d| profiles.iter().any(|(g, _)| g == d)).unwrap_or(list_selected).to_string()
}

/// 13y2 review 9c I2: the edit a scratch profile's diff becomes. A live color preview (a hover,
/// not a click) is never an edit: it shows and reverts when the pointer leaves.
pub fn scratch_edit(diff: Vec<(String, Option<Value>)>, previewing: bool) -> Option<Vec<(String, Option<Value>)>> {
    (!previewing && !diff.is_empty()).then_some(diff)
}

/// 13y2 review 9c I3: a deferred write (the key-binding override warning) that landed on the
/// saved profile `guid` while the session had no copy: the saved profile goes back to `before`
/// and the change returns as the session's diff (invariant 4: the saved profile is never edited
/// from Edit Session).
pub fn redirect_to_session(store: &mut Store, guid: &str, before: Profile) -> Vec<(String, Option<Value>)> {
    let Some(p) = store.get_mut(guid) else { return Vec::new() };
    let diff = session_diff(&before, p);
    *p = before;
    diff
}

pub fn edit_session_after_close(editing: Option<PaneId>, closed: PaneId) -> Option<PaneId> {
    editing.filter(|&p| p != closed)
}

/// Whether the answer to the Replace question (button `index`) goes ahead.
pub fn copy_confirmed(index: usize) -> bool {
    index == 0
}

/// Copy to Profile (`ProfilePreferencesViewController.m:765-812`): the session's values with the
/// destination's guid and name; the original guid, the session hotkey and the keys that make a
/// profile transient or dynamic are removed (P4; the destination keeps its own loader marks),
/// each trigger's performance entry is dropped, and the one network-path filter runs over it (P3).
pub fn copied_profile(session: &Profile, destination: &Profile) -> Profile {
    let mut values = session.values.clone();
    for key in [profile::GUID, profile::NAME, "Shortcut"] {
        values.remove(key);
    }
    for key in [crate::session_profile::ORIGINAL_GUID, "Session Hotkey", "Bonjour Service Address"] {
        values.remove(key);
    }
    crate::dynamic_profiles::strip_internal(&mut values);
    for key in [profile::GUID, profile::NAME, "Shortcut"] {
        if let Some(v) = destination.values.get(key) {
            values.insert(key.to_string(), v.clone());
        }
    }
    if let Some(Value::Array(tags)) = values.get_mut("Tags") {
        tags.retain(|t| t.as_str() != Some("bonjour"));
    }
    if let Some(Value::Array(triggers)) = values.get_mut("Triggers") {
        for t in triggers.iter_mut().filter_map(Value::as_table_mut) {
            t.remove("performance");
        }
    }
    crate::start_dir::scrub_map(&mut values);
    let mut copy = Profile::from_values(values);
    // The destination keeps its own loader marks: a dynamic profile stays dynamic (and out of
    // profiles.toml). `from_values` strips them from outside values, so they go back by `set`.
    for (key, v) in crate::dynamic_profiles::internal_of(&destination.values) {
        copy.set(&key, v);
    }
    copy
}

/// Opening more than this many sessions at once asks first (`kWarningThreshold`, `iTermController.m:950`).
pub const OPEN_ASK_ABOVE: usize = 10;

/// Whether opening `count` profiles at once asks first.
pub fn asks_before_opening(count: usize) -> bool {
    count > OPEN_ASK_ABOVE
}

/// One step of opening several profiles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// A tab in the current window.
    Tab(String),
    /// A window of its own.
    Window(String),
    /// A split of the current pane (side by side when the flag is true).
    Split(bool, String),
    /// A floating pane in the current tab.
    FloatingPane(String),
    /// A new window with the first profile, and the rest as its tabs or splits.
    NewWindow(String, Rest),
}

/// How the profiles after the first join a new window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rest {
    Tabs(Vec<String>),
    Splits(bool, Vec<String>),
}

impl Rest {
    /// The profiles after the first.
    pub fn guids(&self) -> impl Iterator<Item = &String> {
        match self {
            Rest::Tabs(g) | Rest::Splits(_, g) => g.iter(),
        }
    }
}

/// The steps that open `guids` (in list order) as `how` (`_openBookmarkInTab:firstInWindow:inPane:`,
/// `_openProfilesAsSplitsInNewWindow:`, `PWC:213-290`).
pub fn open_plan(guids: &[String], how: How, window_exists: bool) -> Vec<Step> {
    let Some((first, rest)) = guids.split_first() else { return Vec::new() };
    let in_new_window = |rest_of: Rest| if rest.is_empty() { Step::Window(first.clone()) } else { Step::NewWindow(first.clone(), rest_of) };
    match how {
        How::Tab => guids.iter().cloned().map(Step::Tab).collect(),
        How::Window => guids.iter().cloned().map(Step::Window).collect(),
        How::FloatingPane => guids.iter().cloned().map(Step::FloatingPane).collect(),
        How::TabsInNewWindow => vec![in_new_window(Rest::Tabs(rest.to_vec()))],
        How::SplitsInNewWindow(side) => vec![in_new_window(Rest::Splits(side, rest.to_vec()))],
        How::SplitRight | How::SplitDown => {
            let side = how == How::SplitRight;
            if window_exists {
                guids.iter().cloned().map(|g| Step::Split(side, g)).collect()
            } else {
                vec![in_new_window(Rest::Splits(side, rest.to_vec()))]
            }
        }
    }
}

/// What Enter in the search field or a double click opens (`profileTableRowSelected:`): tabs, or
/// windows with Shift. Each profile is launched on its own, so one that refuses tabs still gets a
/// window (`App::new_tab`), whatever the rest of the selection are.
pub fn row_opens(shift: bool) -> How {
    if shift { How::Window } else { How::Tab }
}

/// Stores what an iTerm2 import gave: the profiles (replacing any with the same Guid) and, for a
/// settings plist, its global keys, with the legacy keys migrated and the AI migration redone.
fn apply_import(store: &mut Store, globals: &mut Globals, mut list: Vec<Profile>, globals_read: Option<Imported>) -> Edit {
    let n = list.len();
    let mut values = Vec::new();
    let plist = globals_read.is_some();
    if let Some((v, legacy)) = globals_read {
        values = v;
        crate::import::migrate_legacy(&mut values, &legacy, &mut list);
    }
    for p in list {
        store.profiles.retain(|q| q.guid() != p.guid());
        store.add(p);
    }
    if plist {
        for (k, v) in values {
            globals.set(&k, v);
        }
        crate::ai_models::migrate_after_import(globals);
    }
    Edit::Imported(n)
}

/// What a picked iTerm2 file gives: its profiles and, for a settings plist, the global and legacy
/// keys. The Mac's live iTerm2 file is read from the preferences domain instead (the file can lag).
fn import_picked(path: &std::path::Path, live: Option<&std::path::Path>) -> Result<(Vec<Profile>, Option<Imported>), String> {
    if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("plist")) {
        return crate::import::from_file(path).map(|list| (list, None));
    }
    let bytes = crate::import::source_bytes(
        path,
        live,
        || crate::platform::iterm2_prefs::read_domain(crate::platform::iterm2_prefs::ITERM2_DOMAIN),
        |p| crate::localfs::judge_io(p).and_then(|p| crate::localfs::read(&p)),
    )?;
    let all = crate::import::from_plist_all(&bytes)?;
    Ok((all.profiles, Some((all.globals, all.legacy))))
}

/// The settings editor, or iTerm2's Profiles window (Cmd+O): a list to start sessions from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Settings,
    Profiles,
}

pub struct SettingsWindow {
    host: crate::egui_host::EguiHost,
    selected: Option<String>,
    tab: usize,
    mode: Mode,
    page: Page,
    keys: KeysState,
    mods: Mods,
    /// The Automatic Profile Switching rule warning, until the next commit.
    aps_warning: Option<String>,
    arr: crate::settings_arrangements::State,
    shortcuts: crate::settings_shortcuts::State,
    /// Hotkey windows: the sheet, and registration failures from the app.
    pub hotkeys: crate::settings_hotkey::HotkeyUi,
    /// Profiles > Session's "Configure Status Bar" was pressed for this profile Guid: the
    /// status bar setup window opens for it (the app takes it after each frame).
    pub configure_status_bar: Option<String>,
    /// Profiles > Window's "Rich Tab Content..." was pressed for this profile Guid: the
    /// rich tab content editor opens for it (the app takes it after each frame).
    pub configure_tab_content: Option<String>,
    /// Profiles > Terminal's "Change Locale\u{2026}" was pressed for this profile Guid: the locale
    /// picker opens for it (the app takes it after each frame).
    pub locale_pick: Option<String>,
    /// Profiles > General's Configure SSH sheet.
    ssh_sheet: Option<crate::settings_ssh::Sheet>,
    /// General > Magic's Manage Permissions sheet.
    permissions_sheet: Option<crate::settings_permissions::Sheet>,
    /// A page to open in the browser (the Configure SSH help button); the app takes it after
    /// each frame.
    pub open_url: Option<String>,
    /// Profiles > General's "URL schemes:" menu chose a scheme Termurion does not handle yet: the
    /// not-default question to ask (the app takes it after each frame).
    pub scheme_ask: Option<SchemeAsk>,
    /// Profiles > Text's "Manage Special Exceptions" was pressed for this profile Guid: the
    /// window opens for it (the app takes it after each frame).
    pub special_exceptions: Option<String>,
    /// The window was opened from a tmux session (iTerm2's `_tmuxSession`, set by how the
    /// panel opened, `PreferencePanel.m:725-766`): its status bar controls are disabled.
    tmux_session: bool,
    /// The pane Settings is open for (Edit Session); None for plain Settings. The app keeps it
    /// at the active session unless Pin Edit Session is on (`follow_target`); 13u's "Session
    /// Hotkey" row reads it to know which pane to write.
    pub edit_session: Option<PaneId>,
    /// The shared Guid of the profile that pane uses: its Session Hotkey row shows only while that
    /// profile is the one selected.
    pub edit_session_profile: Option<String>,
    /// Edit Session's Copy to Profile: the destination picked (the shared profile until one is),
    /// the one the question is about, and the confirmed copy the app takes after each frame.
    copy_dest: Option<String>,
    copy_pending: Option<String>,
    pub copy_request: Option<(PaneId, String)>,
    /// What the dynamic profile warning's buttons ask the app to do, taken after each frame.
    pub dynamic_request: Option<DynamicRequest>,
    /// Dynamic profiles whose first edit already showed the warning in this window.
    dynamic_warned: std::collections::HashSet<String>,
    /// `show_shortcuts_editor`'s sheet, opened on the next frame.
    open_editor: Option<(crate::settings_shortcuts::Tab, Option<usize>)>,
    /// The search field's text and highlighted result.
    search: crate::settings_search::SearchState,
    /// Profiles > Bulk Copy from Selected Profile\u{2026}, while its sheet is open.
    bulk: Option<pa::BulkCopy>,
    /// Alerts for JSON files that did not import, shown one after another.
    /// A saved JSON file to show in Explorer (the app takes it with `take_reveal`).
    json_reveal: Option<String>,
    /// The installed font families, for the Text tab's font menus; the app lists them when the
    /// window opens.
    pub fonts: Vec<String>,
    /// What the app found out about fonts: whether "family@pixels" asks for anti-aliasing.
    pub font_hints: std::collections::HashMap<String, bool>,
    /// Fonts the Text tab wants a hint for, as (family, pixels per em); the app answers after
    /// each frame.
    pub font_questions: Vec<(String, u16)>,
    /// What the app found out about a font name: its family and the members of it.
    pub font_info: std::collections::HashMap<String, crate::render::FontInfo>,
    /// Font names the Text tab wants described; the app answers after each frame.
    pub font_info_questions: Vec<String>,
    /// The registered session title providers as (display name, unique id), for the Title
    /// Function popup; the app sets them when the window opens and when they change.
    pub title_providers: Vec<(String, String)>,
    /// The edited session's hotkey, as the app holds it (the row shows it).
    pub session_hotkey: Option<crate::hotkey::Shortcut>,
    /// The row's value waits for the person's answer (a program's or a restored value): not registered.
    pub session_hotkey_waiting: bool,
    /// The row's value is stored but not registered and no question waits (answered Ignore, refused
    /// by a tmux decision, or not the chord that was allowed): the row says so, never shows it as live.
    pub session_hotkey_refused: Option<crate::session_hotkeys::NotLive>,
    /// Session > Prevent Sleep's gray line (`PSV:465-482`), set by the app.
    pub sleep_status: String,
    /// Settings > Advanced: the search, the non-default filter and the field being edited.
    advanced: crate::settings_advanced_pane::AdvancedState,
    /// Settings > General > AI: its sub-tab and whether it was just revealed.
    pub ai: crate::settings_ai::State,
    /// Settings > FX Profiles: the form, and what its buttons ask of the app (taken after each frame).
    fx: crate::settings_fx_profiles::PageState,
    pub fx_actions: Vec<crate::settings_fx_profiles::PageAction>,
    /// The warning shown over the window (iTerm2's sheet), until it is answered.
    sheet: Option<settings_keys::SheetWarning>,
    /// "Always show alerts with remembered selections"; the app sets it before each redraw.
    pub show_remembered: bool,
    /// The unsaved settings notice: shown (Some) when settings load from a custom location and
    /// differ from what it holds; true when that location is a URL. Set by the app each frame.
    pub unsaved: Option<bool>,
    /// The warnings answered since the app last took them: it lists the automatic answers in
    /// Suppressed Alerts and saves the settings a remembered answer changed.
    pub answered: Vec<settings_keys::SheetAnswer>,
    /// The Colors tab's presets: the Editing mode, a live hover preview, the questions and dialogs.
    presets: crate::settings_presets::State,
    /// The profile list's search, tag sidebar and selection. The Profiles window's sidebar state is
    /// saved in `NoSyncProfilesWindowTagsOpen`; Settings keeps its own per window.
    list: crate::profile_list_ui::ListState,
    list_init: bool,
    /// Whether a terminal window is open; the app sets it before each redraw (it enables the
    /// Profiles window's split buttons).
    pub window_exists: bool,
    /// Whether the current terminal window can create a floating pane (enables New Floating Pane).
    pub can_create_float: bool,
    /// Effective UI-element state from `App::presence_tick`, used to force `ShowMenuBarItem`.
    pub ui_element_now: bool,
    /// Set by Pointer > Quick Look Configure sheet when user toggles "Preview links to any domain on hover".
    pub quick_look_allow_all: Option<bool>,
    /// Whether WebView2 runtime is available on Windows (set by `App` before redraw).
    pub quick_look_runtime_ok: bool,
}

/// What the dynamic profile warning asks of the app (its buttons).
#[derive(Clone, Debug, PartialEq)]
pub enum DynamicRequest {
    /// "Mark as Rewritable" for this profile.
    Mark(String),
    /// "Reveal in Explorer" for this profile's file.
    Reveal(String),
}

/// Turning from page `from` to `to` applies a custom scripts folder typed and not yet applied
/// (iTerm2's `willDeselectTab`, `GP:3432-3434`), taking the note; staying on a page keeps it.
fn page_turn_applies(ctx: &egui::Context, from: Page, to: Page) -> bool {
    from != to && settings_keys::take_folder_pending(ctx)
}

impl SettingsWindow {
    /// Turns to one pane of the settings. True when a custom scripts folder typed on the
    /// page left is to be applied (`page_turn_applies`): the caller applies
    /// `Edit::GlobalsChanged`.
    #[must_use]
    pub fn show_page(&mut self, page: Page) -> bool {
        let apply = page_turn_applies(self.host.ctx(), self.page, page);
        self.page = page;
        apply
    }

    /// Reveals one setting as a search result does: its pane and the marked control.
    pub fn reveal_setting(&mut self, key: &str) {
        self.search.pending = Some(key.to_string());
        self.host.window.request_redraw();
    }

    /// Shows Settings > General > AI on one of its sub-tabs (the gate's Reveal, Codecierge's
    /// Reveal Setting; iTerm2 opens Settings at `Enable AI`, `GK:61-63`, `CC:741-743`). It turns
    /// the page through `show_page`, so its answer is the same: true when a typed custom scripts
    /// folder is to be applied.
    #[must_use]
    pub fn show_ai(&mut self, sub: crate::settings_ai::SubTab) -> bool {
        let apply = self.show_page(Page::General);
        self.ai.sub = sub;
        self.ai.reveal = true;
        self.host.window.request_redraw();
        apply
    }

    /// Whether the FX Profiles page is the one shown.
    pub fn shows_fx_profiles(&self) -> bool {
        self.mode == Mode::Settings && self.page == Page::FxProfiles
    }

    /// Whether Settings > General > AI > General shows, where the model popup, the Ollama
    /// pickers and Manage AI Models read the discovered models.
    pub fn shows_ai_models(&self) -> bool {
        shows_ai_models_on(self.mode, self.page, self.ai.sub)
    }

    /// A file to show in Explorer (an exported color preset), taken after each frame.
    pub fn take_reveal(&mut self) -> Option<String> {
        self.presets.reveal.take().or_else(|| self.json_reveal.take()).or_else(crate::settings_triggers::take_reveal)
    }

    /// Puts a live color preview's colors back before anything is saved or the window goes (B2).
    /// True when a profile changed.
    pub fn restore_preview(&mut self, store: &mut Store) -> bool {
        self.presets.restore(store)
    }

    /// Whether a custom scripts folder was typed and not yet applied, clearing the note
    /// (`settings_keys::take_folder_pending`).
    pub fn take_folder_pending(&mut self) -> bool {
        settings_keys::take_folder_pending(self.host.ctx())
    }

    /// Whether the Space row committed a numbered desktop since the last call, clearing the
    /// note: the app then asks the "make sure the desktop exists" warning (`PWP:1087-1098`).
    pub fn take_space_warning(&mut self) -> bool {
        self.host.ctx().data_mut(|d| d.remove_temp::<bool>(egui::Id::new("space_warning"))).unwrap_or(false)
    }

    /// Shows one profile on one of its tabs (Profiles > Session for the status bar).
    pub fn show_profile_tab(&mut self, guid: &str, tab: &str) {
        self.page = Page::Profiles;
        self.selected = Some(guid.to_string());
        if let Some(i) = schema::TABS.iter().position(|t| *t == tab) {
            self.tab = i;
        }
        self.host.window.request_redraw();
        self.focus();
    }

    /// Shows Settings > Shortcuts on one of its tabs (the status bar menus' Edit Actions
    /// and Edit Snippets, iTerm2's `sessionEditActions` and `sessionEditSnippets`).
    pub fn show_shortcuts_tab(&mut self, tab: crate::settings_shortcuts::Tab) {
        self.page = Page::Shortcuts;
        self.shortcuts.show_tab(tab);
        self.host.window.request_redraw();
        self.focus();
    }

    /// Shows Settings > Shortcuts with a tab's editor open (the toolbelt's Add and Edit): a new
    /// snippet or action (`index` None), or the one at `index`. The sheet is filled from the
    /// snippets and the actions on the next frame, which has them.
    pub fn show_shortcuts_editor(&mut self, tab: crate::settings_shortcuts::Tab, index: Option<usize>) {
        self.page = Page::Shortcuts;
        self.shortcuts.show_tab(tab);
        self.open_editor = Some((tab, index));
        self.host.window.request_redraw();
        self.focus();
    }

    /// The Edit Action sheet is open.
    pub fn editing_action(&self) -> bool {
        self.open_editor.is_some_and(|(t, _)| t == crate::settings_shortcuts::Tab::Actions) || self.shortcuts.editing_action()
    }

    /// Follows a forced appearance (`tab_theme::forced_dark`), or Windows' when `None`.
    pub fn follow_theme(&self, forced: Option<bool>) {
        self.host.follow_theme(forced);
    }

    pub fn open(event_loop: &ActiveEventLoop, gpu: &crate::gpu_shared::GpuShared, mode: Mode) -> Result<Self, String> {
        let (title, w, h) = match mode {
            Mode::Settings => ("Termurion Settings", 980.0, 720.0),
            Mode::Profiles => ("Profiles", 420.0, 460.0),
        };
        let host = crate::egui_host::EguiHost::open(event_loop, gpu, title, w, h)?;
        let host_dark = host.window.theme().is_none_or(|t| t == winit::window::Theme::Dark);
        settings_keys::add_icon_font(host.ctx());
        if mode == Mode::Settings
            && let Some(h) = host.hwnd() {
                crate::platform::key_record::set_settings_window(h);
            }
        Ok(SettingsWindow {
            host,
            selected: None,
            tab: 0,
            mode,
            page: Page::Profiles,
            keys: KeysState::default(),
            mods: Mods::default(),
            aps_warning: None,
            arr: Default::default(),
            shortcuts: Default::default(),
            hotkeys: Default::default(),
            configure_status_bar: None,
            configure_tab_content: None,
            locale_pick: None,
            ssh_sheet: None,
            permissions_sheet: None,
            open_url: None,
            scheme_ask: None,
            special_exceptions: None,
            tmux_session: false,
            edit_session: None,
            edit_session_profile: None,
            copy_dest: None,
            copy_pending: None,
            copy_request: None,
            dynamic_request: None,
            dynamic_warned: Default::default(),
            open_editor: None,
            search: Default::default(),
            bulk: None,
            json_reveal: None,
            fonts: Vec::new(),
            font_hints: Default::default(),
            font_questions: Vec::new(),
            font_info: Default::default(),
            font_info_questions: Vec::new(),
            title_providers: Vec::new(),
            session_hotkey: None,
            session_hotkey_waiting: false,
            session_hotkey_refused: None,
            sleep_status: String::new(),
            advanced: Default::default(),
            ai: Default::default(),
            fx: Default::default(),
            fx_actions: Vec::new(),
            sheet: None,
            show_remembered: false,
            unsaved: None,
            answered: Vec::new(),
            presets: crate::settings_presets::State::new(host_dark),
            list: Default::default(),
            list_init: false,
            window_exists: true,
            can_create_float: true,
            ui_element_now: false,
            quick_look_allow_all: None,
            quick_look_runtime_ok: false,
        })
    }

    /// How the window was last opened: from a tmux session (Edit Session) or any other way.
    pub fn set_tmux_session(&mut self, tmux: bool) {
        self.tmux_session = tmux;
        self.host.window.request_redraw();
    }

    /// "Edit Profiles\u{2026}" (`editBookmarks:`): the Profiles page, on this profile's General tab
    /// when there is one.
    pub fn show_profiles(&mut self, guid: Option<&str>) {
        self.page = Page::Profiles;
        if let Some(g) = guid {
            self.selected = Some(g.to_string());
            self.tab = 0;
        }
        self.host.window.request_redraw();
        self.host.focus();
    }

    /// The profile the editor shows.
    pub fn selected_guid(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Shows this profile in the editor (Edit Session).
    pub fn select(&mut self, guid: &str) {
        self.selected = Some(guid.to_string());
        self.copy_dest = None;
        self.host.window.request_redraw();
    }

    pub fn focus(&self) {
        self.host.focus();
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.host.hwnd()
    }

    /// A binding editor is waiting for a key press.
    pub fn recording(&self) -> bool {
        self.keys.recording()
    }

    /// Feeds a window event to egui. Returns true when the window should redraw.
    pub fn event(&mut self, event: &WindowEvent) -> bool {
        if let WindowEvent::ModifiersChanged(m) = event {
            let s = m.state();
            self.mods = Mods { shift: s.shift_key(), alt: s.alt_key(), ctrl: s.control_key(), cmd: s.super_key() };
        }
        if let WindowEvent::KeyboardInput { event: k, .. } = event
            && self.keys.recording() {
                if k.state == winit::event::ElementState::Pressed {
                    let types = k.text.as_deref().is_some_and(|t| t.chars().any(|c| !c.is_control()));
                    let key = crate::platform::key_record::chord_key_of(k);
                    if self.mods.cmd && !crate::platform::keys::CMD_IS_A_KEY {
                        // Windows keeps the Win key: nothing is recorded, the recorder says why.
                        self.keys.refuse_win();
                    } else if let Some(chord) = key.and_then(|key| crate::shortcut_key::mode().table_chord(self.mods, types, &key)) {
                        // A chord with no pair of its own (Alt+Shift+PgUp) is recorded as iTerm2's chord.
                        self.keys.deliver(crate::keyroute::press_from_chord(&chord).stroke);
                        crate::platform::key_record::set_recording(self.keys.recording());
                    } else {
                        // The shortcut key's own modifiers are recorded as Cmd (Ctrl+Shift+D is Cmd+D).
                        let rec = crate::shortcut_key::mode().recorded_mods(self.mods, types);
                        if let Some(stroke) = crate::keystroke::from_key_event(k, rec) {
                            self.keys.deliver(crate::shortcut_key::recorded_stroke(stroke, self.mods, rec));
                            crate::platform::key_record::set_recording(self.keys.recording());
                        }
                    }
                }
                self.host.window.request_redraw();
                return true;
            }
        self.host.event(event)
    }

    pub fn redraw(&mut self, store: &mut Store, globals: &mut Globals, snippets: &mut crate::snippets::Store, fx_store: &mut crate::fx_store::Store, fx_screen: crate::settings_fx_profiles::Preview<'_>) -> Edit {
        let mut edit = Edit::None;
        let owner = self.host.hwnd();
        let selected = self.selected.get_or_insert_with(|| store.default_guid.clone()).clone();
        // Edit Session: the page edits the profile the session uses (its own copy once it has one);
        // the list keeps the saved profile selected, as the destination of Copy Current Settings.
        let page_guid = self.edit_session_profile.clone().filter(|_| self.edit_session.is_some()).unwrap_or_else(|| selected.clone());
        let mut tab = self.tab;
        let mut pick = None;
        // A fixed Theme forces its mode here too (`tab_theme::forced_dark`).
        let style = crate::tab_theme::from_value(globals.int(crate::tab_theme::KEY));
        let dark = crate::tab_theme::forced_dark(style).unwrap_or_else(|| self.host.window.theme().is_none_or(|t| t == winit::window::Theme::Dark));
        self.presets.editing.follow(dark);
        let presets = &mut self.presets;
        if !self.list_init {
            self.list_init = true;
            if self.mode == Mode::Profiles {
                self.list.tags_open = globals.bool(PROFILES_TAGS_OPEN);
                self.list.selection = vec![selected.clone()];
            }
        }
        let window_exists = self.window_exists;
        let can_create_float = self.can_create_float;
        let ui_element_now = self.ui_element_now;
        let list = &mut self.list;
        let list_rows = crate::profile_list::rows(&store.profiles);
        // The monitors, for the Window tab's Screen popup.
        let screens = if self.page == Page::Profiles && schema::TABS[self.tab] == "Window" { screens_of(&self.host.window) } else { Vec::new() };
        let mode = self.mode;
        let mut page = self.page;
        let keys = &mut self.keys;
        keys.quick_look_runtime_ok = self.quick_look_runtime_ok;
        let quick_look_allow_all = &mut self.quick_look_allow_all;
        let aps_warning = &mut self.aps_warning;
        keys.leader = crate::keystroke::parse(&globals.string("Leader"));
        let profiles: Vec<(String, String)> = store.profiles.iter().map(|p| (p.guid(), p.name())).collect();
        let profile_tables: Vec<(String, String, toml::Table)> = store.profiles.iter().map(|p| (p.guid(), p.name(), p.values.clone().into_iter().collect())).collect();
        match self.open_editor.take() {
            Some((crate::settings_shortcuts::Tab::Snippets, index)) => self.shortcuts.edit_snippet(index, crate::settings_shortcuts::clipboard_text().as_deref()),
            Some((crate::settings_shortcuts::Tab::Actions, index)) => self.shortcuts.edit_action(index, &crate::user_actions::load(globals.get("Actions").as_ref())),
            None => {}
        }
        let arr = &mut self.arr;
        let shortcuts = &mut self.shortcuts;
        settings_keys::set_snippets(&snippets.snippets);
        settings_keys::set_indicate_non_default(globals.bool("NoSyncHideDefaultValuedSettings"));
        let hk = &mut self.hotkeys;
        let configure_status_bar = &mut self.configure_status_bar;
        let configure_tab_content = &mut self.configure_tab_content;
        let locale_pick = &mut self.locale_pick;
        let ssh_sheet = &mut self.ssh_sheet;
        let permissions_sheet = &mut self.permissions_sheet;
        let open_url = &mut self.open_url;
        let scheme_ask = &mut self.scheme_ask;
        let special_exceptions = &mut self.special_exceptions;
        let home = crate::platform::paths::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
        let tmux_session = self.tmux_session;
        let edit_session = self.edit_session;
        let edit_session_profile = self.edit_session_profile.clone();
        let copy_dest = &mut self.copy_dest;
        let copy_pending = &mut self.copy_pending;
        let copy_request = &mut self.copy_request;
        let dynamic_request = &mut self.dynamic_request;
        let shortcut_rows: Vec<(String, String, Option<char>)> = store.profiles.iter().map(|p| (p.guid(), p.name(), crate::profile_menu::stored_key(&p.string("Shortcut")))).collect();
        let mut shortcut_take: Option<(String, Option<char>)> = None;
        let title_providers = &self.title_providers;
        let fonts = &self.fonts;
        let search = &mut self.search;
        let bulk = &mut self.bulk;
        let json_reveal = &mut self.json_reveal;
        let font_hints = &self.font_hints;
        let font_info = &self.font_info;
        let info_questions = std::cell::RefCell::new(Vec::<String>::new());
        let facts = |name: &str| match font_info.get(name) {
            Some(i) => Some(i.clone()),
            None => {
                info_questions.borrow_mut().push(name.to_string());
                None
            }
        };
        let questions = std::cell::RefCell::new(Vec::<(String, u16)>::new());
        let recommended = |family: &str, size_pt: f32| match font_hints.get(&crate::settings_fonts::hint_key(family, size_pt)) {
            Some(v) => *v,
            None => {
                questions.borrow_mut().push((family.to_string(), crate::settings_fonts::ppem(size_pt)));
                false
            }
        };
        let session_hotkey = self.session_hotkey.clone();
        let session_hotkey_waiting = self.session_hotkey_waiting;
        let session_hotkey_refused = self.session_hotkey_refused;
        let sleep_status = &self.sleep_status;
        let advanced = &mut self.advanced;
        let ai = &mut self.ai;
        let (fx, fx_actions) = (&mut self.fx, &mut self.fx_actions);
        let sheet = &mut self.sheet;
        let show_remembered = self.show_remembered;
        let unsaved = self.unsaved;
        let answered = &mut self.answered;
        let key_maps: Vec<toml::Table> = store.profiles.iter().map(|p| p.get("Keyboard Map").and_then(|v| v.as_table().cloned()).unwrap_or_default()).collect();
        let global_keys = globals.table("GlobalKeyMap");
        let hotkey_prefs: Vec<(String, crate::hotkey::Prefs)> = store.profiles.iter().map(|p| (p.guid(), crate::hotkey::Prefs::from_profile(p))).collect();
        let rule_owners: Vec<crate::aps::Candidate> = store
            .profiles
            .iter()
            .map(|p| crate::aps::Candidate { guid: p.guid(), name: p.name(), rules: p.get("Bound Hosts").and_then(|v| v.as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())).unwrap_or_default() })
            .collect();
        self.host.paint(|ui| {
            // The field menu item chosen on the last frame acts now, on its field.
            settings_keys::apply_field_op(ui.ctx());
            // A warning an editor raised on the last frame shows now, over everything.
            if sheet.is_none() {
                *sheet = keys.ask.take();
            }
            if let Some(w) = sheet.as_mut()
                && let Some(answer) = settings_keys::sheet_warning(ui.ctx(), globals, w, show_remembered) {
                    // Forget shows the warning again; any other answer ends it.
                    if answer.index < answer.spec.labels.len() {
                        // "Update Which Modes?": load the preset the click was about (P21).
                        if crate::settings_presets::is_question_id(answer.spec.id.as_deref())
                            && let Some((name, _)) = presets.pending.take()
                                && let Some(preset) = crate::color_presets::find(globals, &name) {
                                    if let (Some(pane), false) = (edit_session, store.is_session(&page_guid)) {
                                        // A session with no copy yet: load into a scratch profile; the app divorces.
                                        if let Some(base) = store.get(&page_guid).cloned() {
                                            let mut p = base.clone();
                                            crate::settings_presets::load(preset, &mut p, answer.index == 0, presets.editing.dark, dark);
                                            edit = Edit::SessionEdit(pane, session_diff(&base, &p));
                                        }
                                    } else if let Some(p) = store.get_mut(&page_guid) {
                                        crate::settings_presets::load(preset, p, answer.index == 0, presets.editing.dark, dark);
                                        edit = Edit::Changed(page_guid.clone());
                                    }
                                }
                        // Copy to Profile's question: Replace copies (the app does it), anything else
                        // changes nothing; a dynamic destination then shows its warning.
                        let replacing = answer.spec.id.as_deref() == Some("NoSyncReplaceProfileWarning");
                        let mut then_dynamic = None;
                        if replacing {
                            let dest = copy_pending.take();
                            if let (true, Some(pane), Some(dest)) = (copy_confirmed(answer.index), edit_session, dest) {
                                if store.get(&dest).is_some_and(|d| !d.string("Dynamic Profile Filename").is_empty()) {
                                    then_dynamic = Some(dest.clone());
                                }
                                *copy_request = Some((pane, dest));
                            }
                        }
                        match sheet.take().map(|w| w.then) {
                            Some(settings_keys::SheetThen::SaveKey) => {
                                // A session with no copy: the binding goes to the session, never the saved profile.
                                let no_copy = match edit_session {
                                    Some(pane) if !store.is_session(&page_guid) => store.get(&page_guid).cloned().map(|before| (pane, before)),
                                    _ => None,
                                };
                                match settings_keys::held_answered(keys, answer.index, globals, store) {
                                    settings_keys::Saved::Nothing => {}
                                    settings_keys::Saved::Global => edit = Edit::GlobalsChanged,
                                    settings_keys::Saved::Profile(g) => match no_copy {
                                        Some((pane, before)) if g == page_guid => {
                                            let diff = redirect_to_session(store, &g, before);
                                            if !diff.is_empty() {
                                                edit = Edit::SessionEdit(pane, diff);
                                            }
                                        }
                                        _ => edit = Edit::Changed(g),
                                    },
                                }
                            }
                            Some(settings_keys::SheetThen::CreateHotkey(existing)) => crate::settings_hotkey::create_answered(hk, store, &existing, answer.index),
                            Some(settings_keys::SheetThen::DynamicProfile(guid)) => match answer.index {
                                0 => *dynamic_request = Some(DynamicRequest::Mark(guid)),
                                1 => *dynamic_request = Some(DynamicRequest::Reveal(guid)),
                                _ => {}
                            },
                            Some(settings_keys::SheetThen::Nothing) | None => {}
                        }
                        if let Some(guid) = then_dynamic
                            && let Some(spec) = store.get(&guid).and_then(settings_keys::dynamic_profile_spec) {
                                *sheet = Some(settings_keys::SheetWarning::new(spec, settings_keys::SheetThen::DynamicProfile(guid)));
                            }
                    }
                    answered.push(answer);
                    ui.ctx().request_repaint();
                }
            // Bulk Copy's sheet.
            if let Some(b) = bulk.as_mut() {
                match pa::show(ui.ctx(), b, &list_rows, &store.default_guid) {
                    pa::BulkOutcome::Open => {}
                    pa::BulkOutcome::Cancel => *bulk = None,
                    pa::BulkOutcome::Copy(dests, categories) => {
                        let source = b.source.clone();
                        pa::bulk_copy(store, &source, &dests, &categories);
                        *bulk = None;
                        edit = Edit::Changed(String::new());
                    }
                }
            }
            let mut revealed: Option<&'static crate::settings_search::Doc> = search.pending.take().and_then(|key| crate::settings_search::documents().iter().find(|d| d.key == key));
            if mode == Mode::Settings {
                egui::Panel::top("pages").show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        // The red mark iTerm2 puts at the left of the title bar when settings are unsaved.
                        if let Some(url) = unsaved {
                            let glyph = settings_keys::icon_text(ui.ctx(), crate::transparency::WARNING_GLYPH).unwrap_or_else(|| egui::RichText::new("!"));
                            ui.menu_button(glyph.color(egui::Color32::RED), |ui| {
                                for (label, action) in crate::remote_prefs::unsaved_menu(url) {
                                    if ui.button(label).clicked() {
                                        edit = Edit::Unsaved(action);
                                        ui.close();
                                    }
                                }
                            });
                        }
                        for (p, name) in [(Page::General, "General"), (Page::Appearance, "Appearance"), (Page::Profiles, "Profiles"), (Page::Keys, "Keys"), (Page::Shortcuts, "Shortcuts"), (Page::Pointer, "Pointer"), (Page::FxProfiles, "FX Profiles"), (Page::Arrangements, "Arrangements"), (Page::Advanced, "Advanced")] {
                            if ui.selectable_label(page == p, name).clicked() {
                                page = p;
                            }
                        }
                        // The search field takes its own line when the tabs leave no room.
                        // A wrapping row's `available_width` is the full width, not what is left.
                        if ui.available_size_before_wrap().x < 230.0 {
                            ui.end_row();
                        }
                        let bar = egui::vec2(ui.available_size_before_wrap().x, ui.spacing().interact_size.y);
                        ui.allocate_ui_with_layout(bar, egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let title = settings_keys::icon_text(ui.ctx(), SEARCH_GLYPH).unwrap_or_else(|| egui::RichText::new(SEARCH_OPTIONS));
                            ui.menu_button(title, |ui| {
                                let mut on = globals.bool("NoSyncHideDefaultValuedSettings");
                                if ui.checkbox(&mut on, SHOW_INDICATORS).changed() {
                                    globals.set("NoSyncHideDefaultValuedSettings", Value::Boolean(on));
                                    settings_keys::set_indicate_non_default(on);
                                    edit = Edit::GlobalsChanged;
                                }
                            })
                            .response
                            .on_hover_text(SEARCH_OPTIONS);
                            // The search field, with its results under it (`PreferencePanel.m` search toolbar item).
                            if let Some(doc) = crate::settings_search::field(ui, search) {
                                revealed = Some(doc);
                            }
                        });
                    });
                });
                // A result of the search field opens its pane and tab and marks the control.
                if let Some(doc) = revealed {
                    match &doc.at {
                        crate::settings_search::Where::ProfileTab(t) => {
                            page = Page::Profiles;
                            tab = *t;
                        }
                        crate::settings_search::Where::Pane(p) => page = *p,
                        crate::settings_search::Where::Advanced(q) => {
                            page = Page::Advanced;
                            advanced.query = q.clone();
                        }
                    }
                    crate::settings_search::mark(ui.ctx(), &doc.key);
                }
                if page != Page::Profiles {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let changed = match page {
                            Page::Keys => {
                                crate::color_presets::remember_names(globals);
                                let mut hotkeys = crate::settings_hotkey::KeysEdit::None;
                                let mut c = settings_keys::keys_page(ui, globals, keys, &profiles, &key_maps, &mut |ui, g, k| hotkeys = crate::settings_hotkey::keys_section(ui, g, store, hk, k));
                                match hotkeys {
                                    crate::settings_hotkey::KeysEdit::None => {}
                                    crate::settings_hotkey::KeysEdit::Globals => c = true,
                                    crate::settings_hotkey::KeysEdit::Profile(g) => edit = Edit::Changed(g),
                                }
                                c
                            }
                            Page::General => match settings_keys::schema_page_with(ui, globals, "General", &mut |ui, g| crate::settings_ai::section(ui, g, ai)) {
                                (_, settings_keys::PrefsAction::CopyNow) => {
                                    edit = Edit::PrefsCopyNow;
                                    false
                                }
                                (_, settings_keys::PrefsAction::SaveNow) => {
                                    edit = Edit::PrefsSaveNow;
                                    false
                                }
                                (_, settings_keys::PrefsAction::ExportAll) => {
                                    edit = Edit::ExportAll;
                                    false
                                }
                                (_, settings_keys::PrefsAction::ImportAll) => {
                                    edit = Edit::ImportAll;
                                    false
                                }
                                (_, settings_keys::PrefsAction::EraseAll) => {
                                    edit = Edit::EraseAll;
                                    false
                                }
                                (_, settings_keys::PrefsAction::ManagePermissions) => {
                                    *permissions_sheet = Some(Default::default());
                                    false
                                }
                                (c, _) => c,
                            },
                            Page::Advanced => crate::settings_advanced_pane::page(ui, globals, advanced),
                            Page::Appearance => settings_keys::schema_page_appearance(ui, globals, ui_element_now).0,
                            Page::Arrangements => crate::settings_arrangements::page(ui, globals, &profile_tables, &store.default_guid, keys, arr),
                            Page::Shortcuts => {
                                crate::color_presets::remember_names(globals);
                                match crate::settings_shortcuts::page(ui, globals, snippets, shortcuts, &profiles) {
                                    crate::settings_shortcuts::Changed::None => false,
                                    crate::settings_shortcuts::Changed::Actions => true,
                                    crate::settings_shortcuts::Changed::Snippets => {
                                        edit = Edit::SnippetsChanged;
                                        false
                                    }
                                }
                            }
                            Page::FxProfiles => {
                                fx_actions.extend(crate::settings_fx_profiles::page(ui, fx_store, fx, fx_screen, owner));
                                false
                            }
                            _ => settings_keys::pointer_page(ui, globals, keys, &profiles),
                        };
                        if let Some(wants_on) = keys.quick_look_allow_all_ask.take() {
                            *quick_look_allow_all = Some(wants_on);
                        }
                        if changed {
                            edit = Edit::GlobalsChanged;
                        }
                        if let Some(perm_sheet) = permissions_sheet.as_mut() {
                            let out = crate::settings_permissions::show(ui.ctx(), perm_sheet, globals);
                            if !out.revoked_hosts.is_empty() {
                                edit = Edit::RevokeIt2Grants(out.revoked_hosts);
                            } else if out.changed {
                                edit = Edit::GlobalsChanged;
                            }
                            if out.close {
                                *permissions_sheet = None;
                            }
                        }
                    });
                    return;
                }
            }
            if mode == Mode::Profiles {
                egui::CentralPanel::default().show(ui, |ui| {
                    ui.heading("Profiles");
                    let menu: &dyn Fn(usize) -> Vec<&'static str> = &profiles_context_menu;
                    let event = crate::profile_list_ui::profile_list(ui, list, &list_rows, &store.default_guid, true, Some(menu));
                    if list.tags_open != globals.bool(PROFILES_TAGS_OPEN) {
                        globals.set(PROFILES_TAGS_OPEN, Value::Boolean(list.tags_open));
                        if matches!(edit, Edit::None) {
                            edit = Edit::GlobalsChanged;
                        }
                    }
                    // The selected profiles in list order (`orderedSelectedGuids`).
                    let ordered: Vec<String> = list_rows.iter().filter(|r| list.selection.contains(&r.0)).map(|r| r.0.clone()).collect();
                    let any_prevents = ordered.iter().any(|g| store.get(g).is_some_and(|p| p.bool("Prevent Opening in a Tab")));
                    let b = profiles_buttons(ordered.len(), window_exists, any_prevents);
                    let (shift, alt) = ui.input(|i| (i.modifiers.shift, i.modifiers.alt));
                    let open = |how: How| Edit::OpenMany(ordered.clone(), how);
                    match event {
                        crate::profile_list_ui::ListEvent::Activated(_) if !ordered.is_empty() => edit = open(row_opens(shift)),
                        crate::profile_list_ui::ListEvent::MenuItem(label) => {
                            edit = match label {
                                "Edit Profile\u{2026}" => Edit::EditProfiles(ordered.first().cloned()),
                                "Open in New Tab" | "Open in New Tabs" => open(How::Tab),
                                _ => open(How::Window),
                            }
                        }
                        crate::profile_list_ui::ListEvent::SearchHelp => *open_url = Some(crate::links::HELP_SEARCH_SYNTAX.to_string()),
                        _ => {}
                    }
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(b.new_tab, egui::Button::new("New Tab")).clicked() {
                            edit = open(How::Tab);
                        }
                        if ui.add_enabled(b.new_window, egui::Button::new(b.new_window_title)).clicked() {
                            edit = open(How::Window);
                        }
                        if ui.add_enabled(b.new_tabs_in_new_window, egui::Button::new("New Tabs in New Window")).clicked() {
                            edit = open(How::TabsInNewWindow);
                        }
                        // Alt turns a split into "first in a new window, the rest split into it".
                        for (label, alt_label, side_by_side) in [("Split Right", "New Window, Split Right", true), ("Split Down", "New Window, Split Down", false)] {
                            if ui.add_enabled(b.splits, egui::Button::new(if alt { alt_label } else { label })).clicked() {
                                edit = open(if alt {
                                    How::SplitsInNewWindow(side_by_side)
                                } else if side_by_side {
                                    How::SplitRight
                                } else {
                                    How::SplitDown
                                });
                            }
                        }
                        if ui.add_enabled(b.floating_pane && can_create_float, egui::Button::new("New Floating Pane")).clicked() {
                            edit = open(How::FloatingPane);
                        }
                        if ui.button("Edit Profiles\u{2026}").clicked() {
                            edit = Edit::EditProfiles(ordered.first().cloned());
                        }
                    });
                    let mut close = globals.bool(CLOSE_AFTER_OPENING);
                    if ui.checkbox(&mut close, "Close this window after opening a profile.").changed() {
                        globals.set(CLOSE_AFTER_OPENING, Value::Boolean(close));
                        if matches!(edit, Edit::None) {
                            edit = Edit::GlobalsChanged;
                        }
                    }
                });
                return;
            }
            // The list's search box and rows ask for all the width they get, so an uncapped panel
            // grows to the whole window and the editor beside it is left with none.
            egui::Panel::left("profiles").default_size(220.0).size_range(160.0..=360.0).show(ui, |ui| {
                ui.heading("Profiles");
                list.selection = vec![selected.clone()];
                match crate::profile_list_ui::profile_list(ui, list, &list_rows, &store.default_guid, false, None) {
                    crate::profile_list_ui::ListEvent::Picked(g) => pick = Some(g),
                    crate::profile_list_ui::ListEvent::SearchHelp => *open_url = Some(crate::links::HELP_SEARCH_SYNTAX.to_string()),
                    _ => {}
                }
                ui.separator();
                // Edit Session hides the list's editing buttons (`ProfilePreferencesViewController.m:309-326`).
                if edit_session.is_none() {
                    ui.horizontal(|ui| {
                        if ui.button("+").on_hover_text("New profile").clicked() {
                            let p = Profile::new("New Profile");
                            pick = Some(p.guid());
                            store.add(p);
                            edit = Edit::Changed(String::new());
                        }
                        if ui.button("-").on_hover_text("Delete profile").clicked() && store.delete(&selected) {
                            pick = Some(store.default_guid.clone());
                            edit = Edit::Changed(String::new());
                        }
                        // iTerm2's "Other Actions\u{2026}" popup (`PreferencePanel.xib`).
                        ui.menu_button(pa::OTHER_ACTIONS, |ui| {
                            // A Bonjour host or a Dynamic Profile is not in the file (13t B1, 13v2 B1): it cannot be
                            // the default.
                            let transient = store.unsaved(&selected);
                            if ui.add_enabled(!transient, egui::Button::new(pa::SET_AS_DEFAULT)).clicked() {
                                ui.close();
                                if store.set_default(&selected) {
                                    edit = Edit::Changed(selected.clone());
                                }
                            }
                            ui.separator();
                            if ui.button(pa::DUPLICATE_PROFILE).clicked() {
                                ui.close();
                                pick = store.duplicate(&selected);
                                edit = Edit::Changed(String::new());
                            }
                            if ui.button(pa::BULK_COPY).clicked() {
                                ui.close();
                                *bulk = Some(pa::BulkCopy::new(&selected));
                            }
                            ui.separator();
                            if ui.button(pa::SAVE_JSON).clicked() {
                                ui.close();
                                if let Some(p) = store.get(&selected) {
                                    edit = pa::save_json(&format!("{}.json", p.name()), &pa::profile_json(p), json_reveal);
                                }
                            }
                            if ui.button(pa::SAVE_ALL_JSON).clicked() {
                                ui.close();
                                edit = pa::save_json("Profiles.json", &pa::all_json(&store.profiles), json_reveal);
                            }
                            ui.separator();
                            if ui.button(pa::IMPORT_JSON).clicked() {
                                ui.close();
                                edit = pa::pick_json_files();
                            }
                            ui.separator();
                            if ui.button("Import from iTerm2...").clicked() {
                                ui.close();
                                let live = crate::platform::iterm2_prefs::live_file();
                                let mut dialog = rfd::FileDialog::new().add_filter("iTerm2 settings or Dynamic Profiles", &["plist", "json"]);
                                // Open in the folder iTerm2 keeps its settings in, with the file named.
                                if let Some(l) = live.as_deref().filter(|l| crate::localfs::judge(l).is_some_and(|j| crate::localfs::exists(&j))) {
                                    dialog = dialog.set_directory(l.parent().unwrap_or(l)).set_file_name(l.file_name().and_then(|n| n.to_str()).unwrap_or(""));
                                }
                                if let Some(path) = dialog.pick_file() {
                                    edit = match import_picked(&path, live.as_deref()) {
                                        Ok((list, globals_read)) => apply_import(store, globals, list, globals_read),
                                        Err(e) => Edit::Error(e),
                                    };
                                }
                            }
                        });
                    });
                }
            });
            egui::CentralPanel::default().show(ui, |ui| {
                // A browser profile hides the terminal rows, and the tabs left with none
                // (`ProfilePreferencesViewController.m:575-600`).
                let browser_profiles = globals.bool("BrowserProfiles");
                let browser = browser_profiles && store.get(&selected).is_some_and(|p| crate::browser::is_browser(&p.string("Custom Command")));
                if !crate::browser::tab_visible(schema::TABS[tab], browser, browser_profiles) {
                    tab = 0;
                }
                ui.horizontal_wrapped(|ui| {
                    for (i, name) in schema::TABS.iter().enumerate() {
                        if !crate::browser::tab_visible(name, browser, browser_profiles) {
                            continue;
                        }
                        if ui.selectable_label(tab == i, *name).clicked() {
                            tab = i;
                        }
                    }
                });
                ui.separator();
                let list_selected = selected.clone();
                let selected = page_guid.clone();
                let saved_guid = store.shared_guid(&selected);
                // A session with no copy yet is edited through a scratch profile: a change comes
                // back as `SessionEdit` and the app divorces then, once (never merely for a focus).
                let mut scratch = match edit_session {
                    Some(_) if !store.is_session(&selected) => store.get(&selected).cloned(),
                    _ => None,
                };
                let scratch_base = scratch.clone();
                let profile = match scratch.as_mut() {
                    Some(p) => p,
                    None => {
                        let Some(p) = store.get_mut(&selected) else { return };
                        p
                    }
                };
                let separate = profile.bool("Use Separate Colors for Light and Dark Mode");
                let system_dark = dark;
                let colors = schema::TABS[tab] == "Colors";
                // The Colors tab's wells edit the mode the Editing selector names, not Windows' mode.
                let dark = if colors { presets.editing.dark } else { dark };
                if colors {
                    let h = crate::settings_presets::colors_header(ui, presets, globals, profile, &selected, system_dark);
                    if h.previewed {
                        edit = Edit::Preview;
                    }
                    if h.separate_changed {
                        edit = Edit::Changed(selected.clone());
                    }
                    if h.import {
                        crate::settings_presets::begin_import(presets);
                    }
                    if h.export {
                        crate::settings_presets::begin_export(presets, profile);
                    }
                    if h.save_as {
                        crate::settings_presets::begin_save_as(presets, globals, profile);
                    }
                    if h.delete {
                        crate::settings_presets::begin_delete(presets, globals);
                    }
                    if h.gallery {
                        *open_url = Some(crate::settings_presets::GALLERY_URL.to_string());
                    }
                    if let Some(name) = h.clicked {
                        match crate::settings_presets::click(presets, &name, globals, profile, system_dark) {
                            crate::settings_presets::Click::Loaded => edit = Edit::Changed(selected.clone()),
                            crate::settings_presets::Click::Ask(spec) => {
                                *sheet = Some(settings_keys::SheetWarning::new(spec, settings_keys::SheetThen::Nothing));
                                ui.ctx().request_repaint();
                            }
                            crate::settings_presets::Click::Missing => {}
                        }
                    }
                    if crate::settings_presets::pump_dialogs(ui.ctx(), presets, globals, profile) {
                        edit = Edit::GlobalsChanged;
                    }
                    // iTerm2 shows a warning button whose click shows this text; Termurion shows the text.
                    if separate && crate::tab_theme::mode_warning(style, separate) {
                        ui.colored_label(ui.visuals().warn_fg_color, crate::tab_theme::mode_warning_text(style));
                    }
                }
                egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                    // Edit Session: copy this session's settings to a profile (`02:984`).
                    if edit_session.is_some() && schema::TABS[tab] == "General" {
                        let dest = copy_destination(copy_dest.as_deref(), &profiles, &list_selected);
                        let dest_name = profiles.iter().find(|(g, _)| *g == dest).map(|(_, n)| n.clone()).unwrap_or_default();
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("copy_to_profile_dest").selected_text(crate::profile_list::display_text(&dest_name)).show_ui(ui, |ui| {
                                for (g, n) in &profiles {
                                    if ui.selectable_label(*g == dest, crate::profile_list::display_text(n)).clicked() {
                                        *copy_dest = Some(g.clone());
                                    }
                                }
                            });
                            if ui.button(COPY_TO_PROFILE).clicked() && sheet.is_none() {
                                *copy_pending = Some(dest.clone());
                                *sheet = Some(settings_keys::SheetWarning::new(settings_keys::replace_profile_spec(&dest_name), settings_keys::SheetThen::Nothing));
                                ui.ctx().request_repaint();
                            }
                        });
                        ui.add_space(8.0);
                    }
                    // The hue and chroma wheel sits at the right of the ANSI wells (it takes no
                    // room from them); a drag writes the key as a color well does.
                    if colors {
                        let size = HUE_WHEEL_SIZE.min(ui.available_width() / 2.0);
                        let top_left = egui::pos2(ui.max_rect().right() - size, ui.cursor().top());
                        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(top_left, egui::vec2(size, size))));
                        let id = egui::Id::new("hue_wheel_drag");
                        let mut drag = child.data(|d| d.get_temp::<Option<(String, (f32, f32), (f32, f32))>>(id)).flatten();
                        let points: Vec<(String, crate::palette::Rgb)> = crate::hue_wheel_ui::KEYS.iter().map(|k| ((*k).to_string(), profile.color_for(k, dark))).collect();
                        let moved = crate::hue_wheel_ui::wheel(&mut child, &points, &mut drag);
                        child.data_mut(|d| d.insert_temp(id, drag));
                        if let Some((key, c)) = moved
                            && let Some(s) = schema::find(&key) {
                                let key = edit_key(profile, s, dark);
                                profile.set(&key, value_of_rgb([c.r, c.g, c.b]));
                                crate::bindings::drop_for_write(profile, &key);
                                edit = Edit::Changed(selected.clone());
                            }
                    }
                    // The Colors tab is iTerm2's grid of row headers and wells, not a list of sections.
                    if colors
                        && crate::settings_colors::body(ui, profile, dark) {
                            edit = Edit::Changed(selected.clone());
                        }
                    for (section, list) in sections(schema::TABS[tab]).into_iter().filter(|_| !colors) {
                        if !section.is_empty() && section != "Key Mappings" {
                            ui.add_space(8.0);
                            ui.strong(&section);
                        }
                        let mut framing = crate::settings_search::RowFlash::default();
                        for s in list {
                            if !crate::browser::settings_visible(s.mode.as_deref(), s.hidden_mode, browser, browser_profiles) {
                                continue;
                            }
                            framing.row(ui, &s.key);
                            // The zoom commands set the page zoom; it has no row.
                            // The extension keys are written by the approval window, never by a control.
                            if s.key == "Browser Zoom" || s.key == "Touch Bar Map" || s.key == crate::browser_extensions::ROOT_KEY || s.key == crate::browser_extensions::ACTIVE_KEY {
                                continue;
                            }
                            // Profile type: a two-segment control over Custom Command (`PGP:268-290`).
                            if s.key == "Profile Type (Phony)" {
                                let now = crate::browser::profile_type(&profile.string("Custom Command"));
                                let mut picked = None;
                                ui.horizontal(|ui| {
                                    ui.label(&s.label);
                                    for (i, name) in ["Terminal", "Browser"].iter().enumerate() {
                                        if ui.selectable_label(now == i as i64, *name).on_hover_text(&s.help).clicked() && now != i as i64 {
                                            picked = Some(i as i64);
                                        }
                                    }
                                });
                                if let Some(i) = picked {
                                    let (value, automatic_icon) = crate::browser::set_profile_type(i);
                                    profile.set("Custom Command", Value::String(value.to_string()));
                                    if automatic_icon {
                                        // "Built-in Icon for Current App" (iTerm2's Automatic).
                                        profile.set("Icon", Value::Integer(1));
                                    }
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            // The hotkey keys are one row and the Configure Hotkey Window sheet.
                            if s.key == "Has Hotkey" {
                                // The hotkey window sheet writes the saved profile: a session with no copy leaves it alone.
                                if scratch_base.is_some() {
                                    ui.label("The profile's Hotkey Window is set in Settings > Profiles.");
                                    continue;
                                }
                                if crate::settings_hotkey::profile_row(ui, &selected, profile, hk, keys, &hotkey_prefs) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if s.key.starts_with("HotKey ") {
                                continue;
                            }
                            // The session's own hotkey: a row only while Settings edits a session.
                            if s.key == "Session Hotkey" {
                                if let Some(pane) = crate::settings_hotkey::session_row_pane(edit_session, &selected, edit_session_profile.as_deref())
                                    && let Some(e) = crate::settings_hotkey::session_row(ui, pane, session_hotkey.as_ref(), session_hotkey_waiting, session_hotkey_refused, hk, keys) {
                                        edit = e;
                                    }
                                continue;
                            }
                            if s.key == "Keyboard Map" {
                                crate::color_presets::remember_names(globals);
                                if settings_keys::profile_key_mappings(ui, profile, keys, &profiles, &global_keys) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if s.key == "Bound Hosts" {
                                let others: Vec<crate::aps::Candidate> = rule_owners.iter().filter(|c| c.guid != selected).cloned().collect();
                                if crate::settings_lists::bound_hosts(ui, profile, &others, aps_warning) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            // The Shortcut popup of letters and digits, each with the profile bound to it.
                            if s.key == "Shortcut" {
                                if let Some(key) = shortcut_row(ui, s, profile, &shortcut_rows) {
                                    shortcut_take = Some((selected.clone(), key));
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            // iTerm2's "Configure Status Bar" button, enabled with the
                            // "Status bar enabled" checkbox above it; both disabled for a
                            // tmux session's own profile (PSV:569-573).
                            if s.key == "Show Status Bar" && !status_bar_controls(tmux_session, true).0 {
                                ui.add_enabled_ui(false, |ui| control(ui, profile, s, dark));
                                continue;
                            }
                            if s.key == "Status Bar Layout" {
                                let on = status_bar_controls(tmux_session, profile.bool("Show Status Bar")).1;
                                if ui.add_enabled(on, egui::Button::new("Configure Status Bar")).on_hover_text(&s.help).clicked() {
                                    *configure_status_bar = Some(selected.clone());
                                }
                                continue;
                            }
                            if s.key == crate::tab_content::KEY_SHOW_RICH_TAB_CONTENT {
                                let top = ui.cursor().top();
                                let mut on = profile.bool(&s.key);
                                ui.horizontal(|ui| {
                                    if ui.checkbox(&mut on, &s.label).on_hover_text(&s.help).changed() {
                                        profile.set(&s.key, Value::Boolean(on));
                                        edit = Edit::Changed(selected.clone());
                                    }
                                    if ui.add_enabled(on, egui::Button::new("Rich Tab Content\u{2026}")).clicked() {
                                        *configure_tab_content = Some(selected.clone());
                                    }
                                });
                                crate::settings_search::flash_if_marked(ui, &s.key, top);
                                continue;
                            }
                            // The locale's status line under the mode (`PTM:397-445`) and the Change
                            // Locale button, shown only for the Custom mode; the button is the only
                            // way to set the locale, as in iTerm2.
                            if s.key == "Custom Locale" {
                                if profile.int("Set Local Environment Vars") == 2 && ui.button("Change Locale\u{2026}").on_hover_text(&s.help).clicked() {
                                    *locale_pick = Some(selected.clone());
                                }
                                continue;
                            }
                            if s.key == crate::ssh_config::KEY {
                                if crate::settings_ssh::row(ui, &selected, profile, ssh_sheet, open_url, &home) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            // The Window Style popup and the Columns and Rows row with its
                            // units popups (`PWV:394-700`); the percent fields are in that row.
                            if s.key == "Window Type" {
                                if window_type_row(ui, profile, s) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if s.key == "Columns" {
                                if window_size_row(ui, profile) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if matches!(s.key.as_str(), "Rows" | "Width Percentage" | "Height Percentage") {
                                continue;
                            }
                            if s.key == "Background Image Source Mode" && background_image_row(ui, profile) {
                                edit = Edit::Changed(selected.clone());
                            }
                            // The Title popup holds the components and the script functions in one menu.
                            if s.key == "Title Components" {
                                if crate::settings_title::row(ui, profile, s, title_providers, edit_session.is_some(), browser) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if s.key == "Title Function" {
                                continue;
                            }
                            // Tags and Snippets Filter are token fields (`NSTokenField`).
                            if s.key == "Tags" || s.key == "Snippets Filter" {
                                let hint = if s.key == "Tags" { "Add a tag\u{2026}" } else { "Add a snippet tag\u{2026}" };
                                if crate::settings_lists::tokens_row(ui, profile, s, hint) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            // The subtitle needs a tall enough tab bar (`updateSubtitlesAllowed`).
                            if s.key == "Subtitle" && !subtitles_allowed(style, globals.number("DefaultTabBarHeight")) {
                                ui.add_enabled(false, egui::Label::new(&s.label));
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(egui::RichText::new(SUBTITLE_NEEDS_TALL_BAR).small());
                                    if ui.add(egui::Button::new(ENABLE_TALL_TAB_BAR).small()).clicked() {
                                        globals.set("DefaultTabBarHeight", Value::Float(TALL_TAB_BAR));
                                        edit = Edit::GlobalsChanged;
                                    }
                                });
                                continue;
                            }
                            // The Screen popup lists the monitors (`repopulateScreen`).
                            if s.key == "Screen" {
                                if screen_row(ui, profile, s, &screens) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            // iTerm2's "Manage Special Exceptions" button (the table is its own window).
                            if s.key == crate::font_table::KEY {
                                if ui.button(&s.label).on_hover_text(&s.help).clicked() {
                                    *special_exceptions = Some(selected.clone());
                                }
                                continue;
                            }
                            // The font block: the pickers, spacings, anti-aliasing and ligatures (iTerm2's
                            // font pickers), drawn once at the first of its rows.
                            if s.key == "Normal Font" {
                                if crate::settings_fonts::group(ui, profile, fonts, globals.bool("Bidi"), &recommended, &facts) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if crate::settings_fonts::GROUPED.contains(&s.key.as_str()) {
                                continue;
                            }
                            if s.key == crate::render_fx::PROFILE_KEY {
                                if crate::settings_effects::editor(ui, profile) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            // The effects' shared switches are drawn by the Effects editor, under it.
                            if crate::render_fx::SWITCHES.iter().any(|(k, ..)| *k == s.key) {
                                continue;
                            }
                            if s.key == "Jobs to Ignore" {
                                if crate::settings_lists::jobs_to_ignore(ui, profile) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if s.key == "Triggers" {
                                if crate::settings_triggers::editor(ui, profile, &crate::settings_triggers::workgroup_choices(&globals.string(crate::workgroup::KEY))) {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            if s.key == "Cursor Blink Fade In Duration" {
                                ui.add_enabled_ui(profile_row_enabled(profile, "Presets", dark), |ui| {
                                    if blink_presets_row(ui, profile) {
                                        edit = Edit::Changed(selected.clone());
                                    }
                                });
                            }
                            if s.key == "Smart Selection Rules" || s.key == "Semantic History" {
                                let done = if s.key == "Smart Selection Rules" {
                                    crate::settings_advanced::smart_selection_rules(ui, profile, open_url)
                                } else {
                                    crate::settings_advanced::semantic_history(ui, profile)
                                };
                                if done {
                                    edit = Edit::Changed(selected.clone());
                                }
                                continue;
                            }
                            let enabled = crate::transparency::row_enabled(&s.key, profile.float("Transparency"), profile.bool("Blur")) && profile_row_enabled(profile, &s.key, dark);
                            let mut changed = false;
                            if s.key == "Progress Bar Height" {
                                ui.add_enabled_ui(enabled, |ui| changed = progress_height_row(ui, profile, s, globals.int("TerminalVMargin")));
                            } else if s.key == crate::bell_sound::KEY {
                                let top = ui.cursor().top();
                                ui.add_enabled_ui(enabled, |ui| changed = bell_sound_row(ui, profile, s));
                                crate::settings_search::flash_if_marked(ui, &s.key, top);
                            } else {
                                ui.add_enabled_ui(enabled, |ui| changed = control(ui, profile, s, dark));
                            }
                            // Edit Session's name row: the lock button toggles "Allow Title Setting", and a
                            // typed name locks the title (`PGP:1617-1623`).
                            if s.key == "Name" && edit_session.is_some() {
                                if changed && lock_after_name_edit(profile.bool("Allow Title Setting"), globals.bool("AutoLockSessionNameOnEdit")) {
                                    profile.set("Allow Title Setting", Value::Boolean(false));
                                }
                                let allow = profile.bool("Allow Title Setting");
                                let tip = "Allow Title Setting: when off, programs cannot change this session's title.";
                                if ui.button(if allow { "Title unlocked" } else { "Title locked" }).on_hover_text(tip).clicked() {
                                    profile.set("Allow Title Setting", Value::Boolean(!allow));
                                    changed = true;
                                }
                            }
                            // The notes under Transparency and Blur Radius (PWP:157-170, 762-769).
                            if s.key == "Transparency" && profile.float("Transparency") > 0.0 {
                                ui.label(egui::RichText::new(crate::transparency::OVERRIDE_NOTICE).small());
                            }
                            if s.key == "Blur Radius" && crate::transparency::radius_warning(profile.bool("Blur"), profile.float("Blur Radius")) {
                                ui.horizontal(|ui| {
                                    if let Some(g) = settings_keys::icon_text(ui.ctx(), crate::transparency::WARNING_GLYPH) {
                                        ui.label(g.color(ui.visuals().warn_fg_color));
                                    }
                                    ui.label(egui::RichText::new(crate::transparency::LARGE_RADIUS).small());
                                });
                            }
                            if s.key == crate::session_end::END_ACTION_KEY && short_lived_row(ui, profile, &saved_guid, globals) {
                                edit = Edit::GlobalsChanged;
                            }
                            // The note under Buffer Input by Default (its sign is the warning icon).
                            if s.key == "Buffer Input by Default" {
                                ui.horizontal(|ui| {
                                    if let Some(g) = settings_keys::icon_text(ui.ctx(), crate::scripts::WARNING_GLYPH) {
                                        ui.label(g.color(ui.visuals().warn_fg_color));
                                    }
                                    ui.label(egui::RichText::new(BUFFERING_NOTE).small());
                                });
                            }
                            // Turning on Archive Sessions on Closure with no folder fills in the default one.
                            if changed
                                && s.key == "Archive On Closure"
                                && let Some(dir) = crate::archive::fill_default_folder(profile.bool("Archive On Closure"), &profile.string("Archive Directory"), &crate::archive::default_folder())
                            {
                                profile.set("Archive Directory", Value::String(dir));
                            }
                            if s.key == "Prevent Sleep" && !sleep_status.is_empty() {
                                ui.label(egui::RichText::new(sleep_status).small().color(ui.visuals().weak_text_color()));
                            }
                            if s.key == "Set Local Environment Vars" {
                                locale_status_line(ui, profile, &globals.string("FallbackLCCType"));
                            }
                            if changed {
                                // Choosing Meta for either Option key warns (`PK:554-559`).
                                if chose_meta(&s.key, profile.get(&s.key).as_ref()) {
                                    keys.ask = Some(settings_keys::SheetWarning::new(settings_keys::meta_spec(), settings_keys::SheetThen::Nothing));
                                    ui.ctx().request_repaint();
                                }
                                if s.key == "Space" && profile.int("Space") > 0 {
                                    ui.ctx().data_mut(|d| d.insert_temp(egui::Id::new("space_warning"), true));
                                }
                                edit = Edit::Changed(selected.clone());
                            }
                        }
                        framing.finish(ui);
                    }
                    // iTerm2's "URL schemes:" sits at the bottom of the General tab.
                    if schema::TABS[tab] == "General" {
                        ui.add_space(8.0);
                        if url_schemes_control(ui, globals, &selected, scheme_ask) {
                            edit = Edit::GlobalsChanged;
                        }
                    }
                });
                if let (Some(base), Some(now), Some(pane)) = (&scratch_base, &scratch, edit_session) {
                    let previewing = matches!(edit, Edit::Preview) || presets.preview.is_some();
                    if let Some(diff) = scratch_edit(session_diff(base, now), previewing) {
                        edit = Edit::SessionEdit(pane, diff);
                    }
                }
            });
        });
        // The first edit of a dynamic profile that is not rewritable asks "Changes Will Be Lost"
        // (`PPV:1196-1253`), once per profile in this window; the edit itself stands.
        if let Edit::Changed(guid) = &edit
            && !guid.is_empty() && self.sheet.is_none() && !self.dynamic_warned.contains(guid)
                && let Some(spec) = store.profiles.iter().find(|p| p.guid() == *guid).and_then(settings_keys::dynamic_profile_spec) {
                    self.dynamic_warned.insert(guid.clone());
                    self.sheet = Some(settings_keys::SheetWarning::new(spec, settings_keys::SheetThen::DynamicProfile(guid.clone())));
                    self.host.request_redraw();
                }
        // The shortcut a profile took leaves every other profile (`setShortcutValueToSelectedItem`).
        if let Some((guid, key)) = shortcut_take {
            crate::profile_menu::take_shortcut(&mut store.profiles, &guid, key);
        }
        // A preview whose header is gone (another tab, page or profile) goes back now (B2).
        if self.presets.strand_check(store) && matches!(edit, Edit::None) {
            edit = Edit::Preview;
        }
        if let Some(e) = self.ai.take_error() {
            edit = Edit::Error(e);
        }
        // The Triggers editor's Import and Export alerts, one a frame.
        if matches!(edit, Edit::None)
            && let Some((heading, text)) = crate::settings_triggers::take_alert() {
                edit = Edit::Alert { heading, text };
            }
        if crate::settings_triggers::alerts_pending() {
            self.host.request_redraw();
        }
        let mut asked = questions.into_inner();
        asked.sort();
        asked.dedup();
        self.font_questions = asked;
        let mut named = info_questions.into_inner();
        named.sort();
        named.dedup();
        self.font_info_questions = named;
        self.tab = tab;
        // Leaving a page applies a custom scripts folder typed there (iTerm2's
        // `willDeselectTab`, `GP:3432-3434`); the field is no longer drawn to lose the focus.
        if matches!(edit, Edit::None) && page_turn_applies(self.host.ctx(), self.page, page) {
            edit = Edit::GlobalsChanged;
        }
        self.page = page;
        crate::platform::key_record::set_recording(self.keys.recording());
        if let Some(g) = pick {
            self.selected = Some(g);
        }
        // A probe or a model fetch keeps drawing: its spinner turns and its answer shows at once.
        if self.ai.busy() {
            self.host.request_redraw();
        }
        edit
    }

    /// Edit > Find with Settings in front: the search field takes the keyboard (iTerm2 88c2b73eb).
    pub fn focus_search(&mut self) {
        self.search.focus = true;
        self.host.request_redraw();
    }

    /// Draw again: something the window shows changed outside it (discovered Ollama models, a
    /// discovery answer).
    pub fn request_redraw(&self) {
        self.host.request_redraw();
    }
}

/// The Title Function popup's first item: the Title Components choose the title.
pub const BUILT_IN_COMPONENTS: &str = "Built-in components";

/// The Title Function popup (`PGP:753-775`, `PGP:1507-1526`): the text it shows (with Custom
/// on, the saved function's display name) and its items as (label, unique id): "Built-in
/// components" first, then each registered provider, then the saved function when no
/// registered provider has its unique id (iTerm2 keeps it, disabled).
pub fn title_choice(components: i64, function: Option<(String, String)>, providers: &[(String, String)]) -> (String, Vec<(String, String)>) {
    let mut items = vec![(BUILT_IN_COMPONENTS.to_string(), String::new())];
    items.extend(providers.iter().cloned());
    let text = match &function {
        Some((name, _)) if components & i64::from(crate::jobtitle::CUSTOM) != 0 => crate::inert_files::display_text(name, 128, false),
        _ => match crate::jobtitle::preview(components.clamp(0, i64::from(u32::MAX)) as u32) {
            p if p.trim().is_empty() => BUILT_IN_COMPONENTS.to_string(),
            p => p,
        },
    };
    if let Some(f) = function.filter(|(_, id)| !providers.iter().any(|(_, p)| p == id)) {
        items.push(f);
    }
    (text, items)
}

/// The terminal types the "Report terminal type:" combo box lists (`PreferencePanel.xib`).
pub const TERMINAL_TYPES: [&str; 7] = ["vt100", "xterm", "xterm-new", "xterm-256color", "ansi", "rxvt", "linux"];

/// The note under Buffer Input by Default (`PreferencePanel.xib`, after its warning sign).
pub const BUFFERING_NOTE: &str = "You may want a trigger to stop buffering";

/// The note under Subtitle while the tab bar is too short for one (`PreferencePanel.xib`).
pub const SUBTITLE_NEEDS_TALL_BAR: &str = "Subtitle support requires a taller tab bar.";
/// Its button, which sets the bar to the height a subtitle needs (`enableTallTabBar:`).
pub const ENABLE_TALL_TAB_BAR: &str = "Enable Tall Tab Bar";
/// The tab bar height that button sets, and the least that shows a subtitle.
pub const TALL_TAB_BAR: f64 = 28.0;

/// Whether the profile's Subtitle can show (`updateSubtitlesAllowed`): the Minimal theme, or a tab
/// bar at least `TALL_TAB_BAR` tall (`DefaultTabBarHeight`, 24 when unset).
pub fn subtitles_allowed(style: crate::tab_theme::TabStyle, bar_height: Option<f64>) -> bool {
    style == crate::tab_theme::TabStyle::Minimal || bar_height.unwrap_or(24.0) >= TALL_TAB_BAR
}

/// The Screen popup's items: (stored value, title). No Preference is -1, Screen with Cursor -2, and
/// the monitors follow by index with the first titled Main Screen (`repopulateScreen`).
pub fn screen_items(monitors: &[String]) -> Vec<(i64, String)> {
    let mut items = vec![(-1, "No Preference".to_string()), (-2, "Screen with Cursor".to_string())];
    for (i, name) in monitors.iter().enumerate() {
        items.push((i as i64, if i == 0 { "Main Screen".to_string() } else { name.clone() }));
    }
    items
}

/// The monitors' names for the Screen popup, primary first as iTerm2 numbers screens, with a
/// number after a name two monitors share (`NSScreen it_uniqueName`).
pub fn monitor_names(found: Vec<(crate::placement::Rect, Option<String>)>) -> Vec<String> {
    let mut found = found;
    if let Some(i) = found.iter().position(|(m, _)| m.x <= 0.0 && m.y <= 0.0 && m.x + m.w > 0.0 && m.y + m.h > 0.0) {
        let p = found.remove(i);
        found.insert(0, p);
    }
    let plain: Vec<String> = found.iter().enumerate().map(|(i, (_, n))| n.clone().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| format!("Display {}", i + 1))).collect();
    let mut seen: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    plain
        .iter()
        .map(|n| {
            let total = plain.iter().filter(|o| *o == n).count();
            let nth = seen.entry(n.as_str()).or_insert(0);
            *nth += 1;
            if total > 1 { format!("{n} ({nth})") } else { n.clone() }
        })
        .collect()
}

/// The window's monitors as `monitor_names` wants them.
fn screens_of(window: &winit::window::Window) -> Vec<String> {
    let found = window.available_monitors().map(|m| (crate::placement::Rect { x: m.position().x as f32, y: m.position().y as f32, w: m.size().width as f32, h: m.size().height as f32 }, m.name())).collect();
    monitor_names(found)
}

/// The value a profile row starts with, for its field's "Reset to <default>" item: what a new
/// profile gets (`seed`), else iTerm2's value for a missing key, per light or dark variant.
fn profile_default_value(s: &Setting, key: &str) -> Option<Value> {
    match key.strip_prefix(s.key.as_str()).filter(|v| !v.is_empty()) {
        Some(" (Dark)") => s.seed_dark.clone().or_else(|| s.default_dark.clone()),
        Some(_) => s.seed_light.clone().or_else(|| s.default_light.clone()),
        None if matches!(key, "Normal Font" | "Non Ascii Font") => Some(Value::String(profile::default_font().into())),
        None => s.seed.clone().or_else(|| s.default.clone()),
    }
}

/// The Screen row: the popup of `screen_items` (`ProfilesWindowPreferencesViewController`). A stored
/// monitor that is gone shows No Preference and is kept until another is picked. True when the
/// profile changed.
fn screen_row(ui: &mut egui::Ui, profile: &mut Profile, s: &Setting, monitors: &[String]) -> bool {
    let now = profile.int("Screen");
    let items = screen_items(monitors);
    let shown = items.iter().find(|(v, _)| *v == now).map_or_else(|| items[0].1.clone(), |(_, t)| t.clone());
    let mut picked = None;
    let mut rect = None;
    ui.horizontal(|ui| {
        ui.label(&s.label);
        let r = egui::ComboBox::from_id_salt(&s.key).selected_text(shown).show_ui(ui, |ui| {
            for (i, (v, title)) in items.iter().enumerate() {
                if i == 2 {
                    ui.separator();
                }
                if ui.selectable_label(*v == now, title.as_str()).clicked() {
                    picked = Some(*v);
                }
            }
        });
        rect = Some(r.response.rect);
    })
    .response
    .on_hover_text(&s.help);
    if let Some(r) = rect.filter(|_| settings_keys::indicate_non_default() && !profile_is_default(profile, s, &s.key)) {
        settings_keys::non_default_bar(ui, r, ui.is_enabled());
    }
    match picked {
        Some(v) if v != now => {
            profile.set("Screen", Value::Integer(v));
            true
        }
        _ => false,
    }
}

/// Stores a window type with the units popups' choices and the percent fields
/// (`chrome::units_save`); the percentages are written only for a type that keeps them.
fn save_window_type(profile: &mut Profile, style: i64, columns: chrome::Units, rows: chrome::Units) {
    use crate::frames::{ACCESSORY, FULL_SCREEN, LION_FULL_SCREEN, MAXIMIZED};
    let (stored, w, h) = chrome::units_save(style, columns, rows, profile.float("Width Percentage"), profile.float("Height Percentage"));
    profile.set("Window Type", Value::Integer(stored));
    if !matches!(stored, MAXIMIZED | FULL_SCREEN | LION_FULL_SCREEN | ACCESSORY) {
        profile.set("Width Percentage", Value::Float(w));
        profile.set("Height Percentage", Value::Float(h));
    }
}

/// The units popups' choices for the profile now; a hidden popup (Maximized, full screen)
/// keeps what the percentages say.
fn shown_units(profile: &Profile) -> (chrome::Units, chrome::Units) {
    let (w, h) = crate::frames::profile_percents(profile);
    let row = chrome::units_rows(profile.int("Window Type"), w, h);
    let unit = |p: Option<f64>| if p.is_some_and(|p| p >= 0.0) { chrome::Units::Percent } else { chrome::Units::Cells };
    (row.columns_units.unwrap_or(unit(w)), row.rows_units.unwrap_or(unit(h)))
}

/// The profile's Window Style popup: iTerm2's ten entries (`frames::PROFILE_MENU`), a stored
/// cells id or Compact form showing as its entry without being rewritten until a pick. True
/// when the profile changed.
fn window_type_row(ui: &mut egui::Ui, profile: &mut Profile, s: &Setting) -> bool {
    use crate::frames::{profile_menu_value, PROFILE_MENU};
    let now = profile_menu_value(profile.int("Window Type"));
    let shown = PROFILE_MENU.iter().find(|(id, _)| *id == now).map_or("", |(_, n)| n);
    let mut picked = None;
    let mut popup_rect = None;
    ui.horizontal(|ui| {
        ui.label(&s.label);
        let r = egui::ComboBox::from_id_salt(&s.key).selected_text(shown).show_ui(ui, |ui| {
            for (id, name) in PROFILE_MENU {
                if ui.selectable_label(id == now, name).clicked() {
                    picked = Some(id);
                }
            }
        });
        popup_rect = Some(r.response.rect);
    })
    .response
    .on_hover_text(&s.help);
    if let Some(rect) = popup_rect.filter(|_| settings_keys::indicate_non_default() && !profile_is_default(profile, s, &s.key)) {
        settings_keys::non_default_bar(ui, rect, ui.is_enabled());
    }
    let Some(style) = picked else { return false };
    let (columns, rows) = shown_units(profile);
    save_window_type(profile, style, columns, rows);
    true
}

/// The Columns and Rows row (`updateWindowTypeControlFromSettings`, `PWV:477-700`, laid out
/// by `chrome::units_rows`): each axis's field in cells or percent of the screen and its
/// units popup, "by" between them; without popups (Maximized, the full screen types) the
/// fields read "columns by" and "rows", disabled. True when a change is committed.
fn window_size_row(ui: &mut egui::Ui, profile: &mut Profile) -> bool {
    use chrome::Units;
    let (w, h) = crate::frames::profile_percents(profile);
    let row = chrome::units_rows(profile.int("Window Type"), w, h);
    let mut commit = false;
    let mut units = (row.columns_units, row.rows_units);
    let mut units_changed = false;
    ui.horizontal(|ui| {
        let mut axis = |ui: &mut egui::Ui, u: &mut Option<Units>, enabled: bool, cells_key: &str, percent_key: &str, titles: (&str, &str), id: &str| {
            let percent = *u == Some(Units::Percent);
            let key = if percent { percent_key } else { cells_key };
            let setting = schema::find(key);
            let r = ui.add_enabled_ui(enabled, |ui| {
                let mut v = if percent { profile.float(key).round() as i64 } else { profile.int(key) };
                let range = if percent { 0..=100 } else { 1..=1250 };
                let r = ui.add(egui::DragValue::new(&mut v).range(range));
                if r.changed() {
                    profile.set(key, if percent { Value::Float(v as f64) } else { Value::Integer(v) });
                }
                let mut reset = None;
                if let Some(s) = setting {
                    r.clone().on_hover_text(&s.help);
                    let differs = !profile_is_default(profile, s, key);
                    reset = settings_keys::reset_value(&r, profile_default_value(s, key).as_ref(), differs);
                    if settings_keys::indicate_non_default() && differs {
                        settings_keys::non_default_bar(ui, r.rect, enabled);
                    }
                }
                let was_reset = reset.is_some();
                if let Some(d) = reset {
                    profile.set(key, d);
                }
                was_reset || r.drag_stopped() || (r.changed() && !r.dragged())
            });
            commit |= r.inner;
            if let Some(now) = *u {
                let label = |x: Units| if x == Units::Percent { titles.1 } else { titles.0 };
                egui::ComboBox::from_id_salt(id).selected_text(label(now)).show_ui(ui, |ui| {
                    for x in [Units::Cells, Units::Percent] {
                        if ui.selectable_label(now == x, label(x)).clicked() && now != x {
                            *u = Some(x);
                            units_changed = true;
                        }
                    }
                });
            }
        };
        axis(ui, &mut units.0, row.columns_enabled, "Columns", "Width Percentage", ("Columns", "% of screen width"), "window-columns-units");
        if units.0.is_none() {
            ui.label("columns by");
        }
        if row.by_label {
            ui.label("by");
        }
        axis(ui, &mut units.1, row.rows_enabled, "Rows", "Height Percentage", ("Rows", "% of screen height"), "window-rows-units");
        if units.1.is_none() {
            ui.label("rows");
        }
    });
    let percent_edit = commit && (units.0 == Some(Units::Percent) || units.1 == Some(Units::Percent));
    if units_changed || percent_edit {
        // A popup change or a percent edit saves the type again (`saveWindowType`).
        let style = crate::frames::profile_menu_value(profile.int("Window Type"));
        save_window_type(profile, style, units.0.unwrap_or(Units::Cells), units.1.unwrap_or(Units::Cells));
        commit = true;
    }
    commit
}

/// updateStatusBarSettingsEnabled (`PSV:569-573`): whether "Status bar enabled" and
/// "Configure Status Bar" are enabled. Neither is when Settings was opened from a tmux
/// session, whatever profile it shows; Configure also needs "Status bar enabled" on.
pub fn status_bar_controls(opened_from_tmux: bool, show: bool) -> (bool, bool) {
    (!opened_from_tmux, !opened_from_tmux && show)
}

/// The key a control edits. With separate Light and Dark colors on, a color with
/// variants edits the variant for the current mode, as iTerm2's editor does.
pub fn edit_key(profile: &Profile, s: &Setting, dark: bool) -> String {
    if s.light_dark && profile.bool("Use Separate Colors for Light and Dark Mode") {
        format!("{} ({})", s.key, if dark { "Dark" } else { "Light" })
    } else {
        s.key.clone()
    }
}

/// Whether a profile control shows its default (`iTermProfilePreferencesBaseViewController.m:253-265`):
/// the value of `key` (`edit_key`: the setting or its Light or Dark variant) nullably equals
/// DefaultBookmark.plist's (the schema's seed) or else iTerm2's default, within 0.001. The
/// fonts compare with Termurion's new-profile font, which stands in for Monaco 12; the Guid has no
/// control and is never marked.
///
/// The controls iTerm2 gives a `hasDefaultValue` of their own follow it: the working directory
/// (`working_directory_is_default`), Unicode version 9 (`ProfilesTextPreferencesViewController.m:296-299`,
/// a missing value reading 9 as `iTermProfilePreferences.m:1553-1564`), and the Title Function
/// popup, which is iTerm2's title popup keyed by Title Components
/// (`ProfilesGeneralPreferencesViewController.m:397-398`). Has Hotkey's override (default while
/// off, `ProfilesKeysPreferencesViewController.m:196-198`) is the ordinary rule.
pub fn profile_is_default(profile: &Profile, s: &Setting, key: &str) -> bool {
    match key {
        profile::GUID => return true,
        "Working Directory" => {
            let home = crate::platform::paths::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
            return working_directory_is_default(profile.values.get(key), &home);
        }
        "Unicode Version" => return profile.values.get(key).map_or(9, |v| v.as_integer().unwrap_or(0)) == 9,
        "Title Function" => {
            if let Some(components) = schema::find("Title Components") {
                return profile_is_default(profile, components, "Title Components");
            }
        }
        _ => {}
    }
    let (value, preset) = if let Some(variant) = key.strip_prefix(s.key.as_str()).filter(|v| !v.is_empty()) {
        let (seed, default) = if variant == " (Dark)" { (&s.seed_dark, &s.default_dark) } else { (&s.seed_light, &s.default_light) };
        let preset = seed.clone().or_else(|| default.clone());
        (profile.values.get(key).cloned().or_else(|| default.clone()).or_else(|| profile.get(&s.key)), preset)
    } else if matches!(key, "Normal Font" | "Non Ascii Font") {
        (profile.get(key), Some(Value::String(profile::default_font().into())))
    } else {
        (profile.get(key), s.seed.clone().or_else(|| s.default.clone()))
    };
    settings_keys::nullably_equal(value.as_ref(), preset.as_ref())
}

/// The working directory field's rule (`ProfilesGeneralPreferencesViewController.m:356-359`,
/// "Because new profiles are initialized with NSHomeDirectory here"): default when the text is
/// the home folder. Termurion's new profiles store an empty path, which is default too.
pub fn working_directory_is_default(value: Option<&Value>, home: &str) -> bool {
    let text = value.and_then(Value::as_str).unwrap_or("");
    text.is_empty() || text == home
}

/// Whether a committed change of profile setting `key` to `value` chose Meta (1) for an
/// Option key ("Option Key Sends" or "Right Option Key Sends").
pub fn chose_meta(key: &str, value: Option<&Value>) -> bool {
    matches!(key, "Option Key Sends" | "Right Option Key Sends") && value.and_then(Value::as_integer) == Some(1)
}


/// The not-default question a scheme menu choice raised: the question, its detail, and what it
/// would bind.
pub struct SchemeAsk {
    pub guid: String,
    pub scheme: String,
    pub text: String,
    pub info: String,
}

/// Choosing a scheme in the "URL schemes:" menu: the binding is kept in the app-wide table, never
/// in the profile. `Unbind` and `Bind` change `table`; `Ask` leaves it for the question's OK.
pub fn url_scheme_toggled(table: &mut toml::Table, reg: &dyn crate::url_schemes::SchemeRegistry, scheme: &str, guid: &str, exe: &std::path::Path) -> crate::url_schemes::Pick {
    use crate::url_schemes as us;
    let pick = us::pick(table, reg, scheme, guid, exe);
    match &pick {
        us::Pick::Unbind => us::unbind(table, scheme),
        us::Pick::Bind => us::bind(table, scheme, guid),
        us::Pick::Ask { .. } => {}
    }
    pick
}

/// "URL schemes:" and its "Select URL Schemes..." menu (`PG:1043-1092`). The registry is read
/// only while the menu is open. True when the table changed.
fn url_schemes_control(ui: &mut egui::Ui, globals: &mut Globals, guid: &str, ask: &mut Option<SchemeAsk>) -> bool {
    use crate::url_schemes as us;
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label(us::LABEL);
        // The checks are read once when the menu opens (a registry query per scheme), never per frame.
        let cache_id = egui::Id::new(("url_scheme_checks", guid));
        let shown = ui.menu_button(us::SELECT, |ui| {
            let Some(exe) = us::own_exe() else { return };
            let reg = us::system();
            let mut table = globals.table(us::HANDLERS_KEY);
            let items: Vec<(String, bool)> = match ui.ctx().data(|d| d.get_temp::<Vec<(String, bool)>>(cache_id)) {
                Some(items) => items,
                None => {
                    let items = us::row_items(&table, reg.as_ref(), guid, &exe);
                    ui.ctx().data_mut(|d| d.insert_temp(cache_id, items.clone()));
                    items
                }
            };
            // The first item is the title, which is not a choice.
            for (scheme, on) in items.iter().skip(1) {
                if ui.selectable_label(*on, scheme).clicked() {
                    if let us::Pick::Ask { text, info } = url_scheme_toggled(&mut table, reg.as_ref(), scheme, guid, &exe) {
                        *ask = Some(SchemeAsk { guid: guid.to_string(), scheme: scheme.to_string(), text, info });
                    } else {
                        globals.set(us::HANDLERS_KEY, toml::Value::Table(table.clone()));
                        changed = true;
                    }
                    ui.close();
                }
            }
        });
        if shown.inner.is_none() {
            ui.ctx().data_mut(|d| d.remove_temp::<Vec<(String, bool)>>(cache_id));
        }
    });
    changed
}

/// Whether a profile row is enabled by the rows it depends on; every key without a rule is. The cursor rules
/// are iTerm2's: Cursor Color and Cursor Text Color give way to Smart Cursor Color on a box cursor
/// (`ProfilesColorsPreferencesViewController.m:471-476`), Smart Cursor Color is for the box, the shadow
/// is for the underline and the bar while smooth slide includes the box when GPU rendering is used
/// (`ProfilesTextPreferencesViewController.m:512-543`),
/// smooth blink needs Blinking Cursor and its six timings both (`:537-560`), and the interactive-apps check
/// needs Animate Movement (`:168-175`). `dark` picks the variant of a Light and Dark key.
pub fn profile_row_enabled(p: &Profile, key: &str, dark: bool) -> bool {
    let box_cursor = p.int("Cursor Type") == 2;
    match key {
        "Cursor Color" | "Cursor Text Color" => !(p.bool_for("Smart Cursor Color", dark) && box_cursor),
        "Smart Cursor Color" => box_cursor,
        "Cursor Shadow" => matches!(p.int("Cursor Type"), 0 | 1),
        "Cursor Smooth Slide" => matches!(p.int("Cursor Type"), 0 | 1 | 2),
        "Cursor Smooth Blink" => p.bool("Blinking Cursor"),
        "Presets"
        | "Cursor Blink Fade In Duration"
        | "Cursor Blink Fade Out Duration"
        | "Cursor Blink Fade In Curve"
        | "Cursor Blink Fade Out Curve"
        | "Cursor Blink Visible Dwell"
        | "Cursor Blink Hidden Dwell" => p.bool("Blinking Cursor") && p.bool("Cursor Smooth Blink"),
        "Animate Movement Only in Interactive Apps" => p.bool("Animate Movement"),
        // The directory rows follow Initial working directory (`AWD:60-86`, `ID:19-62`): the custom
        // path is for Custom, the six Advanced rows for Advanced, and each path needs its option on Custom.
        "Working Directory" => p.string("Custom Directory") == "Yes",
        "AWDS Window Option" | "AWDS Tab Option" | "AWDS Pane Option" => p.string("Custom Directory") == "Advanced",
        "AWDS Window Directory" | "AWDS Tab Directory" | "AWDS Pane Directory" => {
            let option = key.replace("Directory", "Option");
            p.string("Custom Directory") == "Advanced" && p.string(&option) == "Yes"
        }
        // The bar's height and scheme need Enable Progress Bars (`PSV:357-385`).
        "Progress Bar Height" | "Progress Bar Color Scheme" => p.bool("Enable Progress Bars"),
        "Bell Sound" => !p.bool("Silence Bell"),
        // Change Locale is for the Custom mode (`PTM:397-445`).
        "Custom Locale" => p.int("Set Local Environment Vars") == 2,
        // The swatch follows its switch (`ProfilesColorsPreferencesViewController.m:468`).
        "Underline Color" => p.bool_for("Use Underline Color", dark),
        "HDR Cursor Brightness" => p.bool_for("HDR Cursor", dark),
        "HDR Text Brightness" => p.bool_for("HDR Text", dark),
        // The logging rows follow "Automatically Log", the archive folder "Archive On Closure"
        // (`ProfilesSessionPreferencesViewController.m:187-213`).
        "Log Directory" | "Log Filename Format" | "Plain Text Logging" => p.bool("Automatically Log"),
        "Archive Directory" => p.bool("Archive On Closure"),
        _ => true,
    }
}

/// The label of the "Warn about short-lived sessions" check box (`PSV:391-446`).
pub const SHORT_LIVED_LABEL: &str = "Warn about short-lived sessions";

/// The phony check box under "After a session ends": checked while the profile's silence key is
/// not set, enabled only for Close (end action 1). Unchecking silences the warning for the saved
/// profile for good (the key true, its selection 0); checking removes both and the silence time. True on a change.
pub fn short_lived_row(ui: &mut egui::Ui, p: &Profile, saved_guid: &str, g: &mut Globals) -> bool {
    let key = crate::session_end::short_lived_key(saved_guid);
    let mut on = !g.bool(&key);
    let enabled = p.int(crate::session_end::END_ACTION_KEY) == 1;
    let changed = ui.add_enabled(enabled, egui::Checkbox::new(&mut on, SHORT_LIVED_LABEL)).changed();
    if changed {
        crate::session_end::set_short_lived_warning(g, saved_guid, on);
    }
    changed
}

/// The line beside the Progress Bar Height field: a typed height above the top margin was cut
/// to it (`PSV:365-371`).
pub fn height_message(typed: f64, margin: i64) -> Option<&'static str> {
    crate::progress::clamp_typed(typed, margin as f64).1.then_some(crate::progress::HEIGHT_TOO_TALL)
}

/// The Progress Bar Height field (`PSV:358-371`): a typed value is cut to 1 up to the top margin,
/// and one above the margin shows `HEIGHT_TOO_TALL` beside the field until the next edit.
/// True when a change is committed (a drag ended or a typed value was taken).
fn progress_height_row(ui: &mut egui::Ui, profile: &mut Profile, s: &Setting, margin: i64) -> bool {
    let id = egui::Id::new("progress_height_cut");
    let mut commit = false;
    ui.horizontal(|ui| {
        ui.label(&s.label);
        let mut height = profile.float(&s.key);
        let r = ui.add(egui::DragValue::new(&mut height).speed(0.1).range(0.0..=1000.0));
        if r.changed() {
            let (value, cut) = crate::progress::clamp_typed(height, margin as f64);
            profile.set(&s.key, Value::Float(value));
            ui.ctx().data_mut(|d| d.insert_temp(id, cut));
            commit = r.drag_stopped() || !r.dragged();
        }
        if let Some(d) = settings_keys::reset_value(&r, profile_default_value(s, &s.key).as_ref(), !profile_is_default(profile, s, &s.key)) {
            // The default is held to the top margin like a typed height.
            let (value, cut) = crate::progress::clamp_typed(d.as_float().unwrap_or_default(), margin as f64);
            profile.set(&s.key, Value::Float(value));
            ui.ctx().data_mut(|d| d.insert_temp(id, cut));
            commit = true;
        }
        if ui.ctx().data(|d| d.get_temp::<bool>(id)).unwrap_or(false) {
            ui.label(egui::RichText::new(crate::progress::HEIGHT_TOO_TALL.replace("**", "")).small());
        }
    });
    commit
}

/// The line under "Set Locale Variables" (`PTM:397-445`): `LANG=<locale>` in the fixed font and
/// the locale's title in gray after three en spaces, or the plain status text.
fn locale_status_line(ui: &mut egui::Ui, profile: &Profile, fallback: &str) {
    let key = (profile.int("Set Local Environment Vars"), profile.string("Custom Locale"), profile.int("Character Encoding"), fallback.to_string());
    let id = egui::Id::new("locale_status");
    // Windows answers are read once per change, not every frame.
    let cached: Option<((i64, String, i64, String), Result<crate::platform::locale::Status, String>)> = ui.ctx().data(|d| d.get_temp(id));
    let status = match cached {
        Some((k, v)) if k == key => v,
        _ => {
            let v = crate::platform::locale::status(key.0, &key.1, key.2, &key.3).map_err(String::from);
            ui.ctx().data_mut(|d| d.insert_temp(id, (key, v.clone())));
            v
        }
    };
    let status = match status {
        Ok(s) => s,
        Err(why) => {
            ui.label(egui::RichText::new(why).color(ui.visuals().weak_text_color()));
            return;
        }
    };
    ui.horizontal_wrapped(|ui| {
        if let Some(lang) = &status.lang {
            ui.label(egui::RichText::new(format!("LANG={lang}")).monospace());
            ui.label(egui::RichText::new(format!("\u{2002}\u{2002}\u{2002}{}", status.text)).color(ui.visuals().weak_text_color()));
        } else {
            ui.label(egui::RichText::new(&status.text).color(ui.visuals().weak_text_color()));
        }
    });
}

/// The title of the smooth-blink presets pull-down (`PreferencePanel.xib:11312`).
pub const PRESETS_TITLE: &str = "Presets";

/// Writes preset `index`'s six keys (`ProfilesTextPreferencesViewController.m:668-697`): the
/// timings as floats, the curves as integers. An index past the five is ignored.
pub fn apply_blink_preset(p: &mut Profile, index: usize) {
    let Some((_, t)) = crate::cursor_anim::PRESETS.get(index) else { return };
    p.set("Cursor Blink Fade In Duration", Value::Float(t.fade_in));
    p.set("Cursor Blink Fade Out Duration", Value::Float(t.fade_out));
    p.set("Cursor Blink Fade In Curve", Value::Integer(t.in_curve.index()));
    p.set("Cursor Blink Fade Out Curve", Value::Integer(t.out_curve.index()));
    p.set("Cursor Blink Visible Dwell", Value::Float(t.visible_dwell));
    p.set("Cursor Blink Hidden Dwell", Value::Float(t.hidden_dwell));
}

/// The Presets pull-down: the five names, the matching one checked. True when one was picked.
fn blink_presets_row(ui: &mut egui::Ui, p: &mut Profile) -> bool {
    let current = crate::cursor_anim::preset_matching(&crate::cursor_anim::FadeTimes::from_profile(p));
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.label(PRESETS_TITLE);
        egui::ComboBox::from_id_salt("blink_presets").selected_text(current.map_or("", |i| crate::cursor_anim::PRESETS[i].0)).show_ui(ui, |ui| {
            for (i, (name, _)) in crate::cursor_anim::PRESETS.iter().enumerate() {
                if ui.selectable_label(current == Some(i), format!("{}{name}", if current == Some(i) { "\u{2713} " } else { "" })).clicked() {
                    picked = Some(i);
                }
            }
        });
    });
    match picked {
        Some(i) => {
            apply_blink_preset(p, i);
            true
        }
        None => false,
    }
}

/// The "Use background image" checkbox row's text (`PP`).
pub const USE_BACKGROUND_IMAGE: &str = "Use background image";
/// The picker's message (`PWP:815-827`).
pub const BACKGROUND_PICKER_MESSAGE: &str = "Choose an image for the background, or a folder to rotate through its images.";

/// On when the path of the current source mode is non-empty (`PWP:937-939`).
pub fn background_checkbox_state(p: &Profile) -> bool {
    !p.string(background_key(p)).is_empty()
}

/// The key the current source mode reads: the folder in folder rotation, else the image.
fn background_key(p: &Profile) -> &'static str {
    if p.int("Background Image Source Mode") == 1 {
        "Background Image Folder Location"
    } else {
        "Background Image Location"
    }
}

/// The unchecked box: clears the key of the current source mode only.
pub fn clear_background_image(p: &mut Profile) {
    p.set(background_key(p), Value::String(String::new()));
}

/// A picked file sets source mode 0 and the location; a folder sets mode 1 and the folder.
pub fn set_background_pick(p: &mut Profile, path: &str, is_dir: bool) {
    p.set("Background Image Source Mode", Value::Integer(is_dir as i64));
    p.set(if is_dir { "Background Image Folder Location" } else { "Background Image Location" }, Value::String(path.to_string()));
}

/// The "Use background image" row (`PWP:815-827`): the box is on while the current source has
/// a path. Checking it opens the picker for a file; the Folder button picks a folder (Windows'
/// dialog cannot take both). Cancel leaves the profile alone; unchecking clears the key.
fn background_image_row(ui: &mut egui::Ui, profile: &mut Profile) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        let mut on = background_checkbox_state(profile);
        if ui.checkbox(&mut on, USE_BACKGROUND_IMAGE).changed() {
            if on {
                if let Some(path) = rfd::FileDialog::new().set_title(BACKGROUND_PICKER_MESSAGE).add_filter("Images", &["png", "jpg", "jpeg", "gif", "bmp", "tif", "tiff", "webp"]).pick_file() {
                    set_background_pick(profile, &path.to_string_lossy(), false);
                    changed = true;
                }
            } else {
                clear_background_image(profile);
                changed = true;
            }
        }
        if ui.button("Folder...").on_hover_text(BACKGROUND_PICKER_MESSAGE).clicked()
            && let Some(path) = rfd::FileDialog::new().set_title(BACKGROUND_PICKER_MESSAGE).pick_folder() {
                if crate::bgimage::folder_images(&path).is_empty() {
                    // An empty folder is not taken (`applyBackgroundImageSelectionAtPath:`).
                    let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    crate::settings_triggers::push_alert(crate::bgimage::EMPTY_FOLDER_HEADING, crate::bgimage::empty_folder_text(&crate::inert_files::shown_name(&name)));
                } else {
                    set_background_pick(profile, &path.to_string_lossy(), true);
                    changed = true;
                }
            }
    });
    changed
}

/// The warning beside the Minimum Contrast slider: shown at 0.97 and above (`PCP:459-463`).
fn contrast_warning(key: &str, value: f64) -> Option<&'static str> {
    (key == "Minimum Contrast" && crate::contrast::warns(value)).then_some(crate::contrast::WARNING_TEXT)
}

/// The "Bell sound:" popup row (`ProfilesTerminalPreferencesViewController.m:265-285`):
/// "System Alert Sound", installed OS sounds, a custom/stale profile entry if any, and "Other...".
/// Shows a note under the menu when Linux lacks a player or the selected sound cannot be played.
fn bell_sound_row(ui: &mut egui::Ui, profile: &mut Profile, s: &Setting) -> bool {
    let raw = profile.get(&s.key);
    let current = crate::bell_sound::profile_value(raw.as_ref());
    let installed_id = egui::Id::new("bell_sound_installed");
    let mut installed: Vec<(String, std::path::PathBuf)> = match ui.ctx().data(|d| d.get_temp(installed_id)) {
        Some(list) => list,
        None => {
            let list = crate::bell_sound::installed();
            ui.ctx().data_mut(|d| d.insert_temp(installed_id, list.clone()));
            list
        }
    };
    let player_id = egui::Id::new("bell_sound_player_note");
    let player_note: Option<String> = match ui.ctx().data(|d| d.get_temp::<Option<String>>(player_id)) {
        Some(note) => note,
        None => {
            let note = crate::platform::clock::sound_player_note();
            ui.ctx().data_mut(|d| d.insert_temp(player_id, note.clone()));
            note
        }
    };
    let shown = if current.is_empty() {
        crate::bell_sound::SYSTEM_ALERT_LABEL.to_string()
    } else if let Some((name, _)) = installed.iter().find(|(n, _)| n == &current) {
        name.clone()
    } else {
        crate::bell_sound::display_name(&current)
    };
    let mut picked: Option<String> = None;
    let mut browse = false;
    let mut rect = None;
    ui.horizontal(|ui| {
        ui.label(&s.label);
        let r = egui::ComboBox::from_id_salt(&s.key).selected_text(shown).show_ui(ui, |ui| {
            if ui.selectable_label(current.is_empty(), crate::bell_sound::SYSTEM_ALERT_LABEL).clicked() {
                picked = Some(String::new());
            }
            if !installed.is_empty() {
                ui.separator();
                for (name, _) in &installed {
                    if ui.selectable_label(current == *name, name.as_str()).clicked() {
                        picked = Some(name.clone());
                    }
                }
            }
            if !current.is_empty() && !installed.iter().any(|(n, _)| n == &current) {
                ui.separator();
                let title = crate::bell_sound::display_name(&current);
                let _ = ui.selectable_label(true, title);
            }
            ui.separator();
            if ui.selectable_label(false, crate::bell_sound::OTHER_LABEL).clicked() {
                browse = true;
            }
        });
        if r.response.clicked() {
            // Refresh installed sounds, player check, and playability when opening the menu.
            ui.ctx().data_mut(|d| {
                d.remove_temp::<Vec<(String, std::path::PathBuf)>>(installed_id);
                d.remove_temp::<Option<String>>(player_id);
                d.remove_temp::<(String, bool)>(egui::Id::new("bell_sound_playable"));
            });
        }
        rect = Some(r.response.rect);
    })
    .response
    .on_hover_text(&s.help);
    if let Some(r) = rect.filter(|_| settings_keys::indicate_non_default() && !profile_is_default(profile, s, &s.key)) {
        settings_keys::non_default_bar(ui, r, ui.is_enabled());
    }
    if browse {
        let exts = crate::platform::clock::sound_extensions();
        let dialog = rfd::FileDialog::new().set_title(crate::bell_sound::CHOOSE_TITLE).add_filter("Audio", exts);
        if let Some(local) = crate::localfs::pick_file(dialog) {
            let fresh = crate::bell_sound::installed();
            ui.ctx().data_mut(|d| d.insert_temp(installed_id, fresh.clone()));
            installed = fresh;
            picked = Some(crate::bell_sound::value_for_picked(local.path(), &installed));
        }
    }
    let (changed, current) = if let Some(val) = picked {
        let value = Value::String(val.clone());
        profile.set(&s.key, value.clone());
        let resolved = crate::bell_sound::resolve_with(&value, &installed, crate::platform::paths::home_dir().as_deref());
        crate::bell::ring_sound(resolved, &crate::platform::clock::play_file, &crate::platform::clock::beep);
        (true, val)
    } else {
        (false, current)
    };
    let playable_id = egui::Id::new("bell_sound_playable");
    let playable: bool = match ui.ctx().data(|d| d.get_temp::<(String, bool)>(playable_id)) {
        Some((cached_val, ok)) if cached_val == current && !changed => ok,
        _ => {
            let home = crate::platform::paths::home_dir();
            let ok = crate::bell_sound::is_playable_with(profile.get(&s.key).as_ref(), &installed, home.as_deref(), &crate::platform::clock::can_play_file);
            ui.ctx().data_mut(|d| d.insert_temp(playable_id, (current.clone(), ok)));
            ok
        }
    };
    if let Some(note) = player_note.or_else(|| (!playable).then(|| crate::bell_sound::UNPLAYABLE_NOTE.to_string())) {
        ui.label(egui::RichText::new(note).small().color(ui.visuals().weak_text_color()));
    }
    changed
}

/// One control for one setting. Returns true when a change is committed: at once for
/// checkboxes, pickers, and colors; when a drag ends for sliders; when the field loses
/// focus (or Enter) for text. Uncommitted edits still update the profile in memory.
pub(crate) fn control(ui: &mut egui::Ui, profile: &mut Profile, s: &Setting, dark: bool) -> bool {
    control_inner(ui, profile, s, dark, true)
}

/// The control alone: a row whose caption the pane draws itself (the Colors grid) has no label here.
pub(crate) fn control_bare(ui: &mut egui::Ui, profile: &mut Profile, s: &Setting, dark: bool) -> bool {
    control_inner(ui, profile, s, dark, false)
}

/// A popup's title for the saved value: its entry, else (for a text value that is in no entry, such
/// as a Dynamic Profile naming a scheme that does not exist) the setting's default's entry instead of
/// a blank popup (iTerm2 8d5538e58). A missing or non-text value, or a default that is no entry
/// either, shows nothing.
pub(crate) fn popup_title(choices: &[schema::Choice], saved: Option<&Value>, default: Option<&Value>) -> String {
    let label_of = |v: &Value| choices.iter().find(|c| &c.value == v).map(|c| c.label.clone());
    match saved {
        Some(v) => label_of(v).or_else(|| if v.is_str() { default.and_then(label_of) } else { None }).unwrap_or_default(),
        None => String::new(),
    }
}

fn control_inner(ui: &mut egui::Ui, profile: &mut Profile, s: &Setting, dark: bool, labels: bool) -> bool {
    let top = ui.cursor().top();
    let key = edit_key(profile, s, dark);
    let current = if key == s.key {
        profile.get(&s.key)
    } else {
        let stock = if dark { s.default_dark.clone() } else { s.default_light.clone() };
        profile.values.get(&key).cloned().or(stock).or_else(|| profile.get(&s.key))
    };
    let mut changed = None;
    let mut commit = false;
    // The widget that takes the value, and whether it is enabled, for the non-default bar.
    let mut widget: Option<(egui::Rect, bool)> = None;
    // A color well or a checkbox can be bound to an expression (`ExpressionBindableView`).
    let bound_expression = matches!(s.kind, Kind::Bool | Kind::Color).then(|| crate::bindings::expression_of(profile, &key).map(str::to_string)).flatten();
    let mut bind_action = None;
    // A text or number field's context menu starts with "Reset to <default>" while it differs.
    let reset_to = profile_default_value(s, &key);
    let differs = !profile_is_default(profile, s, &key);
    ui.horizontal_wrapped(|ui| {
        ui.add_enabled_ui(!s.unavailable_here(), |ui| {
            let enabled = ui.is_enabled();
            match s.kind {
                Kind::Bool => {
                    let mut b = current.as_ref().and_then(|v| v.as_bool()).unwrap_or(false);
                    let r = ui.checkbox(&mut b, &s.label);
                    if r.changed() {
                        changed = Some(Value::Boolean(b));
                        commit = true;
                    }
                    widget = Some((r.rect, enabled));
                    bind_action = binding_menu(ui, &r, bound_expression.as_deref());
                }
                Kind::Int => {
                    if labels {
                        ui.label(&s.label);
                    }
                    let mut i = current.as_ref().and_then(|v| v.as_integer()).unwrap_or(0);
                    let mut w = egui::DragValue::new(&mut i);
                    if let (Some(a), Some(b)) = (s.min_f64(), s.max_f64()) {
                        w = w.range(a as i64..=b as i64);
                    }
                    let r = ui.add(w);
                    if r.changed() {
                        changed = Some(Value::Integer(i));
                    }
                    widget = Some((r.rect, enabled));
                    commit = r.drag_stopped() || (r.changed() && !r.dragged());
                    if let Some(v) = settings_keys::reset_value(&r, reset_to.as_ref(), differs) {
                        changed = Some(v);
                        commit = true;
                    }
                }
                Kind::Float => {
                    if labels {
                        ui.label(&s.label);
                    }
                    let mut f = current.as_ref().and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64))).unwrap_or(0.0);
                    let ranged = s.min_f64().is_some() && s.max_f64().is_some();
                    let r = match (s.min_f64(), s.max_f64()) {
                        (Some(a), Some(b)) => {
                            let mut slider = egui::Slider::new(&mut f, a..=b);
                            if let Some(step) = s.step_f64() {
                                slider = slider.step_by(step);
                            }
                            ui.add(slider)
                        }
                        _ => ui.add(egui::DragValue::new(&mut f).speed(0.01)),
                    };
                    if r.changed() {
                        changed = Some(Value::Float(f));
                    }
                    widget = Some((r.rect, enabled));
                    commit = r.drag_stopped() || (r.changed() && !r.dragged());
                    // A slider has no text field to reset (iTerm2's menu is the field editor's).
                    if !ranged
                        && let Some(v) = settings_keys::reset_value(&r, reset_to.as_ref(), differs)
                    {
                        changed = Some(v);
                        commit = true;
                    }
                    // iTerm2's two outlets (`_bwWarning1`, `_bwWarning2`): the glyph, then the text.
                    if let Some(text) = contrast_warning(&s.key, f) {
                        let color = ui.visuals().warn_fg_color;
                        if let Some(g) = crate::settings_keys::icon_text(ui.ctx(), crate::scripts::WARNING_GLYPH) {
                            ui.label(g.color(color));
                        }
                        ui.label(egui::RichText::new(text).color(color));
                    }
                }
                Kind::String | Kind::Font => {
                    if labels {
                        ui.label(&s.label);
                    }
                    let mut text = current.as_ref().and_then(|v| v.as_str()).unwrap_or("").to_string();
                    // An empty archive folder shows the folder that is used then (iTerm2 72c85bfd1).
                    let r = if s.key == "Archive Directory" { ui.add(egui::TextEdit::singleline(&mut text).hint_text(crate::archive::default_folder())) } else { ui.text_edit_singleline(&mut text) };
                    if r.changed() {
                        changed = Some(Value::String(text));
                    }
                    widget = Some((r.rect, enabled));
                    commit = r.lost_focus();
                    // "Report terminal type:" is a combo box: the field, and a menu of the usual names.
                    if s.key == "Terminal Type" {
                        ui.menu_button("\u{25be}", |ui| {
                            for name in TERMINAL_TYPES {
                                if ui.button(name).clicked() {
                                    changed = Some(Value::String(name.to_string()));
                                    commit = true;
                                    ui.close();
                                }
                            }
                        });
                    }
                    if let Some(v) = settings_keys::reset_value(&r, reset_to.as_ref(), differs) {
                        changed = Some(v);
                        commit = true;
                    }
                }
                Kind::Color => {
                    if labels {
                        ui.label(&s.label);
                    }
                    let mut c = current.as_ref().map(rgb_of).unwrap_or([0, 0, 0]);
                    let r = ui.color_edit_button_srgb(&mut c);
                    if r.changed() {
                        changed = Some(value_of_rgb(c));
                        commit = true;
                    }
                    widget = Some((r.rect, enabled));
                    bind_action = binding_menu(ui, &r, bound_expression.as_deref());
                }
                Kind::Enum => {
                    if labels {
                        ui.label(&s.label);
                    }
                    let now = current.clone();
                    let shown = popup_title(&s.choices, now.as_ref(), reset_to.as_ref());
                    let r = egui::ComboBox::from_id_salt(&s.key).selected_text(shown).show_ui(ui, |ui| {
                        for c in &s.choices {
                            if ui.selectable_label(Some(&c.value) == now.as_ref(), &c.label).clicked() {
                                changed = Some(c.value.clone());
                                commit = true;
                            }
                        }
                    });
                    widget = Some((r.response.rect, enabled));
                }
                // A list or table has its own editor in the profile loop; a row reaching here only names itself.
                Kind::List | Kind::Dict | Kind::Data => {
                    let r = ui.label(if labels { s.label.as_str() } else { "" });
                    widget = Some((r.rect, enabled));
                }
            }
        })
        .response
        .on_hover_text(if s.unavailable_here() {
            format!("{} ({})", s.help, if s.only_on.is_some() { "macOS only" } else { "macOS only, no Windows equivalent" })
        } else {
            s.help.clone()
        });
    });
    if let Some(v) = changed {
        profile.set(&key, v);
        // A color picked in the well wins over a palette-owned binding (`PCP:555-569`).
        if s.kind == Kind::Color {
            crate::bindings::drop_for_write(profile, &key);
        }
    }
    match bind_action {
        Some(BindAction::Remove) => {
            crate::bindings::set(profile, &key, None);
            commit = true;
        }
        Some(BindAction::Edit) => binding_dialog_open(ui.ctx(), &profile.guid(), &key, bound_expression.as_deref().unwrap_or("")),
        None => {}
    }
    if let Some(text) = binding_dialog(ui, &profile.guid(), &key) {
        crate::bindings::set(profile, &key, Some(&text));
        commit = true;
    }
    if let Some((rect, enabled)) = widget.filter(|_| settings_keys::indicate_non_default() && !profile_is_default(profile, s, &key)) {
        settings_keys::non_default_bar(ui, rect, enabled);
    }
    crate::settings_search::flash_if_marked(ui, &s.key, top);
    commit
}

/// What a right click on a bindable control chose.
enum BindAction {
    Edit,
    Remove,
}

/// The link glyph (Segoe Fluent Icons) a bound control shows at its right.
const LINK_GLYPH: char = '\u{E71B}';

/// The right-click menu of a color well or checkbox (`EBV:22-45`) and the glyph a bound one shows.
fn binding_menu(ui: &mut egui::Ui, r: &egui::Response, bound: Option<&str>) -> Option<BindAction> {
    let mut action = None;
    r.context_menu(|ui| {
        if ui.button(if bound.is_some() { crate::bindings::MENU_EDIT } else { crate::bindings::MENU_BIND }).clicked() {
            action = Some(BindAction::Edit);
            ui.close();
        }
        if bound.is_some() && ui.button(crate::bindings::MENU_REMOVE).clicked() {
            action = Some(BindAction::Remove);
            ui.close();
        }
    });
    if let Some(e) = bound {
        let tip = format!("Bound to the expression {e}");
        match settings_keys::icon_text(ui.ctx(), LINK_GLYPH) {
            Some(g) => ui.label(g).on_hover_text(tip),
            None => ui.label("(bound)").on_hover_text(tip),
        };
    }
    action
}

/// The bind dialog's state: which control it is for, its text and whether the help shows.
#[derive(Clone)]
struct BindDialog {
    guid: String,
    key: String,
    text: String,
    help: bool,
}

fn binding_dialog_id() -> egui::Id {
    egui::Id::new("termurion-binding-dialog")
}

fn binding_dialog_open(ctx: &egui::Context, guid: &str, key: &str, text: &str) {
    ctx.data_mut(|d| d.insert_temp(binding_dialog_id(), BindDialog { guid: guid.into(), key: key.into(), text: text.into(), help: false }));
}

/// "Bind Expression to Setting" (`EBV:59-101`), shown by the control it is for. The text to
/// store (empty clears the binding) after OK.
fn binding_dialog(ui: &egui::Ui, guid: &str, key: &str) -> Option<String> {
    let ctx = ui.ctx();
    let mut d = ctx.data(|d| d.get_temp::<BindDialog>(binding_dialog_id())).filter(|d| d.guid == guid && d.key == key)?;
    let mut done = None;
    let mut open = true;
    egui::Window::new(crate::bindings::TITLE).collapsible(false).resizable(false).default_width(420.0).open(&mut open).show(ctx, |ui| {
        ui.label(crate::bindings::INFO);
        let r = crate::settings_keys::field(ui, egui::TextEdit::singleline(&mut d.text).hint_text(crate::bindings::placeholder(key)).desired_width(380.0));
        if !d.help {
            r.request_focus();
        }
        ui.horizontal(|ui| {
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("OK").clicked() || enter {
                done = Some(Some(d.text.clone()));
            }
            if ui.button("Cancel").clicked() {
                done = Some(None);
            }
            if ui.button("?").clicked() {
                d.help = !d.help;
            }
        });
        if d.help {
            ui.separator();
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                ui.label(crate::bindings::help_text(key));
            });
        }
    });
    if !open {
        done = Some(None);
    }
    match done {
        Some(result) => {
            ctx.data_mut(|m| m.remove::<BindDialog>(binding_dialog_id()));
            result
        }
        None => {
            ctx.data_mut(|m| m.insert_temp(binding_dialog_id(), d));
            None
        }
    }
}

/// Whether this mode, page and AI sub-tab show the discovered models.
fn shows_ai_models_on(mode: Mode, page: Page, sub: crate::settings_ai::SubTab) -> bool {
    mode == Mode::Settings && page == Page::General && sub == crate::settings_ai::SubTab::General
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use crate::settings_keys::field_test::Screen;

    /// iTerm2 8d5538e58: a popup whose saved text value is in no entry shows the setting's default,
    /// not a blank; a missing value stays as it was, and a default that is no entry either shows
    /// nothing (the keyboard locale popup stays blank with no locale set).
    #[test]
    fn a_popup_with_an_unknown_saved_value_shows_the_default() {
        use crate::schema::Choice;
        use toml::Value::{Integer, String as Text};
        let choices = vec![Choice { value: Text("a".into()), label: "Alpha".into() }, Choice { value: Text("b".into()), label: "Beta".into() }];
        let t = |s: &str| Text(s.into());
        assert_eq!(super::popup_title(&choices, Some(&t("b")), Some(&t("a"))), "Beta", "a known value shows its entry");
        assert_eq!(super::popup_title(&choices, Some(&t("gone")), Some(&t("a"))), "Alpha", "an unknown value shows the default");
        assert_eq!(super::popup_title(&choices, Some(&t("gone")), Some(&t("also gone"))), "", "no entry for either: no selection");
        assert_eq!(super::popup_title(&choices, Some(&t("gone")), None), "");
        assert_eq!(super::popup_title(&choices, None, Some(&t("a"))), "", "no value: the popup is left alone");
        assert_eq!(super::popup_title(&choices, Some(&Integer(9)), Some(&t("a"))), "", "only a text value falls back");
    }

    /// The Import from iTerm2 path for a settings plist: the picked file's profiles land in the
    /// store, its keys in the globals, and the AI migration flag is reset once for a plist only.
    #[test]
    fn an_iterm2_plist_import_reaches_the_store_and_globals() {
        let _td = TempDir::new("import-picked");
        let path = _td.file("x.plist");
        std::fs::write(&path, concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>FocusFollowsMouse</key><true/>"#,
            r#"<key>New Bookmarks</key><array><dict><key>Guid</key><string>p2m</string><key>Name</key><string>P2 Mac</string></dict></array></dict></plist>"#,
        )).unwrap();
        let (list, read) = import_picked(&path, None).unwrap();
        assert!(read.is_some(), "a plist brings its settings");
        let mut store = crate::store::Store::fresh(std::path::Path::new("x.toml"));
        let before = store.profiles.len();
        let mut plain = Globals::empty(std::path::Path::new("import-picked-test.toml"));
        assert!(matches!(apply_import(&mut store, &mut plain, list, read), Edit::Imported(1)));
        assert_eq!(store.profiles.len(), before + 1);
        assert!(store.profiles.iter().any(|p| p.name() == "P2 Mac"));
        assert_eq!(plain.values().get("FocusFollowsMouse"), Some(&Value::Boolean(true)));
        // A manual model with no headers of its own, and legacy global headers to give it.
        let seeded = || {
            let mut g = Globals::empty(std::path::Path::new("import-picked-test.toml"));
            let mut header = toml::Table::new();
            header.insert("name".into(), Value::String("X-Test".into()));
            header.insert("value".into(), Value::String("1".into()));
            g.set(crate::ai_settings::CUSTOM_HEADERS_ENABLED, Value::Boolean(true));
            g.set(crate::ai_settings::CUSTOM_HEADERS, Value::Array(vec![Value::Table(header)]));
            g.set(crate::ai_settings::MANUAL_MODELS, Value::Array(vec![Value::Table(toml::Table::new())]));
            g
        };
        let has_headers = |g: &Globals| matches!(g.get(crate::ai_settings::MANUAL_MODELS), Some(Value::Array(a)) if a[0].as_table().is_some_and(|t| t.contains_key("customHeaders")));
        let mut globals = seeded();
        let (list, read) = (vec![Profile::new("Q")], Some((Vec::new(), crate::import::Legacy::default())));
        apply_import(&mut store, &mut globals, list, read);
        assert!(has_headers(&globals), "the AI migration runs for a plist, even one with no global keys");
        // JSON profiles carry no settings: nothing is migrated.
        let mut globals = seeded();
        apply_import(&mut store, &mut globals, vec![Profile::new("J")], None);
        assert!(!has_headers(&globals));
    }

    use super::*;

    #[test]
    fn subtitles_need_a_tall_bar() {
        use crate::tab_theme::TabStyle;
        assert!(!subtitles_allowed(TabStyle::Automatic, None), "24 points by default");
        assert!(!subtitles_allowed(TabStyle::Light, Some(27.0)));
        assert!(subtitles_allowed(TabStyle::Light, Some(TALL_TAB_BAR)));
        assert!(subtitles_allowed(TabStyle::Minimal, None), "the Minimal theme always has room");
        assert_eq!((SUBTITLE_NEEDS_TALL_BAR, ENABLE_TALL_TAB_BAR), ("Subtitle support requires a taller tab bar.", "Enable Tall Tab Bar"));
    }

    #[test]
    fn screen_popup_follows_iterm2() {
        let r = |x: f32, w: f32| crate::placement::Rect { x, y: 0.0, w, h: 1080.0 };
        // The monitor holding (0, 0) is first whatever order Windows lists them in; two alike are numbered.
        let names = monitor_names(vec![(r(1920.0, 1920.0), Some("Dell".into())), (r(0.0, 1920.0), Some("Dell".into())), (r(-1920.0, 1920.0), None)]);
        assert_eq!(names, ["Dell (1)", "Dell (2)", "Display 3"]);
        let items = screen_items(&names);
        assert_eq!(items[0], (-1, "No Preference".to_string()));
        assert_eq!(items[1], (-2, "Screen with Cursor".to_string()));
        assert_eq!(items[2], (0, "Main Screen".to_string()));
        assert_eq!(items[3], (1, "Dell (2)".to_string()));
        assert_eq!(items.len(), 5);
    }

    #[test]
    fn field_defaults_for_the_reset_item() {
        let s = crate::schema::find("Scrollback Lines").unwrap();
        assert_eq!(profile_default_value(s, "Scrollback Lines"), s.seed.clone().or_else(|| s.default.clone()));
        let font = crate::schema::find("Normal Font").unwrap();
        assert_eq!(profile_default_value(font, "Normal Font"), Some(Value::String(profile::default_font().into())));
    }

    fn test_profile() -> Profile {
        Profile::new("t")
    }

    #[test]
    fn window_size_and_progress_fields_reset_to_default() {
        for (key, other, value, shown) in [("Columns", "Rows", 120, "120"), ("Rows", "Columns", 40, "40")] {
            let mut p = test_profile();
            p.set(key, Value::Integer(value));
            p.set(other, Value::Integer(999));
            let default = schema::find(key).unwrap().default.as_ref().unwrap().as_integer().unwrap();
            let title = Screen::new(|ui| _ = window_size_row(ui, &mut p)).reset(shown);
            assert_eq!(title, Some(format!("Reset to {default}")), "{key}");
            assert_eq!(p.int(key), default, "{key}");
        }
        // In percent of the screen the same field is another setting.
        for (key, other, value, shown) in [("Width Percentage", "Height Percentage", 50.0, "50"), ("Height Percentage", "Width Percentage", 40.0, "40")] {
            let mut p = test_profile();
            p.set("Window Type", Value::Integer(0));
            p.set(key, Value::Float(value));
            p.set(other, Value::Float(99.0));
            let title = Screen::new(|ui| _ = window_size_row(ui, &mut p)).reset(shown);
            assert_eq!(title.as_deref(), Some("Reset to 100"), "{key}");
            assert_eq!(p.float(key), 100.0, "{key}");
        }
        // With a top margin below the default, the default is held to the margin.
        let s = schema::find("Progress Bar Height").unwrap();
        for (margin, stored) in [(100, 2.0), (1, 1.0)] {
            let mut p = test_profile();
            p.set(&s.key, Value::Float(7.0));
            let title = Screen::new(|ui| _ = progress_height_row(ui, &mut p, s, margin)).reset("7.0");
            assert_eq!(title.as_deref(), Some("Reset to 2"), "{margin}");
            assert_eq!(p.float(&s.key), stored, "{margin}");
        }
    }

    /// A number field being typed into keeps its own text; the reset must beat it (iTerm2 97a204edb).
    #[test]
    fn reset_is_stored_while_the_field_is_edited() {
        let mut p = test_profile();
        p.set("Columns", Value::Integer(120));
        p.set("Rows", Value::Integer(999));
        {
            let mut screen = Screen::new(|ui| _ = window_size_row(ui, &mut p));
            screen.frame(Vec::new());
            let at = screen.find("120").unwrap();
            screen.click(at, egui::PointerButton::Primary);
            screen.frame(Vec::new());
            screen.frame(vec![egui::Event::Text("77".into())]);
            assert_eq!(screen.reset("77").as_deref(), Some("Reset to 80"));
        }
        assert_eq!(p.int("Columns"), 80);
    }

    /// The terminal type combo box's field has the item too (iTerm2 d35b3de3b).
    #[test]
    fn terminal_type_field_resets_to_default() {
        let s = schema::find("Terminal Type").unwrap();
        let mut p = test_profile();
        p.set(&s.key, Value::String("vt100".into()));
        let default = profile_default_value(s, &s.key).unwrap();
        let title = Screen::new(|ui| _ = control_bare(ui, &mut p, s, false)).reset("vt100");
        assert_eq!(title, Some(format!("Reset to {}", default.as_str().unwrap())));
        assert_eq!(p.string(&s.key), default.as_str().unwrap());
    }

    #[test]
    fn session_hotkey_row_is_edit_session_only() {
        use crate::settings_hotkey::session_edit;
        // Which pane's row shows: `the_session_row_shows_only_under_the_edited_sessions_profile`.
        // What it records is the pane's own session value, never the shared profile.
        let s = crate::hotkey::Shortcut { keycode: 18, flags: crate::keystroke::CONTROL | crate::keystroke::OPTION, chars: "1".into(), chars_ignoring: "1".into() };
        match session_edit(7, Some(s.clone())) {
            Edit::SessionHotkey(7, Some(got)) => assert_eq!(got, s),
            _ => panic!("the row edits the session"),
        }
        assert!(matches!(session_edit(7, None), Edit::SessionHotkey(7, None)), "x clears it");
    }

    fn g(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn profiles_window_buttons_follow_iterm2() {
        let none = profiles_buttons(0, true, false);
        assert!(!none.new_tab && !none.new_window && !none.new_tabs_in_new_window && !none.splits);
        let one = profiles_buttons(1, true, false);
        assert!(one.new_tab && one.new_window && one.splits && !one.new_tabs_in_new_window);
        assert_eq!(one.new_window_title, "New Window");
        let no_window = profiles_buttons(1, false, false);
        assert!(no_window.new_tab && no_window.new_window && !no_window.splits, "tab stays enabled for Enter");
        let two = profiles_buttons(2, false, false);
        assert_eq!(two.new_window_title, "New Windows");
        assert!(two.new_tabs_in_new_window && two.splits, "several: splits even with no window");
        let refuses = profiles_buttons(2, true, true);
        assert!(!refuses.new_tab && !refuses.new_tabs_in_new_window && refuses.new_window && refuses.splits);
        let one_refuses = profiles_buttons(1, true, true);
        assert!(!one_refuses.new_tab && one_refuses.new_window);
    }

    #[test]
    fn profiles_window_context_menu_follows_iterm2() {
        assert!(profiles_context_menu(0).is_empty());
        assert_eq!(profiles_context_menu(1), vec!["Edit Profile\u{2026}", "Open in New Tab", "Open in New Window"]);
        assert_eq!(profiles_context_menu(2), vec!["Open in New Tabs", "Open in New Windows"]);
        assert_eq!(profiles_context_menu(5), vec!["Open in New Tabs", "Open in New Windows"]);
    }

    #[test]
    fn close_after_opening_follows_iterm2() {
        let pw = Opener::ProfilesWindow;
        for how in [How::Tab, How::Window, How::TabsInNewWindow, How::SplitsInNewWindow(true), How::SplitsInNewWindow(false)] {
            assert!(closes_after(true, how, pw), "{how:?}");
            assert!(!closes_after(false, how, pw), "{how:?} with the key off");
        }
        // iTerm2 closes after a split into the current window too (`PWC:298-301`, `:311-314`).
        assert!(closes_after(true, How::SplitRight, pw));
        assert!(closes_after(true, How::SplitDown, pw));
        assert!(!closes_after(false, How::SplitDown, pw));
        // Only the Profiles window reads its box: the Profiles menu's Open All leaves it open.
        assert!(!closes_after(true, How::Tab, Opener::Menu));
        assert!(!closes_after(true, How::TabsInNewWindow, Opener::Menu));
    }

    #[test]
    fn open_plan_follows_iterm2() {
        let abc = g(&["a", "b", "c"]);
        assert_eq!(open_plan(&abc, How::Tab, true), vec![Step::Tab("a".into()), Step::Tab("b".into()), Step::Tab("c".into())]);
        assert_eq!(open_plan(&abc[..2], How::Window, true), vec![Step::Window("a".into()), Step::Window("b".into())]);
        assert_eq!(open_plan(&abc, How::TabsInNewWindow, true), vec![Step::NewWindow("a".into(), Rest::Tabs(g(&["b", "c"])))]);
        assert_eq!(open_plan(&abc, How::SplitRight, true), vec![Step::Split(true, "a".into()), Step::Split(true, "b".into()), Step::Split(true, "c".into())]);
        assert_eq!(open_plan(&abc[..2], How::SplitDown, true), vec![Step::Split(false, "a".into()), Step::Split(false, "b".into())]);
        assert_eq!(open_plan(&abc, How::SplitDown, false), vec![Step::NewWindow("a".into(), Rest::Splits(false, g(&["b", "c"])))], "no window: the first opens one");
        assert_eq!(open_plan(&abc, How::SplitsInNewWindow(true), true), vec![Step::NewWindow("a".into(), Rest::Splits(true, g(&["b", "c"])))]);
        assert_eq!(open_plan(&abc[..1], How::SplitsInNewWindow(true), true), vec![Step::Window("a".into())], "one profile is a plain window");
        assert_eq!(open_plan(&abc[..1], How::TabsInNewWindow, true), vec![Step::Window("a".into())]);
        assert_eq!(open_plan(&abc[..2], How::FloatingPane, true), vec![Step::FloatingPane("a".into()), Step::FloatingPane("b".into())]);
        assert!(open_plan(&[], How::Tab, true).is_empty());
        assert!(!profiles_buttons(0, true, false).floating_pane);
        assert!(!profiles_buttons(1, false, false).floating_pane);
        assert!(profiles_buttons(1, true, false).floating_pane);
        assert!(closes_after(true, How::FloatingPane, Opener::ProfilesWindow));
    }

    #[test]
    fn opening_many_asks_above_ten() {
        assert!(!asks_before_opening(1) && !asks_before_opening(10));
        assert!(asks_before_opening(11) && asks_before_opening(500));
    }

    #[test]
    fn row_opens_follows_iterm2() {
        assert_eq!(row_opens(false), How::Tab);
        assert_eq!(row_opens(true), How::Window);
    }

    /// `profileTableRowSelected:` launches each bookmark on its own, so a profile that refuses
    /// tabs gets a window while the rest of a mixed selection follow the chosen mode: the row
    /// action asks for tabs and `new_tab` applies the per-profile rule.
    #[test]
    fn a_mixed_selection_opens_per_profile() {
        let tabs = |how: How| open_plan(&["a".into(), "b".into()], how, true);
        assert_eq!(tabs(row_opens(false)), vec![Step::Tab("a".into()), Step::Tab("b".into())]);
    }

    struct Reg(Option<String>);
    impl crate::url_schemes::SchemeRegistry for Reg {
        fn handler_command(&self, _: &str) -> Option<String> {
            self.0.clone()
        }
        fn handler_name(&self, _: &str) -> Option<String> {
            None
        }
        fn user_choice(&self, _: &str) -> Option<String> {
            None
        }
        fn classes_command(&self, _: &str) -> Option<String> {
            None
        }
        fn register(&mut self, _: &str, _: &std::path::Path) -> Result<(), String> {
            panic!("a menu choice never writes the registry")
        }
    }

    #[test]
    fn background_checkbox_follows_iterm2() {
        let mut p = Profile::new("P");
        assert!(!background_checkbox_state(&p));
        p.set("Background Image Source Mode", Value::Integer(0));
        p.set("Background Image Location", Value::String("C:\\bg.png".into()));
        assert!(background_checkbox_state(&p));
        p.set("Background Image Location", Value::String(String::new()));
        assert!(!background_checkbox_state(&p));
        // Source mode 1 reads the folder key, not the file key.
        p.set("Background Image Source Mode", Value::Integer(1));
        p.set("Background Image Location", Value::String("C:\\bg.png".into()));
        assert!(!background_checkbox_state(&p));
        p.set("Background Image Folder Location", Value::String("C:\\pics".into()));
        assert!(background_checkbox_state(&p));
        // Unchecking clears the current source's key only.
        clear_background_image(&mut p);
        assert_eq!(p.string("Background Image Folder Location"), "");
        assert_eq!(p.string("Background Image Location"), "C:\\bg.png");
        p.set("Background Image Source Mode", Value::Integer(0));
        p.set("Background Image Folder Location", Value::String("C:\\pics".into()));
        clear_background_image(&mut p);
        assert_eq!(p.string("Background Image Location"), "");
        assert_eq!(p.string("Background Image Folder Location"), "C:\\pics");
    }

    #[test]
    fn background_pick_sets_the_source_mode() {
        let mut p = Profile::new("P");
        set_background_pick(&mut p, "C:\\pics", true);
        assert_eq!((p.int("Background Image Source Mode"), p.string("Background Image Folder Location").as_str()), (1, "C:\\pics"));
        assert!(background_checkbox_state(&p));
        set_background_pick(&mut p, "C:\\bg.png", false);
        assert_eq!((p.int("Background Image Source Mode"), p.string("Background Image Location").as_str()), (0, "C:\\bg.png"));
        assert_eq!(USE_BACKGROUND_IMAGE, "Use background image");
        assert_eq!(BACKGROUND_PICKER_MESSAGE, "Choose an image for the background, or a folder to rotate through its images.");
    }

    #[test]
    fn minimum_contrast_warns_near_one() {
        assert_eq!(contrast_warning("Minimum Contrast", 0.97), Some("Black & White Text Only"));
        assert_eq!(contrast_warning("Minimum Contrast", 1.0), Some("Black & White Text Only"));
        assert_eq!(contrast_warning("Minimum Contrast", 0.96), None);
        assert_eq!(contrast_warning("Cursor Boost", 1.0), None);
    }

    #[test]
    fn url_schemes_control_stores_nothing_in_the_profile() {
        use crate::url_schemes as us;
        let exe = std::path::PathBuf::from(r"C:\T\termurion.exe");
        let profile = Profile::new("P");
        let before = profile.values.clone();
        let mut table = toml::Table::new();
        let ours = Reg(Some(us::termurion_command(&exe)));
        assert_eq!(url_scheme_toggled(&mut table, &ours, "ssh", "G1", &exe), us::Pick::Bind);
        assert_eq!(table.get("ssh").and_then(|v| v.as_str()), Some("G1"));
        assert_eq!(table.len(), 1);
        assert_eq!(profile.values, before, "the profile holds no URL scheme key");
        assert_eq!(url_scheme_toggled(&mut table, &ours, "ssh", "G1", &exe), us::Pick::Unbind);
        assert!(table.is_empty());
        // Not the handler: asks, binds nothing, writes nothing.
        let other = Reg(None);
        assert!(matches!(url_scheme_toggled(&mut table, &other, "ssh", "G1", &exe), us::Pick::Ask { .. }));
        assert!(table.is_empty());
        assert!(schema::profile().iter().all(|s| !s.key.starts_with("__") && s.key != us::HANDLERS_KEY && !us::SCHEMES.contains(&s.key.as_str())));
        assert!(crate::schema::global().iter().all(|s| s.key != us::HANDLERS_KEY), "no settings row for the table");
    }

    /// Task 10 re-review: stale Ollama servers are asked again only where the models show.
    #[test]
    fn discovery_reads_only_where_the_models_show() {
        use crate::settings_ai::SubTab;
        assert!(shows_ai_models_on(Mode::Settings, Page::General, SubTab::General));
        assert!(!shows_ai_models_on(Mode::Settings, Page::General, SubTab::Prompts));
        assert!(!shows_ai_models_on(Mode::Settings, Page::General, SubTab::Features));
        assert!(!shows_ai_models_on(Mode::Settings, Page::Keys, SubTab::General));
        assert!(!shows_ai_models_on(Mode::Profiles, Page::General, SubTab::General));
    }

    /// Choosing Meta (1) for either Option key is what warns (`PK:554-559`).
    #[test]
    fn meta_choice_warns() {
        assert!(chose_meta("Option Key Sends", Some(&Value::Integer(1))));
        assert!(chose_meta("Right Option Key Sends", Some(&Value::Integer(1))));
        assert!(!chose_meta("Option Key Sends", Some(&Value::Integer(2))));
        assert!(!chose_meta("Option Key Sends", None));
        assert!(!chose_meta("Mouse Reporting", Some(&Value::Integer(1))));
    }

    #[test]
    fn turning_the_page_applies_the_typed_folder() {
        let ctx = egui::Context::default();
        settings_keys::note_folder_pending(&ctx);
        // Staying on the page keeps the note for the page change or close that follows.
        assert!(!page_turn_applies(&ctx, Page::General, Page::General));
        assert!(page_turn_applies(&ctx, Page::General, Page::Keys));
        // Taken: once only.
        assert!(!page_turn_applies(&ctx, Page::Keys, Page::General));
        assert!(!settings_keys::take_folder_pending(&ctx));
    }

    #[test]
    fn space_row_follows_windows() {
        let s = crate::schema::profile().iter().find(|x| x.key == "Space").unwrap();
        assert!(!s.macos_only);
        assert_eq!(s.label, "Desktop:");
        let got: Vec<(Value, String)> = s.choices.iter().map(|c| (c.value.clone(), c.label.clone())).collect();
        let mut want = vec![(Value::Integer(0), "Current Desktop".to_string()), (Value::Integer(-1), "All Desktops".to_string())];
        for n in 1..=9 {
            want.push((Value::Integer(n), format!("Desktop {n}")));
        }
        assert_eq!(got, want);
    }

    #[test]
    fn every_tab_has_sections_in_schema_order() {
        for tab in crate::schema::TABS {
            let s = sections(tab);
            assert!(!s.is_empty(), "{tab}");
            let keys: Vec<&str> = s.iter().flat_map(|(_, v)| v.iter().map(|x| x.key.as_str())).collect();
            let schema: Vec<&str> = crate::schema::profile().iter().filter(|x| x.tab == tab).map(|x| x.key.as_str()).collect();
            let mut sorted = schema.clone();
            sorted.retain(|k| keys.contains(k));
            assert_eq!(keys.len(), schema.len(), "{tab} lost settings");
        }
    }

    #[test]
    fn stored_rows_are_in_no_pane() {
        use crate::advanced_pane::STORED_TAB;
        // `sections` reads the profile schema, which has no Stored tab, so this first assertion
        // holds trivially; the global checks below are the real guard.
        assert!(sections(STORED_TAB).is_empty());
        // The only tabs a Page draws from the global schema: General and Appearance with
        // settings_keys::schema_page, Advanced with settings_advanced_pane::page.
        assert!(!["General", "Appearance", "Advanced"].contains(&STORED_TAB));
        assert!(crate::schema::global().iter().any(|s| s.tab == STORED_TAB));
    }

    #[test]
    fn color_edits_target_the_current_mode_variant() {
        let fg = crate::schema::find("Foreground Color").unwrap();
        let mut p = Profile::stock();
        assert_eq!(edit_key(&p, fg, true), "Foreground Color (Dark)");
        assert_eq!(edit_key(&p, fg, false), "Foreground Color (Light)");
        p.set("Use Separate Colors for Light and Dark Mode", toml::Value::Boolean(false));
        assert_eq!(edit_key(&p, fg, true), "Foreground Color");
        let cols = crate::schema::find("Columns").unwrap();
        assert_eq!(edit_key(&Profile::default(), cols, true), "Columns");
    }

    #[test]
    fn colors_convert_both_ways() {
        let v = value_of_rgb([255, 128, 0]);
        assert_eq!(rgb_of(&v), [255, 128, 0]);
    }

    /// `PGP:753-775`, `PGP:1507-1526`: the Title Function popup lists the built-in
    /// components and then the providers; a saved function whose provider is not registered
    /// stays an item; Custom shows the function's display name.
    #[test]
    fn title_choice_follows_iterm2() {
        let providers = vec![("Hello".to_string(), "com.ex.t".to_string())];
        let item = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(title_choice(2, None, &providers), ("Job".to_string(), vec![item("Built-in components", ""), item("Hello", "com.ex.t")]));
        assert_eq!(title_choice(16, Some(item("Hello", "com.ex.t")), &providers).0, "Hello");
        assert_eq!(title_choice(16, Some(item("Hello", "com.ex.t")), &providers).1.len(), 2, "the registered one is not listed twice");
        let (text, items) = title_choice(16, Some(item("Old", "com.old")), &providers);
        assert_eq!(text, "Old");
        assert_eq!(items, vec![item("Built-in components", ""), item("Hello", "com.ex.t"), item("Old", "com.old")]);
        assert_eq!(title_choice(2, Some(item("Old", "com.old")), &[]).1, vec![item("Built-in components", ""), item("Old", "com.old")], "kept while not Custom too");
        assert_eq!(title_choice(16, None, &providers).0, "Built-in components", "an empty preview falls back to the item's label");
        let hostile = Some(item("Hi\u{202e}\nthere", "com.ex.t"));
        assert_eq!(title_choice(16, hostile, &providers).0, "Hithere", "a provider's name is untrusted text");
        let long = Some(("x".repeat(500), "com.ex.t".to_string()));
        assert_eq!(title_choice(16, long, &providers).0.chars().count(), 128);
    }

    /// `iTermProfilePreferencesBaseViewController.m:253-265`: a profile control is default when
    /// its value equals DefaultBookmark.plist's (the schema's seed) or else iTerm2's default,
    /// within 0.001.
    #[test]
    fn profile_indicators_follow_iterm2() {
        assert_eq!(SHOW_INDICATORS, "Show indicators for non-default values");
        assert_eq!(SEARCH_OPTIONS, "Search Options");
        let mut p = Profile::new("Default");
        let cols = crate::schema::find("Columns").unwrap();
        assert!(profile_is_default(&p, cols, "Columns"));
        p.set("Columns", Value::Integer(132));
        assert!(!profile_is_default(&p, cols, "Columns"));
        p.set("Columns", Value::Integer(80));
        assert!(profile_is_default(&p, cols, "Columns"));
        // The name compares with DefaultBookmark.plist's "Default" (the source; see the report).
        let name = crate::schema::find("Name").unwrap();
        assert!(profile_is_default(&p, name, "Name"));
        assert!(!profile_is_default(&Profile::new("New Profile"), name, "Name"));
        // The Guid has no control and is never marked.
        assert!(profile_is_default(&Profile::new("x"), name, "Guid"));
        // A color's variant key compares with the variant's seed or, without one, its default.
        let fg = crate::schema::find("Foreground Color").unwrap();
        let fresh = Profile::new("Default");
        assert!(profile_is_default(&fresh, fg, "Foreground Color (Dark)"));
        assert!(profile_is_default(&fresh, fg, "Foreground Color (Light)"));
        let mut q = Profile::default();
        assert!(!profile_is_default(&q, fg, "Foreground Color (Dark)"), "a missing variant reads iTerm2's default, not the seed");
        q.set("Foreground Color (Dark)", fg.seed_dark.clone().unwrap());
        assert!(profile_is_default(&q, fg, "Foreground Color (Dark)"));
        q.set("Foreground Color (Dark)", fg.default_dark.clone().unwrap());
        assert!(!profile_is_default(&q, fg, "Foreground Color (Dark)"), "the seed wins over the default");
        q.set("Foreground Color (Light)", value_of_rgb([255, 0, 0]));
        assert!(!profile_is_default(&q, fg, "Foreground Color (Light)"));
        // Within 0.001 of the seed is default.
        let near = |v: &Value| Value::Table(v.as_table().unwrap().iter().map(|(k, x)| (k.clone(), Value::Float(x.as_float().unwrap() + 0.0005))).collect());
        q.set("Foreground Color (Dark)", near(fg.seed_dark.as_ref().unwrap()));
        assert!(profile_is_default(&q, fg, "Foreground Color (Dark)"));
        // Termurion's new-profile font stands in for Monaco 12 (it is Monaco 12 itself on macOS).
        let font = crate::schema::find("Normal Font").unwrap();
        let mut f = Profile::new("Default");
        assert!(profile_is_default(&f, font, "Normal Font"));
        f.set("Normal Font", Value::String("Courier 12".into()));
        assert!(!profile_is_default(&f, font, "Normal Font"));
        f.set("Normal Font", Value::String(profile::default_font().into()));
        assert!(profile_is_default(&f, font, "Normal Font"));
    }

    /// iTerm2's `hasDefaultValue` overrides for the profile controls that have one.
    #[test]
    fn profile_custom_indicators_follow_iterm2() {
        // `ProfilesGeneralPreferencesViewController.m:356-359`: the working directory is default
        // when it is the home folder (iTerm2 seeds new profiles with it); Termurion seeds new
        // profiles with an empty path, so that is default too.
        let home = "C:\\Users\\rob";
        let wd = |s: &str| Some(Value::String(s.into()));
        assert!(working_directory_is_default(wd(home).as_ref(), home));
        assert!(working_directory_is_default(wd("").as_ref(), home));
        assert!(working_directory_is_default(None, home));
        assert!(!working_directory_is_default(wd("C:\\src").as_ref(), home));
        assert!(!working_directory_is_default(wd("~").as_ref(), home), "iTerm2 compares the text");
        let dir = crate::schema::find("Working Directory").unwrap();
        let mut p = Profile::new("Default");
        assert!(profile_is_default(&p, dir, "Working Directory"));
        let user = crate::platform::paths::home_dir().map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
        p.set("Working Directory", Value::String(user));
        assert!(profile_is_default(&p, dir, "Working Directory"));
        p.set("Working Directory", Value::String("C:\\definitely-not-home".into()));
        assert!(!profile_is_default(&p, dir, "Working Directory"));
        // `ProfilesTextPreferencesViewController.m:296-299`: Unicode version 9 is default, and a
        // missing value reads 9 (`iTermProfilePreferences.m:1553-1564`).
        let uv = crate::schema::find("Unicode Version").unwrap();
        let mut p = Profile::default();
        assert!(profile_is_default(&p, uv, "Unicode Version"));
        p.set("Unicode Version", Value::Integer(8));
        assert!(!profile_is_default(&p, uv, "Unicode Version"));
        p.set("Unicode Version", Value::Integer(9));
        assert!(profile_is_default(&p, uv, "Unicode Version"));
        // `ProfilesKeysPreferencesViewController.m:196-198`: Has Hotkey is default while off.
        let hk = crate::schema::find("Has Hotkey").unwrap();
        let mut p = Profile::new("Default");
        assert!(profile_is_default(&p, hk, "Has Hotkey"));
        p.set("Has Hotkey", Value::Boolean(true));
        assert!(!profile_is_default(&p, hk, "Has Hotkey"));
        // `ProfilesGeneralPreferencesViewController.m:397-398`: the title popup's key is Title
        // Components, so the Title Function popup is marked by it.
        let tf = crate::schema::find("Title Function").unwrap();
        let mut p = Profile::new("Default");
        assert!(profile_is_default(&p, tf, "Title Function"));
        p.set("Title Function", crate::jobtitle::title_function_value("Hello", "com.ex.t"));
        assert!(profile_is_default(&p, tf, "Title Function"), "the function alone is not the popup's key");
        p.set("Title Components", Value::Integer(i64::from(crate::jobtitle::CUSTOM)));
        assert!(!profile_is_default(&p, tf, "Title Function"));
    }

    /// `PSV:569-573`: opened from a tmux session, both status bar controls are disabled.
    #[test]
    fn status_bar_settings_follow_psv() {
        assert_eq!(status_bar_controls(false, true), (true, true));
        assert_eq!(status_bar_controls(false, false), (true, false), "Configure needs the bar on");
        assert_eq!(status_bar_controls(true, true), (false, false));
        assert_eq!(status_bar_controls(true, false), (false, false));
    }

    /// `PG:860-870`, `SC:10-55`: the `SSH` row is General's Configure SSH sheet.
    #[test]
    fn ssh_row_follows_iterm2() {
        let s = crate::schema::find("SSH").unwrap();
        assert_eq!(s.tab, "General");
        assert_eq!(s.kind, Kind::Dict);
        assert_eq!(s.label, "Configure SSH");
        assert_eq!(s.help, "SSH Integration, the environment variables and files to copy to the remote host, and the path to ssh, for the SSH command type.");
    }

    #[test]
    fn blink_presets_write_the_six_keys() {
        assert_eq!(PRESETS_TITLE, "Presets");
        let mut p = Profile::default();
        apply_blink_preset(&mut p, 0);
        assert_eq!(p.get("Cursor Blink Fade In Duration"), Some(Value::Float(0.9)));
        assert_eq!(p.get("Cursor Blink Fade Out Duration"), Some(Value::Float(0.9)));
        assert_eq!(p.get("Cursor Blink Fade In Curve"), Some(Value::Integer(3)));
        assert_eq!(p.get("Cursor Blink Fade Out Curve"), Some(Value::Integer(3)));
        assert_eq!(p.get("Cursor Blink Visible Dwell"), Some(Value::Float(0.5)));
        assert_eq!(p.get("Cursor Blink Hidden Dwell"), Some(Value::Float(0.5)));
        assert_eq!(crate::cursor_anim::preset_matching(&crate::cursor_anim::FadeTimes::from_profile(&p)), Some(0));
        apply_blink_preset(&mut p, 1);
        assert_eq!(p.get("Cursor Blink Fade In Curve"), Some(Value::Integer(0)));
        assert_eq!(crate::cursor_anim::preset_matching(&crate::cursor_anim::FadeTimes::from_profile(&p)), Some(1));
        apply_blink_preset(&mut p, 99);
        assert_eq!(crate::cursor_anim::preset_matching(&crate::cursor_anim::FadeTimes::from_profile(&p)), Some(1));
    }

    #[test]
    fn awds_rows_enable_as_iterm2() {
        let on = |p: &Profile, key: &str| profile_row_enabled(p, key, false);
        let s = |v: &str| Value::String(v.into());
        let rows = ["Window", "Tab", "Pane"];
        let mut p = Profile::default();
        for r in rows {
            assert!(!on(&p, &format!("AWDS {r} Option")) && !on(&p, &format!("AWDS {r} Directory")), "{r}");
        }
        assert!(!on(&p, "Working Directory"));
        p.set("Custom Directory", s("Yes"));
        assert!(on(&p, "Working Directory"));
        for r in rows {
            assert!(!on(&p, &format!("AWDS {r} Option")), "{r}");
        }
        p.set("Custom Directory", s("Advanced"));
        assert!(!on(&p, "Working Directory"));
        for r in rows {
            assert!(on(&p, &format!("AWDS {r} Option")), "{r}");
            assert!(!on(&p, &format!("AWDS {r} Directory")), "{r}: option No");
            p.set(&format!("AWDS {r} Option"), s("Recycle"));
            assert!(!on(&p, &format!("AWDS {r} Directory")), "{r}: option Recycle");
            p.set(&format!("AWDS {r} Option"), s("Yes"));
            assert!(on(&p, &format!("AWDS {r} Directory")), "{r}: option Yes");
        }
        // Each option offers exactly No, Yes and Recycle (`AWD:60-86`).
        for r in rows {
            let values: Vec<_> = crate::schema::find(&format!("AWDS {r} Option")).unwrap().choices.iter().filter_map(|c| c.value.as_str()).collect();
            assert_eq!(values, ["No", "Yes", "Recycle"]);
        }
    }

    #[test]
    fn cursor_profile_rows_enable_as_iterm2() {
        let on = |p: &Profile, key: &str| profile_row_enabled(p, key, false);
        let colors = ["Cursor Color", "Cursor Text Color"];
        let timings = [
            "Presets",
            "Cursor Blink Fade In Duration",
            "Cursor Blink Fade Out Duration",
            "Cursor Blink Fade In Curve",
            "Cursor Blink Fade Out Curve",
            "Cursor Blink Visible Dwell",
            "Cursor Blink Hidden Dwell",
        ];
        let mut p = Profile::default();
        for k in colors {
            assert!(on(&p, k), "{k}");
        }
        assert!(on(&p, "Columns"));
        // Smart Cursor Color with a box (type 2) takes both colors away; any other type gives them back.
        p.set("Smart Cursor Color", Value::Boolean(true));
        p.set("Cursor Type", Value::Integer(2));
        for k in colors {
            assert!(!on(&p, k), "{k}");
        }
        p.set("Cursor Type", Value::Integer(0));
        for k in colors {
            assert!(on(&p, k), "{k}");
        }
        // Smart Cursor Color is for the box only.
        for (ty, want) in [(0, false), (1, false), (2, true)] {
            p.set("Cursor Type", Value::Integer(ty));
            assert_eq!(on(&p, "Smart Cursor Color"), want, "type {ty}");
        }
        // The shadow is for the underline and the bar; smooth slide works for the box too.
        for (ty, want) in [(0, true), (1, true), (2, false)] {
            p.set("Cursor Type", Value::Integer(ty));
            assert_eq!(on(&p, "Cursor Shadow"), want, "type {ty}");
            assert!(on(&p, "Cursor Smooth Slide"), "type {ty}");
        }
        // Smooth blink needs Blinking Cursor; the six timings need both.
        let mut p = Profile::default();
        assert!(!on(&p, "Cursor Smooth Blink"));
        for k in timings {
            assert!(!on(&p, k), "{k}");
        }
        p.set("Blinking Cursor", Value::Boolean(true));
        assert!(on(&p, "Cursor Smooth Blink"));
        for k in timings {
            assert!(!on(&p, k), "{k}");
        }
        p.set("Cursor Smooth Blink", Value::Boolean(true));
        for k in timings {
            assert!(on(&p, k), "{k}");
        }
        p.set("Blinking Cursor", Value::Boolean(false));
        for k in timings {
            assert!(!on(&p, k), "{k}");
        }
        // Animate Movement Only in Interactive Apps follows Animate Movement.
        let mut p = Profile::default();
        assert!(!on(&p, "Animate Movement Only in Interactive Apps"));
        p.set("Animate Movement", Value::Boolean(true));
        assert!(on(&p, "Animate Movement Only in Interactive Apps"));
        // Smart Cursor Color has Light and Dark variants (P7): the mode being edited decides.
        let mut p = Profile::default();
        p.set("Use Separate Colors for Light and Dark Mode", Value::Boolean(true));
        p.set("Smart Cursor Color (Dark)", Value::Boolean(true));
        p.set("Cursor Type", Value::Integer(2));
        assert!(!profile_row_enabled(&p, "Cursor Color", true));
        assert!(profile_row_enabled(&p, "Cursor Color", false));
    }

    #[test]
    fn cursor_profile_help_follows_iterm2() {
        let boost = crate::schema::find("Cursor Boost").unwrap();
        assert_eq!(boost.help, "Amount to dim non-cursor text to highlight cursor");
        assert_eq!(boost.label, "Cursor Boost:");
        assert_eq!((boost.min.clone(), boost.max.clone()), (Some(Value::Float(0.0)), Some(Value::Float(0.8))));
        let shadow = crate::schema::find("Cursor Shadow").unwrap();
        assert_eq!(shadow.help, "Whether the cursor has a shadow");
    }

    /// 13l: "Underline Color" is enabled only while "Use Underline Color" is on
    /// (`ProfilesColorsPreferencesViewController.m:468`); the switch has Light and Dark variants.
    #[test]
    fn underline_color_row_follows_its_switch() {
        let mut p = Profile::default();
        assert!(!profile_row_enabled(&p, "Underline Color", false));
        p.set("Use Underline Color", Value::Boolean(true));
        assert!(profile_row_enabled(&p, "Underline Color", false));
        assert!(profile_row_enabled(&p, "Underline Color", true));
        // With separate colors the mode being edited decides.
        p.set("Use Separate Colors for Light and Dark Mode", Value::Boolean(true));
        p.set("Use Underline Color (Dark)", Value::Boolean(false));
        p.set("Use Underline Color (Light)", Value::Boolean(true));
        assert!(!profile_row_enabled(&p, "Underline Color", true));
        assert!(profile_row_enabled(&p, "Underline Color", false));
        // Reduce Flicker has no rule.
        assert!(profile_row_enabled(&Profile::default(), "Reduce Flicker", false));
    }

    /// 13p (P5): the "Change Locale" row is for the Custom mode only (`PTM:397-445`).
    #[test]
    fn change_locale_row_needs_custom() {
        let mut p = Profile::default();
        for (mode, on) in [(0, false), (1, false), (2, true), (3, false)] {
            p.set("Set Local Environment Vars", Value::Integer(mode));
            assert_eq!(profile_row_enabled(&p, "Custom Locale", false), on, "mode {mode}");
        }
    }

    /// 13p: the progress bar's height and color scheme need "Enable Progress Bars"
    /// (`PSV:357-385`); the switch itself is always on offer.
    #[test]
    fn progress_rows_enable_as_iterm2() {
        let mut p = Profile::default();
        for (on, expect) in [(true, true), (false, false)] {
            p.set("Enable Progress Bars", Value::Boolean(on));
            assert_eq!(profile_row_enabled(&p, "Progress Bar Height", false), expect, "height, enabled {on}");
            assert_eq!(profile_row_enabled(&p, "Progress Bar Color Scheme", false), expect, "scheme, enabled {on}");
            assert!(profile_row_enabled(&p, "Enable Progress Bars", false));
        }
        // The clamp message shows beside the field only for a value above the margin.
        assert_eq!(height_message(5.0, 2), Some(crate::progress::HEIGHT_TOO_TALL));
        assert_eq!(height_message(2.0, 2), None);
        assert_eq!(height_message(0.0, 2), None);
    }

    #[test]
    fn underline_and_flicker_helps_follow_termurion() {
        let help = |k: &str| crate::schema::find(k).unwrap().help.clone();
        assert_eq!(help("Use Underline Color"), "Draws underlines in the Underline Color instead of the text color (an app's SGR 58 color still wins).");
        assert_eq!(help("Reduce Flicker"), "While a program hides the cursor, keep showing the screen as it was for up to 0.2 seconds so half-drawn updates are not seen.");
    }

    /// 13q Task 1 (`AB:414-418`, `PP:1216`, `DB:1038`, `IPR:1326-1328`): "Close Sessions On End"
    /// reads No Action when missing, a new profile starts with Close, and the silence keys are
    /// per saved profile.
    #[test]
    fn end_action_row_follows_iterm2() {
        use crate::session_end::{short_lived_key, short_lived_selection_key, END_ACTION_KEY};
        let row = schema::find(END_ACTION_KEY).expect("end action row");
        assert_eq!(row.kind, Kind::Enum);
        assert_eq!(row.default, Some(Value::Integer(0)));
        assert_eq!(row.seed, Some(Value::Integer(1)));
        assert_eq!(row.label, "After a session ends:");
        let choices: Vec<(Value, &str)> = row.choices.iter().map(|c| (c.value.clone(), c.label.as_str())).collect();
        assert_eq!(choices, vec![(Value::Integer(0), "No Action"), (Value::Integer(1), "Close"), (Value::Integer(2), "Restart")]);
        assert_eq!(Profile::stock().int(END_ACTION_KEY), 1);
        assert_eq!(Profile::default().int(END_ACTION_KEY), 0);
        assert_eq!(short_lived_key("ABC"), "NeverWarnAboutShortLivedSessions_ABC");
        assert_eq!(short_lived_selection_key("ABC"), "NeverWarnAboutShortLivedSessions_ABC_selection");
    }

    /// 13q Task 1 (`PSV:187-213`): the logging rows follow "Automatically Log", the archive
    /// folder follows "Archive On Closure".
    #[test]
    fn session_profile_rows_enable_as_iterm2() {
        let on = |p: &Profile, key: &str| profile_row_enabled(p, key, false);
        let mut p = Profile::stock();
        let logging = ["Log Directory", "Log Filename Format", "Plain Text Logging"];
        for k in logging {
            assert!(!on(&p, k), "{k}");
        }
        assert!(!on(&p, "Archive Directory"));
        p.set("Automatically Log", Value::Boolean(true));
        for k in logging {
            assert!(on(&p, k), "{k}");
        }
        assert!(!on(&p, "Archive Directory"));
        p.set("Archive On Closure", Value::Boolean(true));
        assert!(on(&p, "Archive Directory"));
        assert!(on(&p, "Columns"));
    }

    /// B2: a color preview redraws the panes and never starts the save timer.
    #[test]
    fn preview_never_arms_the_save() {
        assert!(!edit_arms_save(&Edit::Preview));
        assert!(edit_arms_save(&Edit::Changed("g".into())));
    }

    /// B2 through the gate `apply_edit` runs first: a preview stops there with the colors still
    /// previewed; any other edit puts a stale preview back before it is applied and saved.
    #[test]
    fn a_stale_preview_never_reaches_a_save() {
        let _td = TempDir::new("gate");
        let mut store = Store::fresh(&_td.file("x.toml"));
        let guid = store.default_guid.clone();
        let before = store.get(&guid).unwrap().values.clone();
        let mut st = crate::settings_presets::State::new(false);
        let p = store.get_mut(&guid).unwrap();
        st.preview = Some(crate::settings_presets::Preview::begin(p, &guid, false, "Solarized"));
        crate::settings_presets::load(&crate::color_presets::built_in()[0].1, p, false, false, false);
        let previewed = store.get(&guid).unwrap().values.clone();
        assert_ne!(previewed, before);
        let mut run = |edit: &Edit, store: &mut Store| gate_edit(edit, &mut || {
            st.restore(store);
        });
        assert!(!run(&Edit::Preview, &mut store), "a preview stops at the gate");
        assert_eq!(store.get(&guid).unwrap().values, previewed, "and leaves the colors previewed");
        assert!(!run(&Edit::None, &mut store));
        // Another edit (a tab away, then any change) restores before it is applied.
        assert!(run(&Edit::Changed("g".into()), &mut store));
        assert_eq!(store.get(&guid).unwrap().values, before);
    }

    /// B2: every save writes the profile without a live preview, whatever led to it (focus loss,
    /// a trigger, a key action, a direct save), not only the saves an edit starts.
    #[test]
    fn a_save_with_a_live_preview_writes_the_original_colors() {
        let _td = TempDir::new("save");
        let path = _td.file("x.toml");
        let mut store = Store::fresh(&path);
        let guid = store.default_guid.clone();
        let before = store.get(&guid).unwrap().values.clone();
        let mut st = crate::settings_presets::State::new(false);
        let p = store.get_mut(&guid).unwrap();
        st.preview = Some(crate::settings_presets::Preview::begin(p, &guid, false, "Solarized"));
        crate::settings_presets::load(&crate::color_presets::built_in()[0].1, p, false, false, false);
        assert_ne!(store.get(&guid).unwrap().values, before);
        let (restored, saved) = save_restored(&mut store, &mut |s| st.restore(s));
        assert!(restored && saved.is_ok());
        assert!(st.preview.is_none());
        let on_disk = Store::load(&path).unwrap();
        assert_eq!(on_disk.get(&guid).unwrap().color_for("Foreground Color", true), store.get(&guid).unwrap().color_for("Foreground Color", true));
        assert_eq!(store.get(&guid).unwrap().values, before, "the store holds the original colors again");
        assert_eq!(on_disk.file_profiles(), store.file_profiles(), "and so does the file");
        // No save path of the app writes the store around `save_store`.
        for (name, src) in [("mod.rs", include_str!("app/mod.rs")), ("emu_ui.rs", include_str!("app/emu_ui.rs")), ("hotkey_ui.rs", include_str!("app/hotkey_ui.rs")), ("tmux_tabs_ui.rs", include_str!("app/tmux_tabs_ui.rs"))] {
            assert!(!src.contains("self.store.save()"), "{name} saves the store around save_store");
        }
    }

    #[test]
    fn session_diff_lists_only_what_changed() {
        let base = Profile::new("A");
        let mut now = base.clone();
        now.set("Columns", Value::Integer(131));
        now.values.remove("Name");
        let d = session_diff(&base, &now);
        assert!(d.iter().any(|(k, v)| k == "Columns" && *v == Some(Value::Integer(131))));
        assert!(d.iter().any(|(k, v)| k == "Name" && v.is_none()));
        assert_eq!(d.len(), 2);
        assert!(session_diff(&base, &base).is_empty());
    }

    /// 13y2 Task 9c: in Edit Session the profile page edits the session's own copy, the list has no
    /// add or remove, and a pane with no copy yet is edited through a scratch profile that becomes
    /// a `SessionEdit` (the divorce happens once, at the first real edit).
    #[test]
    fn edit_session_page_edits_the_copy() {
        let src = include_str!("settings_ui.rs");
        let live = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert!(live.contains("SessionEdit("), "a scratch edit comes back as Edit::SessionEdit");
        assert!(live.contains("let selected = page_guid.clone();"), "the page edits the session profile, the list keeps the original");
        let at = live.find("on_hover_text(\"New profile\")").unwrap();
        assert!(live[..at].rsplit("egui::Panel::left").next().unwrap().contains("if edit_session.is_none() {"), "no add or remove in Edit Session");
    }

    #[test]
    fn edit_session_copy_preview_and_key_fixes() {
        // I1: the default destination is the list's profile, not the session copy.
        let profiles = vec![("SAVED".to_string(), "Work".to_string()), ("OTHER".to_string(), "Home".to_string())];
        assert_eq!(copy_destination(None, &profiles, "SAVED"), "SAVED");
        assert_eq!(copy_destination(Some("OTHER"), &profiles, "SAVED"), "OTHER");
        assert_eq!(copy_destination(Some("GONE"), &profiles, "SAVED"), "SAVED");
        let src = include_str!("settings_ui.rs");
        let live = src.split("#[cfg(test)]\nmod tests").next().unwrap();
        assert!(live.contains("let list_selected = selected.clone();\n                let selected = page_guid.clone();"));
        assert!(live.contains("copy_destination(copy_dest.as_deref(), &profiles, &list_selected)"));
        // I2: a hover preview never becomes a session edit.
        let diff = vec![("Background Color".to_string(), None)];
        assert!(scratch_edit(diff.clone(), true).is_none());
        assert_eq!(scratch_edit(diff.clone(), false), Some(diff));
        assert!(scratch_edit(Vec::new(), false).is_none());
        // I3: a write to the saved profile is put back and returned as the session's diff.
        let mut store = Store::fresh(std::path::Path::new("x.toml"));
        let guid = store.default_guid.clone();
        let before = store.get(&guid).cloned().unwrap();
        store.get_mut(&guid).unwrap().set("Badge Text", Value::String("held".into()));
        let d = redirect_to_session(&mut store, &guid, before.clone());
        assert_eq!(d, vec![("Badge Text".to_string(), Some(Value::String("held".into())))]);
        assert_eq!(store.get(&guid).unwrap().string("Badge Text"), before.string("Badge Text"), "the saved profile is untouched");
        assert!(live.contains("redirect_to_session(store, &g, before)"));
    }

    #[test]
    fn edit_session_follows_iterm2() {
        assert!(follows(false, true));
        assert!(!follows(true, true));
        assert!(!follows(false, false));
        assert!(!follows(true, false));
    }

    #[test]
    fn edit_session_follows_the_active_pane() {
        // The focus moved from pane 1 to pane 2 while Edit Session is open on pane 1.
        assert_eq!(follow_target(Some(1), Some(2), false, Some(1)), Some(2));
        // No change, nothing open, a pinned window and no active pane do nothing.
        assert_eq!(follow_target(Some(2), Some(2), false, Some(1)), None);
        assert_eq!(follow_target(Some(1), Some(2), false, None), None);
        assert_eq!(follow_target(Some(1), Some(2), true, Some(1)), None);
        assert_eq!(follow_target(Some(1), None, false, Some(1)), None);
        // Already editing the new pane: nothing to do.
        assert_eq!(follow_target(Some(1), Some(2), false, Some(2)), None);
    }

    #[test]
    fn edit_session_clears_when_its_pane_closes() {
        assert_eq!(edit_session_after_close(Some(4), 4), None);
        assert_eq!(edit_session_after_close(Some(4), 5), Some(4));
        assert_eq!(edit_session_after_close(None, 5), None);
    }

    #[test]
    fn auto_lock_follows_iterm2() {
        assert!(lock_after_name_edit(true, true), "Allow Title Setting turns off");
        assert!(!lock_after_name_edit(false, true), "already locked");
        assert!(!lock_after_name_edit(true, false), "the setting is off");
        assert!(!lock_after_name_edit(false, false));
    }

    #[test]
    fn copy_to_profile_follows_iterm2() {
        assert_eq!(COPY_TO_PROFILE, "Copy Current Settings to Selected Profile");
        let mut session = Profile::new("S");
        session.set("Guid", Value::String("s".into()));
        session.set(crate::session_profile::ORIGINAL_GUID, Value::String("d".into()));
        session.set("Session Hotkey", Value::String("x".into()));
        session.set("Shortcut", Value::String("Q".into()));
        session.set("Ansi 1 Color", Value::String("changed".into()));
        session.set("Bonjour Service Address", Value::String("10.0.0.2".into()));
        session.set("Is Dynamic Profile", Value::Boolean(true));
        session.set("Tags", Value::Array(vec![Value::String("bonjour".into()), Value::String("work".into())]));
        session.set("Working Directory", Value::String("\\\\evil\\share".into()));
        let trig: Value = toml::from_str("t = [{ regex = \"a\", action = \"X\", performance = 3 }]").map(|t: toml::Table| t["t"].clone()).unwrap();
        session.set("Triggers", trig);
        let mut dest = Profile::new("Work");
        dest.set("Guid", Value::String("d".into()));
        dest.set("Shortcut", Value::String("W".into()));
        let c = copied_profile(&session, &dest);
        assert_eq!((c.guid(), c.name()), ("d".to_string(), "Work".to_string()));
        for gone in [crate::session_profile::ORIGINAL_GUID, "Session Hotkey", "Bonjour Service Address", "Is Dynamic Profile"] {
            assert!(!c.values.contains_key(gone), "{gone}");
        }
        assert_eq!(c.string("Ansi 1 Color"), "changed");
        assert_eq!(c.string("Shortcut"), "W", "the destination keeps its own shortcut");
        assert_eq!(c.get("Tags").unwrap().as_array().unwrap().len(), 1, "the bonjour tag goes");
        assert_eq!(c.string("Working Directory"), "", "a network path is scrubbed");
        let trig = c.get("Triggers").unwrap();
        assert!(trig.as_array().unwrap()[0].as_table().unwrap().get("performance").is_none());
        // The question is 13b's, and Cancel changes nothing: the copy is only made on Replace.
        let q = settings_keys::replace_profile_spec("Work");
        assert_eq!((q.id.as_deref(), q.labels.clone()), (Some("NoSyncReplaceProfileWarning"), vec!["Replace".to_string(), "Cancel".into()]));
        assert!(copy_confirmed(0) && !copy_confirmed(1));
    }

    /// Final review 1: copying a session into a dynamic profile keeps the destination's own
    /// loader marks (it stays dynamic and out of profiles.toml); the source's marks still go.
    #[test]
    fn copy_into_a_dynamic_profile_keeps_it_dynamic() {
        let mut session = Profile::new("S");
        session.set("Ansi 1 Color", Value::String("changed".into()));
        let mut dest = Profile::new("Dyn");
        dest.set("Guid", Value::String("d".into()));
        for (key, v) in [("Is Dynamic Profile", Value::Boolean(true)), ("Rewritable", Value::Boolean(true)), ("Dynamic Profile Filename", Value::String("f.json".into()))] {
            dest.set(key, v);
        }
        let c = copied_profile(&session, &dest);
        assert_eq!(c.string("Ansi 1 Color"), "changed");
        for key in ["Is Dynamic Profile", "Rewritable", "Dynamic Profile Filename"] {
            assert_eq!(c.values.get(key), dest.values.get(key), "{key} stays the destination's");
        }
        let mut store = crate::store::Store::fresh(std::path::Path::new("x.toml"));
        store.profiles.push(c);
        assert!(store.unsaved("d"));
        assert!(!store.file_profiles().iter().any(|p| p.get("Guid").and_then(|g| g.as_str()) == Some("d")));
        // The source's marks never carry over into a saved destination.
        let mut marked = Profile::new("M");
        marked.set("Is Dynamic Profile", Value::Boolean(true));
        let mut plain = Profile::new("P");
        plain.set("Guid", Value::String("p".into()));
        assert!(!copied_profile(&marked, &plain).values.contains_key("Is Dynamic Profile"));
    }

    #[test]
    fn bell_sound_row_follows_silence_bell() {
        let mut p = Profile::new("Bell");
        assert!(profile_row_enabled(&p, crate::bell_sound::KEY, false));
        p.set("Silence Bell", Value::Boolean(true));
        assert!(!profile_row_enabled(&p, crate::bell_sound::KEY, false));
        let s = crate::schema::find(crate::bell_sound::KEY).unwrap();
        let ctx = egui::Context::default();
        let mut drawn = 0.0;
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let before = ui.min_rect().height();
            let _ = bell_sound_row(ui, &mut p, s);
            drawn = ui.min_rect().height() - before;
        });
        out.textures_delta.clear();
        assert!(drawn > 0.0);
    }
}

