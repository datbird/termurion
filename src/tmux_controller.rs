//! The tmux session behind one gateway (iTerm2's TmuxController, the window-opening half):
//! which windows are open with which panes, the attach list and its replies, the per-pane
//! captures, and the notifications that change windows. It says what the window side must
//! do as `Action`s; it owns no panes.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::layout::Axis;
use crate::tmux_gateway::{Flags, Gateway, Tag};
use crate::tmux_layout::{self, FloatingLeaf, Node};
use crate::tmux_proto::Note;
use crate::tmux_state;
use crate::tmux_windows::{self, Affinities, OpenIn, Place, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Primary,
    Alt,
    State,
    Pending,
    UserVars,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Req {
    ShowSize,
    SessionGuid,
    Hidden,
    Affinities,
    ListSessions,
    ListWindows,
    /// `list-windows -F "#{window_id}"` for a tab reorder: the wanted order.
    Reorder(Vec<u32>),
    /// The command after a reorder's swaps and select.
    Reordered,
    /// `new-window -PF` from Termurion: the tmux window whose Termurion window it joins.
    NewWindow(Option<u32>, Option<usize>),
    /// `refresh-client -A '%P:pause'` for these panes.
    PausePanes(Vec<u32>),
    /// The Dashboard's list of one session's windows.
    SessionWindows(u32),
    /// `display -p` for a window tmux added (or one the Dashboard opens).
    DisplayOne(u32),
    /// A capture for one opener (a window being opened, or one layout change's new panes).
    Capture { opener: u64, pane: u32, part: Part },
    /// The short list-windows after a client resize.
    Relist,
    /// psmux said `%window-close` for this window: is it still in `list-windows`?
    StillThere(u32),
    /// A monitor's `refresh-client -B` and `display-message` replies.
    Subscribed(Key),
    Fetched(Key),
    /// `display-message -p '#{client_name}'`, then the client list.
    ClientName,
    ClientList,
    /// `show-buffer -b bufferN`.
    ShowBuffer,
    /// The attach list's saved window state.
    Buried,
    PerWindow,
    PerTab,
    /// The attach list's `@tab_groups`.
    TabGroups,
    /// The attach list's `@tab_group_parents`.
    TabGroupParents,
    /// `display -p '#{window_id}'` just before our select: if tmux is elsewhere, its echo is expected.
    CurrentBeforeSelect { window: u32, id: u64 },
    /// Our select-pane (it selects the pane's window too).
    Selected { id: u64, window: u32 },
    Origins,
    TabColors,
    /// The attach list's `@hotkeys`.
    Hotkeys,
    /// `list-panes -s` before `@hotkeys` is written: the panes that still exist.
    LiveHotkeys,
    /// `list-panes -s` before `@tab_colors` is written: the panes that still exist.
    LivePanes,
    /// `break-pane -P`: the tmux window whose Termurion window gets the new one (None: a new window).
    BreakPane(Option<u32>),
    /// `display-message -t %P -p '#{pane_pid}'` on a local server (iTerm2's loadTmuxProcessID).
    PanePid(u32),
    /// `display-message -p "#{status-interval}"` for the status monitors.
    StatusInterval,
    /// A command the person asked for: an error reply says why it did not happen.
    Refused(&'static str),
    /// `select-layout` for a moved divider in this window: if tmux refuses it, the layout is
    /// fetched again.
    MovedDivider(u32),
    /// `new-pane -P -F '#{pane_id}' -t "%wp"`.
    NewFloatingPane,
    /// Workgroup state queries (`WgShow`, `WgPanes`, `WgWindows`) and member creation / removal.
    WgShow,
    WgPanes,
    WgWindows,
    WgRemovePanes(u64),
    WgLeaderWindow { id: u64, retried: bool },
    WgPaneExists(u32),
    WgMemberCreated { instance_id: String, config_id: String, tag: Option<crate::tmux_persist::WgPaneTag> },
    Ignore,
}

/// What a pane monitor watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Info {
    Title,
    Job,
    Cwd,
}

/// Which of tmux's status lines: `status-left` or `status-right`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
}

/// A monitor's subject: a pane's value, or a window's title (set-titles).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Key {
    Pane(u32, Info),
    Window(u32),
    /// The session's `#{T:get-clipboard}` (true) or `#{T:set-clipboard}` (false).
    Clipboard(bool),
    /// A window's `#{T:status-left}` or `#{T:status-right}` (the tmux status bar).
    Status(u32, Side),
    /// `#{pane-border-lines}` on `"%*"` (tmux 3.8+ floating panes).
    PaneBorderLines,
    /// `#{@iterm2_wg}` on `"%*"` (tmux 3.2+ server-stored workgroups).
    WorkgroupTag,
}

/// What happened in a tmux pane that may change what its monitors show (tmux before 3.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneEvent {
    /// OSC 0, 1, or 2.
    Title,
    Key,
    LineFeed,
}

/// A pane ready to show: tmux's size, the bytes that rebuild it (fed quietly), and the
/// output tmux had not finished (fed as output).
#[derive(Default, Clone, Debug, PartialEq)]
pub struct PaneOpen {
    pub pane: u32,
    /// Its cell in the layout.
    pub w: u32,
    pub h: u32,
    /// tmux's size of the pane when it differs from the cell (a zoomed window opens unzoomed):
    /// the captures are restored at it (iTerm2 7eacc6e43).
    pub captured: Option<(u32, u32)>,
    /// The window stays zoomed, so the pane keeps `captured`.
    pub keep_captured: bool,
    /// What tmux's count of scrolled lines starts from.
    pub scrolled: tmux_state::Scrolled,
    pub restore: Vec<u8>,
    pub pending: Vec<u8>,
    /// Its `user.*` variables from `@uservars` (tmux 3.1 and later).
    pub user_vars: BTreeMap<String, String>,
    /// tmux's active pane of its window.
    pub active: bool,
    /// Sequences the pane's shell sent while it was opening (user variables, host, directory),
    /// to run once the screen is restored.
    pub deferred: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// `background`: tmux made the window on its own and did not make it current (`new-window -d`),
    /// or the setting forces it: the tab opens behind the selected one. `initial`: part of the attach.
    Open { window: Window, node: Node, floats: Vec<FloatingLeaf>, visible_floats: Option<Vec<FloatingLeaf>>, panes: Vec<PaneOpen>, place: Place, background: bool, initial: bool },
    /// A new layout: `added` panes open, `removed` panes close, `kept` panes (in layout
    /// order) keep their screens and name the tab.
    /// `zoomed`: tmux's Z flag, when the notification or list carried flags.
    /// `zoom`: the zoomed pane and its size in cells (the window's) when tmux's visible layout
    /// names it. The window's own layout holds the hidden split sizes, and shrinking the pane's
    /// grid to those would drop a full-screen program's rows.
    Relayout { window: u32, node: Node, floats: Vec<FloatingLeaf>, visible_floats: Option<Vec<FloatingLeaf>>, added: Vec<PaneOpen>, removed: Vec<u32>, kept: Vec<u32>, zoomed: Option<bool>, zoom: Option<(u32, u32, u32)> },
    Close(u32),
    /// A window that closed before it finished opening (its display reply or captures were
    /// still out): it will never open, so a CreateWindow waiting on it is answered.
    Abandoned(u32),
    Rename(u32, String),
    /// The session changed: every tmux tab of this gateway closes.
    CloseAll,
    Notify(&'static str, &'static str),
    Abort(String),
    Output(u32, Vec<u8>),
    SelectPane(u32, u32),
    /// A pane paused: by tmux (its notification) or by the person (Pause Pane).
    Paused { pane: u32, by_tmux: bool },
    /// Panes unpaused: their contents are replaced by these.
    Unpaused(Vec<PaneOpen>),
    /// The pause warning bar of a pane.
    PauseWarning(u32, crate::tmux_pause::Bar),
    /// The attach's windows are open: show the tab of tmux's current window, telling tmux nothing.
    SelectTabQuietly(u32),
    /// Every window of the attach has opened (iTerm2's tmuxDidOpenInitialWindows).
    InitialWindowsOpened,
    /// The attach found hidden windows or too many (the Dashboard may open).
    Attached { too_many: bool, hidden: bool },
    /// The session's `@iterm2_id`: another gateway of this Termurion may already show it.
    SessionGuid(String),
    SelectWindow(u32),
    /// A pane monitor's new value.
    PaneInfo { pane: u32, what: Info, value: String },
    /// `#{T:set-titles-string}` of a window (tmux has set-titles on).
    WindowTitle(u32, String),
    /// tmux's paste buffer changed (`bufferN`).
    PasteBuffer(String),
    /// A fetched paste buffer's text.
    Clipboard(String),
    /// The reply to `new_window`'s command (tagged `tag`): the new tmux window, None when the
    /// reply failed or named none.
    NewWindowReply { tag: Tag, window: Option<u32> },
    /// `@tab_colors` held iTerm2's pure red: ask "Fix corrupted tab colors?".
    RedTabColors,
    /// A window's tmux status line, sanitized (`tmux_monitor::sanitize_status`).
    StatusLine { window: u32, side: Side, value: String },
    /// A pane's process id on a local server: the process Termurion reads the job from.
    PanePid { pane: u32, pid: u32 },
    /// The server refused a command the person asked for: a short message says why.
    Refused(String),
    /// The reply to `new_floating_pane_near_pane` (tagged `tag`): `%pane` id, or None on error.
    NewFloatingPaneReply { tag: Tag, pane: Option<u32> },
    /// `#{pane-border-lines}` changed for `pane` in `window`.
    PaneBorderChanged { window: u32, pane: u32, borderless: bool },
    /// Workgroups derived from server options, panes, and parked windows (`TmuxWorkgroupState.derive`).
    WorkgroupsDerived(crate::tmux_persist::WgDerivation),
    /// Panes of a parked workgroup window opened hidden (`OpenParked`).
    OpenParked { window: u32, panes: Vec<PaneOpen> },
    /// A parked workgroup window changed layout (size pinned or member replaced in place).
    RelayoutParked { window: u32, pane_windows: Vec<(u32, u32)>, sizes: Vec<(u32, u32, u32)> },
    /// Reply to `verify_pane_exists` for a buried workgroup pane.
    PaneExists { pane: u32, exists: bool },
    /// A workgroup member pane was created on the tmux server (`new-window` / `split-window`).
    WorkgroupMemberPaneCreated { instance_id: String, config_id: String, pane: u32 },
}

/// What Termurion saved about a tmux window's Termurion window and tab.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Restore {
    pub settings: Option<crate::tmux_persist::WindowSettings>,
    pub origin: Option<(i32, i32)>,
    pub tab_title: Option<String>,
    /// The tab's place in its window, when it comes back from being hidden.
    pub tab_index: Option<usize>,
    /// The Termurion window (`pty-<key>`) it was hidden from.
    pub terminal: Option<String>,
    pub tab_colors: Vec<(u32, Option<(u8, u8, u8)>)>,
    /// The panes' session hotkeys `@hotkeys` holds (the person has not allowed them yet).
    pub hotkeys: Vec<(u32, crate::hotkey::Shortcut)>,
    /// The tmux session's name, for the question about them.
    pub session_name: String,
    /// The tab's group, as saved in `@tab_groups`.
    pub tab_group: Option<crate::tmux_persist::GroupMember>,
    /// The tab's parent group, as saved in `@tab_group_parents`.
    pub tab_group_parent: Option<crate::tmux_persist::GroupMember>,
}

/// A tab of this session as the app has it, for saving its group.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveTab {
    pub window: u32,
    pub group: Option<crate::tmux_persist::GroupMember>,
    pub parent: Option<crate::tmux_persist::GroupMember>,
}

/// One Termurion window, as saved: its name, its tmux windows (tab order), where it is, its
/// size, and its tmux tabs' title overrides.
#[derive(Clone, Debug, Default)]
pub struct GroupState {
    pub terminal: String,
    pub windows: Vec<u32>,
    pub origin: (i32, i32),
    pub size: Option<crate::tmux_persist::WinSize>,
    pub tab_titles: Vec<(u32, String)>,
}

#[derive(Default)]
struct Captured {
    primary: Vec<u8>,
    alt: Vec<u8>,
    state: String,
    pending: Vec<u8>,
    user_vars: String,
}

struct Opener {
    window: Window,
    node: Node,
    floats: Vec<FloatingLeaf>,
    visible_floats: Option<Vec<FloatingLeaf>>,
    /// Panes being captured (all of a new window, or the added ones of a layout change).
    panes: Vec<u32>,
    waiting: usize,
    captured: HashMap<u32, Captured>,
    initial: bool,
    anonymous: bool,
    /// Unpausing: the captures replace the panes' contents.
    unpause: bool,
    /// Opening panes inside a parked workgroup window without creating a tab.
    parked: bool,
    /// A layout change of an open window: the panes it removes and keeps.
    update: Option<(Vec<u32>, Vec<u32>, Option<bool>, Option<(u32, u32, u32)>)>,
}

struct PendingWgRemoval {
    session_id: u32,
    instance_id: String,
    leader_pane_id: Option<u32>,
    panes_done: bool,
    member_panes: Vec<u32>,
    leader_window_done: bool,
    leader_commands: Option<Vec<String>>,
}

/// Preferences the controller reads.
#[derive(Clone, Debug)]
pub struct Prefs {
    pub open_in: OpenIn,
    pub limit: i64,
    pub anonymous_location: i64,
    pub prevent_tab: bool,
    pub max_history: u32,
    /// tmuxVariableWindowSizesSupported.
    pub variable_sizes: bool,
    /// TmuxPauseModeAgeLimit, TmuxUnpauseAutomatically, TmuxWarnBeforePausing.
    pub pause_age: f64,
    pub unpause_automatically: bool,
    pub warn_before_pausing: bool,
    /// pollForTmuxForegroundJob: the job monitor polls every second before tmux 3.2.
    pub poll_job: bool,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs { open_in: OpenIn::NativeWindows, limit: 10, anonymous_location: 1, prevent_tab: false, max_history: 1000, variable_sizes: true, pause_age: 120.0, unpause_automatically: false, warn_before_pausing: true, poll_job: false }
    }
}

/// tmux before 3.7 crashes when a detaching client checks every-pane or every-window
/// subscriptions with no session (iTerm2 `df2fd8a6c`).
pub const ALL_TARGETS_MIN_VERSION: f64 = 3.7;

/// Whether `%*` / `@*` subscriptions are safe on this server.
pub fn allows_all_targets_subscription(version: Option<f64>) -> bool {
    version.is_some_and(|v| v >= ALL_TARGETS_MIN_VERSION)
}

pub struct Controller {
    pub session: Option<(u32, String)>,
    pub sessions: Vec<(u32, String)>,
    tags: HashMap<Tag, Req>,
    next_tag: Tag,
    version: Option<f64>,
    known: bool,
    want_open: bool,
    pub tab_bug: bool,
    pub status_bar: bool,
    /// The client size in cells, when tmux has none saved (`@iterm2_size`).
    pub client: (u32, u32),
    hidden: BTreeSet<u32>,
    affinities: Affinities,
    pub prefs: Prefs,
    /// Windows and layout changes waiting for captures, by opener id (iTerm2 gives each
    /// change its own TmuxWindowOpener).
    openers: BTreeMap<u64, Opener>,
    /// The pane tmux made active (by window) while the app had not opened it yet: focused once its
    /// capture finishes.
    focus_after: HashMap<u32, u32>,
    next_opener: u64,
    /// Every pane seen in a window layout learned so far, hidden windows included (`e9786b8bd`).
    panes_in_layouts: BTreeSet<u32>,
    /// Open windows and their panes, first to last.
    pub windows: BTreeMap<u32, Vec<u32>>,
    /// Border status per window ("top", "bottom", "off").
    border: HashMap<u32, String>,
    /// A new `@iterm2_id` this controller set.
    pub session_guid: Option<String>,
    /// The client size last sent (fixed-size mode).
    last_client: Option<(u32, u32)>,
    /// Each window's size last sent (variable-size mode).
    window_sizes: HashMap<u32, (u32, u32)>,
    /// Client resizes whose relist has not come back (only the last one is read).
    outstanding: u32,
    /// Windows Termurion asked for: not anonymous when tmux adds them.
    intentional: BTreeSet<u32>,
    /// The last `@affinities` command sent (iTerm2 skips an unchanged one).
    last_affinities: Option<String>,
    /// Pause mode (tmux 3.2 and later).
    pause_mode: bool,
    monitor: Option<crate::tmux_pause::Monitor>,
    paused: BTreeSet<u32>,
    warnings: HashMap<u32, crate::tmux_pause::Warning>,
    /// Panes tmux paused that unpause by themselves, and when.
    auto_unpause: Vec<(u32, f64)>,
    /// Seconds on the app's clock, for latency samples.
    clock: f64,
    /// Each open window's layout, for the sizes of a recapture.
    nodes: HashMap<u32, Node>,
    /// Each open window's layout as tmux sent it (`nodes` has pane-border-status taken off).
    raw: HashMap<u32, Node>,
    /// Windows tmux last said were zoomed.
    zoomed: BTreeSet<u32>,
    /// Refuses size requests that answer layout changes when they ping-pong.
    guard: crate::tmux_sizes::Oscillation,
    /// The tab sizes last reported, and when the guard lets a refused fit try again.
    last_tabs: Vec<(u32, (u32, u32))>,
    retry_due: Option<f64>,
    /// The Dashboard's windows of each session it looked at.
    pub session_windows: HashMap<u32, Vec<crate::tmux_dashboard::WindowRow>>,
    /// Lists waiting their 1.5 s: sessions (after %sessions-changed) and one session's windows.
    sessions_due: Option<f64>,
    windows_due: Vec<(u32, f64)>,
    /// From the attach's window list until those windows have all opened.
    opening_initial: bool,
    /// tmux's current window as the attach found it, until its tab is selected.
    pub current_window_at_attach: Option<u32>,
    /// Reorders whose swaps have not been answered: the windows they make current are not acted on.
    reordering: u32,
    /// The window a tab reorder selects again (iTerm2's _currentWindowID): the last one selected
    /// here, or the one tmux made current since.
    selected_window: Option<u32>,
    /// Initial windows still capturing.
    initial_pending: usize,
    /// Option monitors, and their subscriptions by id.
    monitors: HashMap<Key, crate::tmux_monitor::Monitor>,
    subscriptions: HashMap<String, Key>,
    cwd_gates: HashMap<u32, crate::tmux_monitor::CwdGate>,
    /// tmux has `set-titles on` (read once per attach, 2.9 and later).
    pub set_titles: bool,
    /// Each pane's variables as tmux has them in `@uservars`.
    user_vars: HashMap<u32, BTreeMap<String, String>>,
    /// The other clients (tmux 3.6 and later), made once per connection.
    tracker: Option<crate::tmux_clients::Tracker>,
    client_name_asked: bool,
    /// SSH conductor `client_unique_id` owning this gateway (None for local tmux).
    pub origin: Option<String>,
    /// Tmux's `#{client_name}` for this client, once retrieved.
    pub tmux_client_name: Option<String>,
    /// JSON `{sock, nonce, py}` record advertised in `@it2_client_<hex>` when over SSH.
    pub it2_client_record: Option<String>,
    /// get-clipboard and set-clipboard levels.
    clip_get: u8,
    clip_set: u8,
    /// Saved window state read on attach, and what Termurion changed since.
    per_window: HashMap<String, crate::tmux_persist::WindowSettings>,
    per_tab: HashMap<u32, String>,
    /// The session's `@per_tab_settings` and `@tab_groups` have been read: nothing is written
    /// before, or it would erase what the session holds.
    per_tab_loaded: bool,
    groups_loaded: bool,
    /// Each tmux window's tab group as last read or saved.
    tab_groups: std::collections::BTreeMap<u32, crate::tmux_persist::GroupMember>,
    /// Each sub-group's parent group definition as last read or saved (`@tab_group_parents`).
    tab_group_parents: std::collections::BTreeMap<String, crate::tmux_persist::GroupMember>,
    had_tab_group_parents: bool,
    /// Windows tmux closed in this attach (their tabs may linger and must not be saved back).
    closed: BTreeSet<u32>,
    /// The attach's windows have all opened.
    initial_opened: bool,
    /// A kill-window went out for this session.
    killed_window: bool,
    /// The attach list has been read: until then nothing is written to the window-state options,
    /// or an empty value would erase what the session holds.
    attach_read: bool,
    /// %session-window-changed notifications still to ignore: each select we sent that moved tmux's
    /// current window echoes one, and by then the UI has moved on (quick tab switching).
    ignore_window_changes: u32,
    /// Selects whose echo is counted, by id.
    expecting_echo: BTreeSet<u64>,
    next_select: u64,
    /// The attached session's current window as tmux last said, from its ordered stream.
    tmux_current: Option<u32>,
    /// Output dropped while a pane opens, scanned for what only Termurion keeps.
    dropped: crate::tmux_dropped::Tracker,
    origins: HashMap<u32, (i32, i32)>,
    buried: HashMap<String, Vec<(u32, usize)>>,
    tab_colors: HashMap<u32, Option<(u8, u8, u8)>>,
    /// `@hotkeys`: what the server held at attach, then what the person allowed.
    pub hotkeys: HashMap<u32, crate::hotkey::Shortcut>,
    /// Where a pane broken out to a new window should open (by pane).
    break_points: HashMap<u32, (i32, i32)>,
    /// Hidden windows opened again: their Termurion window and tab index.
    unburied: HashMap<u32, (String, usize)>,
    /// New tmux tabs asked for at an index, by window, until they open.
    pending_index: HashMap<u32, usize>,
    /// The last command sent for each saved option (iTerm2 skips an unchanged one).
    last_saved: HashMap<&'static str, String>,
    /// The status monitors' timer interval (tmux's `status-interval`, at least 1 s), and
    /// whether it was asked for.
    status_interval: f64,
    status_interval_asked: bool,
    /// The windows whose status pair saw a not-ready line (iTerm2's `_accelerated`, one per
    /// monitor pair, never reset), and the early polls they scheduled.
    accelerated: BTreeSet<u32>,
    accelerated_due: Vec<(u32, f64)>,
    /// The server is psmux: commands it lacks are left out or sent in the form it has
    /// (the app sets this from the handshake before `version_known`).
    pub psmux: bool,
    /// The server is a process on this machine (iTerm2's `serverIsLocal`): the panes' pids are
    /// read, so their jobs come from the process tree.
    pub server_local: bool,
    /// tmux sent a JSON v2 layout (`refresh-client -f new-layouts`), so floating panes are supported.
    pub supports_floating_panes: bool,
    /// Panes whose `#{pane-border-lines}` is `none`: their floating panes omit title bars.
    borderless_panes: BTreeSet<u32>,
    /// Whether `#{pane-border-lines}` on `"%*"` has been subscribed to.
    pane_border_lines_subscribed: bool,
    /// Floating panes in each open window (updated alongside `nodes`).
    window_floats: HashMap<u32, Vec<FloatingLeaf>>,
    /// Attach-time client size deferred on tmux >= 3.4 + variable sizes until existing windows
    /// are pinned to at least their current sizes (`4da67fc7b`).
    deferred_client_size: Option<(u32, u32)>,
    /// Whether `pin_window_sizes_then_set_deferred_client_size` grows split windows to client size.
    deferred_grows_splits: bool,
    /// Windows holding parked workgroup peers (`@iterm2_wg_parked`).
    parked_windows: BTreeSet<u32>,
    /// Pane IDs currently held inside each parked workgroup window.
    parked_window_panes: HashMap<u32, Vec<u32>>,
    /// Live user-var updates made while a parked pane's capture was still in flight.
    opening_buried_user_vars: HashMap<u32, BTreeMap<String, Option<String>>>,
    /// Pending `remove_workgroup_from_server` queries awaiting completion.
    wg_removals: HashMap<u64, PendingWgRemoval>,
    next_wg_removal: u64,
    /// Whether `#{@iterm2_wg}` subscription has been installed for this session.
    wg_subscribed: bool,
    wg_refreshing: bool,
    wg_refresh_again: bool,
    wg_pending_show: Option<String>,
    wg_pending_panes: Option<String>,
    wg_pending_windows: Option<String>,
}

impl Controller {
    pub fn new(first_tag: Tag) -> Controller {
        Controller {
            session: None,
            sessions: Vec::new(),
            tags: HashMap::new(),
            next_tag: first_tag,
            version: None,
            known: false,
            want_open: false,
            tab_bug: false,
            status_bar: false,
            client: (80, 24),
            hidden: BTreeSet::new(),
            affinities: Affinities::default(),
            prefs: Prefs::default(),
            openers: BTreeMap::new(),
            focus_after: HashMap::new(),
            next_opener: 0,
            panes_in_layouts: BTreeSet::new(),
            windows: BTreeMap::new(),
            border: HashMap::new(),
            session_guid: None,
            last_client: None,
            window_sizes: HashMap::new(),
            outstanding: 0,
            intentional: BTreeSet::new(),
            last_affinities: None,
            pause_mode: false,
            monitor: None,
            paused: BTreeSet::new(),
            warnings: HashMap::new(),
            auto_unpause: Vec::new(),
            clock: 0.0,
            nodes: HashMap::new(),
            raw: HashMap::new(),
            zoomed: BTreeSet::new(),
            guard: Default::default(),
            last_tabs: Vec::new(),
            retry_due: None,
            session_windows: HashMap::new(),
            sessions_due: None,
            windows_due: Vec::new(),
            opening_initial: false,
            current_window_at_attach: None,
            selected_window: None,
            reordering: 0,
            initial_pending: 0,
            monitors: HashMap::new(),
            subscriptions: HashMap::new(),
            cwd_gates: HashMap::new(),
            set_titles: false,
            user_vars: HashMap::new(),
            tracker: None,
            client_name_asked: false,
            origin: None,
            tmux_client_name: None,
            it2_client_record: None,
            clip_get: 0,
            clip_set: 0,
            per_window: HashMap::new(),
            per_tab: HashMap::new(),
            per_tab_loaded: false,
            groups_loaded: false,
            tab_groups: Default::default(),
            tab_group_parents: Default::default(),
            had_tab_group_parents: false,
            closed: BTreeSet::new(),
            initial_opened: false,
            killed_window: false,
            attach_read: false,
            ignore_window_changes: 0,
            expecting_echo: BTreeSet::new(),
            next_select: 0,
            tmux_current: None,
            dropped: Default::default(),
            origins: HashMap::new(),
            buried: HashMap::new(),
            tab_colors: HashMap::new(),
            hotkeys: HashMap::new(),
            break_points: HashMap::new(),
            unburied: HashMap::new(),
            pending_index: HashMap::new(),
            last_saved: HashMap::new(),
            status_interval: 1.0,
            status_interval_asked: false,
            accelerated: BTreeSet::new(),
            accelerated_due: Vec::new(),
            psmux: false,
            server_local: false,
            supports_floating_panes: false,
            borderless_panes: BTreeSet::new(),
            pane_border_lines_subscribed: false,
            window_floats: HashMap::new(),
            deferred_client_size: None,
            deferred_grows_splits: false,
            parked_windows: BTreeSet::new(),
            parked_window_panes: HashMap::new(),
            opening_buried_user_vars: HashMap::new(),
            wg_removals: HashMap::new(),
            next_wg_removal: 1,
            wg_subscribed: false,
            wg_refreshing: false,
            wg_refresh_again: false,
            wg_pending_show: None,
            wg_pending_panes: None,
            wg_pending_windows: None,
        }
    }

    fn tag(&mut self, req: Req) -> Tag {
        let t = self.next_tag;
        self.next_tag += 1;
        self.tags.insert(t, req);
        t
    }

    fn v(&self) -> f64 {
        self.version.unwrap_or(0.0)
    }

    /// Whether the server supports format subscriptions and server-stored workgroups (tmux 3.2+).
    pub fn supports_subscriptions(&self) -> bool {
        !self.psmux && crate::workgroup::tmux_version_allows_workgroup(self.version)
    }

    pub fn is_parked_window(&self, window: u32) -> bool {
        self.parked_windows.contains(&window)
    }

    /// Starts watching `@iterm2_wg` on the tmux server and reads any existing workgroups.
    pub fn start_workgroup_attacher(&mut self, gw: &mut Gateway) {
        if !self.supports_subscriptions() {
            return;
        }
        // Before tmux 3.7 a %* subscription crashes the server when a client detaches
        // (iTerm2 df2fd8a6c): read the workgroups once and follow no changes.
        if !self.wg_subscribed && allows_all_targets_subscription(self.version) {
            self.wg_subscribed = true;
            let id = crate::tmux_monitor::next_subscription_id();
            self.subscriptions.insert(id.clone(), Key::WorkgroupTag);
            let cmd = crate::tmux_monitor::subscribe_command(&id, "%*", &format!("#{{{}}}", crate::tmux_persist::WG_PANE_OPTION));
            let t = self.tag(Req::Ignore);
            gw.send(&cmd, Some(t), Flags { tolerate: true, ..Default::default() });
        }
        self.refresh_workgroups(gw);
    }

    pub fn refresh_workgroups(&mut self, gw: &mut Gateway) {
        if !self.supports_subscriptions() {
            return;
        }
        let Some((s, _)) = self.session else { return };
        if self.wg_refreshing {
            self.wg_refresh_again = true;
            return;
        }
        self.wg_refreshing = true;
        self.wg_pending_show = None;
        self.wg_pending_panes = None;
        self.wg_pending_windows = None;
        let queries = crate::tmux_persist::wg_adoption_queries(s);
        let reqs = [Req::WgShow, Req::WgPanes, Req::WgWindows];
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let list = queries
            .into_iter()
            .zip(reqs)
            .map(|(cmd, req)| (cmd, Some(self.tag(req)), tolerate))
            .collect();
        gw.send_list(list, false);
    }

    /// Publishes an entered workgroup's instance record and leader tag atomically to tmux.
    pub fn publish_workgroup(
        &mut self,
        instance_id: &str,
        leader_pane_id: u32,
        record: &crate::tmux_persist::WgInstanceRecord,
        gw: &mut Gateway,
    ) {
        let Some((s, _)) = self.session else { return };
        if !self.supports_subscriptions() {
            return;
        }
        let cmds = crate::tmux_persist::wg_publish_commands(s, instance_id, leader_pane_id, record);
        let list = cmds.into_iter().map(|c| (c, None, Flags { tolerate: true, ..Default::default() })).collect();
        gw.send_list(list, false);
    }

    /// Spawns a tmux workgroup split/tab/parked-peer member on the tmux server.
    pub fn spawn_workgroup_cmds(
        &mut self,
        instance_id: &str,
        config_id: &str,
        cmds: Vec<String>,
        tag_on_create: Option<crate::tmux_persist::WgPaneTag>,
        gw: &mut Gateway,
    ) {
        if cmds.is_empty() {
            return;
        }
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let t = self.tag(Req::WgMemberCreated {
            instance_id: instance_id.to_string(),
            config_id: config_id.to_string(),
            tag: tag_on_create,
        });
        let list = cmds
            .into_iter()
            .enumerate()
            .map(|(i, c)| (c, (i == 0).then_some(t), tolerate))
            .collect();
        gw.send_list(list, false);
    }

    /// Removes a workgroup from the tmux server: queries its member panes and whether its
    /// leader is parked (retrying the leader query once on failure), then brings out any parked
    /// leader, untags leader, unsets record, and kills member panes (iTerm2 11fdf081a).
    pub fn remove_workgroup_from_server(&mut self, instance_id: &str, leader_pane_id: Option<u32>, gw: &mut Gateway) {
        let Some((s, _)) = self.session else { return };
        if !gw.accepts() {
            return;
        }
        let id = self.next_wg_removal;
        self.next_wg_removal += 1;
        self.wg_removals.insert(id, PendingWgRemoval {
            session_id: s,
            instance_id: instance_id.to_string(),
            leader_pane_id,
            panes_done: false,
            member_panes: Vec::new(),
            leader_window_done: leader_pane_id.is_none(),
            leader_commands: None,
        });
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let panes_tag = self.tag(Req::WgRemovePanes(id));
        gw.send(
            &format!("list-panes -s -t ${s} -F '#{{pane_id}} #{{{}}}'", crate::tmux_persist::WG_PANE_OPTION),
            Some(panes_tag),
            tolerate,
        );
        if leader_pane_id.is_some() {
            let leader_tag = self.tag(Req::WgLeaderWindow { id, retried: false });
            gw.send(
                &crate::tmux_persist::wg_leader_window_query(s),
                Some(leader_tag),
                tolerate,
            );
        }
    }

    fn try_finish_wg_removal(&mut self, id: u64, gw: &mut Gateway) {
        let ready = self.wg_removals.get(&id).is_some_and(|r| r.panes_done && r.leader_window_done);
        if !ready {
            return;
        }
        let Some(r) = self.wg_removals.remove(&id) else { return };
        if !gw.accepts() {
            return;
        }
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let end_cmds = crate::tmux_persist::wg_end_instance_commands(
            r.session_id,
            &r.instance_id,
            r.leader_pane_id,
        );
        gw.send_list(end_cmds.into_iter().map(|c| (c, None, tolerate)).collect(), false);
        if let Some(cmds) = r.leader_commands {
            gw.send_list(cmds.into_iter().map(|c| (c, None, tolerate)).collect(), false);
        }
        for pid in r.member_panes {
            gw.send(&crate::tmux_persist::wg_kill_pane_command(pid), None, tolerate);
        }
    }

    /// Swaps a visible workgroup pane with a parked peer in tmux and relists layouts.
    pub fn switch_tmux_peer(
        &mut self,
        _instance_id: &str,
        visible_pane_id: u32,
        target_pane_id: u32,
        gw: &mut Gateway,
    ) {
        if !self.parked_window_panes.values().any(|ps| ps.contains(&target_pane_id))
            && self.window_of(target_pane_id).is_some()
        {
            return;
        }
        self.with_relist(
            crate::tmux_persist::wg_swap_peer_command(visible_pane_id, target_pane_id),
            gw,
        );
    }

    /// Checks whether a buried workgroup pane still exists in tmux.
    pub fn verify_pane_exists(&mut self, pane: u32, gw: &mut Gateway) {
        let t = self.tag(Req::WgPaneExists(pane));
        gw.send(
            &format!("display-message -p -t %{pane} '#{{pane_id}}'"),
            Some(t),
            Flags { tolerate: true, ..Default::default() },
        );
    }

    pub fn clean_up_workgroup_orphans(&mut self, kill_pane_ids: &[u32], untag_pane_ids: &[u32], gw: &mut Gateway) {
        let tolerate = Flags { tolerate: true, ..Default::default() };
        for &pid in kill_pane_ids {
            gw.send(&crate::tmux_persist::wg_kill_pane_command(pid), None, tolerate);
        }
        for &pid in untag_pane_ids {
            let list = crate::tmux_persist::wg_release_pane_commands(pid).into_iter().map(|c| (c, None, tolerate)).collect();
            gw.send_list(list, false);
        }
    }

    fn finish_wg_refresh(&mut self, gw: &mut Gateway) -> Option<Action> {
        let (Some(show), Some(panes_s), Some(windows_s)) = (
            self.wg_pending_show.as_deref(),
            self.wg_pending_panes.as_deref(),
            self.wg_pending_windows.as_deref(),
        ) else {
            return None;
        };
        let options = crate::tmux_persist::parse_wg_instance_options(show);
        let panes = crate::tmux_persist::parse_wg_panes(panes_s);
        let windows = crate::tmux_persist::parse_wg_windows(windows_s);
        for w in &windows {
            if w.parked_tag.as_deref().is_some_and(crate::tmux_persist::is_parked_window_tag) {
                self.parked_windows.insert(w.window_id);
            }
        }
        let derivation = crate::tmux_persist::derive_wg_state(&panes, &windows, &options);
        self.wg_pending_show = None;
        self.wg_pending_panes = None;
        self.wg_pending_windows = None;
        self.wg_refreshing = false;
        if std::mem::take(&mut self.wg_refresh_again) {
            self.refresh_workgroups(gw);
        }
        Some(Action::WorkgroupsDerived(derivation))
    }

    /// The window that shows `pane`.
    pub fn window_of(&self, pane: u32) -> Option<u32> {
        self.windows.iter().find(|(_, ps)| ps.contains(&pane)).map(|(w, _)| *w)
    }

    /// The parked window that currently holds `pane`, if any.
    pub fn parked_window_of(&self, pane: u32) -> Option<u32> {
        self.parked_window_panes.iter().find(|(_, ps)| ps.contains(&pane)).map(|(w, _)| *w)
    }

    pub fn has_open_pane(&self, pane: u32) -> bool {
        self.window_of(pane).is_some() || self.parked_window_of(pane).is_some()
    }

    pub fn pane_is_in_known_layout(&self, pane: u32) -> bool {
        self.panes_in_layouts.contains(&pane) || self.has_open_pane(pane)
    }

    pub fn it2_client_option_name(client_name: &str) -> String {
        let hex: String = client_name.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        format!("@it2_client_{hex}")
    }

    pub fn command_advertising_it2_client(record_json: &str, client_name: &str) -> String {
        let hex: String = record_json.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        format!("set -g {} \"c_{hex}\"", Self::it2_client_option_name(client_name))
    }

    pub fn command_withdrawing_it2_client(client_name: &str) -> String {
        format!("set -gu {}", Self::it2_client_option_name(client_name))
    }

    pub fn advertise_it2_client(&self, gw: &mut Gateway) {
        let (Some(record), Some(name)) = (self.it2_client_record.as_deref(), self.tmux_client_name.as_deref()) else {
            return;
        };
        if !record.is_empty() && !name.is_empty() {
            gw.send(&Self::command_advertising_it2_client(record, name), None, Flags { tolerate: true, ..Default::default() });
        }
    }

    pub fn withdraw_it2_client(&self, gw: &mut Gateway) {
        let Some(name) = self.tmux_client_name.as_deref() else {
            return;
        };
        if !name.is_empty() && self.it2_client_record.is_some() {
            gw.send(&Self::command_withdrawing_it2_client(name), None, Flags { tolerate: true, ..Default::default() });
        }
    }

    /// The tmux tabs' sizes in cells (by tmux window) after Termurion laid them out: per
    /// window on tmux 2.9 and later, else one client size, the smallest. `from_layout` is
    /// decided by the caller's call path (true when answering an `Action::Relayout`, false for
    /// a user or window resize).
    pub fn tabs_resized(&mut self, tabs: &[(u32, (u32, u32))], from_layout: bool, gw: &mut Gateway) {
        self.fit(tabs, from_layout, gw);
    }

    /// `from_layout`: the sizes answer a layout change, so a ping-pong with tmux is refused
    /// (iTerm2's fitLayoutToWindowsInResponseToLayoutChange).
    fn fit(&mut self, tabs: &[(u32, (u32, u32))], from_layout: bool, gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        if !self.known || tabs.is_empty() {
            return;
        }
        if !from_layout {
            self.guard.reset();
            self.retry_due = None;
        }
        self.last_tabs = tabs.to_vec();
        let now = self.clock;
        let mut refused = false;
        if crate::tmux_sizes::variable(self.version, self.prefs.variable_sizes) {
            let keyed: Vec<(String, (u32, u32))> = tabs
                .iter()
                .filter(|(w, size)| {
                    let ok = !from_layout || self.window_sizes.get(w) == Some(size) || self.guard.allow(*w as i64, *size, now);
                    refused |= !ok;
                    ok
                })
                .map(|(w, size)| (w.to_string(), *size))
                .collect();
            if refused {
                self.retry_fit();
            }
            let v = self.v();
            let cmds = crate::tmux_sizes::window_size_commands(&keyed, &mut self.window_sizes, v);
            if !cmds.is_empty() {
                gw.send_list(cmds.into_iter().map(|c| (c, None, Flags { tolerate: true, ..Default::default() })).collect(), false);
            }
            return;
        }
        let sizes: Vec<(u32, u32)> = tabs.iter().map(|(_, s)| *s).collect();
        let Some(size) = crate::tmux_sizes::fixed_client_size(&sizes) else { return };
        if self.last_client == Some(size) {
            return;
        }
        // The client size is not a window's: -1 is no window id.
        if from_layout && !self.guard.allow(-1, size, now) {
            self.retry_fit();
            return;
        }
        self.last_client = Some(size);
        self.window_sizes.clear();
        let list = crate::tmux_sizes::client_size_commands(s, size.0, size.1, self.status_bar, self.version)
            .into_iter()
            .enumerate()
            .map(|(i, (cmd, tolerate))| {
                let tag = match i {
                    0 => Some(self.tag(Req::Ignore)),
                    2 => Some(self.tag(Req::Relist)),
                    _ => None,
                };
                (cmd, tag, Flags { tolerate, ..Default::default() })
            })
            .collect();
        self.outstanding += 1;
        gw.send_list(list, false);
    }

    /// A refused fit tries once more when the guard's interval has passed: the refused size may be
    /// the one that fits, and nothing else would send it.
    fn retry_fit(&mut self) {
        if self.guard.retry_after_refusal() {
            // A little past the interval so the guard's history has expired.
            self.retry_due = Some(self.clock + crate::tmux_sizes::INTERVAL + 0.25);
        }
    }

    /// One command line for tmux. psmux 3.4.0 runs the rest of a line after a command fails
    /// and answers each one, where tmux (and psmux master) stop: the gateway would match those
    /// replies to the next commands, so psmux gets one command per line.
    fn send_list_or_each(&self, list: Vec<(String, Option<Tag>, Flags)>, gw: &mut Gateway) {
        if self.psmux {
            for (cmd, tag, flags) in list {
                gw.send(&cmd, tag, flags);
            }
        } else {
            gw.send_list(list, false);
        }
    }

    /// A command, then the short list whose layouts follow it (iTerm2's edits that relist).
    fn with_relist(&mut self, cmd: String, gw: &mut Gateway) {
        let t = self.tag(Req::Relist);
        self.outstanding += 1;
        gw.send_list(vec![(cmd, None, Flags::default()), (crate::tmux_sizes::short_list(self.v()), Some(t), Flags::default())], false);
    }

    /// A divider moved `cells` (plus is right or down) before `pane`, the first pane right of
    /// or below it.
    pub fn resize_pane(&mut self, pane: u32, cells: i32, horizontal: bool, gw: &mut Gateway) {
        if cells != 0 {
            self.with_relist(crate::tmux_edits::resize_pane(pane, cells, horizontal), gw);
        }
    }

    /// A divider drag ended `cells` (plus is right or down) from where it began. `pane` is a pane
    /// before the divider and `before` all of them. The window is sent the layout the drag
    /// showed (resize-pane moves the nearest same-direction divider as seen from its pane, which
    /// is not always the dragged one). A layout made from a stale one would undo a resize still
    /// waiting on tmux, and a zoomed window shows one pane: those use resize-pane, and when no
    /// pane can address the divider the layout is fetched again.
    pub fn move_divider(&mut self, pane: u32, before: &[u32], cells: i32, horizontal: bool, gw: &mut Gateway) {
        let Some(window) = self.window_of(pane).filter(|_| cells != 0) else { return };
        let axis = if horizontal { Axis::Row } else { Axis::Column };
        let root = self.raw.get(&window);
        let has_floats = self.window_floats.get(&window).is_some_and(|fs| !fs.is_empty());
        let layout = root.filter(|_| !has_floats && self.outstanding == 0 && !self.zoomed.contains(&window)).and_then(|n| tmux_layout::move_divider(n, before, cells, axis));
        if let Some(layout) = layout {
            // The layout is quoted: unquoted, tmux takes its braces for a command block.
            let moved = self.tag(Req::MovedDivider(window));
            let relist = self.tag(Req::Relist);
            self.outstanding += 1;
            let flags = Flags { tolerate: true, wants_error: true, ..Default::default() };
            let list = vec![(format!("select-layout -t @{window} \"{layout}\""), Some(moved), flags), (crate::tmux_sizes::short_list(self.v()), Some(relist), Flags { tolerate: true, ..Default::default() })];
            gw.send_list(list, false);
            return;
        }
        match root.and_then(|n| tmux_layout::resize_target(n, before, axis)) {
            Some(target) => self.resize_pane(target, cells, horizontal, gw),
            // Nothing tmux can do matches the drag: show what tmux has.
            None => self.refresh_window(window, gw),
        }
    }

    pub fn zoom(&mut self, pane: u32, gw: &mut Gateway) {
        // Zooming changes which size fits, so the sizes asked for next are not a ping-pong.
        self.guard.reset();
        self.with_relist(crate::tmux_edits::zoom(pane), gw);
    }

    pub fn swap(&mut self, a: u32, b: u32, gw: &mut Gateway) {
        self.with_relist(crate::tmux_edits::swap_panes(a, b), gw);
    }

    /// Move Session to Split Pane: `pane` joins `dest`'s window beside it (`side_by_side`) or
    /// above or below it, before it when `before`. Numeric ids only.
    pub fn move_pane(&mut self, src: u32, dst: u32, side_by_side: bool, before: bool, gw: &mut Gateway) {
        // Sent to every server: one that lacks move-pane (psmux 3.4.0) says so in a message.
        let t = self.tag(Req::Refused("move the pane"));
        let relist = self.tag(Req::Relist);
        self.outstanding += 1;
        let refusal = Flags { tolerate: true, wants_error: true, ..Default::default() };
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let list = vec![(crate::tmux_edits::move_pane(src, dst, side_by_side, before), Some(t), refusal), (crate::tmux_sizes::short_list(self.v()), Some(relist), tolerate)];
        self.send_list_or_each(list, gw);
    }

    /// New Tmux Tab (`affinity`: the tmux window whose Termurion window gets the tab) or New
    /// Tmux Window. With variable sizes the client first takes the new window's size.
    /// Returns the tag of the `new-window` command, whose reply comes as `NewWindowReply`.
    pub fn new_window(&mut self, affinity: Option<u32>, dir: &crate::tmux_edits::Dir, size: Option<(u32, u32)>, gw: &mut Gateway) -> Tag {
        self.new_window_at(affinity, dir, size, None, gw)
    }

    /// `new_window` whose tab opens at `index` in its window (iTerm2's `newTmuxTabAtIndex:`,
    /// `TmuxController.m:4625-4633`, `TmuxWindowOpener.m:722-724`).
    pub fn new_window_at(&mut self, affinity: Option<u32>, dir: &crate::tmux_edits::Dir, size: Option<(u32, u32)>, index: Option<usize>, gw: &mut Gateway) -> Tag {
        let mut list = Vec::new();
        if let Some((w, h)) = size.filter(|_| crate::tmux_sizes::variable(self.version, self.prefs.variable_sizes)) {
            self.window_sizes.clear();
            let h = crate::tmux_windows::client_height(h, self.status_bar, self.version);
            list.push((format!("refresh-client -C {w},{h}"), None, Flags { tolerate: true, ..Default::default() }));
        }
        let recycling = self.version.is_some_and(|v| v >= 1.9);
        let t = self.tag(Req::NewWindow(affinity, index));
        list.push((crate::tmux_edits::new_window(None, dir, recycling), Some(t), Flags::default()));
        gw.send_list(list, false);
        t
    }

    /// Hide: the window stays in tmux, is saved in `@hidden`, and its tab closes.
    pub fn hide(&mut self, window: u32, gw: &mut Gateway) -> Vec<Action> {
        let Some((s, _)) = self.session.clone() else { return Vec::new() };
        self.hidden.insert(window);
        gw.send(&crate::tmux_persist::hidden_command(s, &self.hidden), None, Flags::default());
        self.unwatch_window(window, gw);
        match self.windows.remove(&window) {
            Some(_) => vec![Action::Close(window)],
            None => Vec::new(),
        }
    }

    /// The person cleared `pane` here: tmux forgets its history too (clearHistoryForWindowPane).
    pub fn clear_history(&mut self, pane: u32, gw: &mut Gateway) {
        gw.send(&format!("clear-history -t \"%{pane}\""), None, Flags { tolerate: true, ..Default::default() });
    }

    /// A tmux pane took focus in Termurion. This does not move tmux's current window
    /// (`select_window` does).
    pub fn select_pane(&mut self, command: Option<String>, gw: &mut Gateway) {
        if let Some(command) = command {
            gw.send(&command, None, Flags::default());
        }
    }

    /// Termurion shows `window` (its tab was selected, or its window took the keyboard):
    /// iTerm2's setCurrentWindow. Not while the attach's windows open, when tabs are selected by
    /// opening. The current window is read in the same command list, which tmux runs without
    /// other clients' commands in between, and an echo is expected only when the select moves
    /// tmux there.
    pub fn select_window(&mut self, window: u32, gw: &mut Gateway) {
        self.selected_window = Some(window);
        if self.opening_initial {
            return;
        }
        let id = self.next_select;
        self.next_select += 1;
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let d = self.tag(Req::CurrentBeforeSelect { window, id });
        let s = self.tag(Req::Selected { id, window });
        self.send_list_or_each(vec![("display -p \"#{window_id}\"".to_string(), Some(d), tolerate), (format!("select-window -t @{window}"), Some(s), tolerate)], gw);
    }

    pub fn kill_window(&mut self, window: u32, gw: &mut Gateway) {
        self.killed_window = true;
        gw.send(&crate::tmux_edits::kill_window(window), None, Flags { tolerate: true, laggy: true, ..Default::default() });
    }

    /// Which tmux windows share a Termurion window, saved for the next attach (skipped while
    /// windows are still opening, and when unchanged).
    pub fn save_affinities(&mut self, groups: &[crate::tmux_persist::Group], gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        if !self.openers.is_empty() {
            return;
        }
        let value = crate::tmux_persist::affinities_value(groups);
        let cmd = crate::tmux_persist::affinities_command(s, &value);
        if self.last_affinities.as_deref() == Some(cmd.as_str()) {
            return;
        }
        self.affinities = Affinities::parse(&value);
        self.last_affinities = Some(cmd.clone());
        gw.send(&cmd, None, Flags::default());
    }

    /// The Dashboard wants a session's windows: listed 1.5 s from now, once per request.
    pub fn dashboard_windows(&mut self, session: u32, now: f64) {
        if !self.windows_due.iter().any(|(s, _)| *s == session) {
            self.windows_due.push((session, now + 1.5));
        }
    }

    /// A list of this session's windows is waiting its turn or on its way (the Dashboard shows a
    /// spinner while its list is empty).
    pub fn windows_loading(&self, session: u32) -> bool {
        self.windows_due.iter().any(|(s, _)| *s == session) || self.tags.values().any(|r| matches!(r, Req::SessionWindows(s) if *s == session))
    }

    /// When the next Dashboard list is due (the app wakes for it).
    pub fn next_due(&self) -> Option<f64> {
        self.sessions_due
            .into_iter()
            .chain(self.retry_due)
            .chain(self.windows_due.iter().map(|(_, t)| *t))
            .chain(self.monitors.values().filter_map(|m| m.next_tick()))
            .chain(self.accelerated_due.iter().map(|(_, t)| *t))
            .reduce(f64::min)
    }

    /// The Dashboard's window list of the attached session goes stale: list it again.
    fn windows_changed(&mut self) {
        if let Some((s, _)) = self.session
            && self.session_windows.contains_key(&s) {
                let now = self.clock;
                self.dashboard_windows(s, now);
            }
    }

    /// Sends the lists that are due (the Dashboard's; iTerm2's timers).
    pub fn poll(&mut self, now: f64, gw: &mut Gateway) {
        self.clock = self.clock.max(now);
        let mut ticks: Vec<(Key, String)> = self.monitors.iter_mut().filter_map(|(k, m)| Some((*k, m.tick(now)?))).collect();
        // In a fixed order (by command), not the map's.
        ticks.sort_by(|a, b| a.1.cmp(&b.1));
        for (key, cmd) in ticks {
            let t = self.tag(Req::Fetched(key));
            gw.send(&cmd, Some(t), Flags { tolerate: true, ..Default::default() });
        }
        let fast: Vec<u32> = self.accelerated_due.iter().filter(|(_, t)| *t <= now).map(|(w, _)| *w).collect();
        self.accelerated_due.retain(|(_, t)| *t > now);
        for w in fast {
            self.update(Key::Status(w, Side::Left), gw);
            self.update(Key::Status(w, Side::Right), gw);
        }
        if self.sessions_due.is_some_and(|t| t <= now) {
            self.sessions_due = None;
            self.list_sessions(gw);
        }
        if self.retry_due.is_some_and(|t| t <= now) {
            self.retry_due = None;
            let tabs = self.last_tabs.clone();
            self.fit(&tabs, true, gw);
        }
        let due: Vec<u32> = self.windows_due.iter().filter(|(_, t)| *t <= now).map(|(s, _)| *s).collect();
        self.windows_due.retain(|(_, t)| *t > now);
        let format = tmux_windows::detailed_format(self.v());
        for s in due {
            let t = self.tag(Req::SessionWindows(s));
            gw.send(&crate::tmux_dashboard::list_windows(s, &format), Some(t), Flags { tolerate: true, ..Default::default() });
        }
    }

    pub fn list_sessions(&mut self, gw: &mut Gateway) {
        let t = self.tag(Req::ListSessions);
        gw.send(crate::tmux_dashboard::list_sessions(), Some(t), Flags::default());
    }

    /// A Dashboard command with no reply to read (rename, attach, and the like).
    pub fn command(&mut self, cmd: &str, gw: &mut Gateway) {
        gw.send(cmd, None, Flags::default());
    }

    /// Kill Session and New Session list the sessions again afterwards.
    pub fn command_then_list(&mut self, cmd: &str, laggy: bool, gw: &mut Gateway) {
        gw.send(cmd, None, Flags { tolerate: true, laggy, ..Default::default() });
        self.list_sessions(gw);
    }

    pub fn hidden(&self) -> &BTreeSet<u32> {
        &self.hidden
    }

    /// Opens windows from the Dashboard (iTerm2's openWindowWithId intentional): out of
    /// `@hidden`, then listed and opened; `tabs`: all in one Termurion window.
    pub fn open_windows(&mut self, windows: &[u32], tabs: bool, gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        for w in windows {
            self.hidden.remove(w);
            // A window hidden from a tab goes back to that window and place.
            self.unbury(*w);
        }
        gw.send(&crate::tmux_persist::hidden_command(s, &self.hidden), None, Flags::default());
        if tabs
            && let Some(first) = windows.first() {
                for w in &windows[1..] {
                    self.affinities.set_equal(&w.to_string(), &first.to_string());
                }
            }
        let format = tmux_windows::detailed_format(self.v());
        for w in windows {
            self.intentional.insert(*w);
            self.dropped.awaiting_layout(*w);
            let t = self.tag(Req::DisplayOne(*w));
            gw.send(&format!("display -p -F {format} -t @{w}"), Some(t), Flags { tolerate: true, ..Default::default() });
        }
    }

    pub fn pause_mode(&self) -> bool {
        self.pause_mode
    }

    pub fn is_paused(&self, pane: u32) -> bool {
        self.paused.contains(&pane)
    }

    /// The app's clock in seconds (latency samples are timed with it).
    pub fn set_clock(&mut self, now: f64) {
        self.clock = now;
    }

    /// Shell > tmux > Pause Pane (iTerm2's pausePanes): only in pause mode.
    pub fn pause_panes(&mut self, panes: &[u32], gw: &mut Gateway) {
        if !self.pause_mode || panes.is_empty() {
            return;
        }
        let t = self.tag(Req::PausePanes(panes.to_vec()));
        gw.send(&crate::tmux_pause::pause_command(panes), Some(t), Flags::default());
    }

    /// Unpause: each pane is captured again (with `continue`) and its contents replaced.
    pub fn unpause(&mut self, panes: &[u32], gw: &mut Gateway) {
        for &p in panes {
            if !self.paused.remove(&p) {
                continue;
            }
            let Some(window) = self.window_of(p) else { continue };
            let node = self.nodes.get(&window).cloned().unwrap_or(Node::Leaf { w: 80, h: 24, x: 0, y: 0, pane: Some(p) });
            let id = self.next_opener;
            self.next_opener += 1;
            let waiting = self.capture(id, window, &[p], false, false, gw);
            let w = Window { id: window, ..Default::default() };
            self.openers.insert(id, Opener { window: w, node, floats: self.window_floats.get(&window).cloned().unwrap_or_default(), visible_floats: None, panes: vec![p], waiting, captured: HashMap::new(), initial: false, anonymous: false, unpause: true, parked: false, update: None });
        }
    }

    /// TmuxPauseModeAgeLimit changed: tmux gets the new age (iTerm2 sends it again).
    pub fn set_age_limit(&mut self, age: f64, gw: &mut Gateway) {
        if (age - self.prefs.pause_age).abs() < f64::EPSILON {
            return;
        }
        self.prefs.pause_age = age;
        if let Some(m) = &mut self.monitor {
            m.age_limit = age;
        }
        if self.pause_mode {
            gw.send(&crate::tmux_pause::enable_command(age), None, Flags::default());
        }
    }

    /// Once a second: automatic unpauses that are due, and the pause warnings.
    pub fn tick(&mut self, now: f64, gw: &mut Gateway) -> Vec<Action> {
        self.clock = now;
        let due: Vec<u32> = self.auto_unpause.iter().filter(|(_, t)| *t <= now).map(|(p, _)| *p).collect();
        self.auto_unpause.retain(|(_, t)| *t > now);
        if !due.is_empty() {
            self.unpause(&due, gw);
        }
        let mut out = Vec::new();
        let Some(m) = &mut self.monitor else { return out };
        for (pane, ttl, red) in m.update(now) {
            if self.window_of(pane).is_none() {
                continue;
            }
            let paused = self.paused.contains(&pane);
            if let Some(bar) = self.warnings.entry(pane).or_default().update(ttl, red, paused, self.prefs.warn_before_pausing) {
                out.push(Action::PauseWarning(pane, bar));
            }
        }
        out
    }

    /// A tmux pane shows: its title, working directory, and (`job`, the profile has an icon)
    /// foreground job are watched.
    pub fn watch_pane(&mut self, pane: u32, job: bool, gw: &mut Gateway) {
        let target = format!("%{pane}");
        self.install(Key::Pane(pane, Info::Title), &target, "#{pane_title}", None, gw);
        if job {
            // pollForTmuxForegroundJob: a timer, only where subscriptions are missing.
            let timer = (self.prefs.poll_job && self.v() < 3.2).then_some(1.0);
            self.install(Key::Pane(pane, Info::Job), &target, "#{pane_current_command}", timer, gw);
        }
        self.cwd_gates.insert(pane, crate::tmux_monitor::CwdGate::default());
        self.install(Key::Pane(pane, Info::Cwd), &target, "#{pane_current_path}", None, gw);
        if self.server_local {
            self.ask_pane_pid(pane, gw);
        }
    }

    /// The handshake found the server's pid is a local tmux process: every pane shown so far
    /// and each one that opens later is asked for its pid.
    pub fn set_server_local(&mut self, local: bool, gw: &mut Gateway) {
        if self.server_local == local {
            return;
        }
        self.server_local = local;
        if local {
            let panes: BTreeSet<u32> = self.monitors.keys().filter_map(|k| if let Key::Pane(p, _) = k { Some(*p) } else { None }).collect();
            for pane in panes {
                self.ask_pane_pid(pane, gw);
            }
        }
    }

    /// iTerm2's loadTmuxProcessID: only a local server's pane pid means anything here.
    fn ask_pane_pid(&mut self, pane: u32, gw: &mut Gateway) {
        let t = self.tag(Req::PanePid(pane));
        gw.send(&format!("display-message -t '%{pane}' -p '#{{pane_pid}}'"), Some(t), Flags { tolerate: true, ..Default::default() });
    }

    pub fn unwatch_pane(&mut self, pane: u32, gw: &mut Gateway) {
        for what in [Info::Title, Info::Job, Info::Cwd] {
            self.uninstall(Key::Pane(pane, what), gw);
        }
        self.cwd_gates.remove(&pane);
    }

    /// Something happened in a pane that may change its monitors' values.
    pub fn pane_event(&mut self, pane: u32, event: PaneEvent, gw: &mut Gateway) {
        let now = self.clock;
        match event {
            PaneEvent::Title => {
                self.update(Key::Pane(pane, Info::Title), gw);
                self.update(Key::Pane(pane, Info::Job), gw);
            }
            PaneEvent::Key => {
                if self.cwd_gates.get_mut(&pane).is_some_and(|g| g.key_pressed(now)) {
                    self.update(Key::Pane(pane, Info::Cwd), gw);
                }
            }
            PaneEvent::LineFeed => {
                if self.cwd_gates.get_mut(&pane).is_some_and(|g| g.line_feed(now)) {
                    self.update(Key::Pane(pane, Info::Cwd), gw);
                }
            }
        }
    }

    /// The set-titles reply: open windows' titles are watched when it is on.
    pub fn set_titles_known(&mut self, on: bool, gw: &mut Gateway) {
        self.set_titles = on;
        let windows: Vec<u32> = self.windows.keys().copied().collect();
        for w in windows {
            self.watch_window(w, gw);
        }
    }

    /// A window's `#{T:set-titles-string}` (tmux 2.9 and later, with set-titles on).
    fn watch_window(&mut self, window: u32, gw: &mut Gateway) {
        if self.set_titles && self.v() >= 2.9 && !self.monitors.contains_key(&Key::Window(window)) {
            self.install(Key::Window(window), &format!("@{window}"), "#{T:set-titles-string}", None, gw);
        }
    }

    /// The tmux status bar of a window (iTerm2's iTermTmuxStatusBarMonitor, tmux 2.9 and
    /// later): `status-left` and `status-right` watched on `@window` (on) or no longer (off).
    /// tmux's `status-interval` is asked for once; before 3.2 the monitors poll on it.
    pub fn watch_status(&mut self, window: u32, on: bool, gw: &mut Gateway) {
        if !on {
            self.uninstall(Key::Status(window, Side::Left), gw);
            self.uninstall(Key::Status(window, Side::Right), gw);
            self.accelerated_due.retain(|(w, _)| *w != window);
            return;
        }
        if self.v() < 2.9 || self.monitors.contains_key(&Key::Status(window, Side::Left)) {
            return;
        }
        if !self.status_interval_asked {
            self.status_interval_asked = true;
            let t = self.tag(Req::StatusInterval);
            gw.send("display-message -p \"#{status-interval}\"", Some(t), Flags::default());
        }
        let timer = (self.v() < 3.2).then_some(self.status_interval);
        let target = format!("@{window}");
        self.install(Key::Status(window, Side::Left), &target, "#{T:status-left}", timer, gw);
        self.install(Key::Status(window, Side::Right), &target, "#{T:status-right}", timer, gw);
    }

    /// The windows whose tmux status lines are watched.
    pub fn status_windows(&self) -> BTreeSet<u32> {
        self.monitors.keys().filter_map(|k| if let Key::Status(w, _) = k { Some(*w) } else { None }).collect()
    }

    /// A status line came back: a not-ready part polls both of its window's lines once more
    /// 0.01 s later, once per window's pair (accelerateUpdateIfStringContainsNotReady). A
    /// late reply for a window no longer watched does nothing.
    fn status_not_ready(&mut self, key: Key, raw: &str) {
        if let Key::Status(w, _) = key
            && self.monitors.contains_key(&key) && !self.accelerated.contains(&w) && crate::tmux_monitor::not_ready(raw) {
                self.accelerated.insert(w);
                self.accelerated_due.push((w, self.clock + 0.01));
            }
    }

    fn install(&mut self, key: Key, target: &str, format: &str, timer: Option<f64>, gw: &mut Gateway) {
        self.uninstall(key, gw);
        let (m, cmds) = crate::tmux_monitor::Monitor::new(target, format, self.v() >= 3.2, timer);
        if let Some(id) = &m.id {
            self.subscriptions.insert(id.clone(), key);
        }
        self.monitors.insert(key, m);
        let tolerate = Flags { tolerate: true, ..Default::default() };
        for c in cmds {
            match c {
                crate::tmux_monitor::Cmd::Subscribe(cmd) => {
                    let t = self.tag(Req::Subscribed(key));
                    gw.send(&cmd, Some(t), tolerate);
                }
                crate::tmux_monitor::Cmd::Poll(cmd) => {
                    let t = self.tag(Req::Fetched(key));
                    gw.send(&cmd, Some(t), tolerate);
                }
            }
        }
    }

    fn uninstall(&mut self, key: Key, gw: &mut Gateway) {
        let Some(m) = self.monitors.remove(&key) else { return };
        if let Some(id) = &m.id {
            self.subscriptions.remove(id);
        }
        if let Some(cmd) = m.unsubscribe() {
            gw.send(&cmd, None, Flags { tolerate: true, ..Default::default() });
        }
    }

    /// iTerm2's updateOnce on one monitor.
    fn update(&mut self, key: Key, gw: &mut Gateway) {
        if let Some(cmd) = self.monitors.get_mut(&key).and_then(|m| m.update_once()) {
            let t = self.tag(Req::Fetched(key));
            gw.send(&cmd, Some(t), Flags { tolerate: true, ..Default::default() });
        }
    }

    /// A pane's variables changed in Termurion: all of them go to `@uservars` (tmux 3.1 and
    /// later), unless tmux has them already.
    pub fn sync_user_vars(&mut self, pane: u32, vars: &BTreeMap<String, String>, gw: &mut Gateway) {
        if let Some(live) = self.opening_buried_user_vars.get_mut(&pane) {
            let prev = self.user_vars.get(&pane);
            for (k, v) in vars {
                if prev.and_then(|m| m.get(k)) != Some(v) {
                    live.insert(k.clone(), Some(v.clone()));
                }
            }
            if let Some(prev) = prev {
                for k in prev.keys() {
                    if !vars.contains_key(k) {
                        live.insert(k.clone(), None);
                    }
                }
            }
        }
        // psmux 3.4.0 refuses pane options named @...; the error is tolerated.
        if self.v() < 3.1 || self.user_vars.get(&pane) == Some(vars) {
            return;
        }
        self.user_vars.insert(pane, vars.clone());
        gw.send(&crate::tmux_persist::user_vars_command(pane, &crate::tmux_persist::user_vars_value(vars)), None, Flags { tolerate: true, ..Default::default() });
    }

    fn list_clients(&mut self, gw: &mut Gateway) {
        let Some(cmd) = self.tracker.as_ref().map(|t| t.list_command()) else { return };
        let t = self.tag(Req::ClientList);
        gw.send(&cmd, Some(t), Flags { tolerate: true, ..Default::default() });
    }

    /// What was saved about a tmux window that is opening (with these panes): the Termurion
    /// window's settings, origin, the tab's title and place, and the panes' tab colors.
    pub fn restore_of(&mut self, window: u32, panes: &[u32]) -> Restore {
        let terminal = self.affinities.class_of(&window.to_string()).into_iter().find(|n| n.starts_with("pty-"));
        // A break-out point is used once, then the saved origin (iTerm2's positionForWindowWithPanes).
        let point = panes.iter().find_map(|p| self.break_points.remove(p));
        let unburied = self.unburied.remove(&window);
        let pending = self.pending_index.remove(&window);
        Restore {
            settings: terminal.and_then(|t| self.per_window.get(&t).cloned()),
            origin: point.or_else(|| self.origins.get(&window).copied()),
            tab_title: self.per_tab.get(&window).cloned(),
            tab_index: unburied.as_ref().map(|u| u.1).or(pending),
            terminal: unburied.map(|u| u.0),
            tab_colors: panes.iter().filter_map(|p| Some((*p, *self.tab_colors.get(p)?))).collect(),
            hotkeys: panes.iter().filter_map(|p| Some((*p, self.hotkeys.get(p)?.clone()))).collect(),
            session_name: self.session.as_ref().map(|(_, n)| n.clone()).unwrap_or_default(),
            tab_group: self.tab_groups.get(&window).cloned(),
            tab_group_parent: self.tab_groups.get(&window).and_then(|g| self.tab_group_parents.get(&g.id).cloned()),
        }
    }

    /// Saves the Termurion windows' state (per-window settings, per-tab settings, origins, and
    /// buried indexes), each only when it changed; skipped while windows are opening.
    pub fn save_window_state(&mut self, groups: &[GroupState], gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        if !self.openers.is_empty() || !self.attach_read {
            return;
        }
        use crate::tmux_persist::{option_command, WindowSettings};
        let windows: Vec<(String, WindowSettings)> = groups.iter().map(|g| (g.terminal.clone(), WindowSettings { size: g.size })).collect();
        let open: BTreeSet<u32> = groups.iter().flat_map(|g| g.windows.iter().copied()).filter(|w| !self.closed.contains(w)).collect();
        let titles: Vec<(u32, String)> = groups.iter().flat_map(|g| g.tab_titles.iter().cloned()).collect();
        let origins: Vec<(Vec<u32>, (i32, i32))> = groups.iter().filter(|g| !g.windows.is_empty()).map(|g| (g.windows.clone(), g.origin)).collect();
        let mut buried: Vec<(String, Vec<(u32, usize)>)> = self.buried.iter().map(|(t, v)| (t.clone(), v.clone())).collect();
        buried.sort();
        let tolerate = Flags { tolerate: true, ..Default::default() };
        self.save_option("@per_window_settings", option_command(s, "@per_window_settings", &crate::tmux_persist::per_window_value(&windows)), tolerate, gw);
        // Nothing goes to @per_tab_settings until the session's own has been read. Hidden windows
        // keep their saved titles; the open tabs decide their own.
        if self.per_tab_loaded {
            let merged = crate::tmux_persist::merge_per_tab(&self.per_tab, &open, &titles);
            self.per_tab = merged.iter().map(|(w, t)| (*w, t.clone())).collect();
            let tabs: Vec<(u32, String)> = merged.into_iter().collect();
            self.save_option("@per_tab_settings", option_command(s, "@per_tab_settings", &crate::tmux_persist::per_tab_value(&tabs)), tolerate, gw);
        }
        // iTerm2 sends @origins without tolerating an error.
        self.save_option("@origins", option_command(s, "@origins", &crate::tmux_persist::origins_value(&origins)), Flags::default(), gw);
        self.save_option("@buried_indexes", option_command(s, "@buried_indexes", &crate::tmux_persist::buried_value(&buried)), tolerate, gw);
        for (ws, point) in &origins {
            for w in ws {
                self.origins.insert(*w, *point);
            }
        }
    }

    /// Saves the tabs' groups in `@tab_groups`. Windows without a tab (hidden, buried, still
    /// opening) keep their entries, refreshed from live members of the same group; an entry goes
    /// when its tab leaves the group or tmux closes the window. Nothing is saved until the attach's
    /// windows have opened and the session's own groups were read.
    pub fn save_tab_groups(&mut self, live: &[LiveTab], gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        if !self.initial_opened || !self.groups_loaded || !self.openers.is_empty() || gw.detach_sent() {
            return;
        }
        let mut groups = self.tab_groups.clone();
        let mut definitions: HashMap<String, crate::tmux_persist::GroupMember> = HashMap::new();
        for t in live.iter().filter(|t| !self.closed.contains(&t.window)) {
            match &t.group {
                Some(g) => {
                    groups.insert(t.window, g.clone());
                    definitions.insert(g.id.clone(), g.clone());
                }
                None => {
                    groups.remove(&t.window);
                }
            }
        }
        for m in groups.values_mut() {
            if let Some(d) = definitions.get(&m.id) {
                *m = d.clone();
            }
        }
        self.tab_groups = groups;
        let cmd = crate::tmux_persist::option_command(s, "@tab_groups", &crate::tmux_persist::tab_groups_value(&self.tab_groups));
        self.save_option("@tab_groups", cmd, Flags::default(), gw);
        let mut parents = self.tab_group_parents.clone();
        for t in live.iter().filter(|t| !self.closed.contains(&t.window)) {
            if let Some(g) = &t.group {
                match &t.parent {
                    Some(p) => {
                        parents.insert(g.id.clone(), p.clone());
                    }
                    None => {
                        parents.remove(&g.id);
                    }
                }
            }
        }
        let parents = crate::tmux_persist::adopt_parent_definitions(&parents, &self.tab_groups);
        self.tab_group_parents = crate::tmux_persist::prune_parents(&parents, &self.tab_groups);
        if !self.tab_group_parents.is_empty() || self.had_tab_group_parents || self.last_saved.contains_key("@tab_group_parents") {
            let pcmd = crate::tmux_persist::option_command(s, "@tab_group_parents", &crate::tmux_persist::tab_group_parents_value(&self.tab_group_parents));
            self.save_option("@tab_group_parents", pcmd, Flags::default(), gw);
        }
    }

    /// Sends a saved option's command unless it is the last one sent for it.
    fn save_option(&mut self, name: &'static str, cmd: String, flags: Flags, gw: &mut Gateway) {
        if self.last_saved.get(name) == Some(&cmd) {
            return;
        }
        gw.send(&cmd, None, flags);
        self.last_saved.insert(name, cmd);
    }

    /// Panes' tab colors: saved in `@tab_colors` for the panes tmux still has.
    pub fn save_tab_colors(&mut self, colors: &[(u32, Option<(u8, u8, u8)>)], gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        let changed = colors.iter().any(|(p, c)| self.tab_colors.get(p) != Some(c));
        if !changed {
            return;
        }
        self.tab_colors.extend(colors.iter().copied());
        let t = self.tag(Req::LivePanes);
        gw.send(&format!("list-panes -s -t ${s} -F \"#{{pane_id}}\""), Some(t), Flags { tolerate: true, ..Default::default() });
    }

    /// The panes' session hotkeys the person set or allowed: written to `@hotkeys` for the panes tmux
    /// still has (`setHotkeyForWindowPane:`). A value the server held that nobody allowed is not
    /// written back.
    pub fn save_hotkeys(&mut self, allowed: &[(u32, crate::hotkey::Shortcut)], gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        self.hotkeys = allowed.iter().cloned().collect();
        let t = self.tag(Req::LiveHotkeys);
        gw.send(&format!("list-panes -s -t ${s} -F \"#{{pane_id}}\""), Some(t), Flags { tolerate: true, ..Default::default() });
    }

    /// "Fix corrupted tab colors?" answered Reset: the pure red entries go.
    pub fn reset_red_tab_colors(&mut self) {
        self.tab_colors.retain(|_, c| *c != Some(crate::tmux_persist::PURE_RED));
    }

    /// Move Session to Window (`sibling` None, opening at `point`) or to Tab (`sibling`: a
    /// tmux window in the Termurion window that gets it).
    pub fn break_pane(&mut self, pane: u32, sibling: Option<u32>, point: Option<(i32, i32)>, gw: &mut Gateway) {
        if let Some(p) = point {
            self.break_points.insert(pane, p);
        }
        let flag = if self.v() >= 2.1 { "-s" } else { "-t" };
        let t = self.tag(Req::BreakPane(sibling));
        gw.send(&format!("break-pane -P -F \"#{{window_id}}\" {flag} \"%{pane}\""), Some(t), Flags::default());
    }

    /// A tmux window hidden from `terminal`'s tab `index` (iTerm2's buried windows).
    pub fn bury_window(&mut self, window: u32, terminal: &str, index: usize) {
        for list in self.buried.values_mut() {
            list.retain(|(w, _)| *w != window);
        }
        self.buried.entry(terminal.to_string()).or_default().push((window, index));
    }

    /// A hidden window opens again: it goes back to its Termurion window and tab index.
    pub fn unbury(&mut self, window: u32) -> Option<(String, usize)> {
        let (terminal, index) = self.buried.iter_mut().find_map(|(t, list)| {
            let i = list.iter().position(|(w, _)| *w == window)?;
            Some((t.clone(), list.remove(i).1))
        })?;
        self.buried.retain(|_, list| !list.is_empty());
        self.affinities.set_equal(&window.to_string(), &terminal);
        self.unburied.insert(window, (terminal.clone(), index));
        Some((terminal, index))
    }

    /// Windows have their own sizes (tmux 2.9 and later, tmuxVariableWindowSizesSupported).
    pub fn variable_sizes(&self) -> bool {
        crate::tmux_sizes::variable(self.version, self.prefs.variable_sizes)
    }

    /// The tab color saved for a pane on attach (Some(None): saved as none).
    pub fn saved_tab_color(&self, pane: u32) -> Option<Option<(u8, u8, u8)>> {
        self.tab_colors.get(&pane).copied()
    }

    /// This client answers OSC 4 color queries of its panes.
    pub fn answers_osc4(&self) -> bool {
        crate::tmux_clients::answers_osc4(self.v(), self.tracker.as_ref().is_some_and(|t| t.responsible()))
    }

    /// This client answers OSC 52 clipboard reads of its panes.
    pub fn answers_osc52(&self) -> bool {
        crate::tmux_clients::answers_osc52(self.v(), self.tracker.as_ref().is_some_and(|t| t.responsible()), self.clip_get, self.clip_set)
    }

    /// Fetches a paste buffer for the clipboard.
    pub fn fetch_buffer(&mut self, name: &str, gw: &mut Gateway) {
        let t = self.tag(Req::ShowBuffer);
        // Tolerate errors because the buffer may be deleted before tmux runs show-buffer
        // (e.g. `tmux set-buffer text \; paste-buffer -d`, iTerm2 7e24c5c3c).
        gw.send(&format!("show-buffer -b {name}"), Some(t), Flags { tolerate: true, ..Default::default() });
    }

    /// A pane's foreground and background colors, for tmux to answer OSC 10 and 11. iTerm2
    /// sends them from 3.4, but `refresh-client -r` arrived in tmux 3.5 (3.4 answers an error on
    /// every attach), so Termurion waits for 3.5.
    pub fn color_reports(&mut self, pane: u32, fg: (u8, u8, u8), bg: (u8, u8, u8), sixteen: bool, gw: &mut Gateway) {
        if self.v() < 3.5 {
            return;
        }
        let tolerate = Flags { tolerate: true, ..Default::default() };
        for (osc, rgb) in [(10, fg), (11, bg)] {
            gw.send(&crate::tmux_clients::report_command(pane, &crate::tmux_clients::color_report(osc, rgb, sixteen)), None, tolerate);
        }
    }

    /// Every monitor of a window and its panes goes.
    fn unwatch_window(&mut self, window: u32, gw: &mut Gateway) {
        self.uninstall(Key::Window(window), gw);
        self.watch_status(window, false, gw);
        for p in self.windows.get(&window).cloned().unwrap_or_default() {
            self.unwatch_pane(p, gw);
        }
    }

    /// Tabs moved: tmux's windows take the tabs' order (iTerm2's setPartialWindowIdOrder).
    pub fn reorder(&mut self, wanted: Vec<u32>, gw: &mut Gateway) {
        let t = self.tag(Req::Reorder(wanted));
        gw.send("list-windows -F \"#{window_id}\"", Some(t), Flags::default());
    }

    /// Termurion closed this pane (tmux still has it, until milestone 8c sends kill-pane): the
    /// next layout that names it opens it again.
    pub fn forget_pane(&mut self, pane: u32) {
        for ps in self.windows.values_mut() {
            ps.retain(|p| *p != pane);
        }
    }

    /// iTerm2's didGuessVersion: windows wait for the version.
    pub fn version_known(&mut self, min: Option<f64>, tab_bug: bool, status_bar: bool, gw: &mut Gateway) {
        self.version = min;
        // tmux 1.8 can omit a reply's end guard before %exit; later servers never do.
        gw.set_end_guard_optional(min.is_none_or(|v| v < 1.9));
        self.tab_bug = tab_bug;
        self.status_bar = status_bar;
        self.known = true;
        // iTerm2's enablePauseModeIfPossible.
        if min.is_some_and(|v| v >= 3.2) && !self.pause_mode {
            self.pause_mode = true;
            self.monitor = Some(crate::tmux_pause::Monitor::new(self.prefs.pause_age));
            gw.send(&crate::tmux_pause::enable_command(self.prefs.pause_age), None, Flags::default());
        }
        gw.send("refresh-client -f new-layouts", None, Flags { tolerate: true, ..Default::default() });
        if std::mem::take(&mut self.want_open) {
            self.open_initial(gw);
        }
    }

    fn note_layout_format(&mut self, window: u32, layout: &str, gw: &mut Gateway) {
        if !self.supports_floating_panes && tmux_layout::is_json_layout(layout) {
            self.supports_floating_panes = true;
            self.subscribe_pane_border_lines(gw);
        }
        if let Some(parsed) = tmux_layout::parse_full(layout) {
            let panes = tmux_layout::all_panes_of(&parsed.root, &parsed.floats);
            self.panes_in_layouts.extend(panes.iter().copied());
            self.dropped.learned(window, &panes);
        }
    }

    fn subscribe_pane_border_lines(&mut self, gw: &mut Gateway) {
        if self.pane_border_lines_subscribed || !allows_all_targets_subscription(self.version) {
            return;
        }
        self.pane_border_lines_subscribed = true;
        let id = crate::tmux_monitor::next_subscription_id();
        self.subscriptions.insert(id.clone(), Key::PaneBorderLines);
        let cmd = crate::tmux_monitor::subscribe_command(&id, "%*", "#{pane-border-lines}");
        let t = self.tag(Req::Ignore);
        gw.send(&cmd, Some(t), Flags { tolerate: true, ..Default::default() });
    }

    /// Whether `pane` has `pane-border-lines = none`, hiding its floating title bar.
    pub fn pane_is_borderless(&self, pane: u32) -> bool {
        self.borderless_panes.contains(&pane)
    }

    /// Whether each window gets its own size before the client size on attach, so attaching does
    /// not shrink it and grow it back: tmux then pulls back only what scrolled off since the last
    /// clear. Needs `refresh-client -C @W:WxH` (tmux 3.4; psmux takes it too).
    fn can_pin_window_sizes(&self) -> bool {
        self.variable_sizes() && self.v() >= 3.4
    }

    fn pin_window_sizes_then_set_deferred_client_size(&mut self, windows: &[Window], gw: &mut Gateway) -> bool {
        let Some((cw, ch)) = self.deferred_client_size.take() else {
            return false;
        };
        let mut sizes: Vec<(String, (u32, u32))> = Vec::new();
        let mut largest = (0u32, 0u32);
        let mut any_grows = false;
        for win in windows {
            if win.w < 1 || win.h < 1 {
                continue;
            }
            let tiled_panes = tmux_layout::parse_full(&win.layout).map(|p| tmux_layout::tiled_leaves(&p.root).len()).unwrap_or(0);
            let has_splits = tiled_panes > 1;
            let grow = self.deferred_grows_splits || !has_splits;
            let pinned = if grow { (win.w.max(cw), win.h.max(ch)) } else { (win.w, win.h) };
            if pinned != (win.w, win.h) {
                any_grows = true;
            }
            largest.0 = largest.0.max(pinned.0);
            largest.1 = largest.1.max(pinned.1);
            sizes.push((win.id.to_string(), pinned));
        }
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let mut cmds: Vec<(String, Option<Tag>, Flags)> = Vec::new();
        let v = self.v();
        if !sizes.is_empty() {
            cmds.push((format!("refresh-client -C {},{}", largest.0, largest.1), None, tolerate));
            for cmd in crate::tmux_sizes::window_size_commands(&sizes, &mut self.window_sizes, v) {
                cmds.push((cmd, None, tolerate));
            }
        }
        cmds.push((format!("refresh-client -C {cw},{ch}"), None, tolerate));
        self.send_list_or_each(cmds, gw);
        any_grows
    }

    fn relative_flags(dx: i32, dy: i32, right: &str, left: &str, down: &str, up: &str) -> String {
        let mut parts = Vec::new();
        if dx != 0 {
            parts.push(format!("-{} {}", if dx > 0 { right } else { left }, dx.unsigned_abs()));
        }
        if dy != 0 {
            parts.push(format!("-{} {}", if dy > 0 { down } else { up }, dy.unsigned_abs()));
        }
        parts.join(" ")
    }

    /// Resizes and/or moves a tmux floating pane.
    pub fn resize_floating_pane(&mut self, pane: u32, dx: i32, dy: i32, dw: i32, dh: i32, gw: &mut Gateway) {
        let tolerate = Flags { tolerate: true, ..Default::default() };
        let mut cmds = Vec::new();
        if dx != 0 || dy != 0 {
            let flags = Self::relative_flags(dx, dy, "R", "L", "D", "U");
            cmds.push((format!("move-pane -t \"%{pane}\" {flags}"), None, tolerate));
        }
        if dw != 0 || dh != 0 {
            let flags = Self::relative_flags(dw, dh, "R", "L", "D", "U");
            cmds.push((format!("resize-pane -t \"%{pane}\" {flags}"), None, tolerate));
        }
        if !cmds.is_empty() {
            gw.send_list(cmds, false);
        }
    }

    /// Creates a tmux floating pane near `pane`.
    pub fn new_floating_pane_near_pane(&mut self, pane: u32, gw: &mut Gateway) -> Tag {
        let t = self.tag(Req::NewFloatingPane);
        gw.send(&format!("new-pane -P -F '#{{pane_id}}' -t \"%{pane}\""), Some(t), Flags { tolerate: true, ..Default::default() });
        t
    }

    /// Docks a tmux floating pane into the tiled layout.
    pub fn tile_floating_pane(&mut self, pane: u32, gw: &mut Gateway) {
        let t = self.tag(Req::Refused("dock the floating pane"));
        gw.send(&format!("join-pane -s \"%{pane}\" -t \"%{pane}\""), Some(t), Flags { tolerate: true, wants_error: true, ..Default::default() });
    }

    /// Floats a tiled pane.
    pub fn float_tiled_pane(&mut self, pane: u32, gw: &mut Gateway) {
        let t = self.tag(Req::Refused("float the pane"));
        gw.send(&format!("break-pane -W -s \"%{pane}\""), Some(t), Flags { tolerate: true, wants_error: true, ..Default::default() });
    }

    /// Raises or lowers a tmux floating pane in z-order.
    pub fn raise_floating_pane(&mut self, pane: u32, to_front: bool, gw: &mut Gateway) {
        let z = if to_front { 0 } else { 9999 };
        gw.send(&format!("move-pane -t \"%{pane}\" -z {z}"), None, Flags { tolerate: true, ..Default::default() });
    }

    /// iTerm2's sessionChangedTo: close everything, then open the new session's windows.
    pub fn session_changed(&mut self, id: u32, name: &str, gw: &mut Gateway) -> Vec<Action> {
        self.session = Some((id, name.to_string()));
        self.session_guid = None;
        let keys: Vec<Key> = self.monitors.keys().copied().collect();
        for k in keys {
            self.uninstall(k, gw);
        }
        self.cwd_gates.clear();
        self.panes_in_layouts.clear();
        self.windows.clear();
        self.raw.clear();
        self.window_floats.clear();
        self.deferred_client_size = None;
        self.deferred_grows_splits = false;
        self.zoomed.clear();
        self.openers.clear();
        // The old session's saved tab state must not be written into the new session's options,
        // which are not read yet.
        self.per_tab.clear();
        self.tab_groups.clear();
        self.tab_group_parents.clear();
        self.had_tab_group_parents = false;
        self.closed.clear();
        self.per_tab_loaded = false;
        self.groups_loaded = false;
        self.initial_opened = false;
        self.opening_initial = false;
        self.initial_pending = 0;
        self.current_window_at_attach = None;
        self.selected_window = None;
        self.reordering = 0;
        self.killed_window = false;
        self.attach_read = false;
        self.ignore_window_changes = 0;
        self.expecting_echo.clear();
        self.tmux_current = None;
        self.dropped.reset();
        self.last_saved.remove("@per_tab_settings");
        self.last_saved.remove("@tab_groups");
        self.last_saved.remove("@tab_group_parents");
        self.parked_windows.clear();
        self.parked_window_panes.clear();
        self.opening_buried_user_vars.clear();
        self.wg_removals.clear();
        self.wg_subscribed = false;
        self.wg_refreshing = false;
        self.wg_refresh_again = false;
        self.wg_pending_show = None;
        self.wg_pending_panes = None;
        self.wg_pending_windows = None;
        self.open_initial(gw);
        vec![Action::CloseAll]
    }

    fn open_initial(&mut self, gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        if !self.known {
            self.want_open = true;
            return;
        }
        // iTerm2's initializeClientTracker (once) and the clipboard monitors (each session).
        if (self.v() >= 3.6 || self.it2_client_record.is_some()) && !self.client_name_asked {
            self.client_name_asked = true;
            let t = self.tag(Req::ClientName);
            gw.send("display-message -p '#{client_name}'", Some(t), Flags { tolerate: true, ..Default::default() });
        }
        if self.v() >= 3.7 {
            self.install(Key::Clipboard(true), "", "#{T:get-clipboard}", None, gw);
        }
        if self.v() >= 3.6 {
            self.install(Key::Clipboard(false), "", "#{T:set-clipboard}", None, gw);
        }
        let t = self.tag(Req::ShowSize);
        gw.send(&format!("show -v -q -t ${s} @iterm2_size"), Some(t), Flags::default());
    }

    fn open_windows_of_size(&mut self, w: u32, h: u32, gw: &mut Gateway) {
        let Some((s, _)) = self.session.clone() else { return };
        let w = w.max(2);
        let h = tmux_windows::client_height(h, self.status_bar, self.version).max(2);
        let defer = self.can_pin_window_sizes();
        self.deferred_client_size = defer.then_some((w, h));
        self.deferred_grows_splits = self.prefs.open_in != OpenIn::TabsInAttachingWindow;
        let format = tmux_windows::detailed_format(self.v());
        let reqs = [Req::SessionGuid, Req::Ignore, Req::Hidden, Req::Buried, Req::Affinities, Req::PerWindow, Req::PerTab, Req::TabGroups, Req::TabGroupParents, Req::Origins, Req::Hotkeys, Req::TabColors, Req::ListSessions, Req::ListWindows];
        let strict = [0usize, 12, 13];
        let list = tmux_windows::open_list(s, w, h, &format)
            .into_iter()
            .zip(reqs)
            .enumerate()
            .filter(|(i, _)| !(defer && *i == 1))
            .map(|(i, (cmd, req))| {
                let t = self.tag(req);
                (cmd, Some(t), Flags { tolerate: !strict.contains(&i), ..Default::default() })
            })
            .collect();
        gw.send_list(list, false);
    }

    /// A reply to one of the controller's commands; None when the tag is not its.
    pub fn reply(&mut self, tag: Tag, ok: bool, text: &str, data: &[u8], gw: &mut Gateway) -> Option<Vec<Action>> {
        let req = self.tags.remove(&tag)?;
        let mut out = Vec::new();
        match req {
            Req::Ignore => {}
            Req::CurrentBeforeSelect { window, id } => {
                // tmux sends no notification when the window is already current. Note: a stale
                // local window map can count an echo that never comes (same as upstream).
                if ok && text.trim() != format!("@{window}") {
                    self.ignore_window_changes += 1;
                    self.expecting_echo.insert(id);
                }
            }
            // tmux sends no notification for a select that failed (the pane is gone).
            Req::Selected { id, window } => {
                if self.expecting_echo.remove(&id) && !ok {
                    self.ignore_window_changes = self.ignore_window_changes.saturating_sub(1);
                }
                if !ok && self.tmux_current == Some(window) {
                    self.tmux_current = None;
                }
                if !ok && self.selected_window == Some(window) {
                    self.selected_window = None;
                }
            }
            Req::ClientName => {
                let me = text.trim();
                if ok && !me.is_empty() {
                    self.tmux_client_name = Some(me.to_string());
                    self.advertise_it2_client(gw);
                }
                if let (true, false, Some((s, _))) = (ok && self.v() >= 3.6, me.is_empty(), self.session.clone()) {
                    self.tracker = Some(crate::tmux_clients::Tracker::new(me, s));
                    self.list_clients(gw);
                }
            }
            Req::ClientList => {
                if let (true, Some(t)) = (ok, self.tracker.as_mut()) {
                    t.listed(text);
                }
            }
            // An empty buried value leaves the map as it is (iTerm2's).
            Req::Buried => {
                let b = crate::tmux_persist::parse_buried(if ok { text } else { "" });
                if !b.is_empty() {
                    self.buried = b;
                }
            }
            Req::PerWindow => self.per_window = crate::tmux_persist::parse_per_window(if ok { text } else { "" }),
            Req::PerTab => {
                self.per_tab = crate::tmux_persist::parse_per_tab(if ok { text } else { "" });
                self.per_tab_loaded = true;
            }
            Req::TabGroups => {
                let saved = crate::tmux_persist::parse_tab_groups(if ok { text } else { "" });
                // Windows that share an affinity class open in the same Termurion window.
                let aff = &self.affinities;
                self.tab_groups = crate::tmux_persist::confine_groups(&saved, |w| {
                    let class = aff.class_of(&w.to_string());
                    (!class.is_empty()).then(|| class.into_iter().collect::<Vec<_>>().join(","))
                });
                self.groups_loaded = true;
            }
            Req::TabGroupParents => {
                let raw = crate::tmux_persist::parse_tab_group_parents(if ok { text } else { "" });
                let aff = &self.affinities;
                let adopted = crate::tmux_persist::adopt_parent_definitions(&raw, &self.tab_groups);
                let pruned = crate::tmux_persist::prune_parents(&adopted, &self.tab_groups);
                self.tab_group_parents = crate::tmux_persist::confine_parents(&pruned, &self.tab_groups, |w| {
                    let class = aff.class_of(&w.to_string());
                    (!class.is_empty()).then(|| class.into_iter().collect::<Vec<_>>().join(","))
                });
                self.had_tab_group_parents = !self.tab_group_parents.is_empty();
            }
            Req::Origins => self.origins = crate::tmux_persist::parse_origins(if ok { text } else { "" }),
            Req::TabColors => {
                let (colors, red) = crate::tmux_persist::parse_tab_colors(if ok { text } else { "" });
                self.tab_colors = colors;
                if red {
                    out.push(Action::RedTabColors);
                }
            }
            Req::Hotkeys => self.hotkeys = crate::tmux_persist::parse_hotkeys(if ok { text.trim() } else { "" }),
            Req::LiveHotkeys => {
                if ok {
                    let live: BTreeSet<u32> = text.lines().filter_map(|l| l.trim().strip_prefix('%')?.parse().ok()).collect();
                    let entries: Vec<(u32, crate::hotkey::Shortcut)> = self.hotkeys.iter().map(|(p, s)| (*p, s.clone())).collect();
                    if let Some((s, _)) = self.session.clone() {
                        let cmd = crate::tmux_persist::option_command(s, "@hotkeys", &crate::tmux_persist::hotkeys_string(&entries, &live));
                        self.save_option("@hotkeys", cmd, Flags { tolerate: true, ..Default::default() }, gw);
                    }
                }
            }
            Req::LivePanes => {
                if ok {
                    let live: BTreeSet<u32> = text.lines().filter_map(|l| l.trim().strip_prefix('%')?.parse().ok()).collect();
                    let mut entries: Vec<(u32, Option<(u8, u8, u8)>)> = self.tab_colors.iter().filter(|(p, _)| live.contains(p)).map(|(p, c)| (*p, *c)).collect();
                    entries.sort_by_key(|(p, _)| *p);
                    if let Some((s, _)) = self.session.clone() {
                        let cmd = crate::tmux_persist::option_command(s, "@tab_colors", &crate::tmux_persist::tab_colors_value(&entries));
                        self.save_option("@tab_colors", cmd, Flags { tolerate: true, ..Default::default() }, gw);
                    }
                }
            }
            Req::BreakPane(sibling) => {
                if ok {
                    let w = crate::tmux_windows::window_id(text.trim());
                    match sibling {
                        Some(s) => self.affinities.set_equal(&w.to_string(), &s.to_string()),
                        None => {
                            self.intentional.insert(w);
                        }
                    }
                }
            }
            Req::PanePid(pane) => {
                if let Some(pid) = ok.then(|| text.trim().parse::<u32>().ok()).flatten().filter(|p| *p > 0) {
                    out.push(Action::PanePid { pane, pid });
                }
            }
            Req::ShowBuffer => {
                if ok && !text.is_empty() {
                    out.push(Action::Clipboard(text.to_string()));
                }
            }
            Req::Subscribed(key) => {
                if let Some(m) = self.monitors.get_mut(&key) {
                    m.subscribed(ok);
                }
            }
            Req::Refused(what) => {
                if !ok {
                    let server = if self.psmux { "psmux" } else { "tmux" };
                    let why = text.trim();
                    out.push(Action::Refused(if why.is_empty() { format!("{server} could not {what}.") } else { format!("{server} could not {what}: {why}") }));
                }
            }
            Req::StatusInterval => {
                // handleStatusIntervalResponse: `integerValue`, at least 1.
                if ok {
                    let digits: String = text.trim().chars().enumerate().take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && *c == '-')).map(|(_, c)| c).collect();
                    self.status_interval = digits.parse::<i64>().unwrap_or(0).max(1) as f64;
                    let interval = self.status_interval;
                    for (k, m) in self.monitors.iter_mut() {
                        if matches!(k, Key::Status(..)) {
                            m.set_interval(interval);
                        }
                    }
                }
            }
            Req::Fetched(key) => {
                if ok {
                    self.status_not_ready(key, text);
                }
                let value = self.monitors.get_mut(&key).and_then(|m| m.fetched(ok.then_some(text)));
                if let Key::Pane(p, Info::Cwd) = key
                    && ok {
                        self.cwd_gates.entry(p).or_default().known();
                    }
                out.extend(value.and_then(|v| self.monitor_value(key, v)));
            }
            Req::NewWindow(affinity, index) => {
                if ok {
                    let w = crate::tmux_windows::window_id(text.trim());
                    self.intentional.insert(w);
                    // The index waits for the window to open (iTerm2's pending window).
                    if let Some(i) = index.filter(|_| text.trim().starts_with('@')) {
                        self.pending_index.insert(w, i);
                    }
                    if let Some(a) = affinity {
                        self.affinities.set_equal(&w.to_string(), &a.to_string());
                    }
                }
                // iTerm2 takes the new window only from a reply that starts with `@`
                // (newWindowWithAffinityCreated:).
                let window = (ok && text.trim().starts_with('@')).then(|| crate::tmux_windows::window_id(text.trim()));
                out.push(Action::NewWindowReply { tag, window });
            }
            Req::SessionWindows(session) => {
                let open: BTreeSet<u32> = self.windows.keys().copied().collect();
                let parsed = tmux_windows::parse_windows(text, self.v(), self.tab_bug);
                let rows = crate::tmux_dashboard::dashboard_windows(&parsed, &open);
                self.session_windows.insert(session, rows);
            }
            Req::PausePanes(panes) => {
                for p in panes {
                    self.paused.insert(p);
                    if let Some(m) = &mut self.monitor {
                        m.reset(p);
                    }
                    self.warnings.entry(p).or_default().reset();
                    out.push(Action::Paused { pane: p, by_tmux: false });
                }
            }
            Req::Reorder(wanted) => {
                let cmds = crate::tmux_edits::reorder(text, &wanted);
                if !cmds.is_empty() {
                    // A server without swap-window (psmux 3.4.0) refuses the first swap, and the
                    // rest of the list with it: one message, and tmux mode goes on.
                    let t = self.tag(Req::Refused("reorder the tabs"));
                    let list = cmds.into_iter().enumerate().map(|(i, c)| {
                        let flags = Flags { tolerate: true, wants_error: i == 0, ..Default::default() };
                        (c, (i == 0).then_some(t), flags)
                    });
                    self.send_list_or_each(list.collect(), gw);
                    // A swap moves tmux's current window: ours is selected again, as iTerm2 does.
                    // The command after it says when the swaps' own window changes have passed.
                    // No select while an attach's windows open, as in `select_window`.
                    if let Some(w) = self.selected_window.filter(|_| !self.opening_initial) {
                        self.reordering += 1;
                        let done = self.tag(Req::Reordered);
                        let tolerate = Flags { tolerate: true, ..Default::default() };
                        self.send_list_or_each(vec![(format!("select-window -t @{w}"), None, tolerate), ("display -p \"\"".to_string(), Some(done), tolerate)], gw);
                    }
                }
            }
            Req::Reordered => self.reordering = self.reordering.saturating_sub(1),
            Req::MovedDivider(window) => {
                // The window still shows the divider where it was dropped.
                if !ok {
                    self.refresh_window(window, gw);
                }
            }
            Req::StillThere(window) => {
                let alive = ok && text.lines().any(|l| l.trim().strip_prefix('@').and_then(|n| n.parse::<u32>().ok()) == Some(window));
                if alive {
                    // The window stays and a pane went: its layout says which.
                    let t = self.tag(Req::Relist);
                    self.outstanding += 1;
                    gw.send(&crate::tmux_sizes::short_list(self.v()), Some(t), Flags::default());
                } else {
                    out.extend(self.window_closed(window, gw));
                }
            }
            Req::Relist => {
                self.outstanding = self.outstanding.saturating_sub(1);
                if self.outstanding == 0 && ok {
                    for row in crate::tmux_sizes::parse_short(text) {
                        if let Some(b) = row.border {
                            self.border.insert(row.window, b);
                        }
                        out.extend(self.layout_changed(row.window, &row.layout, row.zoomed, row.visible.as_deref(), false, gw));
                    }
                }
            }
            Req::ShowSize => {
                let size = text.split_once(',').and_then(|(w, h)| Some((w.trim().parse().ok()?, h.trim().parse().ok()?)));
                let (w, h) = size.filter(|_| ok).unwrap_or(self.client);
                self.open_windows_of_size(w, h, gw);
            }
            Req::SessionGuid => {
                if ok && text.is_empty() {
                    if let Some((s, _)) = &self.session {
                        let guid = new_guid();
                        gw.send(&format!("set -t ${s} @iterm2_id \"{guid}\""), None, Flags::default());
                        self.session_guid = Some(guid);
                    }
                } else if ok {
                    self.session_guid = Some(text.to_string());
                    out.push(Action::SessionGuid(text.to_string()));
                }
            }
            Req::Hidden => self.hidden = if ok { tmux_windows::hidden(text) } else { BTreeSet::new() },
            Req::Affinities => self.affinities = Affinities::parse(if ok { text } else { "" }),
            Req::ListSessions => {
                self.sessions = text.lines().filter_map(|l| l.split_once(' ')).filter_map(|(id, name)| Some((id.strip_prefix('$')?.parse().ok()?, name.to_string()))).collect();
            }
            Req::ListWindows => {
                if !ok {
                    return Some(out);
                }
                self.attach_read = true;
                let windows = tmux_windows::parse_windows(text, self.v(), self.tab_bug);
                if self.pin_window_sizes_then_set_deferred_client_size(&windows, gw) {
                    let format = tmux_windows::detailed_format(self.v());
                    let t = self.tag(Req::ListWindows);
                    gw.send(&format!("list-windows -F {format}"), Some(t), Flags::default());
                    return Some(out);
                }
                // Titles and groups of windows that no longer exist are forgotten (the next save
                // writes the pruned set).
                let existing: BTreeSet<u32> = windows.iter().map(|w| w.id).collect();
                self.per_tab.retain(|w, _| existing.contains(w));
                self.tab_groups.retain(|w, _| existing.contains(w));
                self.tab_group_parents = crate::tmux_persist::prune_parents(&self.tab_group_parents, &self.tab_groups);
                for w in &windows {
                    self.note_layout_format(w.id, &w.layout, gw);
                    self.note_current_from_display(w);
                }
                self.current_window_at_attach = windows.iter().find(|w| w.active).map(|w| w.id);
                let mut open_candidates = Vec::with_capacity(windows.len());
                let mut parked_to_open = Vec::new();
                for w in windows {
                    if w.parked_tag.as_deref().is_some_and(crate::tmux_persist::is_parked_window_tag) {
                        self.parked_windows.insert(w.id);
                        parked_to_open.push(w);
                    } else {
                        open_candidates.push(w);
                    }
                }
                for w in parked_to_open {
                    out.extend(self.open_parked_window(w, gw));
                }
                let initial = tmux_windows::initial(open_candidates, &self.hidden, &mut self.affinities, self.prefs.open_in, self.prefs.limit);
                if let Some((t, x)) = initial.notify {
                    out.push(Action::Notify(t, x));
                    out.push(Action::Attached { too_many: !initial.hide.is_empty(), hidden: initial.hide.is_empty() });
                }
                self.initial_pending = initial.open.len();
                self.opening_initial = !initial.open.is_empty();
                if initial.open.is_empty() {
                    gw.accept_notifications();
                    self.initial_windows_opened(gw, &mut out);
                }
                // Too many: they are saved hidden, so the next attach says so.
                if !initial.hide.is_empty() {
                    self.hidden.extend(initial.hide.iter().copied());
                    if let Some((s, _)) = &self.session {
                        gw.send(&crate::tmux_persist::hidden_command(*s, &self.hidden), None, Flags::default());
                    }
                }
                for w in initial.open {
                    out.extend(self.open_window(w, true, false, gw));
                }
            }
            Req::DisplayOne(window) => {
                if let Some(w) = tmux_windows::parse_windows(text, self.v(), self.tab_bug).into_iter().next() {
                    self.note_current_from_display(&w);
                    if w.parked_tag.as_deref().is_some_and(crate::tmux_persist::is_parked_window_tag) {
                        self.parked_windows.insert(w.id);
                        let wid = w.id;
                        let layout = w.layout.clone();
                        out.extend(self.open_parked_window(w, gw));
                        // Stop awaiting after registering parked pane captures so dropped tokens stay
                        // alive, then learn the layout (iTerm2 d0c4c39b6).
                        self.dropped.stopped_awaiting(window);
                        self.note_layout_format(wid, &layout, gw);
                        self.refresh_workgroups(gw);
                        return Some(out);
                    } else if !self.windows.contains_key(&w.id) && !self.openers.values().any(|o| o.window.id == w.id) {
                        let anonymous = !self.intentional.remove(&w.id);
                        out.extend(self.open_window(w, false, anonymous, gw));
                    }
                }
                // The opener, if any, has registered its panes, so they keep being scanned.
                self.dropped.stopped_awaiting(window);
            }
            Req::Capture { opener, pane, part } => {
                let Some(o) = self.openers.get_mut(&opener) else { return Some(out) };
                if part != Part::Other {
                    let c = o.captured.entry(pane).or_default();
                    if ok {
                        match part {
                            Part::Primary => c.primary = data.to_vec(),
                            Part::Alt => c.alt = data.to_vec(),
                            Part::State => c.state = text.to_string(),
                            Part::Pending => c.pending = tmux_state::pending_bytes(data),
                            Part::UserVars => c.user_vars = text.to_string(),
                            Part::Other => {}
                        }
                    }
                }
                o.waiting = o.waiting.saturating_sub(1);
                if o.waiting == 0 {
                    let o = self.openers.remove(&opener).expect("opener");
                    let initial = o.initial && o.update.is_none() && !o.unpause;
                    let action = self.finish_opener(o, gw);
                    if let Action::Open { window, .. } = &action {
                        let w = window.id;
                        self.watch_window(w, gw);
                        // It opens unzoomed: the layout, asked for again, zooms it as when
                        // another client does.
                        if self.keeps_zoom(window) {
                            self.refresh_window(w, gw);
                        }
                    }
                    let focus = match &action {
                        Action::Relayout { window, added, .. } => self.focus_after.get(window).filter(|p| added.iter().any(|a| a.pane == **p)).map(|p| (*window, *p)),
                        Action::Open { window, panes, .. } => self.focus_after.get(&window.id).filter(|p| panes.iter().any(|a| a.pane == **p)).map(|p| (window.id, *p)),
                        _ => None,
                    };
                    out.push(action);
                    if let Some((window, pane)) = focus {
                        self.focus_after.remove(&window);
                        out.push(Action::SelectPane(window, pane));
                    }
                    if initial {
                        self.initial_window_done(gw, &mut out);
                    }
                }
            }
            Req::NewFloatingPane => {
                let pane = ok.then(|| text.trim().strip_prefix('%').and_then(|s| s.parse::<u32>().ok())).flatten();
                out.push(Action::NewFloatingPaneReply { tag, pane });
            }
            Req::WgShow => {
                self.wg_pending_show = Some(if ok { text.to_string() } else { String::new() });
                if let Some(act) = self.finish_wg_refresh(gw) {
                    out.push(act);
                }
            }
            Req::WgPanes => {
                self.wg_pending_panes = Some(if ok { text.to_string() } else { String::new() });
                if let Some(act) = self.finish_wg_refresh(gw) {
                    out.push(act);
                }
            }
            Req::WgWindows => {
                self.wg_pending_windows = Some(if ok { text.to_string() } else { String::new() });
                if let Some(act) = self.finish_wg_refresh(gw) {
                    out.push(act);
                }
            }
            Req::WgRemovePanes(id) => {
                if let Some(r) = self.wg_removals.get_mut(&id) {
                    if ok {
                        r.member_panes = crate::tmux_persist::wg_member_pane_ids(
                            text,
                            &r.instance_id,
                            r.leader_pane_id,
                        );
                    } else {
                        crate::rlog!(
                            "tmux workgroup {}: failed to list member panes before ending",
                            crate::dlog::name(&r.instance_id)
                        );
                    }
                    r.panes_done = true;
                }
                self.try_finish_wg_removal(id, gw);
            }
            Req::WgLeaderWindow { id, retried } => {
                let retry_query = if let Some(r) = self.wg_removals.get_mut(&id) {
                    if ok {
                        if let Some(lp) = r.leader_pane_id {
                            r.leader_commands = crate::tmux_persist::wg_bring_out_parked_leader(
                                text,
                                lp,
                                r.session_id,
                            );
                        }
                        r.leader_window_done = true;
                        None
                    } else if !retried {
                        crate::rlog!(
                            "tmux workgroup {}: leader window query failed, retrying once",
                            crate::dlog::name(&r.instance_id)
                        );
                        Some(crate::tmux_persist::wg_leader_window_query(r.session_id))
                    } else {
                        crate::rlog!(
                            "tmux workgroup {}: leader window query failed after retry",
                            crate::dlog::name(&r.instance_id)
                        );
                        r.leader_window_done = true;
                        None
                    }
                } else {
                    None
                };
                if let Some(cmd) = retry_query {
                    let t = self.tag(Req::WgLeaderWindow { id, retried: true });
                    gw.send(&cmd, Some(t), Flags { tolerate: true, ..Default::default() });
                } else {
                    self.try_finish_wg_removal(id, gw);
                }
            }
            Req::WgPaneExists(pane) => {
                let exists = ok && text.trim().starts_with(&format!("%{pane}"));
                out.push(Action::PaneExists { pane, exists });
            }
            Req::WgMemberCreated { instance_id, config_id, tag } => {
                if ok && let Some(pane) = text.trim().strip_prefix('%').and_then(|s| s.parse::<u32>().ok()) {
                    if let Some(tag) = tag {
                        let tolerate = Flags { tolerate: true, ..Default::default() };
                        let list = crate::tmux_persist::wg_tag_pane_commands(pane, &tag)
                            .into_iter()
                            .map(|c| (c, None, tolerate))
                            .collect();
                        gw.send_list(list, false);
                    }
                    out.push(Action::WorkgroupMemberPaneCreated { instance_id, config_id, pane });
                }
            }
        }
        Some(out)
    }

    /// One of the attach's windows opened, or closed before it could.
    fn initial_window_done(&mut self, gw: &mut Gateway, out: &mut Vec<Action>) {
        if self.initial_pending > 0 {
            self.initial_pending -= 1;
            if self.initial_pending == 0 {
                self.initial_windows_opened(gw, out);
            }
        }
    }

    /// The attach's windows are open. Each tab was selected as it opened, so tmux's current one
    /// is selected now (unless it is hidden or gone).
    fn initial_windows_opened(&mut self, gw: &mut Gateway, out: &mut Vec<Action>) {
        self.opening_initial = false;
        self.initial_opened = true;
        if let Some(w) = self.current_window_at_attach.take() {
            // Tabs were selected as they opened: this is the window tmux has.
            self.selected_window = Some(w);
            if self.windows.contains_key(&w) {
                out.push(Action::SelectTabQuietly(w));
            }
        }
        out.push(Action::InitialWindowsOpened);
        self.start_workgroup_attacher(gw);
    }

    /// Sends the capture list for `panes` of `window` under `opener`; its last command is
    /// `initial`.
    fn capture(&mut self, opener: u64, window: u32, panes: &[u32], initial: bool, zoomed: bool, gw: &mut Gateway) -> usize {
        let format = tmux_state::format();
        let mut list = Vec::new();
        for &p in panes {
            self.dropped.will_open(p);
            let cmds = tmux_windows::capture_list(p, self.prefs.max_history, self.version, self.pause_mode, &format);
            let parts = [Part::Primary, Part::Alt, Part::State, Part::Pending, Part::Other];
            for (i, cmd) in cmds.into_iter().enumerate() {
                let part = if cmd.ends_with("@uservars") { Part::UserVars } else { parts[i.min(4)] };
                let t = self.tag(Req::Capture { opener, pane: p, part });
                list.push((cmd, Some(t), Flags { tolerate: true, wants_data: true, ..Default::default() }));
            }
        }
        if zoomed {
            let t = self.tag(Req::Capture { opener, pane: u32::MAX, part: Part::Other });
            list.push((format!("resize-pane -Z -t @{window}"), Some(t), Flags { tolerate: true, ..Default::default() }));
        }
        let n = list.len();
        gw.send_list(list, initial);
        n
    }

    fn open_window(&mut self, window: Window, initial: bool, anonymous: bool, gw: &mut Gateway) -> Vec<Action> {
        self.note_layout_format(window.id, &window.layout, gw);
        let Some(parsed) = tmux_layout::parse_full(&window.layout) else {
            return vec![Action::Abort(format!("Error parsing layout {}", window.layout))];
        };
        if let Some(b) = &window.border_status {
            self.border.insert(window.id, b.clone());
        }
        self.raw.insert(window.id, parsed.root.clone());
        let node = self.adjusted(window.id, parsed.root);
        let floats = parsed.floats;
        let visible_floats = window.visible_layout.as_deref().filter(|v| !v.is_empty()).and_then(tmux_layout::parse_full).map(|p| p.floats);
        let panes = tmux_layout::all_panes_of(&node, &floats);
        let id = self.next_opener;
        self.next_opener += 1;
        // tmux 2.1 could not say which pane was zoomed, so the window is unzoomed; later ones
        // name it in the visible layout and the zoom is kept (see `keeps_zoom`).
        let unzoom = window.zoomed() && !self.keeps_zoom(&window);
        let waiting = self.capture(id, window.id, &panes, initial, unzoom, gw);
        self.openers.insert(id, Opener { window, node, floats, visible_floats, panes, waiting, captured: HashMap::new(), initial, anonymous, unpause: false, parked: false, update: None });
        Vec::new()
    }

    fn open_parked_window(&mut self, window: Window, gw: &mut Gateway) -> Vec<Action> {
        let Some(parsed) = tmux_layout::parse_full(&window.layout) else {
            return Vec::new();
        };
        if let Some(b) = &window.border_status {
            self.border.insert(window.id, b.clone());
        }
        let node = self.adjusted(window.id, parsed.root);
        let floats = parsed.floats;
        let all = tmux_layout::all_panes_of(&node, &floats);
        let sizes = tmux_layout::all_sizes_of(&node, &floats);
        let mut already_open: std::collections::HashSet<u32> = self.windows.values().flatten().copied().collect();
        already_open.extend(self.parked_window_panes.values().flatten().copied());
        already_open.extend(self.openers.values().flat_map(|o| o.panes.iter().copied()));
        let to_open: Vec<u32> = all.iter().copied().filter(|p| !already_open.contains(p)).collect();
        self.parked_window_panes.insert(window.id, all.clone());
        if to_open.is_empty() {
            let pane_windows = all.into_iter().map(|p| (p, window.id)).collect();
            return vec![Action::RelayoutParked { window: window.id, pane_windows, sizes }];
        }
        for &p in &to_open {
            self.opening_buried_user_vars.entry(p).or_default();
        }
        let id = self.next_opener;
        self.next_opener += 1;
        let waiting = self.capture(id, window.id, &to_open, false, false, gw);
        self.openers.insert(id, Opener {
            window,
            node,
            floats,
            visible_floats: None,
            panes: to_open,
            waiting,
            captured: HashMap::new(),
            initial: false,
            anonymous: false,
            unpause: false,
            parked: true,
            update: None,
        });
        Vec::new()
    }

    /// A zoomed window stays zoomed when it opens: tmux names the zoomed pane in the visible
    /// layout, and 3.3 is the oldest version where keeping the zoom was tested to work (tmux 2.8
    /// left a zoomed pane with stale content until its program redrew).
    fn keeps_zoom(&self, window: &Window) -> bool {
        window.zoomed() && window.visible_layout.as_deref().is_some_and(|v| !v.is_empty()) && self.v() >= 3.3
    }

    /// The window's layout asked for again, answered as a `%layout-change` would be.
    pub fn refresh_window(&mut self, window: u32, gw: &mut Gateway) {
        let t = self.tag(Req::Relist);
        self.outstanding += 1;
        gw.send(&crate::tmux_sizes::short_display(self.v(), window), Some(t), Flags { tolerate: true, ..Default::default() });
    }

    /// The zoomed pane in tmux's visible layout, with its size. None when tmux sent no visible
    /// layout (before 2.2, or empty from 3.8) or it does not show which pane is zoomed.
    fn zoom_of(&self, window: u32, visible: Option<&str>) -> Option<(u32, u32, u32)> {
        let parsed = tmux_layout::parse_full(visible?)?;
        let node = self.adjusted(window, parsed.root);
        tmux_layout::zoomed_leaf(&node, &parsed.floats)
    }

    fn adjusted(&self, window: u32, node: Node) -> Node {
        let b = self.border.get(&window).map(String::as_str);
        let h = match &node {
            Node::Split { h, .. } | Node::Leaf { h, .. } => *h,
        };
        tmux_layout::border_status(node, b == Some("top"), b == Some("bottom"), h)
    }

    fn finish_opener(&mut self, mut o: Opener, gw: &mut Gateway) -> Action {
        let mut changed: Vec<(u32, BTreeMap<String, String>)> = Vec::new();
        let sizes: HashMap<u32, (u32, u32)> = tmux_layout::all_sizes_of(&o.node, &o.floats).into_iter().map(|(p, w, h)| (p, (w, h))).collect();
        let tab_bug = self.tab_bug;
        let version = self.v();
        // A window that stays zoomed: an open one that tmux said is, or one opening zoomed.
        let keep = match &o.update {
            Some((_, _, zoomed, _)) => *zoomed == Some(true),
            None => self.keeps_zoom(&o.window) || (o.parked && o.window.zoomed()),
        };
        let panes: Vec<PaneOpen> = o
            .panes
            .iter()
            .map(|&p| {
                let c = o.captured.remove(&p).unwrap_or_default();
                let (w, h) = sizes.get(&p).copied().unwrap_or((80, 24));
                let state = tmux_state::parse(&c.state, p, tab_bug);
                let mut user_vars = crate::tmux_persist::parse_user_vars(&c.user_vars);
                // What the shell set while the pane opened is newer than what was fetched. It is
                // saved to tmux and runs once the screen is restored. Live writes to a buried pane
                // while it opens win over earlier dropped output (iTerm2 d0c4c39b6).
                let live_vars = self.opening_buried_user_vars.remove(&p).unwrap_or_default();
                let kept = self.dropped.take_except_user_vars(p, &live_vars);
                let before = user_vars.clone();
                for (name, value) in kept.user_vars {
                    match value {
                        Some(v) => {
                            user_vars.insert(name, v);
                        }
                        None => {
                            user_vars.remove(&name);
                        }
                    }
                }
                for (name, value) in live_vars {
                    match value {
                        Some(v) => {
                            user_vars.insert(name, v);
                        }
                        None => {
                            user_vars.remove(&name);
                        }
                    }
                }
                if user_vars != before {
                    changed.push((p, user_vars.clone()));
                }
                self.user_vars.insert(p, user_vars.clone());
                let captured = state.size().filter(|&s| s != (w, h));
                let scrolled = state.scrolled(version);
                PaneOpen { pane: p, w, h, captured, keep_captured: captured.is_some() && keep, scrolled, restore: tmux_state::restore_bytes(&state, &c.primary, &c.alt, h as usize), pending: c.pending, user_vars, active: state.active(), deferred: kept.bytes }
            })
            .collect();
        self.dropped.finished(&o.panes);
        for (p, vars) in changed {
            if self.v() >= 3.1 {
                gw.send(&crate::tmux_persist::user_vars_command(p, &crate::tmux_persist::user_vars_value(&vars)), None, Flags { tolerate: true, ..Default::default() });
            }
        }
        let all = tmux_layout::all_panes_of(&o.node, &o.floats);
        if o.unpause {
            return Action::Unpaused(panes);
        }
        if o.parked {
            self.nodes.insert(o.window.id, o.node);
            return Action::OpenParked { window: o.window.id, panes };
        }
        self.nodes.insert(o.window.id, o.node.clone());
        self.window_floats.insert(o.window.id, o.floats.clone());
        match o.update {
            // The window's pane list changed when the layout came.
            Some((removed, kept, zoomed, zoom)) => {
                let _ = all;
                Action::Relayout { window: o.window.id, node: o.node, floats: o.floats, visible_floats: o.visible_floats, added: panes, removed, kept, zoomed, zoom }
            }
            None => {
                let open: Vec<u32> = self.windows.keys().copied().collect();
                let place = tmux_windows::place(o.window.id, &self.affinities, &open, self.prefs.prevent_tab, o.initial, o.anonymous, self.prefs.open_in, self.prefs.anonymous_location);
                self.windows.insert(o.window.id, all);
                // A window tmux made on its own opens behind the selected tab unless tmux made it
                // the session's current one, so `new-window -d` does not take focus.
                let background = !o.initial && o.anonymous && self.tmux_current != Some(o.window.id);
                Action::Open { window: o.window, node: o.node, floats: o.floats, visible_floats: o.visible_floats, panes, place, background, initial: o.initial }
            }
        }
    }

    /// A notification the gateway passed on.
    #[allow(clippy::collapsible_match)] // the arm names the case and carries the rationale; a match guard would fold both into the pattern line
    pub fn note(&mut self, note: Note, gw: &mut Gateway) -> Vec<Action> {
        match note {
            Note::Pause(pane) => {
                if self.window_of(pane).is_none() || !self.paused.insert(pane) {
                    return Vec::new();
                }
                if let Some(m) = &mut self.monitor {
                    m.reset(pane);
                }
                self.warnings.entry(pane).or_default().reset();
                if self.prefs.unpause_automatically {
                    self.auto_unpause.push((pane, self.clock + 1.0));
                    return Vec::new();
                }
                return vec![Action::Paused { pane, by_tmux: true }];
            }
            Note::ExtendedOutput { pane, latency_ms, data } => {
                if let Some(m) = &mut self.monitor {
                    m.set_latency(pane, latency_ms as f64 / 1000.0, self.clock);
                }
                // A pane still opening has no screen yet: what only Termurion keeps is read from
                // its output (free when nothing is opening).
                self.dropped.dropped(pane, &data);
                if self.has_open_pane(pane) {
                    if data.contains(&b'\n') {
                        self.pane_event(pane, PaneEvent::LineFeed, gw);
                    }
                    return vec![Action::Output(pane, data)];
                }
            }
            Note::Output { pane, data } => {
                self.dropped.dropped(pane, &data);
                if self.has_open_pane(pane) {
                    if data.contains(&b'\n') {
                        self.pane_event(pane, PaneEvent::LineFeed, gw);
                    }
                    return vec![Action::Output(pane, data)];
                }
            }
            Note::PasteBufferChanged(name) => return vec![Action::PasteBuffer(name)],
            Note::ClientSessionChanged(_) => self.list_clients(gw),
            Note::ClientDetached(name) => {
                if !name.is_empty() && self.it2_client_record.is_some() {
                    gw.send(&Self::command_withdrawing_it2_client(&name), None, Flags { tolerate: true, ..Default::default() });
                }
                if let Some(t) = self.tracker.as_mut() {
                    t.detached(&name);
                }
            }
            Note::SubscriptionChanged { name, args, value } => {
                let Some(key) = self.subscriptions.get(&name).copied() else { return Vec::new() };
                if key == Key::WorkgroupTag {
                    self.refresh_workgroups(gw);
                    return Vec::new();
                }
                if key == Key::PaneBorderLines {
                    let window = args.get(2).and_then(|s| s.strip_prefix('@')).and_then(|s| s.parse::<u32>().ok());
                    let pane = args.get(4).and_then(|s| s.strip_prefix('%')).and_then(|s| s.parse::<u32>().ok());
                    if let (Some(window), Some(pane)) = (window, pane) {
                        let borderless = value == "none";
                        if borderless != self.borderless_panes.contains(&pane) {
                            if borderless {
                                self.borderless_panes.insert(pane);
                            } else {
                                self.borderless_panes.remove(&pane);
                            }
                            return vec![Action::PaneBorderChanged { window, pane, borderless }];
                        }
                    }
                    return Vec::new();
                }
                self.status_not_ready(key, &value);
                if let Some(v) = self.monitors.get_mut(&key).and_then(|m| m.changed(&value)) {
                    return self.monitor_value(key, v).into_iter().collect();
                }
            }
            Note::LayoutChange { window, layout, zoomed, visible } => return self.layout_changed(window, &layout, zoomed, visible.as_deref(), true, gw),
            Note::WindowAdd(window) => {
                self.windows_changed();
                // A window that left the session and came back with its id (move-window,
                // link-window) is not a closed one.
                self.closed.remove(&window);
                if !self.windows.contains_key(&window) && !self.hidden.contains(&window) {
                    self.dropped.awaiting_layout(window);
                    let t = self.tag(Req::DisplayOne(window));
                    let format = tmux_windows::detailed_format(self.v());
                    gw.send(&format!("display -p -F {format} -t @{window}"), Some(t), Flags { tolerate: true, ..Default::default() });
                }
            }
            // psmux says %window-close when one pane of a window dies and the window stays: ask
            // before closing the tab (a window that is gone for good is not in the list).
            Note::WindowClose(window) if self.psmux && self.windows.contains_key(&window) => {
                let t = self.tag(Req::StillThere(window));
                gw.send("list-windows -F \"#{window_id}\"", Some(t), Flags { tolerate: true, ..Default::default() });
            }
            Note::WindowClose(window) => return self.window_closed(window, gw),
            Note::WindowRenamed { window, name } => {
                self.windows_changed();
                if self.windows.contains_key(&window) {
                    return vec![Action::Rename(window, name)];
                }
            }
            Note::SessionChanged { session, name } => return self.session_changed(session, &name, gw),
            Note::SessionsChanged => {
                if self.sessions_due.is_none() {
                    self.sessions_due = Some(self.clock + 1.5);
                }
            }
            Note::SessionRenamed { session, name } => {
                if let Some((s, n)) = &mut self.session
                    && *s == session {
                        *n = name;
                    }
            }
            Note::WindowPaneChanged { window, pane } => {
                // tmux says the new pane is active before it sends the layout that holds it (and
                // the pane is captured after that), so the app has no pane to focus yet: the choice
                // waits until the pane opens (`focus_after`).
                let pending = self.openers.values().any(|o| o.window.id == window && o.panes.contains(&pane));
                if !pending && self.windows.get(&window).is_some_and(|ps| ps.contains(&pane)) {
                    self.focus_after.remove(&window);
                    return vec![Action::SelectPane(window, pane)];
                }
                if self.windows.contains_key(&window) || pending {
                    self.focus_after.insert(window, pane);
                }
            }
            Note::SessionWindowChanged { session, window } => {
                if self.session.as_ref().is_some_and(|(s, _)| *s == session) {
                    // tmux's own word on its current window, before anything can ignore it. When it
                    // makes a window without -d this comes just before %window-add.
                    self.tmux_current = Some(window);
                    if self.opening_initial {
                        self.current_window_at_attach = Some(window);
                    }
                    if self.reordering > 0 {
                        return Vec::new();
                    }
                    // The echo of a select we sent: the UI has moved on since, so it is not acted on.
                    if self.ignore_window_changes > 0 {
                        self.ignore_window_changes -= 1;
                        return Vec::new();
                    }
                    self.selected_window = Some(window);
                    if self.windows.contains_key(&window) {
                        return vec![Action::SelectWindow(window)];
                    }
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// `notified`: it came as `%layout-change`, not from a list we asked for.
    fn layout_changed(&mut self, window: u32, layout: &str, zoomed: Option<bool>, visible: Option<&str>, notified: bool, gw: &mut Gateway) -> Vec<Action> {
        self.note_layout_format(window, layout, gw);
        if self.parked_windows.contains(&window) && !self.windows.contains_key(&window) {
            let Some(parsed) = tmux_layout::parse_full(layout) else {
                return Vec::new();
            };
            let node = self.adjusted(window, parsed.root);
            let floats = parsed.floats;
            let now = tmux_layout::all_panes_of(&node, &floats);
            let sizes = tmux_layout::all_sizes_of(&node, &floats);
            let mut open_set: std::collections::HashSet<u32> = self.windows.values().flatten().copied().collect();
            open_set.extend(self.parked_window_panes.values().flatten().copied());
            open_set.extend(self.openers.values().flat_map(|o| o.panes.iter().copied()));
            let to_open: Vec<u32> = now.iter().copied().filter(|p| !open_set.contains(p)).collect();
            self.parked_window_panes.insert(window, now.clone());
            self.nodes.insert(window, node);
            let pane_windows = now.into_iter().map(|p| (p, window)).collect();
            let out = vec![Action::RelayoutParked { window, pane_windows, sizes }];
            if !to_open.is_empty() {
                for &p in &to_open {
                    self.opening_buried_user_vars.entry(p).or_default();
                }
                let id = self.next_opener;
                self.next_opener += 1;
                let waiting = self.capture(id, window, &to_open, false, false, gw);
                let w = Window { id: window, layout: layout.to_string(), ..Default::default() };
                self.openers.insert(id, Opener {
                    window: w,
                    node: self.nodes[&window].clone(),
                    floats,
                    visible_floats: None,
                    panes: to_open,
                    waiting,
                    captured: HashMap::new(),
                    initial: false,
                    anonymous: false,
                    unpause: false,
                    parked: true,
                    update: None,
                });
            }
            return out;
        }
        let Some(old) = self.windows.get(&window).cloned() else {
            return Vec::new();
        };
        // Whenever tmux resizes a zoomed window, even to its own size, it unzooms it, says so, and
        // zooms it again. Fitting to the transient layout would ask for a size that suits the
        // unzoomed panes, and the zoomed one would ask for another, for ever. So ask for the
        // layout: by the time tmux answers, a transient unzoom is zoomed again.
        if notified && zoomed == Some(false) && self.zoomed.contains(&window) {
            self.refresh_window(window, gw);
            return Vec::new();
        }
        let Some(parsed) = tmux_layout::parse_full(layout) else {
            return vec![Action::Abort(format!("Error parsing layout {layout}"))];
        };
        match zoomed {
            Some(true) => self.zoomed.insert(window),
            Some(false) => self.zoomed.remove(&window),
            None => false,
        };
        self.raw.insert(window, parsed.root.clone());
        let node = self.adjusted(window, parsed.root);
        let floats = parsed.floats;
        let visible_floats = visible.filter(|v| !v.is_empty()).and_then(tmux_layout::parse_full).map(|p| p.floats);
        let now = tmux_layout::all_panes_of(&node, &floats);
        // `old` holds panes an earlier change is still capturing, so they are not added twice.
        let added: Vec<u32> = now.iter().copied().filter(|p| !old.contains(p)).collect();
        let removed: Vec<u32> = old.iter().copied().filter(|p| !now.contains(p)).collect();
        let kept: Vec<u32> = now.iter().copied().filter(|p| old.contains(p)).collect();
        for p in &removed {
            self.unwatch_pane(*p, gw);
        }
        self.windows.insert(window, now.clone());
        self.nodes.insert(window, node.clone());
        self.window_floats.insert(window, floats.clone());
        // The tab may not know tmux's active pane yet (right after attaching to a zoomed window):
        // follow tmux, to a float it has active in front of the zoomed pane, else to that pane.
        // It already has the pane selected.
        let zoom = if zoomed == Some(true) { self.zoom_of(window, visible) } else { None };
        let in_front = visible_floats.as_deref().and_then(|v| v.iter().find(|f| f.active)).map(|f| f.pane);
        let mut out = Vec::new();
        if let Some(p) = zoom.map(|(p, ..)| in_front.unwrap_or(p)).filter(|p| now.contains(p) && !added.contains(p)) {
            out.push(Action::SelectPane(window, p));
        }
        if added.is_empty() {
            out.push(Action::Relayout { window, node, floats, visible_floats, added: Vec::new(), removed, kept, zoomed, zoom });
            return out;
        }
        let id = self.next_opener;
        self.next_opener += 1;
        let waiting = self.capture(id, window, &added, false, false, gw);
        let w = Window { id: window, layout: layout.to_string(), ..Default::default() };
        self.openers.insert(id, Opener { window: w, node, floats, visible_floats, panes: added, waiting, captured: HashMap::new(), initial: false, anonymous: false, unpause: false, parked: false, update: Some((removed, kept, zoomed, zoom)) });
        out
    }
}

impl Controller {
    /// tmux's window is gone: its tab closes (or its open was still waiting).
    fn window_closed(&mut self, window: u32, gw: &mut Gateway) -> Vec<Action> {
        self.windows_changed();
        let was_initial = self.openers.values().any(|o| o.window.id == window && o.initial && o.update.is_none() && !o.unpause);
        self.drop_openers_of(window);
        // Its title and group are forgotten, and a tab still going away must not save them back.
        self.per_tab.remove(&window);
        self.closed.insert(window);
        self.tab_groups.remove(&window);
        self.tab_group_parents = crate::tmux_persist::prune_parents(&self.tab_group_parents, &self.tab_groups);
        self.zoomed.remove(&window);
        self.raw.remove(&window);
        self.window_floats.remove(&window);
        self.parked_windows.remove(&window);
        self.parked_window_panes.remove(&window);
        self.unwatch_window(window, gw);
        if self.windows.remove(&window).is_some() {
            return vec![Action::Close(window)];
        }
        // Never opened (or never will): no tab to close, but the app may be waiting.
        let mut out = vec![Action::Abandoned(window)];
        if was_initial {
            self.initial_window_done(gw, &mut out);
        }
        out
    }

    /// A display reply's `window_active`, trusted only when it describes our session (a window
    /// can be linked into several).
    fn note_current_from_display(&mut self, w: &Window) {
        if self.session.as_ref().is_none_or(|(_, n)| *n != w.session) {
            return;
        }
        if w.active {
            self.tmux_current = Some(w.id);
        } else if self.tmux_current == Some(w.id) {
            // tmux has since moved on to a window we have not heard about yet.
            self.tmux_current = None;
        }
    }

    /// Whether tmux is expected to end control mode soon: a detach went out, or a window kill went
    /// out and no hidden window keeps the session alive. A buried gateway comes back then, so the
    /// app must not quit for having no windows in the meantime.
    pub fn exit_expected(&self, gw: &Gateway) -> bool {
        gw.detach_sent() || (self.killed_window && self.hidden.is_empty() && self.buried.values().all(Vec::is_empty))
    }

    /// The openers waiting on `window` end, and its panes are no longer being opened.
    fn drop_openers_of(&mut self, window: u32) {
        let gone: Vec<u64> = self.openers.iter().filter(|(_, o)| o.window.id == window).map(|(k, _)| *k).collect();
        for k in gone {
            if let Some(o) = self.openers.remove(&k) {
                for p in &o.panes {
                    self.opening_buried_user_vars.remove(p);
                }
                self.dropped.finished(&o.panes);
            }
        }
    }

    /// A monitor's new value: an action, or (the clipboard options) a level kept here.
    fn monitor_value(&mut self, key: Key, value: String) -> Option<Action> {
        match key {
            Key::Pane(pane, what) => Some(Action::PaneInfo { pane, what, value }),
            Key::Window(w) => Some(Action::WindowTitle(w, value)),
            Key::Clipboard(true) => {
                self.clip_get = crate::tmux_clients::get_level(&value);
                None
            }
            Key::Clipboard(false) => {
                self.clip_set = crate::tmux_clients::set_level(&value);
                None
            }
            Key::Status(window, side) => Some(Action::StatusLine { window, side, value: crate::tmux_monitor::sanitize_status(&value) }),
            Key::PaneBorderLines | Key::WorkgroupTag => None,
        }
    }
}

/// A new GUID for `@iterm2_id`.
fn new_guid() -> String {
    uuid::Uuid::new_v4().to_string().to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tmux_gateway::Event;

    struct Rig {
        gw: Gateway,
        ctl: Controller,
        n: u32,
    }

    impl Rig {
        /// tmux 3.1: capture-pane -N and user vars, no pause mode.
        fn new() -> Rig {
            Rig::with_version(3.1)
        }

        fn with_version(v: f64) -> Rig {
            let mut gw = Gateway::new("\r");
            for l in ["%begin 1 1 0", "%end 1 1 0"] {
                gw.line(l.as_bytes());
            }
            let mut ctl = Controller::new(100);
            ctl.version_known(Some(v), false, false, &mut gw);
            let mut r = Rig { gw, ctl, n: 10 };
            if v >= 3.2 {
                // pause mode's refresh-client -fpause-after goes first.
                r.answer(Some(""));
            }
            // refresh-client -f new-layouts is tolerated on every server.
            r.answer(Some(""));
            r.sent();
            r
        }

        /// Feeds tmux lines; replies go to the controller, notes too.
        fn lines(&mut self, lines: &[&str]) -> Vec<Action> {
            let mut out = Vec::new();
            for l in lines {
                for e in self.gw.line(l.as_bytes()) {
                    match e {
                        Event::Reply { tag, ok, text, data } => out.extend(self.ctl.reply(tag, ok, &text, &data, &mut self.gw).unwrap_or_default()),
                        Event::Note(n) => out.extend(self.ctl.note(n, &mut self.gw)),
                        _ => {}
                    }
                }
            }
            out
        }

        /// Answers the next command with `reply` (None: an error).
        fn answer(&mut self, reply: Option<&str>) -> Vec<Action> {
            self.n += 1;
            let n = self.n;
            let mut ls = vec![format!("%begin {n} {n} 1")];
            if let Some(r) = reply {
                ls.extend(r.split('\n').map(String::from));
            }
            ls.push(format!("%{} {n} {n} 1", if reply.is_some() { "end" } else { "error" }));
            let refs: Vec<&str> = ls.iter().map(String::as_str).collect();
            self.lines(&refs)
        }

        fn sent(&mut self) -> String {
            String::from_utf8(self.gw.take_writes()).unwrap()
        }
    }

    const ONE_PANE: &str = "main\t@0\tbash\t80\t24\tb25d,80x24,0,0,0\t*\t1\tb25d,80x24,0,0,0\toff";

    /// Session changed, size and the attach list answered, one window with one pane listed.
    fn attached() -> Rig {
        let mut r = Rig::new();
        let a = r.lines(&["%session-changed $0 main"]);
        assert_eq!(a, vec![Action::CloseAll]);
        assert_eq!(r.sent(), "refresh-client -f new-layouts\rshow -v -q -t $0 @iterm2_size\r");
        r.answer(Some(""));
        let list = r.sent();
        assert!(list.starts_with("show -v -q -t $0 @iterm2_id; refresh-client -C 80,24; "), "{list}");
        for _ in 0..13 {
            assert!(r.answer(Some("")).is_empty());
        }
        assert!(r.answer(Some(ONE_PANE)).is_empty(), "captures come first");
        r
    }

    #[test]
    fn early_output_is_not_doubled() {
        let mut r = attached();
        let caps = r.sent();
        assert!(caps.starts_with("set -t $0 @iterm2_id \""), "an empty @iterm2_id gets one: {caps}");
        assert!(caps.contains("\rcapture-pane -peqJN -t \"%0\" -S -1000; capture-pane -peqJN -a -t \"%0\""), "{caps}");
        assert!(r.answer(Some("")).is_empty(), "the set command's reply");
        assert!(r.lines(&["%output %0 early"]).is_empty(), "dropped until the capture list is answered");
        r.answer(Some("line1\nline2"));
        r.answer(Some(""));
        r.answer(Some("pane_id=%0\tcursor_x=5\tcursor_y=1"));
        r.answer(Some("early"));
        let a = r.answer(Some(""));
        let [Action::Open { window, panes, place, .. }, Action::SelectTabQuietly(0), Action::InitialWindowsOpened] = &a[..] else { panic!("{a:?}") };
        assert_eq!((window.id, place), (0, &Place::NewWindow));
        assert_eq!(panes[0].pending, b"early", "once, from the capture");
        assert_eq!((panes[0].w, panes[0].h), (80, 24));
        assert!(panes[0].restore.starts_with(b"line1\r\nline2"));
        assert_eq!(r.lines(&["%output %0 late"]), vec![Action::Output(0, b"late".to_vec())]);
        assert!(r.lines(&["%output %9 other"]).is_empty(), "a pane Termurion does not show");
    }

    fn opened() -> Rig {
        let mut r = attached();
        r.sent();
        for _ in 0..6 {
            r.answer(Some(""));
        }
        r
    }

    #[test]
    fn layout_changes_add_and_remove_panes() {
        let mut r = opened();
        let a = r.lines(&["%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} *"]);
        assert!(a.is_empty(), "the new pane is captured first");
        assert!(r.sent().starts_with("capture-pane -peqJN -t \"%1\""));
        for _ in 0..4 {
            r.answer(Some(""));
        }
        let a = r.answer(Some(""));
        let [Action::Relayout { window: 0, added, removed, kept, .. }] = &a[..] else { panic!("{a:?}") };
        assert_eq!((added.iter().map(|p| p.pane).collect::<Vec<_>>(), removed.clone()), (vec![1], vec![]));
        assert_eq!(kept, &vec![0], "the tab is found through a pane it already has");
        assert_eq!(r.ctl.windows[&0], vec![0, 1]);
        // Pane 0 goes and pane 2 comes in one change.
        r.lines(&["%layout-change @0 aaaa,80x24,0,0{40x24,0,0,2,39x24,41,0,1} x *"]);
        for _ in 0..4 {
            r.answer(Some(""));
        }
        let a = r.answer(Some(""));
        let [Action::Relayout { added, removed, .. }] = &a[..] else { panic!("{a:?}") };
        assert_eq!((added[0].pane, removed.clone()), (2, vec![0]));
        // A change with no new pane acts at once.
        let a = r.lines(&["%layout-change @0 aaaa,80x24,0,0,1 x *"]);
        assert!(matches!(&a[..], [Action::Relayout { removed, added, .. }] if *removed == vec![2] && added.is_empty()));
        assert_eq!(r.lines(&["%window-renamed @0 vi"]), vec![Action::Rename(0, "vi".into())]);
        assert_eq!(r.lines(&["%window-close @0"]), vec![Action::Close(0)]);
        assert!(r.ctl.windows.is_empty());
    }

    /// Item (h), the attach: each pane says whether tmux has it active, so the window opens on it.
    #[test]
    fn an_opened_pane_says_whether_tmux_has_it_active() {
        let mut r = opened();
        r.lines(&["%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} *"]);
        r.answer(Some(""));
        r.answer(Some(""));
        r.answer(Some("pane_id=%1\tpane_active=1"));
        r.answer(Some(""));
        let a = r.answer(Some(""));
        let [Action::Relayout { added, .. }, ..] = &a[..] else { panic!("{a:?}") };
        assert!(added[0].active);
    }

    /// Item (h): after split-window tmux says the new pane is active (before the layout that holds
    /// it, or right after it); the app has no pane then, so the focus follows once the pane opens.
    #[test]
    fn a_split_focuses_the_new_pane_once_it_is_open() {
        const LAYOUT: &str = "%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} *";
        // Real tmux 3.8 order: the pane change first.
        let mut r = opened();
        assert!(r.lines(&["%window-pane-changed @0 %1"]).is_empty(), "the pane is not known yet");
        assert!(r.lines(&[LAYOUT]).is_empty());
        for _ in 0..4 {
            r.answer(Some(""));
        }
        let a = r.answer(Some(""));
        assert!(matches!(&a[..], [Action::Relayout { window: 0, .. }, Action::SelectPane(0, 1)]), "{a:?}");
        // The layout first, then the pane change while the capture runs.
        let mut r = opened();
        assert!(r.lines(&[LAYOUT]).is_empty());
        let a = r.lines(&["%window-pane-changed @0 %1"]);
        assert!(a.is_empty(), "the pane is not open yet: {a:?}");
        for _ in 0..4 {
            r.answer(Some(""));
        }
        let a = r.answer(Some(""));
        assert!(matches!(&a[..], [Action::Relayout { window: 0, .. }, Action::SelectPane(0, 1)]), "{a:?}");
        // A later change of a pane that is open acts at once.
        assert_eq!(r.lines(&["%window-pane-changed @0 %0"]), vec![Action::SelectPane(0, 0)]);
    }

    #[test]
    fn two_quick_splits_each_get_their_captures() {
        let mut r = opened();
        r.sent();
        r.lines(&["%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} x *"]);
        r.lines(&["%layout-change @0 aaaa,80x24,0,0{40x24,0,0,0,19x24,41,0,1,19x24,61,0,2} x *"]);
        let mut acts = Vec::new();
        for i in 0..10 {
            acts.extend(r.answer(Some(&format!("h{i}"))));
        }
        let added: Vec<(u32, Vec<u8>)> = acts
            .iter()
            .flat_map(|a| match a {
                Action::Relayout { added, .. } => added.iter().map(|p| (p.pane, p.restore.clone())).collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(added.iter().map(|(p, _)| *p).collect::<Vec<_>>(), vec![1, 2], "{acts:?}");
        assert!(added[0].1.starts_with(b"h0"), "pane 1 gets the first change's captures");
        assert!(added[1].1.starts_with(b"h5"), "pane 2 gets the second change's captures");
        assert_eq!(r.ctl.windows[&0], vec![0, 1, 2]);
    }

    #[test]
    fn a_pane_closed_in_termurion_comes_back_with_the_next_layout() {
        let mut r = opened();
        r.sent();
        r.lines(&["%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} x *"]);
        for _ in 0..5 {
            r.answer(Some(""));
        }
        r.ctl.forget_pane(1);
        assert_eq!(r.ctl.windows[&0], vec![0]);
        r.lines(&["%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} x *"]);
        assert!(r.sent().starts_with("capture-pane -peqJN -t \"%1\""), "tmux still has it, so it opens again");
    }

    #[test]
    fn resizes_follow_the_size_mode() {
        let mut r = opened();
        r.sent();
        r.ctl.tabs_resized(&[(0, (100, 30))], false, &mut r.gw);
        assert_eq!(r.sent(), "resize-window -x 100 -y 30 -t @0\r", "tmux 3.1: per window with resize-window");
        r.answer(Some(""));
        r.ctl.tabs_resized(&[(0, (100, 30))], false, &mut r.gw);
        assert!(r.sent().is_empty(), "unchanged");
        // Fixed size (variable sizes off): one client size, then the relist relays out.
        r.ctl.prefs.variable_sizes = false;
        r.ctl.tabs_resized(&[(0, (90, 20)), (5, (100, 25))], false, &mut r.gw);
        let sent = r.sent();
        assert!(sent.starts_with("set -t $0 @iterm2_size 90,20; refresh-client -C 90,20; list-windows -F "), "{sent}");
        r.answer(Some(""));
        r.answer(Some(""));
        let a = r.answer(Some("@0 b25d,90x20,0,0,0 * b25d,90x20,0,0,0 off"));
        assert!(matches!(&a[..], [Action::Relayout { window: 0, kept, .. }] if *kept == vec![0]), "{a:?}");
    }

    #[test]
    fn drags_send_one_resize_on_release() {
        let mut r = opened();
        r.sent();
        r.ctl.resize_pane(1, -3, true, &mut r.gw);
        let sent = r.sent();
        assert!(sent.starts_with("resize-pane -L -t \"%1\" 3; list-windows -F "), "{sent}");
        r.answer(Some(""));
        let a = r.answer(Some("@0 b25d,80x24,0,0,0 *Z b25d,80x24,0,0,0 off"));
        // The visible layout names the zoomed pane: it becomes the active one (tmux is not told).
        assert!(matches!(&a[..], [Action::SelectPane(0, 0), Action::Relayout { zoomed: Some(true), .. }]), "{a:?}");
        r.ctl.zoom(0, &mut r.gw);
        assert!(r.sent().starts_with("resize-pane -Z -t \"%0\"; list-windows"));
        r.answer(Some(""));
        r.answer(Some(""));
        r.ctl.swap(0, 1, &mut r.gw);
        assert!(r.sent().starts_with("swap-pane -s \"%0\" -t \"%1\"; list-windows"));
        r.answer(Some(""));
        r.answer(Some(""));
        r.ctl.reorder(vec![2, 0], &mut r.gw);
        assert_eq!(r.sent(), "list-windows -F \"#{window_id}\"\r");
        r.answer(Some("@0\n@2"));
        // The swap can move tmux's current window: the attach's is selected again.
        assert_eq!(r.sent(), "swap-window -s @0 -t @2\rselect-window -t @0; display -p \"\"\r");
    }

    #[test]
    fn new_tabs_join_their_window() {
        let mut r = opened();
        r.sent();
        let tag = r.ctl.new_window(Some(0), &crate::tmux_edits::Dir::Home, Some((80, 25)), &mut r.gw);
        assert_eq!(r.sent(), "refresh-client -C 80,25; new-window -PF '#{window_id}'\r");
        r.answer(Some(""));
        assert_eq!(r.answer(Some("@7")), vec![Action::NewWindowReply { tag, window: Some(7) }], "the API waits on this tag");
        r.lines(&["%window-add @7"]);
        r.answer(Some("main\t@7\tzsh\t80\t24\tb25d,80x24,0,0,9\t\t0\tb25d,80x24,0,0,9\toff"));
        for _ in 0..4 {
            r.answer(Some(""));
        }
        let a = r.answer(Some(""));
        assert!(matches!(&a[..], [Action::Open { place: Place::WithSibling(0), .. }]), "{a:?}");
    }

    /// I5: a tmux tab asked for at an index opens there (`TmuxController.m:4631`,
    /// `TmuxController.m:482`, `TmuxWindowOpener.m:722-724`); a window brought back from being
    /// hidden keeps its own place (`TmuxController.m:3375-3381`).
    #[test]
    fn a_new_tmux_tab_opens_at_its_index() {
        let mut r = opened();
        r.sent();
        r.ctl.new_window_at(Some(0), &crate::tmux_edits::Dir::Home, None, Some(2), &mut r.gw);
        r.answer(Some("@7"));
        assert_eq!(r.ctl.restore_of(7, &[]).tab_index, Some(2));
        assert_eq!(r.ctl.restore_of(7, &[]).tab_index, None, "used once");
        r.ctl.new_window(Some(0), &crate::tmux_edits::Dir::Home, None, &mut r.gw);
        r.answer(Some("@8"));
        assert_eq!(r.ctl.restore_of(8, &[]).tab_index, None, "a plain new tmux tab: where it would go");
    }

    #[test]
    fn a_window_closed_while_it_opens_is_abandoned() {
        let mut r = opened();
        r.sent();
        // Closed before its display reply: that reply is a tolerated error and opens nothing.
        r.ctl.new_window(None, &crate::tmux_edits::Dir::Home, None, &mut r.gw);
        assert!(matches!(&r.answer(Some("@7"))[..], [Action::NewWindowReply { window: Some(7), .. }]));
        r.lines(&["%window-add @7"]);
        assert_eq!(r.lines(&["%window-close @7"]), vec![Action::Abandoned(7)]);
        assert!(r.answer(None).is_empty(), "the display reply for a gone window");
        // Closed during its captures.
        r.ctl.new_window(None, &crate::tmux_edits::Dir::Home, None, &mut r.gw);
        r.answer(Some("@8"));
        r.lines(&["%window-add @8"]);
        assert!(r.answer(Some("main\t@8\tzsh\t80\t24\tb25d,80x24,0,0,9\t\t0\tb25d,80x24,0,0,9\toff")).is_empty());
        r.answer(Some(""));
        assert_eq!(r.lines(&["%window-close @8"]), vec![Action::Abandoned(8)]);
        for _ in 0..4 {
            assert!(r.answer(Some("")).is_empty(), "the rest of its captures open nothing");
        }
        assert!(!r.ctl.windows.contains_key(&8));
        // A window Termurion shows still closes its tab.
        assert_eq!(r.lines(&["%window-close @0"]), vec![Action::Close(0)]);
    }

    #[test]
    fn new_window_replies_name_the_window() {
        let mut r = opened();
        r.sent();
        let tag = r.ctl.new_window(None, &crate::tmux_edits::Dir::Home, None, &mut r.gw);
        assert_eq!(r.answer(Some("7")), vec![Action::NewWindowReply { tag, window: None }], "no `@`: no window (newWindowWithAffinityCreated:)");
        let tag = r.ctl.new_window(None, &crate::tmux_edits::Dir::Home, None, &mut r.gw);
        // A failed reply (the gateway aborts before one reaches the controller).
        assert_eq!(r.ctl.reply(tag, false, "", &[], &mut r.gw), Some(vec![Action::NewWindowReply { tag, window: None }]), "a failed reply");
    }

    #[test]
    fn hides_and_affinities_are_saved() {
        let mut r = opened();
        r.sent();
        assert_eq!(r.ctl.hide(0, &mut r.gw), vec![Action::Close(0)]);
        assert_eq!(r.sent(), "set -t $0 @hidden \"i_30\"\r");
        r.answer(Some(""));
        let g = [crate::tmux_persist::Group { windows: vec![1, 2], terminal: "pty-9".into(), full_screen: false }];
        r.ctl.save_affinities(&g, &mut r.gw);
        assert!(r.sent().starts_with("set -t $0 @affinities \"a_"));
        r.ctl.save_affinities(&g, &mut r.gw);
        assert!(r.sent().is_empty(), "unchanged");
        r.ctl.kill_window(2, &mut r.gw);
        assert_eq!(r.sent(), "kill-window -t @2\r");
    }

    #[test]
    fn double_attach_is_found() {
        let mut r = Rig::new();
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        r.answer(Some(""));
        r.sent();
        let a = r.answer(Some("ABC-123"));
        assert_eq!(a, vec![Action::SessionGuid("ABC-123".into())]);
        assert_eq!(r.ctl.session_guid.as_deref(), Some("ABC-123"));
        let (heading, text, buttons) = crate::tmux_persist::attach_warning(true);
        assert_eq!((heading, text), ("Cannot Attach", "This instance of Termurion is already attached to this session"));
        assert_eq!(buttons, vec!["OK", "Reveal", "Force Detach Other"]);
        assert_eq!(crate::tmux_persist::attach_warning(false).2, vec!["OK"]);
    }

    /// tmux 3.4 attached with one window, one pane (%0), six captures a pane.
    fn opened_34() -> Rig {
        opened_at(3.4)
    }

    fn opened_at(v: f64) -> Rig {
        let mut r = Rig::with_version(v);
        r.lines(&["%session-changed $0 main"]);
        r.answer(Some(""));
        // From 3.4 the client size leaves the list and follows the pins.
        let pins = v >= 3.4;
        for _ in 0..if pins { 12 } else { 13 } {
            r.answer(Some(""));
        }
        r.answer(Some(ONE_PANE));
        r.answer(Some(""));
        for _ in 0..if pins { 3 } else { 0 } {
            r.answer(Some(""));
        }
        let caps = r.sent();
        assert!(caps.contains("refresh-client -A '%0:continue'"), "pause mode adds continue: {caps}");
        for _ in 0..6 {
            r.answer(Some(""));
        }
        if v >= 3.2 {
            // The %* workgroup subscription is one command fewer before tmux 3.7.
            for _ in 0..if allows_all_targets_subscription(Some(v)) { 4 } else { 3 } {
                r.answer(Some(""));
            }
        }
        r.sent();
        r
    }

    #[test]
    fn user_vars_are_saved_and_read() {
        let mut r = attached();
        r.sent();
        r.answer(Some(""));
        r.answer(Some("line1"));
        r.answer(Some(""));
        r.answer(Some("pane_id=%0\tcursor_x=0\tcursor_y=0"));
        r.answer(Some(""));
        let enc = "u_757365722e613d31";
        let a = r.answer(Some(enc));
        let Some(Action::Open { panes, .. }) = a.first() else { panic!("{a:?}") };
        assert_eq!(panes[0].user_vars.get("user.a").map(String::as_str), Some("1"));
        let mut vars = panes[0].user_vars.clone();
        r.ctl.sync_user_vars(0, &vars, &mut r.gw);
        assert_eq!(r.sent(), "", "tmux has them");
        vars.insert("user.b".into(), "2".into());
        r.ctl.sync_user_vars(0, &vars, &mut r.gw);
        assert_eq!(r.sent(), format!("set -p -t %0 @uservars \"{}\"\r", crate::tmux_persist::user_vars_value(&vars)));
        r.ctl.sync_user_vars(0, &vars, &mut r.gw);
        assert_eq!(r.sent(), "", "unchanged");
        let mut old = Rig::with_version(3.0);
        old.ctl.sync_user_vars(0, &vars, &mut old.gw);
        assert_eq!(old.sent(), "", "tmux 3.0 has no pane options");
    }

    /// A 3.1 attach whose option replies are given: buried, affinities, per-window,
    /// per-tab, tab groups, origins, tab colors.
    fn attached_with(options: [&str; 7]) -> (Rig, Vec<Action>) {
        let mut r = Rig::new();
        r.lines(&["%session-changed $0 main"]);
        r.answer(Some(""));
        let [buried, aff, pw, pt, groups, origins, colors] = options;
        let mut out = Vec::new();
        for reply in ["", "", "", buried, aff, pw, pt, groups, "", origins, "", colors, ""] {
            out.extend(r.answer(Some(reply)));
        }
        r.answer(Some(ONE_PANE));
        r.sent();
        (r, out)
    }

    /// tmux says whether a window it made on its own became current: `new-window -d` does not
    /// take the selection, a plain `new-window` does (iTerm2 d5b299707).
    #[test]
    fn new_window_d_opens_a_background_tab() {
        let row = |session: &str, active: u8| format!("{session}\t@4\tzsh\t80\t24\tb25d,80x24,0,0,6\t\t{active}\tb25d,80x24,0,0,6\toff");
        let open = |r: &mut Rig| {
            for _ in 0..4 {
                r.answer(Some(""));
            }
            r.answer(Some(""))
        };
        // -d: no %session-window-changed, and the display reply says it is not active.
        let mut r = opened();
        r.sent();
        r.lines(&["%window-add @4"]);
        r.answer(Some(&row("main", 0)));
        let a = open(&mut r);
        assert!(matches!(&a[..], [Action::Open { window, background: true, initial: false, .. }] if window.id == 4), "{a:?}");
        // No -d: tmux made it current first.
        let mut r = opened();
        r.sent();
        r.lines(&["%session-window-changed $0 @4", "%window-add @4"]);
        r.answer(Some(&row("main", 1)));
        let a = open(&mut r);
        assert!(matches!(&a[..], [Action::Open { background: false, .. }]), "{a:?}");
        // The notification alone is enough, and so is the display reply alone.
        let mut r = opened();
        r.sent();
        r.lines(&["%session-window-changed $0 @4", "%window-add @4"]);
        r.answer(Some(&row("main", 0)));
        let a = open(&mut r);
        assert!(matches!(&a[..], [Action::Open { background: true, .. }]), "a display reply that says inactive wins: tmux moved on");
        let mut r = opened();
        r.sent();
        r.lines(&["%window-add @4"]);
        r.answer(Some(&row("main", 1)));
        let a = open(&mut r);
        assert!(matches!(&a[..], [Action::Open { background: false, .. }]), "{a:?}");
        // A window linked into another session: its row describes that session, so it says nothing.
        let mut r = opened();
        r.sent();
        r.lines(&["%window-add @4"]);
        r.answer(Some(&row("other", 1)));
        let a = open(&mut r);
        assert!(matches!(&a[..], [Action::Open { background: true, .. }]), "{a:?}");
        // A window of another session's change is not ours.
        let mut r = opened();
        r.sent();
        r.lines(&["%session-window-changed $7 @4", "%window-add @4"]);
        r.answer(Some(&row("main", 0)));
        assert!(matches!(&open(&mut r)[..], [Action::Open { background: true, .. }]));
        // The attach's own windows, and one Termurion asked for, never open behind.
        let mut r = opened();
        r.sent();
        r.ctl.new_window(Some(0), &crate::tmux_edits::Dir::Home, None, &mut r.gw);
        r.answer(Some("@7"));
        r.lines(&["%window-add @7"]);
        r.answer(Some("main\t@7\tzsh\t80\t24\tb25d,80x24,0,0,9\t\t0\tb25d,80x24,0,0,9\toff"));
        let a = open(&mut r);
        assert!(matches!(&a[..], [Action::Open { background: false, .. }]), "{a:?}");
    }

    /// A pane's shell sets a variable while the pane opens: the dropped output is read, the value
    /// replaces the stale one, tmux holds it, and the pane runs it once restored (d2de7d6a4).
    #[test]
    fn user_vars_reported_while_opening_are_kept() {
        let mut r = opened();
        r.sent();
        r.lines(&["%layout-change @0 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} 8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1} *"]);
        r.lines(&["%output %1 \\033]1337;SetUserVar=host=b2xk\\007\\033]1337;SetUserVar=host=aGVsbG8=\\007plain\\033]1337;CurrentDir=/tmp\\007"]);
        r.lines(&["%output %9 \\033]1337;SetUserVar=host=bm8=\\007"]);
        r.sent();
        r.answer(Some(""));
        r.answer(Some(""));
        r.answer(Some("pane_id=%1\tpane_active=1"));
        r.answer(Some(""));
        // The fetched @uservars is stale.
        let a = r.answer(Some("u_757365722e686f73743d6f6c64"));
        let [Action::Relayout { added, .. }, ..] = &a[..] else { panic!("{a:?}") };
        assert_eq!(added[0].user_vars.get("user.host").map(String::as_str), Some("hello"));
        assert_eq!(added[0].deferred, b"\x1b]1337;SetUserVar=host=aGVsbG8=\x1b\\\x1b]1337;CurrentDir=/tmp\x1b\\");
        let saved = r.sent();
        assert!(saved.contains("set -p -t %1 @uservars"), "tmux holds the new value: {saved}");
        assert_eq!(r.ctl.user_vars[&1]["user.host"], "hello");
        // A pane tmux made that is not opening was ignored, and the scan ended with the open.
        r.lines(&["%output %1 \\033]1337;SetUserVar=host=bGF0ZQ==\\007"]);
        assert_eq!(r.ctl.dropped.take(1), crate::tmux_dropped::Kept::default());
    }

    /// Titles and groups are one session's: a hidden window keeps its title, a closed one loses it,
    /// windows that no longer exist are pruned on attach, and nothing of an old session reaches a
    /// new one before the new one's own were read (iTerm2 cb2749b60 3ec44777a).
    #[test]
    fn custom_titles_and_groups_stay_per_session() {
        use crate::tmux_persist::{encode_option, GroupMember};
        let g = |name: &str| GroupMember { id: "G".into(), name: Some(name.into()), color: None, collapsed: false };
        let groups = crate::tmux_persist::tab_groups_value(&[(0, g("Mine")), (9, g("Mine"))].into());
        let (mut r, _) = attached_with(["", "", "", &encode_option("0:t=bG9ncw==;5:t=Z29uZQ==", "T_"), &encode_option(&groups, "g_"), "", ""]);
        for _ in 0..6 {
            r.answer(Some(""));
        }
        r.sent();
        let titles = |sent: &str| sent.split("@per_tab_settings \"").nth(1).and_then(|t| t.split('"').next()).map(|t| crate::tmux_windows::decode_option(t, "T_"));
        let group = |sent: &str| sent.split("@tab_groups \"").nth(1).and_then(|t| t.split('"').next()).map(|t| crate::tmux_persist::parse_tab_groups(t));
        // Every command sent is answered, as tmux does, so the next reply is the next command's.
        let take = |r: &mut Rig| {
            let sent = r.sent();
            for _ in 0..sent.matches('\r').count() {
                r.answer(Some(""));
            }
            sent
        };
        // The windows that no longer exist (@5, @9) were pruned on attach; @0 opened.
        let state = |windows: Vec<u32>, titles: Vec<(u32, String)>| [GroupState { terminal: "pty-1".into(), windows, origin: (0, 0), size: None, tab_titles: titles }];
        // Hidden: no tab for @0, and its title stays.
        r.ctl.save_window_state(&state(vec![], vec![]), &mut r.gw);
        assert_eq!(titles(&take(&mut r)).as_deref(), Some("0:t=bG9ncw=="), "@5 pruned, @0 kept");
        // A tab brings it back with a new title; a tab without one removes the entry.
        r.ctl.save_window_state(&state(vec![0], vec![(0, "new".into())]), &mut r.gw);
        assert_eq!(titles(&take(&mut r)).as_deref(), Some("0:t=bmV3"));
        r.ctl.save_window_state(&state(vec![0], vec![]), &mut r.gw);
        assert_eq!(titles(&take(&mut r)).as_deref(), Some(""), "an open tab decides");
        // Groups: the window without a tab keeps its entry (@9 was pruned), a rename is saved.
        assert!(r.ctl.initial_opened, "the attach finished");
        r.ctl.save_tab_groups(&[], &mut r.gw);
        assert_eq!(group(&take(&mut r)).map(|m| m.keys().copied().collect::<Vec<_>>()), Some(vec![0]));
        r.ctl.save_tab_groups(&[LiveTab { window: 0, group: Some(g("Renamed")), parent: None }], &mut r.gw);
        assert_eq!(group(&take(&mut r)).map(|m| m[&0].name.clone()), Some(Some("Renamed".to_string())));
        // tmux closes the window: its title and group go, and a tab still going away cannot save
        // them back.
        r.ctl.save_window_state(&state(vec![0], vec![(0, "new".into())]), &mut r.gw);
        take(&mut r);
        r.lines(&["%window-close @0"]);
        take(&mut r);
        r.ctl.save_window_state(&state(vec![0], vec![(0, "new".into())]), &mut r.gw);
        assert_eq!(titles(&take(&mut r)).as_deref(), Some(""));
        r.ctl.save_tab_groups(&[LiveTab { window: 0, group: Some(g("Renamed")), parent: None }], &mut r.gw);
        assert_eq!(group(&take(&mut r)).map(|m| m.len()), Some(0));
        // It comes back with the same id (move-window): its changes are saved again.
        r.lines(&["%window-add @0"]);
        take(&mut r);
        r.ctl.save_window_state(&state(vec![0], vec![(0, "again".into())]), &mut r.gw);
        assert_eq!(titles(&take(&mut r)).as_deref(), Some("0:t=YWdhaW4="));
        // The client moves to another session: its old titles and groups are gone, and nothing is
        // saved until the new session's were read.
        r.lines(&["%session-changed $2 other"]);
        r.answer(Some(""));
        r.ctl.save_window_state(&state(vec![], vec![(0, "old".into())]), &mut r.gw);
        r.ctl.save_tab_groups(&[LiveTab { window: 0, group: Some(g("Old")), parent: None }], &mut r.gw);
        let sent = r.sent();
        assert!(!sent.contains("set -t $2 @per_tab_settings") && !sent.contains("set -t $2 @tab_groups"), "{sent}");
        let mine = encode_option("1:t=bWluZQ==", "T_");
        for reply in ["", "", "", "", "", "", mine.as_str(), "", "", "", "", "", ""] {
            r.answer(Some(reply));
        }
        // Its windows open (the list names @1), and only its own title is saved.
        r.answer(Some("other\t@1\tzsh\t80\t24\tb25d,80x24,0,0,3\t*\t1\tb25d,80x24,0,0,3\toff"));
        for _ in 0..6 {
            r.answer(Some(""));
        }
        r.sent();
        r.ctl.save_window_state(&state(vec![1], vec![(1, "mine".into())]), &mut r.gw);
        assert_eq!(titles(&r.sent()).as_deref(), Some("1:t=bWluZQ=="), "only the new session's title");
    }

    /// Groups are saved as `@tab_groups` and read back with the tabs on the next attach; a group
    /// an older Termurion split across windows stays with the window holding most of it.
    #[test]
    fn tab_groups_come_back_after_reattach() {
        use crate::tmux_persist::{confine_groups, encode_option, parse_tab_groups, tab_groups_value, GroupMember};
        let m = |id: &str, name: Option<&str>, color: Option<(u8, u8, u8)>, collapsed: bool| GroupMember { id: id.into(), name: name.map(str::to_string), color, collapsed };
        // The encoding round trips and is the same whatever the order of the map.
        let all = std::collections::BTreeMap::from([(1, m("A", Some("Build \u{201c}server\u{201d}"), Some((255, 0, 0)), true)), (2, m("A", Some("Build \u{201c}server\u{201d}"), Some((255, 0, 0)), true)), (5, m("B", None, None, false))]);
        let text = tab_groups_value(&all);
        assert_eq!(parse_tab_groups(&encode_option(&text, "g_")), all);
        assert_eq!(text, r##"{"groups":{"A":{"collapsed":true,"color":"#ff0000","name":"Build “server”"},"B":{"collapsed":false}},"tabs":{"1":"A","2":"A","5":"B"}}"##.replace("\\u201c", "\u{201c}").replace("\\u201d", "\u{201d}"));
        assert_eq!(tab_groups_value(&Default::default()), "");
        assert!(parse_tab_groups("not json").is_empty() && parse_tab_groups("[1,2]").is_empty());
        let skipped = parse_tab_groups(r#"{"groups":{"A":{"collapsed":false}},"tabs":{"1":"A","2":"Z","x":"A"}}"#);
        assert_eq!(skipped.keys().copied().collect::<Vec<_>>(), vec![1], "an unknown group, a bad id");
        // A member an older Termurion moved into another window leaves; a tie goes to the lowest id.
        let key = |k: &'static [(u32, &'static str)]| move |w: u32| k.iter().find(|(x, _)| *x == w).map(|(_, v)| v.to_string());
        let three = std::collections::BTreeMap::from([(1, m("A", None, None, false)), (2, m("A", None, None, false)), (3, m("A", None, None, false))]);
        let kept = confine_groups(&three, key(&[(1, "w1"), (2, "w1"), (3, "w2")]));
        assert_eq!(kept.keys().copied().collect::<Vec<_>>(), vec![1, 2]);
        let tie = std::collections::BTreeMap::from([(4, m("A", None, None, false)), (7, m("A", None, None, false))]);
        assert_eq!(confine_groups(&tie, key(&[(4, "w2"), (7, "w1")])).keys().copied().collect::<Vec<_>>(), vec![4]);
        let unknown = std::collections::BTreeMap::from([(1, m("A", None, None, false)), (9, m("A", None, None, false))]);
        assert_eq!(confine_groups(&unknown, key(&[(1, "w1")])).len(), 2, "a window with no known place is left alone");
        // On attach the window's group is read and handed to its tab as it opens.
        let saved = tab_groups_value(&std::collections::BTreeMap::from([(0, m("G", Some("Build"), Some((0, 128, 255)), true))]));
        let (mut r, out) = attached_with(["", "", "", "", &encode_option(&saved, "g_"), "", ""]);
        assert!(out.is_empty());
        let mut acts = Vec::new();
        for _ in 0..6 {
            acts.extend(r.answer(Some("")));
        }
        assert!(matches!(acts.last(), Some(Action::InitialWindowsOpened)), "{acts:?}");
        assert_eq!(r.ctl.restore_of(0, &[0]).tab_group, Some(m("G", Some("Build"), Some((0, 128, 255)), true)));
        // Saving: unchanged sends nothing, a change is written, and it reads back.
        r.sent();
        let live = |g: Option<GroupMember>| [LiveTab { window: 0, group: g, parent: None }];
        r.ctl.save_tab_groups(&live(Some(m("G", Some("Build"), Some((0, 128, 255)), true))), &mut r.gw);
        assert_eq!(r.sent(), format!("{}\r", crate::tmux_persist::option_command(0, "@tab_groups", &saved)), "the first save writes what is there");
        r.ctl.save_tab_groups(&live(Some(m("G", Some("Build"), Some((0, 128, 255)), true))), &mut r.gw);
        assert_eq!(r.sent(), "");
        r.ctl.save_tab_groups(&live(Some(m("G", Some("Build"), Some((0, 128, 255)), false))), &mut r.gw);
        let sent = r.sent();
        let value = sent.split('"').nth(1).unwrap();
        assert!(!parse_tab_groups(value)[&0].collapsed, "{sent}");
        r.ctl.save_tab_groups(&live(None), &mut r.gw);
        assert!(r.sent().contains("@tab_groups \"g_\""), "leaving the group removes its entry");
    }

    /// A tmux window shown before the attach finished is not saved over what tmux holds.
    #[test]
    fn groups_are_not_saved_before_the_attach_finishes() {
        let mut r = attached();
        r.sent();
        r.ctl.save_tab_groups(&[], &mut r.gw);
        assert_eq!(r.sent(), "", "windows are still opening");
    }

    /// Two quick selects then the stale echo of the first: the UI stays on the last selected tab
    /// and no select goes back to tmux. A select that fails leaves no echo to ignore (iTerm2 94a40e856).
    #[test]
    fn quick_selects_ignore_their_stale_echoes() {
        let mut r = opened();
        r.ctl.windows.insert(1, vec![5]);
        r.sent();
        r.ctl.select_window(0, &mut r.gw);
        r.ctl.select_window(1, &mut r.gw);
        let sent = r.sent();
        assert_eq!(sent.matches("select-window").count(), 2, "{sent}");
        // tmux was in @9, then @0 after the first select: both moves echo (Rig answers in FIFO order).
        for reply in ["@9", "", "@0", ""] {
            r.answer(Some(reply));
        }
        assert_eq!(r.ctl.ignore_window_changes, 2);
        assert!(r.lines(&["%session-window-changed $0 @0"]).is_empty(), "stale: the UI is on the second tab");
        assert!(r.lines(&["%session-window-changed $0 @1"]).is_empty());
        assert_eq!(r.sent(), "", "nothing goes back to tmux");
        // A later change, from another client, is acted on.
        assert_eq!(r.lines(&["%session-window-changed $0 @0"]), vec![Action::SelectWindow(0)]);
        // Already current: no echo is expected. A failed select takes back the one it counted.
        r.ctl.select_window(0, &mut r.gw);
        r.sent();
        r.answer(Some("@0"));
        r.answer(Some(""));
        assert_eq!(r.ctl.ignore_window_changes, 0);
        r.ctl.select_window(1, &mut r.gw);
        r.sent();
        r.answer(Some("@0"));
        assert_eq!(r.ctl.ignore_window_changes, 1);
        r.answer(None);
        assert_eq!(r.ctl.ignore_window_changes, 0);
        assert_eq!(r.lines(&["%session-window-changed $0 @0"]), vec![Action::SelectWindow(0)]);
    }

    /// The window-state options are not written before the attach list read them: the empty
    /// values a %session-changed leaves behind would erase what the session holds.
    #[test]
    fn window_state_waits_for_the_attach_list() {
        let groups = [GroupState { terminal: "pty-1".into(), windows: vec![], origin: (5, 6), size: Some(crate::tmux_persist::WinSize::Size(800, 600)), tab_titles: vec![] }];
        let mut r = Rig::new();
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        r.ctl.save_window_state(&groups, &mut r.gw);
        assert_eq!(r.sent(), "", "nothing before the list");
        let mut r = opened();
        r.sent();
        r.ctl.save_window_state(&groups, &mut r.gw);
        let sent = r.sent();
        for o in ["@per_window_settings", "@per_tab_settings", "@buried_indexes"] {
            assert!(sent.contains(o), "{o} in {sent}");
        }
        assert!(r.ctl.attach_read);
        // Another session starts over.
        r.lines(&["%session-changed $2 other"]);
        r.sent();
        r.ctl.save_window_state(&groups, &mut r.gw);
        assert_eq!(r.sent(), "");
        // A failed ListWindows never marks the attach list as read, and a failed DisplayOne still
        // drops the window from awaiting_layout.
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        let list_tag = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::ListWindows)).map(|(t, _)| *t).unwrap();
        r.ctl.reply(list_tag, false, "err", b"", &mut r.gw);
        assert!(!r.ctl.attach_read);
        r.sent();
        r.ctl.save_window_state(&groups, &mut r.gw);
        assert_eq!(r.sent(), "");
        r.lines(&["%window-add @7"]);
        assert!(r.ctl.dropped.is_awaiting(7));
        let disp_tag = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::DisplayOne(7))).map(|(t, _)| *t).unwrap();
        r.ctl.reply(disp_tag, false, "gone", b"", &mut r.gw);
        assert!(!r.ctl.dropped.is_awaiting(7));
    }

    #[test]
    fn window_state_round_trips() {
        let mut r = opened();
        let groups = vec![GroupState { terminal: "pty-1".into(), windows: vec![0], origin: (100, 50), size: Some(crate::tmux_persist::WinSize::Size(800, 600)), tab_titles: vec![(0, "logs".into())] }];
        r.ctl.save_window_state(&groups, &mut r.gw);
        let sent = r.sent();
        let pw = crate::tmux_persist::option_command(0, "@per_window_settings", "pty-1:size={800, 600}");
        let pt = crate::tmux_persist::option_command(0, "@per_tab_settings", "0:t=bG9ncw==");
        let or = crate::tmux_persist::option_command(0, "@origins", "0:100,50");
        for cmd in [&pw, &pt, &or] {
            assert!(sent.contains(cmd.as_str()), "{cmd} in {sent}");
        }
        r.ctl.save_window_state(&groups, &mut r.gw);
        assert_eq!(r.sent(), "", "unchanged: nothing sent");
        for _ in 0..4 {
            r.answer(Some(""));
        }
        r.ctl.save_tab_colors(&[(0, Some((255, 128, 0)))], &mut r.gw);
        assert_eq!(r.sent(), "list-panes -s -t $0 -F \"#{pane_id}\"\r");
        r.answer(Some("%0\n%1"));
        assert_eq!(r.sent(), format!("{}\r", crate::tmux_persist::option_command(0, "@tab_colors", "0=#ff8000")));
        let enc = |p: &str, t: &str| crate::tmux_persist::encode_option(t, p);
        let (mut a, out) = attached_with(["", "0,pty-1", &enc("w_", "pty-1:size={800, 600}"), &enc("T_", "0:t=bG9ncw=="), "", &enc("o_", "0:100,50"), &enc("t_", "0=#ff8000 9=p3#ffff00000000")]);
        assert!(out.contains(&Action::RedTabColors), "{out:?}");
        let got = a.ctl.restore_of(0, &[0]);
        assert_eq!(got.settings.and_then(|s| s.size), Some(crate::tmux_persist::WinSize::Size(800, 600)));
        assert_eq!((got.origin, got.tab_title.as_deref()), (Some((100, 50)), Some("logs")));
        assert_eq!(got.tab_colors, vec![(0, Some((255, 128, 0)))]);
        a.ctl.reset_red_tab_colors();
        assert!(!a.ctl.tab_colors.contains_key(&9));
    }

    #[test]
    fn tmux_hotkeys_not_written_for_pending() {
        let sc = |code: u16, text: &str| crate::hotkey::Shortcut { keycode: code, flags: crate::keystroke::CONTROL | crate::keystroke::OPTION, chars: text.into(), chars_ignoring: text.into() };
        // The server holds a hotkey for pane 0 at attach: it is read, and handed to the pane's open.
        let held = crate::tmux_persist::encode_option("0=18,786432,1,1", "h_");
        let mut r = Rig::new();
        r.lines(&["%session-changed $0 main"]);
        r.answer(Some(""));
        for reply in ["", "", "", "", "", "", "", "", "", "", held.as_str(), "", ""] {
            r.answer(Some(reply));
        }
        r.answer(Some(ONE_PANE));
        r.sent();
        for _ in 0..6 {
            r.answer(Some(""));
        }
        let got = r.ctl.restore_of(0, &[0]);
        assert_eq!(got.hotkeys, vec![(0, sc(18, "1"))]);
        assert_eq!(got.session_name, "main");
        // The person allows one on pane 1 only: the held, unallowed one is not written back.
        r.ctl.save_hotkeys(&[(1, sc(19, "2"))], &mut r.gw);
        assert_eq!(r.sent(), "list-panes -s -t $0 -F \"#{pane_id}\"\r");
        r.answer(Some("%0\n%1"));
        assert_eq!(r.sent(), format!("{}\r", crate::tmux_persist::option_command(0, "@hotkeys", "1=19,786432,2,2")));
    }

    #[test]
    fn break_pane_places_the_new_window() {
        let mut r = opened();
        r.ctl.break_pane(0, None, Some((10, 20)), &mut r.gw);
        assert_eq!(r.sent(), "break-pane -P -F \"#{window_id}\" -s \"%0\"\r");
        r.answer(Some("@5"));
        assert!(r.ctl.intentional.contains(&5), "a new Termurion window");
        assert_eq!(r.ctl.restore_of(5, &[0]).origin, Some((10, 20)));
        assert_eq!(r.ctl.restore_of(5, &[0]).origin, None, "a break-out point is used once");
        r.ctl.break_pane(0, Some(3), None, &mut r.gw);
        r.sent();
        r.answer(Some("@6"));
        assert!(r.ctl.affinities.class_of("6").contains("3"), "a tab beside window 3");
    }

    #[test]
    fn buried_windows_remember_their_tab() {
        let mut r = opened();
        r.ctl.bury_window(0, "pty-2", 1);
        r.ctl.save_window_state(&[], &mut r.gw);
        assert!(r.sent().contains(&crate::tmux_persist::option_command(0, "@buried_indexes", "pty-2:0=1")));
        assert_eq!(r.ctl.unbury(0), Some(("pty-2".into(), 1)));
        assert!(r.ctl.affinities.class_of("0").contains("pty-2"), "back to its Termurion window");
        let back = r.ctl.restore_of(0, &[0]);
        assert_eq!((back.tab_index, back.terminal.as_deref()), (Some(1), Some("pty-2")), "its window, even with no tmux tab left there");
        assert_eq!(r.ctl.unbury(0), None);
    }

    #[test]
    fn clients_elect_one_responder() {
        let mut r = Rig::with_version(3.6);
        r.lines(&["%session-changed $0 main"]);
        let sent = r.sent();
        // Writes wait for %session-changed, so pause mode and new-layouts go out with these.
        assert!(sent.starts_with("refresh-client -fpause-after=120\rrefresh-client -f new-layouts\rdisplay-message -p '#{client_name}'\r"), "{sent}");
        assert!(sent.contains("#{T:set-clipboard}") && !sent.contains("get-clipboard"), "{sent}");
        assert!(sent.ends_with("show -v -q -t $0 @iterm2_size\r"), "{sent}");
        r.answer(Some("client-2"));
        for reply in ["", "off", ""] {
            r.answer(Some(reply));
        }
        let sent = r.sent();
        assert!(sent.starts_with("list-clients -t '$0' -F '#{client_name}\t#{client_control_mode}'\r"), "{sent}");
        assert!(!r.ctl.answers_osc4(), "not listed yet");
        r.answer(Some("client-2\t1\nclient-5\t1"));
        assert!(r.ctl.answers_osc4());
        assert!(r.ctl.answers_osc52(), "set-clipboard off");
        r.ctl.note(Note::ClientSessionChanged("client-5".into()), &mut r.gw);
        assert!(r.sent().contains("list-clients -t '$0'"), "relisted");
        r.ctl.note(Note::ClientDetached("client-2".into()), &mut r.gw);
        assert!(!r.ctl.answers_osc4(), "this client is gone from the list");
        r.lines(&["%session-changed $1 other"]);
        assert!(!r.sent().contains("client_name"), "the tracker is made once");
    }

    /// `iTermTmuxStatusBarMonitor.m`, `PTYSession.m:10077-10091`: 2.9 and later only; the
    /// interval asked once and `max(1, value)`; one early poll of both after 0.01 s, ever.
    #[test]
    fn status_monitors_follow_iterm2() {
        let line = |side, v: &str| Action::StatusLine { window: 1, side, value: v.into() };
        // Attached: tmux takes commands and sends notifications.
        let rig = |v: f64| {
            let mut r = Rig::with_version(v);
            r.gw.enable_writes();
            r.gw.accept_notifications();
            r.sent();
            r
        };
        let mut r = rig(2.9);
        r.ctl.set_clock(10.0);
        r.ctl.watch_status(1, true, &mut r.gw);
        assert_eq!(r.sent(), "display-message -p \"#{status-interval}\"\rdisplay-message -t '@1' -p '#{T:status-left}'\rdisplay-message -t '@1' -p '#{T:status-right}'\r");
        r.ctl.watch_status(1, true, &mut r.gw);
        assert_eq!(r.sent(), "", "already watched");
        assert!(r.answer(Some("5")).is_empty());
        assert_eq!(r.answer(Some("#[fg=red]a#[default] | b")), vec![line(Side::Left, "a | b")]);
        assert_eq!(r.answer(Some("c")), vec![line(Side::Right, "c")]);
        // The timers' first tick comes at once, then every 5 s.
        r.ctl.poll(10.0, &mut r.gw);
        assert_eq!(r.sent().matches("display-message -t '@1'").count(), 2);
        assert!(r.answer(Some("#[fg=red]a#[default] | b")).is_empty(), "unchanged");
        assert_eq!(r.answer(Some("x <'git' not ready> y")), vec![line(Side::Right, "x  y")]);
        assert_eq!(r.ctl.next_due(), Some(10.01), "one accelerated poll 0.01 s later");
        r.ctl.poll(10.01, &mut r.gw);
        let sent = r.sent();
        assert_eq!(sent.matches("display-message -t '@1'").count(), 2, "one poll of both: {sent}");
        r.answer(Some("a"));
        r.answer(Some("x <'git' not ready> y"));
        assert_eq!(r.ctl.next_due(), Some(15.0), "a second not-ready value schedules none");
        r.ctl.poll(14.9, &mut r.gw);
        assert_eq!(r.sent(), "");
        r.ctl.poll(15.0, &mut r.gw);
        assert_eq!(r.sent().matches("display-message").count(), 2, "5 s later");
        r.answer(Some("a"));
        r.answer(Some("y"));
        assert_eq!(r.ctl.status_windows(), BTreeSet::from([1]));
        r.ctl.watch_status(1, false, &mut r.gw);
        assert!(r.ctl.status_windows().is_empty());
        r.ctl.poll(30.0, &mut r.gw);
        assert_eq!(r.sent(), "", "uninstalled: no timers");
        // Each window's pair gets its own one fast re-poll.
        let line2 = |side, v: &str| Action::StatusLine { window: 2, side, value: v.into() };
        r.ctl.set_clock(40.0);
        r.ctl.watch_status(2, true, &mut r.gw);
        assert_eq!(r.sent().matches("display-message -t '@2'").count(), 2, "the interval is not asked again");
        assert_eq!(r.answer(Some("<'a' not ready>L")), vec![line2(Side::Left, "L")]);
        r.answer(Some("R"));
        assert_eq!(r.ctl.accelerated_due.iter().map(|(w, _)| *w).collect::<Vec<_>>(), vec![2], "window 1 spent its own, not window 2's");
        r.ctl.poll(40.01, &mut r.gw);
        assert_eq!(r.sent().matches("display-message -t '@2'").count(), 2, "window 2's fast re-poll (with its first ticks)");
        r.answer(Some("<'a' not ready>L"));
        r.answer(Some("R"));
        assert_eq!(r.ctl.next_due(), Some(45.01), "used once for window 2 too");
        r.ctl.watch_status(2, false, &mut r.gw);
        // A late reply for a window no longer watched spends nothing and schedules nothing.
        r.ctl.watch_status(3, true, &mut r.gw);
        r.sent();
        r.ctl.watch_status(3, false, &mut r.gw);
        assert!(r.answer(Some("<'a' not ready>")).is_empty());
        assert!(r.answer(Some("<'a' not ready>")).is_empty());
        assert_eq!(r.ctl.next_due(), None);
        assert!(!r.ctl.accelerated.contains(&3), "not spent");
        r.ctl.poll(50.0, &mut r.gw);
        assert_eq!(r.sent(), "");
        r.ctl.watch_status(3, true, &mut r.gw);
        r.sent();
        r.answer(Some("<'a' not ready>"));
        r.answer(Some("x"));
        assert_eq!(r.ctl.next_due().map(|t| t < 50.02), Some(true), "window 3 still has its fast re-poll");
        // 0 is at least 1 s.
        let mut z = rig(2.9);
        z.ctl.watch_status(1, true, &mut z.gw);
        z.sent();
        z.answer(Some("0"));
        z.answer(Some("l"));
        z.answer(Some("r"));
        z.ctl.poll(0.0, &mut z.gw);
        z.sent();
        z.answer(Some("l"));
        z.answer(Some("r"));
        z.ctl.poll(0.9, &mut z.gw);
        assert_eq!(z.sent(), "");
        z.ctl.poll(1.0, &mut z.gw);
        assert_eq!(z.sent().matches("display-message").count(), 2, "1 s");
        // 3.2: subscriptions, no timers; off unsubscribes.
        let mut s = rig(3.2);
        s.ctl.watch_status(1, true, &mut s.gw);
        let sent = s.sent();
        assert!(sent.starts_with("display-message -p \"#{status-interval}\"\r"), "{sent}");
        assert!(sent.contains(":@1:#{T:status-left}'\rdisplay-message -t '@1' -p '#{T:status-left}'\r"), "{sent}");
        assert!(sent.contains(":@1:#{T:status-right}'\rdisplay-message -t '@1' -p '#{T:status-right}'\r"), "{sent}");
        s.answer(Some("5"));
        s.answer(Some(""));
        s.answer(Some("L"));
        s.answer(Some(""));
        s.answer(Some("R"));
        assert_eq!(s.ctl.next_due(), None, "no timers on 3.2");
        let id = s.ctl.monitors[&Key::Status(1, Side::Left)].id.clone().unwrap();
        assert_eq!(s.lines(&[&format!("%subscription-changed {id} $0 @1 0 %0 : #[bold]L2")]), vec![line(Side::Left, "L2")]);
        s.ctl.watch_status(1, false, &mut s.gw);
        assert_eq!(s.sent().matches("refresh-client -B 'it2_").count(), 2);
        // 2.8: nothing.
        let mut old = rig(2.8);
        old.ctl.watch_status(1, true, &mut old.gw);
        assert_eq!(old.sent(), "");
        assert!(old.ctl.status_windows().is_empty());
    }

    #[test]
    fn clipboard_levels_come_from_monitors() {
        let mut r = Rig::with_version(3.7);
        r.lines(&["%session-changed $0 main"]);
        let sent = r.sent();
        assert!(sent.contains("#{T:get-clipboard}") && sent.contains("#{T:set-clipboard}"), "{sent}");
        for reply in ["client-1", "", "request", "", "on", ""] {
            r.answer(Some(reply));
        }
        r.answer(Some("client-1\t1"));
        assert!(r.ctl.answers_osc52(), "get-clipboard request");
        let id = r.ctl.monitors[&Key::Clipboard(true)].id.clone().unwrap();
        r.ctl.note(Note::SubscriptionChanged { name: id, args: Vec::new(), value: "off".into() }, &mut r.gw);
        assert!(!r.ctl.answers_osc52(), "get-clipboard off with set-clipboard on");
        assert!(!Rig::with_version(3.5).ctl.answers_osc52());
    }

    #[test]
    fn paste_buffers_are_fetched() {
        let mut r = opened();
        assert_eq!(r.lines(&["%paste-buffer-changed buffer3"]), vec![Action::PasteBuffer("buffer3".into())]);
        r.ctl.fetch_buffer("buffer3", &mut r.gw);
        assert_eq!(r.sent(), "show-buffer -b buffer3\r");
        assert_eq!(r.answer(Some("hello\nworld")), vec![Action::Clipboard("hello\nworld".into())]);
        r.ctl.fetch_buffer("buffer3", &mut r.gw);
        assert!(r.answer(Some("")).is_empty(), "an empty buffer leaves the clipboard alone");
    }

    #[test]
    fn colors_are_reported_from_35() {
        let mut r = opened_at(3.5);
        r.ctl.color_reports(0, (1, 2, 3), (0x1e, 0x1e, 0x1e), true, &mut r.gw);
        assert_eq!(r.sent(), "refresh-client -r \"%0:\\033]10;rgb:0101/0202/0303\\033\\\\\"\rrefresh-client -r \"%0:\\033]11;rgb:1e1e/1e1e/1e1e\\033\\\\\"\r");
        let mut r34 = opened_34();
        r34.ctl.color_reports(0, (1, 2, 3), (4, 5, 6), true, &mut r34.gw);
        assert_eq!(r34.sent(), "", "tmux 3.4 has no refresh-client -r");
        let mut old = opened();
        old.ctl.color_reports(0, (1, 2, 3), (4, 5, 6), true, &mut old.gw);
        assert_eq!(old.sent(), "", "tmux 3.1 has no report forwarding");
    }

    #[test]
    fn subscriptions_carry_pane_titles() {
        let mut r = opened_34();
        r.ctl.watch_pane(0, true, &mut r.gw);
        let sent = r.sent();
        assert_eq!(sent.matches("refresh-client -B 'it2_").count(), 3, "{sent}");
        assert!(sent.contains(":%0:#{pane_title}'\rdisplay-message -t '%0' -p '#{pane_title}'\r"), "{sent}");
        assert!(sent.contains("#{pane_current_command}") && sent.contains("#{pane_current_path}"), "{sent}");
        let mut got = Vec::new();
        for reply in ["", "title", "", "bash", "", "/home/me"] {
            got.extend(r.answer(Some(reply)));
        }
        assert_eq!(
            got,
            vec![
                Action::PaneInfo { pane: 0, what: Info::Title, value: "title".into() },
                Action::PaneInfo { pane: 0, what: Info::Job, value: "bash".into() },
                Action::PaneInfo { pane: 0, what: Info::Cwd, value: "/home/me".into() },
            ]
        );
        let id = r.ctl.monitors[&Key::Pane(0, Info::Job)].id.clone().unwrap();
        assert_eq!(r.lines(&[&format!("%subscription-changed {id} $0 @0 0 %0 : vim")]), vec![Action::PaneInfo { pane: 0, what: Info::Job, value: "vim".into() }]);
        r.ctl.pane_event(0, PaneEvent::Title, &mut r.gw);
        assert_eq!(r.sent(), "", "subscriptions carry it");
        r.ctl.unwatch_pane(0, &mut r.gw);
        assert_eq!(r.sent().matches("refresh-client -B 'it2_").count(), 3);
    }

    #[test]
    fn old_tmux_polls_on_events() {
        let mut r = opened();
        r.ctl.set_clock(10.0);
        r.ctl.watch_pane(0, true, &mut r.gw);
        let sent = r.sent();
        assert_eq!(sent.matches("display-message -t '%0'").count(), 3, "{sent}");
        assert!(!sent.contains("refresh-client -B"), "{sent}");
        for reply in ["t", "bash", "/x"] {
            r.answer(Some(reply));
        }
        r.ctl.pane_event(0, PaneEvent::Title, &mut r.gw);
        assert_eq!(r.sent(), "display-message -t '%0' -p '#{pane_title}'\rdisplay-message -t '%0' -p '#{pane_current_command}'\r");
        r.answer(Some("t"));
        r.answer(Some("bash"));
        r.ctl.poll(11.5, &mut r.gw);
        assert_eq!(r.sent(), "", "no timer");
        assert_eq!(r.lines(&["%output %0 a\\012b"]).len(), 1);
        assert_eq!(r.sent(), "", "a known directory waits for a key press");
        r.ctl.pane_event(0, PaneEvent::Key, &mut r.gw);
        assert_eq!(r.sent(), "display-message -t '%0' -p '#{pane_current_path}'\r");
        r.answer(Some("/x"));
        r.ctl.unwatch_pane(0, &mut r.gw);
        r.ctl.prefs.poll_job = true;
        r.ctl.watch_pane(0, true, &mut r.gw);
        for reply in ["t", "bash", "/x"] {
            r.answer(Some(reply));
        }
        r.sent();
        r.ctl.poll(13.0, &mut r.gw);
        assert_eq!(r.sent(), "display-message -t '%0' -p '#{pane_current_command}'\r", "PollForTmuxForegroundJob");
    }

    /// iTerm2's loadTmuxProcessID: a local server is asked for each pane's pid, those already
    /// shown and those that open later; any other server is never asked.
    #[test]
    fn a_local_server_is_asked_for_its_pane_pids() {
        let mut r = opened();
        r.ctl.watch_pane(0, true, &mut r.gw);
        r.sent();
        for reply in ["t", "bash", "/x"] {
            r.answer(Some(reply));
        }
        r.ctl.set_server_local(true, &mut r.gw);
        assert_eq!(r.sent(), "display-message -t '%0' -p '#{pane_pid}'\r", "the pane already shown");
        let a = r.answer(Some("4321"));
        assert_eq!(a, vec![Action::PanePid { pane: 0, pid: 4321 }]);
        r.ctl.watch_pane(7, false, &mut r.gw);
        assert!(r.sent().contains("display-message -t '%7' -p '#{pane_pid}'"), "a pane that opens later");
        let mut remote = opened();
        remote.ctl.watch_pane(0, true, &mut remote.gw);
        assert!(!remote.sent().contains("pane_pid"), "WSL and ssh servers are never asked");
        remote.ctl.set_server_local(false, &mut remote.gw);
        assert!(!remote.sent().contains("pane_pid"));
    }

    #[test]
    fn window_titles_follow_set_titles() {
        let mut r = opened_34();
        r.ctl.set_titles_known(true, &mut r.gw);
        let sent = r.sent();
        assert!(sent.contains(":@0:#{T:set-titles-string}'\rdisplay-message -t '@0' -p '#{T:set-titles-string}'\r"), "{sent}");
        r.answer(Some(""));
        assert_eq!(r.answer(Some("vim - main")), vec![Action::WindowTitle(0, "vim - main".into())]);
        let id = r.ctl.monitors[&Key::Window(0)].id.clone().unwrap();
        assert_eq!(r.lines(&["%window-close @0"]), vec![Action::Close(0)]);
        assert_eq!(r.sent(), format!("refresh-client -B '{id}'\r"));
    }

    #[test]
    fn automatic_unpause_waits_a_second() {
        let mut r = opened_34();
        r.ctl.prefs.unpause_automatically = true;
        r.ctl.set_clock(100.0);
        assert!(r.lines(&["%pause %0"]).is_empty(), "no bar when it unpauses by itself");
        assert!(r.ctl.tick(100.5, &mut r.gw).is_empty());
        r.ctl.tick(101.0, &mut r.gw);
        assert!(r.sent().contains("refresh-client -A '%0:continue'"), "a second later it recaptures");
    }

    #[test]
    fn unpause_replaces_contents() {
        let mut r = opened_34();
        assert_eq!(r.lines(&["%pause %0"]), vec![Action::Paused { pane: 0, by_tmux: true }]);
        assert!(r.ctl.is_paused(0));
        r.ctl.unpause(&[0], &mut r.gw);
        assert!(r.sent().starts_with("capture-pane -peqJN -t \"%0\""));
        r.answer(Some("fresh"));
        for _ in 0..4 {
            r.answer(Some(""));
        }
        let a = r.answer(Some(""));
        let [Action::Unpaused(panes)] = &a[..] else { panic!("{a:?}") };
        assert!(panes[0].restore.starts_with(b"fresh"));
        assert!(!r.ctl.is_paused(0));
    }

    #[test]
    fn pause_needs_pause_mode() {
        let mut r = opened();
        r.sent();
        assert!(!r.ctl.pause_mode());
        r.ctl.pause_panes(&[0], &mut r.gw);
        assert!(r.sent().is_empty(), "tmux 3.1 has no pause mode");
        let mut r = opened_34();
        assert!(r.ctl.pause_mode());
        r.ctl.pause_panes(&[0], &mut r.gw);
        assert_eq!(r.sent(), "refresh-client -A '%0:pause'\r");
        assert_eq!(r.answer(Some("")), vec![Action::Paused { pane: 0, by_tmux: false }]);
    }

    #[test]
    fn age_limit_changes_are_sent() {
        let mut r = opened_34();
        r.ctl.set_age_limit(30.0, &mut r.gw);
        assert_eq!(r.sent(), "refresh-client -fpause-after=30\r");
        r.ctl.set_age_limit(30.0, &mut r.gw);
        assert!(r.sent().is_empty(), "unchanged");
    }

    #[test]
    fn dashboard_lists_follow_the_session() {
        let mut r = opened();
        r.sent();
        r.ctl.dashboard_windows(0, 10.0);
        r.ctl.dashboard_windows(0, 10.2);
        r.ctl.poll(11.0, &mut r.gw);
        assert!(r.sent().is_empty(), "iTerm2 waits 1.5 s");
        r.ctl.poll(11.6, &mut r.gw);
        let sent = r.sent();
        assert!(sent.starts_with("list-windows -F \"#{session_name}") && sent.ends_with(" -t \"$0\"\r"), "{sent}");
        assert_eq!(sent.matches("list-windows").count(), 1, "once per request");
        r.answer(Some(&format!("{ONE_PANE}\nmain\t@4\tlogs\t80\t24\tb25d,80x24,0,0,9\t\t0\tb25d,80x24,0,0,9\toff")));
        let rows = &r.ctl.session_windows[&0];
        assert_eq!(rows.iter().map(|w| (w.id, w.name.as_str(), w.open)).collect::<Vec<_>>(), vec![(0, "bash", true), (4, "logs", false)]);
        r.lines(&["%sessions-changed"]);
        r.ctl.poll(20.0, &mut r.gw);
        r.ctl.poll(21.6, &mut r.gw);
        assert_eq!(r.sent(), "list-sessions -F \"#{session_id} #{session_name}\"\r");
        r.answer(Some("$0 main\n$1 other"));
        assert_eq!(r.ctl.sessions, vec![(0, "main".into()), (1, "other".into())]);
    }

    #[test]
    fn initial_opens_are_announced_and_lists_refresh() {
        let mut r = attached();
        r.sent();
        r.answer(Some(""));
        let mut acts = Vec::new();
        for _ in 0..5 {
            acts.extend(r.answer(Some("")));
        }
        assert!(matches!(acts.last(), Some(Action::InitialWindowsOpened)), "after the last initial window: {acts:?}");
        r.ctl.dashboard_windows(0, 10.0);
        assert_eq!(r.ctl.next_due(), Some(11.5), "the loop wakes for the Dashboard's list");
        r.ctl.poll(11.5, &mut r.gw);
        r.sent();
        r.answer(Some(ONE_PANE));
        assert_eq!(r.ctl.next_due(), None);
        r.ctl.set_clock(20.0);
        r.lines(&["%window-renamed @0 vi"]);
        assert_eq!(r.ctl.next_due(), Some(21.5), "a rename lists the Dashboard's windows again");
    }

    #[test]
    fn session_change_closes_everything() {
        let mut r = opened();
        r.sent();
        assert_eq!(r.lines(&["%session-changed $2 other"]), vec![Action::CloseAll]);
        assert!(r.ctl.windows.is_empty());
        assert_eq!(r.sent(), "show -v -q -t $2 @iterm2_size\r", "the new session's windows open");
        // A window tmux adds is listed, then opened like the others (anonymous).
        let mut r = opened();
        r.sent();
        r.lines(&["%window-add @4"]);
        assert!(r.sent().starts_with("display -p -F \"#{session_name}\t#{window_id}"));
        r.answer(Some("main\t@4\tzsh\t80\t24\tb25d,80x24,0,0,6\t\t0\tb25d,80x24,0,0,6\toff"));
        for _ in 0..4 {
            r.answer(Some(""));
        }
        let a = r.answer(Some(""));
        assert!(matches!(&a[..], [Action::Open { window, place: Place::Focused, .. }] if window.id == 4));
    }

    #[test]
    fn versions_wait_before_windows_open() {
        let mut gw = Gateway::new("\r");
        for l in ["%begin 1 1 0", "%end 1 1 0"] {
            gw.line(l.as_bytes());
        }
        let mut ctl = Controller::new(100);
        ctl.session_changed(1, "s", &mut gw);
        gw.line(b"%session-changed $1 s");
        assert!(gw.take_writes().is_empty(), "no version yet");
        ctl.version_known(Some(3.4), false, false, &mut gw);
        assert_eq!(gw.take_writes(), b"refresh-client -fpause-after=120\rrefresh-client -f new-layouts\rshow -v -q -t $1 @iterm2_size\r", "pause mode and new-layouts first, as iTerm2's didGuessVersion");
    }

    /// Every server gets move-pane, swap-window and pane `@` options (psmux master has them; psmux
    /// 3.4.0 refuses them). A refused move or reorder says why in a message and keeps tmux mode;
    /// `show-buffer` for a deleted buffer is tolerated.
    #[test]
    fn psmux_gets_the_commands_and_a_refusal_is_a_message() {
        let mut r = opened();
        r.ctl.psmux = true;
        r.sent();
        r.ctl.move_pane(0, 1, true, true, &mut r.gw);
        assert!(r.sent().starts_with("move-pane -s \"%0\" -t \"%1\" -h -b\rlist-windows"), "psmux: move-pane and the relist on lines of their own");
        // psmux 3.4.0: the move is refused, and the relist still answers.
        let mut ev = Vec::new();
        for l in ["%begin 99 99 1", "unknown command: move-pane", "%error 99 99 1", "%begin 99 100 1", "%end 99 100 1"] {
            ev.extend(r.gw.line(l.as_bytes()));
        }
        assert!(!ev.iter().any(|e| matches!(e, Event::Abort(_))), "no abort: {ev:?}");
        let mut actions = Vec::new();
        for e in ev {
            if let Event::Reply { tag, ok, text, data } = e {
                actions.extend(r.ctl.reply(tag, ok, &text, &data, &mut r.gw).unwrap_or_default());
            }
        }
        assert_eq!(actions, vec![Action::Refused("psmux could not move the pane: unknown command: move-pane".into())]);
        r.ctl.reorder(vec![2, 0], &mut r.gw);
        assert_eq!(r.sent(), "list-windows -F \"#{window_id}\"\r");
        r.answer(Some(""));
        let mut vars = BTreeMap::new();
        vars.insert("user.a".to_string(), "1".to_string());
        r.ctl.sync_user_vars(0, &vars, &mut r.gw);
        assert!(r.sent().contains("@uservars"), "pane @ options go to psmux too");
        r.answer(Some(""));
        r.ctl.fetch_buffer("buffer3", &mut r.gw);
        assert_eq!(r.sent(), "show-buffer -b buffer3\r");
        let mut aborted = false;
        for l in ["%begin 98 98 1", "no buffer buffer3", "%error 98 98 1"] {
            aborted |= r.gw.line(l.as_bytes()).iter().any(|e| matches!(e, Event::Abort(_)));
        }
        assert!(!aborted);
        // Real tmux: a refused move names tmux.
        let mut t = opened();
        t.sent();
        t.ctl.move_pane(0, 1, true, true, &mut t.gw);
        assert!(t.sent().starts_with("move-pane -s"));
        let mut ev = Vec::new();
        for l in ["%begin 97 97 1", "source and target panes must be different", "%error 97 97 1"] {
            ev.extend(t.gw.line(l.as_bytes()));
        }
        let refused: Vec<Action> = ev.into_iter().filter_map(|e| if let Event::Reply { tag, ok, text, data } = e { t.ctl.reply(tag, ok, &text, &data, &mut t.gw) } else { None }).flatten().collect();
        assert_eq!(refused, vec![Action::Refused("tmux could not move the pane: source and target panes must be different".into())]);
    }

    /// psmux says `%window-close` when one pane of a window dies and the window stays: the tab
    /// closes only when the window is gone from `list-windows`. Real tmux closes at once.
    #[test]
    fn psmux_window_close_is_checked_against_the_list() {
        let mut r = opened();
        r.ctl.psmux = true;
        r.sent();
        assert!(r.lines(&["%window-close @0"]).is_empty(), "held for the check");
        assert_eq!(r.sent(), "list-windows -F \"#{window_id}\"\r");
        assert!(r.ctl.windows.contains_key(&0));
        // Still there: its layout is read again, and the tab stays.
        let a = r.answer(Some("@0"));
        assert!(!a.iter().any(|x| matches!(x, Action::Close(_))), "{a:?}");
        assert!(r.sent().starts_with("list-windows -F \"#{window_id} #{window_layout}"), "the short list follows");
        assert!(r.ctl.windows.contains_key(&0));
        // Gone: the tab closes.
        let mut g = opened();
        g.ctl.psmux = true;
        g.sent();
        g.lines(&["%window-close @0"]);
        g.sent();
        assert_eq!(g.answer(Some("@1")), vec![Action::Close(0)]);
        assert!(!g.ctl.windows.contains_key(&0));
        // A failed check closes it too.
        let mut e = opened();
        e.ctl.psmux = true;
        e.lines(&["%window-close @0"]);
        assert_eq!(e.answer(None), vec![Action::Close(0)]);
        // Real tmux: at once, no list.
        let mut t = opened();
        t.sent();
        assert_eq!(t.lines(&["%window-close @0"]), vec![Action::Close(0)]);
        assert_eq!(t.sent(), "");
    }

    const TWO: &str = "8205,80x24,0,0{40x24,0,0,0,39x24,41,0,1}";

    /// Answers the waiting command of a kind, by tag (the order of tmux's replies does not matter).
    fn reply_where(r: &mut Rig, kind: impl Fn(&Req) -> bool, text: &str) -> Vec<Action> {
        let tag = *r.ctl.tags.iter().find(|(_, q)| kind(q)).map(|(t, _)| t).expect("the command is waiting");
        r.ctl.reply(tag, true, text, text.as_bytes(), &mut r.gw).unwrap_or_default()
    }

    #[test]
    fn pins_window_sizes_on_tmux_3_4_to_3_7() {
        for v in [3.4, 3.5, 3.7] {
            let mut r = Rig::with_version(v);
            r.ctl.client = (120, 40);
            r.lines(&["%session-changed $0 main"]);
            r.sent();
            reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
            let list = r.sent();
            assert!(!list.contains("refresh-client -C 120,40"), "{v}: the client size waits: {list}");
            reply_where(&mut r, |q| matches!(q, Req::ListWindows), ONE_PANE);
            let pin = r.sent();
            let at = |s: &str| pin.find(s).unwrap_or_else(|| panic!("{v}: no {s} in {pin}"));
            // The first `-C 120,40` is the largest pinned size, the last the client's own.
            let client = pin.rfind("refresh-client -C 120,40").expect("the client size");
            assert!(at("refresh-client -C @0:120x40") < client && client < at("list-windows -F"), "{v}: {pin}");
        }
        let (_, sent, _) = attach_window(3.3, "*", "");
        assert!(sent.contains("refresh-client -C 80,24; "), "3.3 keeps the size in the list: {sent}");
        assert!(!sent.contains("refresh-client -C @"), "3.3 pins nothing: {sent}");
    }

    /// psmux takes `refresh-client -C @W:WxH`; its commands go one a line.
    #[test]
    fn psmux_3_4_pins_window_sizes_too() {
        let mut r = Rig::with_version(3.4);
        r.ctl.psmux = true;
        r.ctl.client = (120, 40);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        assert!(!r.sent().contains("refresh-client -C 120,40"));
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), ONE_PANE);
        let pin = r.sent();
        assert!(pin.starts_with("refresh-client -C 120,40\rrefresh-client -C @0:120x40\rrefresh-client -C 120,40\rlist-windows -F "), "{pin}");
    }

    /// Two windows of `session`, `first` (active) and `first + 1`, listed and not yet captured.
    fn list_two(r: &mut Rig, session: &str, id: u32, first: u32) {
        r.lines(&[&format!("%session-changed ${id} {session}")]);
        reply_where(r, |q| matches!(q, Req::ShowSize), "");
        let row = |w: u32, active: u8| format!("{session}\t@{w}\tsh\t80\t24\tb25d,80x24,0,0,{w}\t\t{active}\tb25d,80x24,0,0,{w}\toff");
        reply_where(r, |q| matches!(q, Req::ListWindows), &format!("{}\n{}", row(first, 1), row(first + 1, 0)));
        r.sent();
    }

    /// Answers the captures of `window`, or of every window.
    fn capture_answers(r: &mut Rig, window: Option<u32>) -> Vec<Action> {
        let mut out = Vec::new();
        loop {
            let waiting = |q: &Req| matches!(q, Req::Capture { opener, .. } if window.is_none_or(|w| r.ctl.openers.get(opener).is_some_and(|o| o.window.id == w)));
            let Some(tag) = r.ctl.tags.iter().filter(|(_, q)| waiting(q)).map(|(t, _)| *t).min() else { return out };
            out.extend(r.ctl.reply(tag, true, "", b"", &mut r.gw).unwrap_or_default());
        }
    }

    /// The actions that are not the windows' own opening.
    fn after_opens(actions: Vec<Action>) -> Vec<Action> {
        actions.into_iter().filter(|a| !matches!(a, Action::Open { .. })).collect()
    }

    fn two_open() -> Rig {
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        capture_answers(&mut r, None);
        r.gw = Gateway::new("\r");
        for l in ["%begin 1 1 0", "%end 1 1 0"] {
            r.gw.line(l.as_bytes());
        }
        r.gw.accept_notifications();
        r.gw.enable_writes();
        r.ctl.tags.clear();
        r.sent();
        r
    }

    #[test]
    fn attach_selects_tmux_current_window() {
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        assert_eq!(r.ctl.current_window_at_attach, Some(0));
        let a = after_opens(capture_answers(&mut r, None));
        assert_eq!(a, vec![Action::SelectTabQuietly(0), Action::InitialWindowsOpened]);
        // Another client moves while the windows open: that window is the one shown.
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        r.gw.accept_notifications();
        r.lines(&["%session-window-changed $0 @1"]);
        let a = after_opens(capture_answers(&mut r, None));
        assert_eq!(a, vec![Action::SelectTabQuietly(1), Action::InitialWindowsOpened]);
    }

    #[test]
    fn no_select_window_while_initial_windows_open() {
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        capture_answers(&mut r, Some(1));
        r.sent();
        r.ctl.select_window(1, &mut r.gw);
        r.ctl.select_pane(crate::tmux_windows::select_pane_command(1, Some(3.4)), &mut r.gw);
        assert_eq!(r.sent(), "select-pane -t \"%1\"\r");
        assert_eq!(r.ctl.ignore_window_changes, 0);
        capture_answers(&mut r, None);
        r.sent();
        r.ctl.select_window(1, &mut r.gw);
        assert_eq!(r.sent(), "display -p \"#{window_id}\"; select-window -t @1\r", "open: tmux is told again");
    }

    #[test]
    fn window_closed_during_attach_is_skipped() {
        // tmux's current window goes while it opens: nothing to select, and the attach ends.
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        r.gw.accept_notifications();
        assert_eq!(r.ctl.note(Note::WindowClose(0), &mut r.gw), vec![Action::Abandoned(0)]);
        assert_eq!(after_opens(capture_answers(&mut r, None)), vec![Action::InitialWindowsOpened]);
        // The last one still opening goes: the attach ends there.
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        r.gw.accept_notifications();
        capture_answers(&mut r, Some(0));
        assert_eq!(r.ctl.note(Note::WindowClose(1), &mut r.gw), vec![Action::Abandoned(1), Action::SelectTabQuietly(0), Action::InitialWindowsOpened]);
    }

    #[test]
    fn session_change_selects_its_current_window() {
        let mut r = two_open();
        list_two(&mut r, "other", 2, 4);
        let a = after_opens(capture_answers(&mut r, None));
        assert_eq!(a, vec![Action::SelectTabQuietly(4), Action::InitialWindowsOpened]);
    }

    #[test]
    fn selecting_a_tab_sends_select_window() {
        let mut r = two_open();
        r.ctl.select_window(1, &mut r.gw);
        assert_eq!(r.sent(), "display -p \"#{window_id}\"; select-window -t @1\r");
        r.answer(Some("@0"));
        r.answer(Some(""));
        assert!(r.lines(&["%session-window-changed $0 @1"]).is_empty(), "its own echo");
        // Moving tabs can move tmux's current window: it is selected again (setPartialWindowIdOrder:).
        r.ctl.reorder(vec![1, 0], &mut r.gw);
        r.sent();
        r.answer(Some("@0\n@1"));
        assert_eq!(r.sent(), "swap-window -s @0 -t @1\rselect-window -t @1; display -p \"\"\r");
    }

    #[test]
    fn selecting_the_current_window_counts_no_echo() {
        let mut r = two_open();
        r.ctl.select_window(1, &mut r.gw);
        r.answer(Some("@1"));
        r.answer(Some(""));
        assert_eq!(r.ctl.ignore_window_changes, 0);
        assert_eq!(r.lines(&["%session-window-changed $0 @0"]), vec![Action::SelectWindow(0)]);
    }

    #[test]
    fn a_change_from_another_client_after_a_selection_is_followed() {
        let mut r = two_open();
        r.ctl.select_window(1, &mut r.gw);
        r.answer(Some("@0"));
        r.answer(Some(""));
        assert!(r.lines(&["%session-window-changed $0 @1"]).is_empty());
        assert_eq!(r.lines(&["%session-window-changed $0 @0"]), vec![Action::SelectWindow(0)]);
        // The window closed just before the select: no echo comes, none is waited for.
        r.ctl.select_window(1, &mut r.gw);
        r.answer(Some("@0"));
        r.answer(None);
        assert_eq!(r.ctl.ignore_window_changes, 0);
        assert_eq!(r.lines(&["%session-window-changed $0 @1"]), vec![Action::SelectWindow(1)]);
    }

    /// The tabs are moved, and tmux answers with its order: what goes out after the swap.
    fn reorder_sent(r: &mut Rig) -> String {
        r.ctl.reorder(vec![1, 0], &mut r.gw);
        r.sent();
        r.answer(Some("@0\n@1"));
        r.sent()
    }

    #[test]
    fn reorder_after_an_attach_keeps_tmux_current_window() {
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        // Each tab is selected as it opens, the last one last.
        r.ctl.select_window(0, &mut r.gw);
        r.ctl.select_window(1, &mut r.gw);
        capture_answers(&mut r, None);
        r.gw = Gateway::new("\r");
        for l in ["%begin 1 1 0", "%end 1 1 0"] {
            r.gw.line(l.as_bytes());
        }
        r.gw.enable_writes();
        r.ctl.tags.clear();
        r.sent();
        let sent = reorder_sent(&mut r);
        assert!(sent.ends_with("select-window -t @0; display -p \"\"\r"), "{sent}");
    }

    #[test]
    fn reorder_after_an_external_change_keeps_it() {
        let mut r = two_open();
        r.ctl.select_window(1, &mut r.gw);
        r.answer(Some("@1"));
        r.answer(Some(""));
        assert_eq!(r.lines(&["%session-window-changed $0 @0"]), vec![Action::SelectWindow(0)]);
        r.sent();
        let sent = reorder_sent(&mut r);
        assert!(sent.ends_with("select-window -t @0; display -p \"\"\r"), "{sent}");
    }

    /// psmux reports each swap as it makes it (tmux reports once, afterwards): a window named
    /// while our reorder runs is not somebody's choice, and the app keeps its tab.
    #[test]
    fn a_reorder_ignores_the_window_changes_of_its_own_swaps() {
        let mut r = two_open();
        r.ctl.select_window(1, &mut r.gw);
        r.answer(Some("@1"));
        r.answer(Some(""));
        r.sent();
        reorder_sent(&mut r);
        r.answer(Some(""));
        assert!(r.lines(&["%session-window-changed $0 @0"]).is_empty(), "the first swap's");
        r.answer(Some(""));
        assert!(r.lines(&["%session-window-changed $0 @1"]).is_empty(), "our select's");
        r.answer(Some(""));
        assert_eq!(r.ctl.ignore_window_changes, 0, "no echo is left counted");
        assert_eq!(r.lines(&["%session-window-changed $0 @0"]), vec![Action::SelectWindow(0)], "another client's, afterwards");
    }

    /// iTerm2 sends no select-window while an attach's windows open (dd7219cb5).
    #[test]
    fn a_reorder_during_the_initial_open_sends_no_select() {
        let mut r = Rig::with_version(3.4);
        list_two(&mut r, "main", 0, 0);
        assert!(r.ctl.opening_initial);
        r.ctl.select_window(1, &mut r.gw);
        r.sent();
        r.ctl.reorder(vec![1, 0], &mut r.gw);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::Reorder(_)), "@0\n@1");
        assert_eq!(r.sent(), "swap-window -s @0 -t @1\r");
    }

    /// iTerm2's didSelectWindow: a window that could not be selected is not selected again.
    #[test]
    fn reorder_after_a_failed_select_selects_nothing() {
        let mut r = two_open();
        r.ctl.select_window(1, &mut r.gw);
        r.answer(Some("@0"));
        r.answer(None);
        r.sent();
        assert_eq!(reorder_sent(&mut r), "swap-window -s @0 -t @1\r");
    }

    /// The capture replies of panes 1 and 2 with `state` as each pane's line, and what opens.
    fn open_captured(flags: &str, visible: &str, layout: &str, state: &dyn Fn(u32) -> String) -> Vec<PaneOpen> {
        let row = format!("main\t@0\tbash\t80\t24\t{layout}\t{flags}\t1\t{visible}\toff");
        let mut r = Rig::with_version(3.4);
        r.lines(&["%session-changed $0 main"]);
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        let mut actions = Vec::new();
        while let Some((tag, pane, part)) = r.ctl.tags.iter().find_map(|(t, q)| match q {
            Req::Capture { pane, part, .. } => Some((*t, *pane, *part)),
            _ => None,
        }) {
            let text = if part == Part::State { state(pane) } else { String::new() };
            actions.extend(r.ctl.reply(tag, true, &text, text.as_bytes(), &mut r.gw).unwrap_or_default());
        }
        actions
            .into_iter()
            .find_map(|a| match a {
                Action::Open { panes, .. } => Some(panes),
                _ => None,
            })
            .expect("the window opened")
    }

    fn sized(pane: u32, w: u32, h: u32) -> String {
        format!("pane_id=%{pane}\tpane_width={w}\tpane_height={h}\tcursor_x=2\tcursor_y=1\thistory_scrolled=0")
    }

    const SPLIT: &str = "b25f,80x24,0,0{40x24,0,0,1,39x24,41,0,2}";

    /// A zoomed window opens unzoomed: tmux's captures are for the zoomed size, and a window
    /// that stays zoomed keeps the pane at it (iTerm2 7eacc6e43).
    #[test]
    fn zoomed_pane_restores_at_the_captured_size() {
        let panes = open_captured("*Z", "c3d0,80x24,0,0,1", SPLIT, &|p| if p == 1 { sized(p, 80, 24) } else { sized(p, 39, 24) });
        assert_eq!((panes[0].w, panes[0].h, panes[0].captured, panes[0].keep_captured), (40, 24, Some((80, 24)), true));
        assert_eq!((panes[1].captured, panes[1].keep_captured), (None, false));
        assert_eq!(panes[0].scrolled.history_scrolled, Some(0));
        let mut p = crate::pane::Pane::tmux(5, 1, 1, 40, 24);
        p.tmux_restore(&panes[0]);
        p.tmux_fit(&panes[0], (40, 24));
        assert_eq!(p.tmux_size(), Some((80, 24)));
        assert_eq!(p.screen().tmux_scrolled_count(), Some(0), "counted at the size it was loaded at");
    }

    /// A float zoomed in a window that stays zoomed: its cell in the layout is small, and it
    /// opens at its zoomed size.
    #[test]
    fn zoomed_float_in_a_zoomed_window_opens_at_its_zoomed_size() {
        let layout = r#"{"V":2,"L":{"t":"h","w":80,"h":24,"x":0,"y":0,"c":[{"t":"p","w":80,"h":24,"x":0,"y":0,"I":"%1"},{"t":"p","w":20,"h":6,"x":4,"y":4,"z":0,"I":"%2"}]}}"#;
        let panes = open_captured("*Z", r#"{"V":2,"L":{"t":"p","w":80,"h":24,"x":0,"y":0,"z":0,"I":"%2"}}"#, layout, &|p| sized(p, 80, 24));
        let float = panes.iter().find(|p| p.pane == 2).unwrap();
        assert_eq!((float.w, float.h, float.captured, float.keep_captured), (20, 6, Some((80, 24)), true));
    }

    /// Without the zoom (tmux unzooms it, or it was never zoomed there) the pane takes its
    /// cell's size once restored.
    #[test]
    fn unzoomed_window_fits_the_pane_to_its_cell() {
        let panes = open_captured("*", "", SPLIT, &|p| sized(p, 80, 24));
        assert_eq!((panes[0].captured, panes[0].keep_captured), (Some((80, 24)), false));
        let mut p = crate::pane::Pane::tmux(5, 1, 1, 40, 24);
        p.tmux_restore(&panes[0]);
        assert_eq!(p.tmux_size(), Some((80, 24)), "restored at tmux's size");
        p.tmux_fit(&panes[0], (40, 24));
        assert_eq!(p.tmux_size(), Some((40, 24)));
    }

    /// A session whose one window (panes 1 and 2) is listed with `flags` and `visible`; its
    /// captures answered. The commands sent so far, and what the open did.
    fn attach_window(v: f64, flags: &str, visible: &str) -> (Rig, String, Vec<Action>) {
        let row = format!("main\t@0\tbash\t80\t24\tb25f,80x24,0,0{{40x24,0,0,1,39x24,41,0,2}}\t{flags}\t1\t{visible}\toff");
        let mut r = Rig::with_version(v);
        r.lines(&["%session-changed $0 main"]);
        let mut sent = r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        sent += &r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        sent += &r.sent();
        let mut actions = Vec::new();
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            actions.extend(r.ctl.reply(tag, true, "", b"", &mut r.gw).unwrap_or_default());
        }
        sent += &r.sent();
        assert!(actions.iter().any(|a| matches!(a, Action::Open { .. })), "the window opened: {sent}");
        (r, sent, actions)
    }

    fn attach_zoomed(v: f64, visible: &str) -> (Rig, String, Vec<Action>) {
        attach_window(v, "*Z", visible)
    }

    /// The reply to the layout request that follows a zoomed window's open.
    fn relist_reply(r: &mut Rig, row: &str) -> Vec<Action> {
        reply_where(r, |q| matches!(q, Req::Relist), row)
    }

    #[test]
    fn a_zoomed_window_stays_zoomed_on_3_3() {
        for v in [3.3, 3.4, 3.8] {
            let (mut r, sent, _) = attach_zoomed(v, "abcd,80x24,0,0,2");
            assert!(!sent.contains("resize-pane -Z"), "{v}: {sent}");
            assert!(sent.contains("display -p -t @0 -F \"#{window_id} #{window_layout} #{window_flags} #{window_visible_layout}"), "{v}: the layout is asked for again: {sent}");
            let a = relist_reply(&mut r, "@0 b25f,80x24,0,0{40x24,0,0,1,39x24,41,0,2} *Z abcd,80x24,0,0,2 off");
            assert_eq!(a[0], Action::SelectPane(0, 2), "{v}: the named pane is active, and tmux is not told");
            assert!(matches!(&a[1], Action::Relayout { zoomed: Some(true), zoom: Some((2, 80, 24)), .. }), "{a:?}");
            assert!(!r.sent().contains("select-pane"), "tmux already has it selected");
        }
    }

    #[test]
    fn older_tmux_still_unzooms() {
        let (_, sent, _) = attach_zoomed(3.2, "abcd,80x24,0,0,2");
        assert!(sent.contains("resize-pane -Z -t @0"), "{sent}");
        assert!(!sent.contains("display -p -t @0"), "{sent}");
        let (_, sent, _) = attach_zoomed(2.8, "abcd,80x24,0,0,2");
        assert!(sent.contains("resize-pane -Z -t @0"), "{sent}");
        // No visible layout (tmux 3.8 can leave it empty): nothing names the pane.
        let (_, sent, _) = attach_zoomed(3.8, "");
        assert!(sent.contains("resize-pane -Z -t @0") && !sent.contains("display -p -t @0"), "{sent}");
    }

    #[test]
    fn a_zoom_without_a_visible_layout_names_no_pane() {
        let mut r = opened();
        r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
        for _ in 0..5 {
            r.answer(Some(""));
        }
        let a = r.lines(&[&format!("%layout-change @0 {TWO} x *Z")]);
        assert!(matches!(&a[..], [Action::Relayout { zoomed: Some(true), zoom: None, .. }]), "{a:?}");
    }

    /// Two panes open in window 0 (pane 0 and 1), at tmux 3.1.
    fn two_panes() -> Rig {
        let mut r = opened();
        r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
        for _ in 0..5 {
            r.answer(Some(""));
        }
        assert_eq!(r.ctl.windows[&0], vec![0, 1]);
        r.sent();
        r
    }

    #[test]
    fn a_zoomed_grid_survives_a_layout_update() {
        let mut r = two_panes();
        // Pane 1 is zoomed: the window's layout still holds the hidden split's 39 columns, and the
        // zoomed pane keeps the whole window's size.
        let a = r.lines(&[&format!("%layout-change @0 {TWO} abcd,80x24,0,0,1 *Z")]);
        let [Action::SelectPane(0, 1), Action::Relayout { node, zoom, .. }] = &a[..] else { panic!("{a:?}") };
        assert_eq!(*zoom, Some((1, 80, 24)));
        assert_eq!(tmux_layout::sizes(node)[1], (1, 39, 24), "the split's size is still in the layout");
    }

    #[test]
    fn resizing_with_a_zoomed_pane_does_not_oscillate() {
        let mut r = two_panes();
        r.lines(&[&format!("%layout-change @0 {TWO} abcd,80x24,0,0,1 *Z")]);
        r.sent();
        // tmux unzooms to resize and zooms again: the transient unzoom fits nothing, it asks.
        let a = r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
        assert!(a.is_empty(), "{a:?}");
        assert!(r.sent().starts_with("display -p -t @0 -F"), "the layout is asked for");
        let a = relist_reply(&mut r, &format!("@0 {TWO} *Z abcd,80x24,0,0,1 off"));
        assert!(matches!(&a[..], [Action::SelectPane(0, 1), Action::Relayout { zoomed: Some(true), .. }]), "{a:?}");
        // A real unzoom (the answer says unzoomed) shows as one.
        r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
        let a = relist_reply(&mut r, &format!("@0 {TWO} * {TWO} off"));
        assert!(matches!(&a[..], [Action::Relayout { zoomed: Some(false), .. }]), "{a:?}");
        // Sizes asked for in answer to layout changes that flip back and forth stop.
        r.sent();
        let mut sent = Vec::new();
        for w in [196, 193, 196, 193, 196] {
            r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
            r.ctl.tabs_resized(&[(0, (w, 43))], true, &mut r.gw);
            sent.push(r.sent());
            if !sent.last().unwrap().is_empty() {
                r.answer(Some(""));
            }
        }
        assert!(sent[0].starts_with("resize-window -x 196") && sent[1].starts_with("resize-window -x 193") && sent[2].starts_with("resize-window -x 196"), "{sent:?}");
        assert_eq!(sent[3], "", "the third return is refused: {sent:?}");
        assert_eq!(sent[4], "");
        // A user resize (no layout change before it) is never refused.
        r.ctl.tabs_resized(&[(0, (193, 43))], false, &mut r.gw);
        assert!(r.sent().starts_with("resize-window -x 193"));
    }

    #[test]
    fn a_user_resize_after_a_quiet_layout_change_is_never_refused() {
        let mut r = two_panes();
        // tmux echoes a layout after a user resize; the tab size did not change, so no report.
        // An intervening layout change that adds panes defers its relayout while a user resize
        // still passes false and is never refused.
        r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
        for w in [196, 193, 196, 193, 196, 193] {
            r.ctl.tabs_resized(&[(0, (w, 43))], false, &mut r.gw);
            assert!(r.sent().contains(&format!("resize-window -x {w}")), "{w}");
            r.answer(Some(""));
        }
        assert_eq!(r.ctl.retry_due, None);
    }

    #[test]
    fn a_refused_size_request_is_retried() {
        let mut r = two_panes();
        for w in [196, 193, 196, 193] {
            r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
            r.ctl.tabs_resized(&[(0, (w, 43))], true, &mut r.gw);
            // A command nobody sent has no reply to answer.
            if !r.sent().is_empty() {
                r.answer(Some(""));
            }
        }
        let due = r.ctl.retry_due.expect("a retry is due");
        assert!((due - (crate::tmux_sizes::INTERVAL + 0.25)).abs() < 1e-9, "{due}");
        assert!(r.ctl.next_due().is_some_and(|d| d <= due), "the app wakes for it");
        r.ctl.poll(2.0, &mut r.gw);
        assert!(!r.sent().contains("resize-window"), "the interval has not passed");
        r.ctl.poll(due, &mut r.gw);
        let sent = r.sent();
        assert!(sent.contains("resize-window -x 193"), "the refused size goes once the guard has forgotten: {sent:?} {:?}", r.ctl.window_sizes);
        assert_eq!(r.ctl.retry_due, None);
        // A loop that goes on does not retry again until something resets the guard.
        r.answer(Some(""));
        for w in [196, 193, 196, 193, 196, 193] {
            r.lines(&[&format!("%layout-change @0 {TWO} {TWO} *")]);
            r.ctl.tabs_resized(&[(0, (w, 43))], true, &mut r.gw);
            // A command nobody sent has no reply to answer.
            if !r.sent().is_empty() {
                r.answer(Some(""));
            }
        }
        assert_eq!(r.ctl.retry_due, None, "one retry per reset");
        // A zoom toggle resets the guard.
        r.ctl.zoom(0, &mut r.gw);
        assert!(r.ctl.guard.retry_after_refusal());
    }

    /// tmux 3.8 pins each window before setting the client size, growing single-pane windows
    /// smaller than the client size to the profile size and relisting so the window opens larger.
    #[test]
    fn tmux_3_8_opens_at_the_profile_size() {
        let mut r = Rig::with_version(3.8);
        r.ctl.client = (120, 40);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        let list = r.sent();
        assert!(!list.contains("refresh-client -C 120,40"), "client size waits until windows are pinned: {list}");
        assert!(list.contains("list-windows -F"), "{list}");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), ONE_PANE);
        let pin = r.sent();
        let (grow, client, relist) = (
            pin.find("refresh-client -C @0:120x40").expect("pins and grows @0"),
            pin.find("refresh-client -C 120,40\r").or_else(|| pin.find("refresh-client -C 120,40;")).expect("client size goes out last"),
            pin.find("list-windows -F").expect("relists after growing @0"),
        );
        assert!(grow < client && client < relist, "grow before client size before relist: {pin}");
    }

    #[test]
    fn attaching_in_tabs_mode_does_not_grow_split_windows() {
        let row = format!("main\t@0\tbash\t80\t24\t{TWO}\t*\t1\t{TWO}\toff");
        let mut r = Rig::with_version(3.8);
        r.ctl.prefs.open_in = OpenIn::TabsInAttachingWindow;
        r.ctl.client = (100, 30);
        r.lines(&["%session-changed $0 main"]);
        let mut sent = r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            r.ctl.reply(tag, true, "", b"", &mut r.gw);
        }
        sent += &r.sent();
        // Split windows are pinned at their existing 80x24 size before refresh-client -C 100,30.
        let pin = sent.find("refresh-client -C @0:80x24").expect("split window pinned at 80x24");
        let client = sent.find("refresh-client -C 100,30").expect("deferred client size");
        assert!(pin < client, "pinned before client size: {sent}");
        assert_eq!(r.ctl.windows[&0], vec![0, 1]);
        r.ctl.tabs_resized(&[(0, (78, 22))], false, &mut r.gw);
        assert_eq!(r.sent(), "refresh-client -C @0:78x22\r");
    }

    #[test]
    fn floats_keep_their_place_on_attach_past_column_80() {
        let json_layout = r#"{"V":2,"L":{"t":"h","w":140,"h":40,"x":0,"y":0,"c":[{"t":"p","I":"%0","w":140,"h":40,"x":0,"y":0},{"t":"p","I":"%1","w":30,"h":10,"x":105,"y":12,"z":0}]}}"#;
        let row = format!("main\t@0\tbash\t140\t40\t{json_layout}\t*\t1\t{json_layout}\toff");
        let mut r = Rig::with_version(3.8);
        r.ctl.client = (80, 24);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        let sent = r.sent();
        assert!(sent.contains("refresh-client -C 140,40"), "largest pinned size before pin: {sent}");
        assert!(sent.contains("refresh-client -C @0:140x40"), "window pinned at 140x40: {sent}");
        assert!(sent.contains("refresh-client -C 80,24"), "client size follows pins: {sent}");
        assert!(r.ctl.supports_floating_panes);
        assert!(sent.contains("#{pane-border-lines}"), "subscribed to pane-border-lines: {sent}");
        // Drain capture requests to finish opening.
        let mut open_action = None;
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            for act in r.ctl.reply(tag, true, "", b"", &mut r.gw).unwrap_or_default() {
                if matches!(act, Action::Open { .. }) {
                    open_action = Some(act);
                }
            }
        }
        let Some(Action::Open { floats, .. }) = open_action else { panic!("expected Open") };
        assert_eq!(floats.len(), 1);
        assert_eq!(floats[0].x, 105);
    }

    #[test]
    fn resizing_a_tmux_float_asks_tmux() {
        let json_layout = r#"{"V":2,"L":{"t":"h","w":100,"h":40,"x":0,"y":0,"c":[{"t":"p","I":"%0","w":50,"h":40,"x":0,"y":0},{"t":"p","I":"%1","w":49,"h":40,"x":51,"y":0},{"t":"p","I":"%2","w":30,"h":10,"x":10,"y":5,"z":0}]}}"#;
        let row = format!("main\t@0\tbash\t100\t40\t{json_layout}\t*\t1\t{json_layout}\toff");
        let mut r = Rig::with_version(3.8);
        r.ctl.client = (100, 40);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            r.ctl.reply(tag, true, "", b"", &mut r.gw);
        }
        r.sent();
        r.ctl.resize_floating_pane(2, 3, -2, 4, -1, &mut r.gw);
        assert_eq!(r.sent(), "move-pane -t \"%2\" -R 3 -U 2; resize-pane -t \"%2\" -R 4 -U 1\r");
        r.ctl.resize_floating_pane(2, -1, 2, -3, 5, &mut r.gw);
        assert_eq!(r.sent(), "move-pane -t \"%2\" -L 1 -D 2; resize-pane -t \"%2\" -L 3 -D 5\r");
        // Divider drag on a window with floats falls back to resize-pane instead of select-layout.
        r.ctl.move_divider(0, &[0], 5, true, &mut r.gw);
        let div = r.sent();
        assert!(div.starts_with("resize-pane -R -t \"%0\" 5;"), "no select-layout when floats exist: {div}");
    }

    #[test]
    fn borderless_subscription_and_floats_only_window() {
        let floats_only = r#"{"V":2,"L":{"t":"p","I":"%1","w":30,"h":10,"x":5,"y":2,"z":0}}"#;
        let row = format!("main\t@0\tbash\t80\t24\t{floats_only}\t*\t1\t{floats_only}\toff");
        let mut r = Rig::with_version(3.8);
        r.ctl.client = (80, 24);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        let sent = r.sent();
        let sub_cmd = sent
            .lines()
            .flat_map(|l| l.split("; "))
            .find(|c| c.contains("#{pane-border-lines}"))
            .expect("subscribed to pane-border-lines");
        let sub_id = sub_cmd.split('\'').nth(1).and_then(|s| s.split(':').next()).expect("sub id").to_string();

        let mut open_action = None;
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            for act in r.ctl.reply(tag, true, "", b"", &mut r.gw).unwrap_or_default() {
                if matches!(act, Action::Open { .. }) {
                    open_action = Some(act);
                }
            }
        }
        r.gw.accept_notifications();
        let Some(Action::Open { node, floats, panes, .. }) = open_action else { panic!("expected Open") };
        assert!(tmux_layout::is_floats_only(&node));
        assert_eq!(floats.len(), 1);
        assert_eq!(floats[0].pane, 1);
        assert_eq!(panes.len(), 1);

        let line = format!("%subscription-changed {sub_id} $0 @0 0 %1 : none");
        let border = r.lines(&[&line]);
        assert_eq!(border, vec![Action::PaneBorderChanged { window: 0, pane: 1, borderless: true }]);
        assert!(r.ctl.pane_is_borderless(1));

        let line = format!("%subscription-changed {sub_id} $0 @0 0 %1 : single");
        let border = r.lines(&[&line]);
        assert_eq!(border, vec![Action::PaneBorderChanged { window: 0, pane: 1, borderless: false }]);
        assert!(!r.ctl.pane_is_borderless(1));

        r.sent();
        let tag = r.ctl.new_floating_pane_near_pane(1, &mut r.gw);
        assert_eq!(r.sent(), "new-pane -P -F '#{pane_id}' -t \"%1\"\r");
        let reply = r.ctl.reply(tag, true, "%2\n", b"%2\n", &mut r.gw).unwrap();
        assert_eq!(reply, vec![Action::NewFloatingPaneReply { tag, pane: Some(2) }]);

        r.ctl.tile_floating_pane(1, &mut r.gw);
        r.ctl.float_tiled_pane(0, &mut r.gw);
        r.ctl.raise_floating_pane(1, true, &mut r.gw);
        r.ctl.raise_floating_pane(1, false, &mut r.gw);
        let cmds = r.sent();
        assert!(cmds.contains("join-pane -s \"%1\" -t \"%1\""));
        assert!(cmds.contains("break-pane -W -s \"%0\""));
        assert!(cmds.contains("move-pane -t \"%1\" -z 0"));
        assert!(cmds.contains("move-pane -t \"%1\" -z 9999"));
    }

    /// Layouts as tmux 3.8b sends them: a tiled %1 and a float %2, and with %3 (`new-pane -A`,
    /// kept in front). The zoomed float has no z-index in the visible layout.
    const FLOAT_ONE: &str = r#"{"V":2,"L":{"t":"h","w":100,"h":40,"x":0,"y":0,"c":[{"t":"p","I":"%1","w":100,"h":40,"x":0,"y":0},{"t":"p","I":"%2","w":26,"h":6,"x":12,"y":7,"a":true,"z":0}]}}"#;
    const FLOAT_ONE_ZOOMED: &str = r#"{"V":2,"L":{"t":"p","I":"%2","w":100,"h":40,"x":0,"y":0,"a":true}}"#;
    const FLOAT_TWO: &str = r#"{"V":2,"L":{"t":"h","w":100,"h":40,"x":0,"y":0,"c":[{"t":"p","I":"%1","w":100,"h":40,"x":0,"y":0},{"t":"p","I":"%3","w":18,"h":3,"x":51,"y":21,"a":true,"z":0},{"t":"p","I":"%2","w":26,"h":6,"x":12,"y":7,"z":1}]}}"#;
    const FLOAT_TWO_ZOOMED: &str = r#"{"V":2,"L":{"t":"v","w":100,"h":40,"x":0,"y":0,"c":[{"t":"p","I":"%2","w":100,"h":40,"x":0,"y":0},{"t":"p","I":"%3","w":18,"h":3,"x":51,"y":21,"a":true,"z":0}]}}"#;

    /// Answers every capture, and what that did.
    fn answer_captures(r: &mut Rig) -> Vec<Action> {
        let mut a = Vec::new();
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            a.extend(r.ctl.reply(tag, true, "", b"", &mut r.gw).unwrap_or_default());
        }
        a
    }

    /// A 3.8 session whose one window is listed with `flags` and these layouts, opened.
    fn open_floats(flags: &str, layout: &str, visible: &str) -> Rig {
        let row = format!("main\t@0\tbash\t100\t40\t{layout}\t{flags}\t1\t{visible}\toff");
        let mut r = Rig::with_version(3.8);
        r.ctl.client = (100, 40);
        r.lines(&["%session-changed $0 main"]);
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        answer_captures(&mut r);
        r.gw.accept_notifications();
        r
    }

    #[test]
    fn tab_follows_tmux_to_its_active_float_after_attach() {
        let mut r = open_floats("*Z", FLOAT_TWO, FLOAT_TWO_ZOOMED);
        r.sent();
        let a = relist_reply(&mut r, &format!("@0 {FLOAT_TWO} *Z {FLOAT_TWO_ZOOMED} off"));
        assert_eq!(a.first(), Some(&Action::SelectPane(0, 3)), "the float in front is active, not the zoomed one: {a:?}");
        assert!(matches!(a.get(1), Some(Action::Relayout { zoomed: Some(true), zoom: Some((2, 100, 40)), .. })), "{a:?}");
        assert!(!r.sent().contains("select-pane"), "tmux already has it selected");
    }

    #[test]
    fn layout_change_adding_panes_keeps_the_zoom_flag() {
        let mut r = open_floats("*", FLOAT_ONE, FLOAT_ONE);
        let mut a = r.lines(&[&format!("%layout-change @0 {FLOAT_TWO} {FLOAT_TWO_ZOOMED} *Z")]);
        a.extend(answer_captures(&mut r));
        let Some(Action::Relayout { added, zoomed, zoom, .. }) = a.iter().find(|a| matches!(a, Action::Relayout { .. })) else { panic!("{a:?}") };
        assert_eq!(added.iter().map(|p| p.pane).collect::<Vec<_>>(), vec![3]);
        assert_eq!((*zoomed, *zoom), (Some(true), Some((2, 100, 40))));
    }

    /// The zoomed float alone, as tmux 3.8b shows it: its size is the window's.
    #[test]
    fn zoomed_float_alone_is_the_zoomed_pane() {
        let mut r = open_floats("*", FLOAT_ONE, FLOAT_ONE);
        let a = r.lines(&[&format!("%layout-change @0 {FLOAT_ONE} {FLOAT_ONE_ZOOMED} *Z")]);
        assert!(a.iter().any(|a| matches!(a, Action::Relayout { zoom: Some((2, 100, 40)), .. })), "{a:?}");
    }

    #[test]
    fn zoomed_tmux_float_reports_zoom_size() {
        let unzoomed = r#"{"V":2,"L":{"t":"h","w":100,"h":40,"x":0,"y":0,"c":[{"t":"p","I":"%0","w":100,"h":40,"x":0,"y":0},{"t":"p","I":"%1","w":30,"h":10,"x":10,"y":5,"z":0}]}}"#;
        let zoomed_vis = r#"{"V":2,"L":{"t":"p","I":"%1","w":100,"h":40,"x":0,"y":0,"z":0}}"#;
        let row = format!("main\t@0\tbash\t100\t40\t{unzoomed}\t*\t1\t{unzoomed}\toff");
        let mut r = Rig::with_version(3.8);
        r.ctl.client = (100, 40);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &row);
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            r.ctl.reply(tag, true, "", b"", &mut r.gw);
        }
        r.gw.accept_notifications();
        let line = format!("%layout-change @0 {unzoomed} {zoomed_vis} *Z");
        let actions = r.lines(&[&line]);
        let relayout = actions.iter().find(|a| matches!(a, Action::Relayout { .. })).expect("Relayout");
        let Action::Relayout { floats, visible_floats, zoomed, zoom, .. } = relayout else { unreachable!() };
        assert_eq!(*zoomed, Some(true));
        assert_eq!(*zoom, Some((1, 100, 40)));
        assert_eq!(floats.len(), 1);
        assert_eq!(visible_floats.as_ref().map(|v| v.iter().map(|f| f.pane).collect::<Vec<_>>()), Some(vec![1]));
    }

    #[test]
    fn a_divider_drag_ends_where_it_showed() {
        let mut r = two_panes();
        // The cell before the divider grows by 5, the one after shrinks by 5.
        r.ctl.move_divider(0, &[0], 5, true, &mut r.gw);
        let sent = r.sent();
        let layout = sent.strip_prefix("select-layout -t @0 \"").and_then(|r| r.split_once("\"; list-windows")).map(|(l, _)| l.to_string()).unwrap_or_else(|| panic!("{sent}"));
        assert_eq!(tmux_layout::sizes(&tmux_layout::parse(&layout).unwrap()), vec![(0, 45, 24), (1, 34, 24)]);
        assert_eq!(tmux_layout::checksum(&layout[5..]), layout, "tmux's checksum");
        // Another drag before tmux answers is not built from the layout this one replaces.
        r.ctl.move_divider(0, &[0], 2, true, &mut r.gw);
        assert!(r.sent().starts_with("resize-pane -R -t \"%0\" 2; list-windows"));
        r.answer(Some(""));
        r.answer(Some(""));
        r.answer(Some(""));
        r.answer(Some(""));
        r.sent();
        // tmux refuses the layout: the layout is asked for again.
        r.ctl.move_divider(0, &[0], 5, true, &mut r.gw);
        r.sent();
        r.answer(None);
        assert!(r.sent().starts_with("display -p -t @0 -F"), "the window shows tmux's layout again");
        // A divider no cell of the layout has before it: nothing can address it, tmux's layout is shown.
        r.answer(Some(""));
        r.ctl.move_divider(0, &[1], 3, true, &mut r.gw);
        assert!(r.sent().starts_with("display -p -t @0 -F"));
    }

    /// tmux is expected to end control mode after a detach, or after a kill-window when no hidden
    /// window keeps the session: a buried gateway then comes back (iTerm2 8bf82e429).
    #[test]
    fn exit_is_expected_after_a_detach_or_the_last_kill() {
        let mut r = opened();
        assert!(!r.ctl.exit_expected(&r.gw));
        r.ctl.kill_window(0, &mut r.gw);
        assert!(r.ctl.exit_expected(&r.gw), "the kill took the last window");
        r.lines(&["%session-changed $2 other"]);
        assert!(!r.ctl.exit_expected(&r.gw), "another session is a new start");
        let mut r = opened();
        r.ctl.hidden.insert(5);
        r.ctl.kill_window(0, &mut r.gw);
        assert!(!r.ctl.exit_expected(&r.gw), "a hidden window keeps the session alive");
        let mut r = opened();
        r.gw.detach();
        assert!(r.ctl.exit_expected(&r.gw), "a detach went out");
    }

    #[test]
    fn attach_picks_it_up() {
        let w = crate::workgroup::presets::coding_agent_plus_diff();
        let skel = crate::workgroup::TmuxSkeleton::from_workgroup(&w).unwrap();
        let rec = crate::tmux_persist::WgInstanceRecord {
            version: crate::tmux_persist::WG_VERSION,
            workgroup_id: w.unique_identifier.clone(),
            git_base: "main".into(),
            skeleton: skel,
            code_review_model: None,
            unknown_fields: Default::default(),
        };
        let inst_id = "wg-11111111-1111-1111-1111-111111111111";
        let opt = crate::tmux_persist::wg_instance_option_name(inst_id);
        let leader_tag = crate::tmux_persist::WgPaneTag { instance_id: inst_id.into(), position: 0, waiting: false }.encode();
        let peer_tag = crate::tmux_persist::WgPaneTag { instance_id: inst_id.into(), position: 1, waiting: true }.encode();
        let parked_tag = crate::tmux_persist::WgParkedTag { instance_id: inst_id.into() }.encode();

        let row_open = format!("main\t@0\tbash\t80\t24\tb25d,80x24,0,0,0\t*\t1\tb25d,80x24,0,0,0\toff\t");
        let row_parked = format!("main\t@1\tpeer\t80\t24\tb25d,80x24,0,0,1\t\t0\tb25d,80x24,0,0,1\toff\t{parked_tag}");

        let mut r = Rig::with_version(3.2);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        reply_where(&mut r, |q| matches!(q, Req::ShowSize), "");
        reply_where(&mut r, |q| matches!(q, Req::ListWindows), &format!("{row_open}\n{row_parked}"));
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { .. })).map(|(t, _)| *t) {
            r.ctl.reply(tag, true, "", b"", &mut r.gw);
        }
        // Only @0 opens as a tab; @1 is parked and stays hidden.
        assert!(r.ctl.windows.contains_key(&0));
        assert!(!r.ctl.windows.contains_key(&1));
        assert!(r.ctl.is_parked_window(1));

        let sent = r.sent();
        assert!(sent.contains("show -q -t $0"), "{sent}");
        assert!(sent.contains(crate::tmux_persist::WG_PANE_OPTION), "{sent}");
        assert!(sent.contains(crate::tmux_persist::WG_PARKED_OPTION), "{sent}");

        reply_where(&mut r, |q| matches!(q, Req::WgShow), &format!("{opt} {}", rec.encode()));
        reply_where(&mut r, |q| matches!(q, Req::WgPanes), &format!("%0 @0 80x24 {leader_tag}\n%1 @1 80x24 {peer_tag}"));
        let actions = reply_where(&mut r, |q| matches!(q, Req::WgWindows), &format!("@0 \n@1 {parked_tag}"));
        let derived = actions.iter().find_map(|a| match a {
            Action::WorkgroupsDerived(d) => Some(d),
            _ => None,
        }).expect("WorkgroupsDerived emitted");

        let steps = crate::tmux_persist::plan_wg_adoption(derived, &[w.clone()], &Default::default());
        assert_eq!(steps.len(), 1);
        match &steps[0] {
            crate::tmux_persist::WgAdoptionStep::Adopt(a) => {
                assert_eq!(a.instance_id, inst_id);
                assert_eq!(a.leader_pane_id, 0);
                assert_eq!(a.git_base, "main");
                assert_eq!(a.peer_pane_ids.get(&w.sessions[1].unique_identifier), Some(&1));
                assert_eq!(a.active_config_id, w.sessions[0].unique_identifier);
            }
            other => panic!("expected Adopt, got {other:?}"),
        }
    }

    #[test]
    fn shell_integration_loads_inside_tmux() {
        for f in crate::ssh_inject::FILES.iter().chain(crate::ssh_inject::LOCAL_ONLY.iter()) {
            if f.name.starts_with("iterm2_shell_integration.") {
                let text = std::str::from_utf8(f.bytes).expect("utf8");
                assert!(text.contains("ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX"), "{}", f.name);
                assert!(text.contains("screen-256color"), "{}", f.name);
                if matches!(f.name, "iterm2_shell_integration.bash" | "iterm2_shell_integration.zsh") {
                    assert!(text.contains(r#"printf "\033]1337;SetUserVar=%s=%s\007""#), "{} writes SetUserVar whole", f.name);
                }
            }
        }
        let script = crate::tmux_persist::wg_member_script("", Some("/tmp/my dir"), "wg-1");
        assert_eq!(script, "export ITERM_WORKGROUP_ID='wg-1'; cd '/tmp/my dir' 2>/dev/null; exec \"${SHELL:-/bin/sh}\" -l");
        let cmd = crate::tmux_persist::wg_encoded_command(&script);
        assert!(cmd.starts_with("/bin/sh -c 'eval \"$(printf \""));

        if !crate::platform::IS_WINDOWS {
            let td = crate::test_tmp::TempDir::new("tmux-si");
            let bash_si = crate::ssh_inject::FILES.iter().find(|f| f.name == "iterm2_shell_integration.bash").unwrap().bytes;
            let script_path = td.path().join("si.bash");
            let judged = crate::localfs::LocalPath::judge(&script_path).expect("temp script local");
            crate::localfs::write(&judged, bash_si).expect("write si.bash");

            let run_bash = |envs: &[(&str, &str)]| -> Option<bool> {
                let mut cmd = std::process::Command::new("/bin/bash");
                cmd.args(["--norc", "--noprofile", "+m", "-i", "-c", "source \"$1\"; echo \"LOADED=[$ITERM_SHELL_INTEGRATION_INSTALLED]\"", "x"])
                    .arg(&script_path)
                    .stdin(std::process::Stdio::null())
                    .env_clear()
                    .env("HOME", td.path())
                    .env("PATH", "/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
                    .env("LANG", "en_US.UTF-8");
                #[cfg(unix)]
                {
                    use std::os::unix::process::CommandExt;
                    // SAFETY: setsid is async-signal-safe and detaches the test shell from the runner's tty.
                    unsafe {
                        cmd.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
                    }
                }
                for (k, v) in envs {
                    cmd.env(k, v);
                }
                let out = match cmd.output() {
                    Ok(o) => o,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                    Err(e) => panic!("bash failed: {e}"),
                };
                Some(String::from_utf8_lossy(&out.stdout).contains("LOADED=[Yes]"))
            };

            if let Some(loaded) = run_bash(&[("TERM", "tmux-256color"), ("TMUX", "/tmp/tmux-501/default,123,0"), ("TERM_PROGRAM", "tmux")]) {
                assert!(loaded, "in a tmux pane");
                assert_eq!(run_bash(&[("TERM", "tmux-256color")]), Some(true), "ssh from tmux pane");
                assert_eq!(run_bash(&[("TERM", "screen"), ("TMUX", "/tmp/tmux-501/default,123,0"), ("TERM_PROGRAM", "tmux")]), Some(true), "tmux with screen TERM");
                assert_eq!(run_bash(&[("TERM", "screen-256color")]), Some(true), "screen-256color");
                assert_eq!(run_bash(&[("TERM", "screen"), ("STY", "123.ttys001.host")]), Some(false), "GNU screen skipped");
                assert_eq!(run_bash(&[("TERM", "screen"), ("ITERM_ENABLE_SHELL_INTEGRATION_WITH_TMUX", "1")]), Some(true), "forced in screen");
                assert_eq!(run_bash(&[("TERM", "linux"), ("TMUX", "/tmp/tmux-501/default,123,0")]), Some(false), "linux skipped");
                assert_eq!(run_bash(&[("TERM", "dumb"), ("TMUX", "/tmp/tmux-501/default,123,0")]), Some(false), "dumb skipped");
            }
        }
    }

    /// A rig at `v` with a session, the attacher started, every command it sent.
    fn attacher_sent(v: f64) -> String {
        let mut r = Rig::with_version(v);
        r.lines(&["%session-changed $0 main"]);
        let mut all = r.sent();
        r.ctl.start_workgroup_attacher(&mut r.gw);
        all.push_str(&r.sent());
        all
    }

    #[test]
    fn workgroup_attacher_makes_no_all_pane_subscription_before_3_7() {
        let sent = attacher_sent(3.4);
        assert!(!sent.contains(":%*:") && !sent.contains(":@*:"), "{sent}");
        assert!(sent.contains("@iterm2_wg"), "workgroups are still read once: {sent}");
    }

    #[test]
    fn workgroup_attacher_subscribes_on_3_7() {
        let sent = attacher_sent(3.7);
        assert!(sent.contains(":%*:"), "{sent}");
    }

    #[test]
    fn all_targets_gate_is_3_7() {
        assert!(!allows_all_targets_subscription(None));
        assert!(!allows_all_targets_subscription(Some(3.6)));
        assert!(allows_all_targets_subscription(Some(3.7)));
        assert!(allows_all_targets_subscription(Some(3.8)));
    }

    #[test]
    fn no_all_target_subscription_anywhere_before_3_7() {
        for v in [3.2, 3.4, 3.6] {
            let sent = attacher_sent(v);
            assert!(!sent.contains(":%*:") && !sent.contains(":@*:"), "{v}: {sent}");
            let mut r = Rig::with_version(v);
            r.ctl.supports_floating_panes = false;
            r.ctl.note_layout_format(0, "{\"x\":1}", &mut r.gw);
            r.ctl.subscribe_pane_border_lines(&mut r.gw);
            let sent = r.sent();
            assert!(!sent.contains(":%*:") && !sent.contains(":@*:"), "{v}: {sent}");
        }
        // Every subscribe_command call site outside tests: all-target ones must be gated.
        let src = include_str!("tmux_controller.rs");
        let body = src.split("\nmod tests {").next().unwrap();
        assert_eq!(ungated_all_target_subscriptions(body), Vec::<usize>::new());
    }

    /// The 1-based lines of all-target `subscribe_command` calls with no gate call in code
    /// (not a comment) on the 12 lines before them.
    fn ungated_all_target_subscriptions(body: &str) -> Vec<usize> {
        let lines: Vec<&str> = body.lines().collect();
        let code = |l: &str| !l.trim_start().starts_with("//");
        let mut bad = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if code(l) && l.contains("subscribe_command(") && (l.contains("\"%*\"") || l.contains("\"@*\"")) {
                let gated = lines[i.saturating_sub(12)..i].iter().any(|b| code(b) && b.contains("allows_all_targets_subscription("));
                if !gated {
                    bad.push(i + 1);
                }
            }
        }
        bad
    }

    #[test]
    fn the_gate_scan_needs_a_real_gate_close_by() {
        let call = "    let cmd = crate::tmux_monitor::subscribe_command(&id, \"%*\", \"#{x}\");\n";
        let gate = "    if !allows_all_targets_subscription(self.version) { return; }\n";
        assert_eq!(ungated_all_target_subscriptions(&format!("{gate}{call}")), Vec::<usize>::new());
        assert_eq!(ungated_all_target_subscriptions(&format!("    // allows_all_targets_subscription( is checked by the caller\n{call}")), vec![2], "a comment is no gate");
        let far = format!("{gate}{}{call}", "    let x = 1;\n".repeat(12));
        assert_eq!(ungated_all_target_subscriptions(&far), vec![14], "a gate 13 lines up belongs to other code");
        let wide = format!("{gate}    let s = \"{}\";\n{call}", "\u{e9}".repeat(400));
        assert_eq!(ungated_all_target_subscriptions(&wide), Vec::<usize>::new(), "non-ASCII text is never sliced");
        assert_eq!(ungated_all_target_subscriptions(&format!("    // {}", call.trim_start())), Vec::<usize>::new(), "a commented-out call is not a call");
    }

    #[test]
    fn supports_subscriptions_rejects_psmux() {
        let mut gw = Gateway::new("\r");
        gw.enable_writes();
        let mut ctl = Controller::new(100);
        ctl.psmux = true;
        ctl.version_known(Some(3.4), false, false, &mut gw);
        gw.take_writes();
        assert!(!ctl.supports_subscriptions());
        ctl.start_workgroup_attacher(&mut gw);
        ctl.refresh_workgroups(&mut gw);
        assert_eq!(String::from_utf8_lossy(&gw.take_writes()), "");
    }

    #[test]
    fn vars_set_before_the_peer_exists_apply() {
        use base64::Engine as _;
        let mut r = Rig::with_version(3.4);
        r.lines(&["%session-changed $0 main"]);
        r.gw.accept_notifications();
        r.sent();
        let parked_tag = crate::tmux_persist::WgParkedTag { instance_id: "I".into() }.encode();

        // %window-add arrives for a new parked peer's window; shell emits SetUserVar before DisplayOne returns.
        r.lines(&["%window-add @9"]);
        let sent = r.sent();
        assert!(sent.contains("display -p -F"), "{sent}");
        let encoded = base64::engine::general_purpose::STANDARD.encode("new");
        let seq = format!("\x1b]1337;SetUserVar=host_name={encoded}\x07");
        r.ctl.note(Note::Output { pane: 5, data: seq.into_bytes() }, &mut r.gw);

        let layout = "af3d,80x24,0,0,5";
        let row = format!("main\t@9\tzsh\t80\t24\t{layout}\t\t0\t{layout}\toff\t{parked_tag}");
        reply_where(&mut r, |q| matches!(q, Req::DisplayOne(9)), &row);
        assert!(r.ctl.is_parked_window(9));
        assert!(!r.ctl.windows.contains_key(&9));
        assert!(!r.ctl.dropped.is_awaiting(9), "parked window must stop awaiting its layout");

        let mut open_actions = Vec::new();
        while let Some(tag) = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Capture { opener: _, pane: 5, .. })).map(|(t, _)| *t) {
            open_actions.extend(r.ctl.reply(tag, true, "", b"", &mut r.gw).unwrap_or_default());
        }
        assert!(open_actions.iter().any(|a| matches!(a, Action::OpenParked { window: 9, panes } if panes.len() == 1 && panes[0].user_vars.get("user.host_name").map(String::as_str) == Some("new"))));
        let sent = r.sent();
        assert!(sent.contains("set -p -t %5 @uservars"), "user var must sync back to tmux: {sent}");

        // Live write while an opening buried peer captures wins over both @uservars and earlier dropped tokens.
        r.lines(&["%window-add @10"]);
        let layout2 = "af3d,80x24,0,0,6";
        let row2 = format!("main\t@10\tzsh\t80\t24\t{layout2}\t\t0\t{layout2}\toff\t{parked_tag}");
        reply_where(&mut r, |q| matches!(q, Req::DisplayOne(10)), &row2);
        let stale_enc = base64::engine::general_purpose::STANDARD.encode("dropped_first");
        r.ctl.note(Note::Output { pane: 6, data: format!("\x1b]1337;SetUserVar=host_name={stale_enc}\x07").into_bytes() }, &mut r.gw);
        let mut live = BTreeMap::new();
        live.insert("user.host_name".into(), "live".into());
        r.ctl.sync_user_vars(6, &live, &mut r.gw);

        let mut open2 = Vec::new();
        while let Some((tag, part)) = r.ctl.tags.iter().find_map(|(t, q)| match q {
            Req::Capture { pane: 6, part, .. } => Some((*t, *part)),
            _ => None,
        }) {
            let reply_text = if part == Part::UserVars {
                let mut old_vars = BTreeMap::new();
                old_vars.insert("user.host_name".into(), "from_tmux".into());
                crate::tmux_persist::user_vars_value(&old_vars)
            } else {
                String::new()
            };
            open2.extend(r.ctl.reply(tag, true, &reply_text, b"", &mut r.gw).unwrap_or_default());
        }
        let opened = open2.into_iter().find_map(|a| match a {
            Action::OpenParked { panes, .. } => panes.into_iter().next(),
            _ => None,
        }).expect("OpenParked");
        assert_eq!(opened.user_vars.get("user.host_name").map(String::as_str), Some("live"));
        assert!(!String::from_utf8_lossy(&opened.deferred).contains("SetUserVar=host_name"), "overridden token must be stripped from deferred bytes");
    }

    #[test]
    fn wg_removal_retries_leader_query_once_and_failed_select_clears_tmux_current() {
        let mut r = Rig::with_version(3.4);
        r.lines(&["%session-changed $0 main"]);
        r.gw.accept_notifications();
        r.sent();
        r.ctl.tmux_current = Some(7);
        r.ctl.windows.insert(7, vec![3]);
        r.ctl.select_window(7, &mut r.gw);
        let sel_tag = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::Selected { .. })).map(|(t, _)| *t).unwrap();
        r.ctl.reply(sel_tag, false, "can't find pane: %3", b"", &mut r.gw);
        assert_eq!(r.ctl.tmux_current, None, "failed select clears tmux_current so a later select is not suppressed");

        r.ctl.remove_workgroup_from_server("wg-1", Some(10), &mut r.gw);
        let leader_tag = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::WgLeaderWindow { retried: false, .. })).map(|(t, _)| *t).unwrap();
        r.sent();
        r.ctl.reply(leader_tag, false, "temporary failure", b"", &mut r.gw);
        let sent = r.sent();
        assert!(sent.contains("list-panes -s -t $0"), "must retry leader window query once: {sent}");
        let retry_tag = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::WgLeaderWindow { retried: true, .. })).map(|(t, _)| *t).unwrap();
        let parked = crate::tmux_persist::WgParkedTag { instance_id: "wg-1".into() }.encode();
        r.ctl.reply(retry_tag, true, &format!("%10 @12 1 {parked}"), b"", &mut r.gw);
        assert!(!r.sent().contains("set -u -t $0"), "must wait until panes query also returns before ending");
        let panes_tag = r.ctl.tags.iter().find(|(_, q)| matches!(q, Req::WgRemovePanes(_))).map(|(t, _)| *t).unwrap();
        let member_tag = crate::tmux_persist::WgPaneTag { instance_id: "wg-1".into(), position: 1, waiting: false }.encode();
        r.ctl.reply(panes_tag, true, &format!("%10 {member_tag}\n%11 {member_tag}"), b"", &mut r.gw);
        let sent = r.sent();
        assert!(sent.contains("set -u -t $0"), "{sent}");
        assert!(sent.contains("swap-pane -d -t %10"), "parked leader brought out on retry: {sent}");
        assert!(sent.contains("kill-pane -t %11"), "{sent}");
        assert!(!sent.contains("kill-pane -t %10"), "{sent}");
    }

    #[test]
    fn pane_is_in_known_layout_includes_hidden_windows_and_rejects_other_sessions() {
        let mut r = Rig::with_version(3.4);
        r.ctl.note_layout_format(10, "a1b2,80x24,0,0,5", &mut r.gw);
        assert!(r.ctl.pane_is_in_known_layout(5), "pane in a learned (even hidden) window layout belongs to this client");
        assert!(!r.ctl.pane_is_in_known_layout(99), "pane of another session on the same server is not in any learned layout");
        r.ctl.session_changed(1, "other", &mut r.gw);
        assert!(!r.ctl.pane_is_in_known_layout(5), "session_changed clears learned layouts from the previous session");
    }

    #[test]
    fn a_gone_paste_buffer_keeps_the_connection() {
        let mut r = opened();
        r.sent();
        assert_eq!(r.lines(&["%paste-buffer-changed buffer3"]), vec![Action::PasteBuffer("buffer3".into())]);
        r.ctl.fetch_buffer("buffer3", &mut r.gw);
        assert_eq!(r.sent(), "show-buffer -b buffer3\r");
        let mut events = Vec::new();
        for l in ["%begin 98 98 1", "no buffer buffer3", "%error 98 98 1"] {
            events.extend(r.gw.line(l.as_bytes()));
        }
        assert!(!events.iter().any(|e| matches!(e, Event::Abort(_))), "show-buffer error must not abort: {events:?}");
        let mut actions = Vec::new();
        for e in events {
            if let Event::Reply { tag, ok, text, data } = e {
                actions.extend(r.ctl.reply(tag, ok, &text, &data, &mut r.gw).unwrap_or_default());
            }
        }
        assert!(!actions.iter().any(|a| matches!(a, Action::Clipboard(_))), "clipboard unchanged: {actions:?}");
        r.ctl.fetch_buffer("buffer4", &mut r.gw);
        assert_eq!(r.sent(), "show-buffer -b buffer4\r");
        assert_eq!(r.answer(Some("hi")), vec![Action::Clipboard("hi".into())]);
    }

    #[test]
    fn layout_subscription_only_with_floating_panes() {
        // Without JSON layouts (v1 layout), no @* or %* subscription is made on 3.3 or 3.8.
        for v in [3.3, 3.8] {
            let mut r = Rig::with_version(v);
            r.lines(&["%session-changed $0 main"]);
            r.sent();
            r.ctl.note_layout_format(0, "b25d,80x24,0,0,0", &mut r.gw);
            let sent = r.sent();
            assert!(!sent.contains(":@*:") && !sent.contains(":%*:"), "{v}: {sent}");
            assert!(!r.ctl.supports_floating_panes);
        }
        // Once a JSON layout arrives on 3.8, floating panes are supported and %* is subscribed.
        let mut r = Rig::with_version(3.8);
        r.lines(&["%session-changed $0 main"]);
        r.sent();
        r.ctl.note_layout_format(0, r#"{"width":80,"height":24}"#, &mut r.gw);
        assert!(r.ctl.supports_floating_panes);
        let sent = r.sent();
        assert!(sent.contains(":%*:"), "3.8 JSON layout subscribes to pane-border-lines: {sent}");
        assert!(!sent.contains(":@*:"), "a JSON layout subscribes to no window option: {sent}");
    }

    #[test]
    fn one_pane_split_tree_is_sent_as_a_leaf() {
        let leaf = Node::Leaf { w: 80, h: 24, x: 0, y: 0, pane: Some(5) };
        let one_pane_split = Node::Split { axis: Axis::Row, w: 80, h: 24, x: 0, y: 0, children: vec![leaf] };
        let out = tmux_layout::layout_string(&one_pane_split).expect("layout string");
        assert!(out.ends_with(",80x24,0,0,5"), "single session link is a leaf, not a 1-child split: {out}");

        let inner = Node::Split {
            axis: Axis::Row,
            w: 71,
            h: 20,
            x: 0,
            y: 0,
            children: vec![
                Node::Leaf { w: 30, h: 20, x: 0, y: 0, pane: Some(0) },
                Node::Leaf { w: 40, h: 20, x: 31, y: 0, pane: Some(1) },
            ],
        };
        let outer = Node::Split { axis: Axis::Column, w: 71, h: 20, x: 0, y: 0, children: vec![inner] };
        let nested_out = tmux_layout::layout_string(&outer).expect("nested layout string");
        assert!(nested_out.ends_with(",71x20,0,0{30x20,0,0,0,40x20,31,0,1}"), "single nested split unwraps: {nested_out}");
    }
}
