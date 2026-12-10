//! The password manager window (`W`, `WX`): the search field, the accounts table, the bottom
//! row of buttons, the gear pull-down, the row menu, and, modal inside the window, the New
//! Account / Edit Account panel, the alerts and the busy scrim. The window is an egui host
//! window owned by its terminal window (iTerm2 shows a sheet), so it stays above it. It holds
//! only what is being typed; everything else comes from `PwmView` each redraw, and what the
//! user does comes back as `PwmAct`s. The rules (titles, enabling, Tab, double-click, the gear
//! validation) are `pwm.rs`'s, not re-derived here.
//!
//! Secrets: a typed or fetched password lives in a `pwm::Secret` edited in place by
//! `secret_field::secret_field` (egui's `TextEdit` keeps plain copies of its text in its undo
//! history), and leaves only in a `PwmAct` (whose `Debug` is redacted). A revealed password is drawn as text,
//! so egui lays it out for the frames it shows; nothing logs or prints it.
//!
//! `disablePasswordManagerAnimations` has nothing to turn off: egui windows do not animate open
//! and the busy scrim appears at once. The shake of a refused panel is iTerm2's `it_shakeNo`,
//! which that setting does not cover.

use std::time::Instant;

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::Key;
use winit::window::WindowId;

use crate::egui_host::EguiHost;
use crate::pwm::{self, Account, Buttons, Entry, RowItem, Secret};
pub use crate::pwm::{AccountPanel, Alert, Gear, GearItem};

/// What the window shows, built by the app at each redraw.
pub struct PwmView<'a> {
    /// Every account, sorted (`pwm::sorted`); the window filters them by `filter` itself, and
    /// every index in `selected` and in a `PwmAct` is an index into this list. The selection
    /// must be a row the filter shows (`pwm::select_after_filter`); a hidden one is treated as
    /// none (no Enter, Edit, Remove or copy).
    pub accounts: &'a [Account],
    pub filter: &'a str,
    pub selected: Option<usize>,
    pub buttons: Buttons,
    /// `pwm::Busy::shown`.
    pub busy: bool,
    pub gear: Gear,
    pub panel: Option<&'a AccountPanel>,
    pub alert: Option<&'a Alert>,
}

/// What the user asked for. Indexes are into `PwmView::accounts`. `Debug` is safe: every
/// password is a `Secret`.
#[derive(Debug)]
pub enum PwmAct {
    Filter(String),
    /// The new selection; `None` clears it (the filter hid the selected row).
    Select(Option<usize>),
    EnterPassword,
    EnterUserName,
    Close,
    Add,
    Remove,
    Edit(usize),
    TwoFactor(String),
    Broadcast(bool),
    Gear(GearItem),
    AppendOtp(usize),
    Reveal(usize),
    CopyPassword(usize),
    PanelOk { name: String, user: String, password: Secret, toggle: Option<bool> },
    PanelCancel,
    /// The dice: the app answers with `PwmWindow::fill_password`.
    Generate { alnum: bool },
    AlertButton(usize),
    /// OK on an adapter Settings sheet: every field as (key, value).
    Settings(Vec<(String, Secret)>),
    CancelBusy,
}

/// The New Account / Edit Account fields being typed, for the panel with `serial`.
struct PanelFields {
    serial: u64,
    name: String,
    user: String,
    password: Secret,
    toggle: bool,
    first: bool,
}

/// One adapter Settings value being typed.
enum SettingValue {
    Plain(String),
    /// The value and whether Show is on.
    Secret(Secret, bool),
}

/// How long a refused panel shakes.
const SHAKE_SECS: f32 = 0.4;
/// The table's header and row heights (`WX:64-92`: 17-point rows and 2 points apart).
const HEADER_H: f32 = 17.0;
const ROW_H: f32 = 19.0;
/// The xib's column widths, scaled to the table's width.
const COLUMNS: [f32; 3] = [383.0, 101.0, 212.0];
/// The Settings sheet's width and label column (`W:1363-1366`).
const SETTINGS_WIDTH: f32 = 560.0;
const SETTINGS_LABEL: f32 = 90.0;
const ALERT_WIDTH: f32 = 420.0;

const SEARCH_ID: &str = "pwm-search";
const TABLE_ID: &str = "pwm-table";
const TWO_FACTOR_ID: &str = "pwm-2fa";
const PANEL_NAME_ID: &str = "pwm-panel-name";
const PANEL_PASSWORD_ID: &str = "pwm-panel-password";

pub struct PwmWindow {
    host: EguiHost,
    search: String,
    two_factor: String,
    broadcast: bool,
    panel: Option<PanelFields>,
    /// A Settings sheet's typed values, for the alert with this serial.
    settings: Option<(u64, Vec<SettingValue>)>,
    /// A password for a panel whose fields do not exist yet (it arrived before the panel's first
    /// redraw): the fields start with it.
    pending_password: Option<(u64, Secret)>,
    shake: Option<Instant>,
    focus_password: bool,
    /// The search field takes the focus once the window is authenticated.
    focus_search: bool,
    /// The shortcut key's own chords (Ctrl+Shift+B) for the window's keys; the hook carries Win.
    keys: crate::shortcut_key::WindowKeys,
    /// Win chords (b, u, c) waiting for the next redraw.
    chords: Vec<char>,
    /// A manager a web page's button asked for: input is ignored for the one shared guard's delay after it
    /// appears and after it regains focus (`prompt_ui::InputGuard`, the one owner), so a lured click plus
    /// Return cannot fill.
    guard: Option<crate::prompt_ui::InputGuard>,
    /// A page-opened manager has no keyboard default (pre-flight B4, R13x77-3): only the arrows,
    /// Home, End, Page keys and Escape reach it, no chord (Win+U) is taken, and picking an
    /// account needs a pointer click or a tap.
    pointer_only: bool,
}

impl PwmWindow {
    /// A window over `owner` (the terminal window's HWND), centered on it under its title bar.
    pub fn open(
        event_loop: &ActiveEventLoop,
        gpu: &crate::gpu_shared::GpuShared,
        owner: isize,
        forced: Option<bool>,
    ) -> Result<PwmWindow, String> {
        let (w, h) = pwm::WINDOW_SIZE;
        let attrs = crate::platform::window::attributes()
            .with_title(pwm::TITLE_WINDOW)
            .with_inner_size(winit::dpi::LogicalSize::new(w as f64, h as f64))
            .with_min_inner_size(winit::dpi::LogicalSize::new(w as f64, h as f64))
            .with_visible(false);
        let attrs = crate::platform::window_style::owner_window(attrs, owner);
        let host = EguiHost::open_with(event_loop, gpu, attrs)?;
        host.follow_theme(forced);
        if let Some((x, y)) = crate::platform::display::sheet_origin(owner, host.window.outer_size().width) {
            host.window.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        }
        host.window.set_visible(true);
        host.focus();
        Ok(PwmWindow {
            host,
            search: String::new(),
            two_factor: String::new(),
            broadcast: false,
            panel: None,
            settings: None,
            pending_password: None,
            shake: None,
            focus_password: false,
            focus_search: true,
            keys: Default::default(),
            chords: Vec::new(),
            guard: None,
            pointer_only: false,
        })
    }

    /// Follows a forced appearance (`tab_theme::forced_dark`), or Windows' when `None`.
    pub fn follow_theme(&self, forced: Option<bool>) {
        self.host.follow_theme(forced);
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    pub fn focus(&self) {
        self.host.focus();
    }

    /// The window's Win32 handle (for the Win chord hook).
    pub fn hwnd(&self) -> Option<isize> {
        self.host.hwnd()
    }

    pub fn request_redraw(&self) {
        self.host.request_redraw();
    }

    /// Puts `p` in the password field of the panel with `serial`: the Edit panel's fetched
    /// password, or the dice's. The field's old value is wiped. A password that arrives before
    /// that panel's first redraw is kept for it; one for an older panel is dropped.
    pub fn fill_password(&mut self, serial: u64, p: Secret) {
        match self.panel.as_mut() {
            Some(f) if f.serial == serial => f.password = p,
            Some(f) if f.serial > serial => {}
            _ => self.pending_password = Some((serial, p)),
        }
        self.host.request_redraw();
    }

    /// The app refused the panel's OK: it shakes (`it_shakeNo`), and with `focus_password` the
    /// password field takes the focus (Add without a required password).
    pub fn shake(&mut self, focus_password: bool) {
        self.shake = Some(Instant::now());
        self.focus_password = focus_password;
        self.host.request_redraw();
    }

    /// Guards a manager a page opened (see `guard`, `pointer_only`). Call right after opening.
    pub fn guard_input(&mut self) {
        self.guard = Some(crate::prompt_ui::InputGuard::new(Instant::now()));
        self.pointer_only = true;
    }

    /// Feeds a window event to egui. True when the window should redraw.
    pub fn event(&mut self, e: &WindowEvent) -> bool {
        let now = Instant::now();
        if let Some(g) = self.guard.as_mut() {
            g.window_event(e, now);
            if g.drops(e, now) {
                return false;
            }
        }
        if self.pointer_only && pointer_only_drops(e) {
            return false;
        }
        if let Some(c) = self.keys.chord(e)
            && let (true, crate::menus::ChordKey::Char(k)) = (crate::platform::keys::pwm_chord(&c), c.key) {
                self.chords.push(k);
                self.host.request_redraw();
                return true;
            }
        // iTerm2 makes the search field first responder whenever the window becomes key.
        if let WindowEvent::Focused(true) = e {
            self.focus_search = true;
        }
        self.host.event(e)
    }

    /// Draws the window from `v`; returns what the user did.
    pub fn redraw(&mut self, v: &PwmView) -> Vec<PwmAct> {
        let mut acts = Vec::new();
        self.sync(v);
        let shaking = self.shake.map(|t| t.elapsed().as_secs_f32()).filter(|s| *s < SHAKE_SECS);
        if shaking.is_none() {
            self.shake = None;
        }
        let chords = std::mem::take(&mut self.chords);
        let rows: Vec<usize> = (0..v.accounts.len()).filter(|&i| pwm::matches(&v.accounts[i], &self.search)).collect();
        // A selection the filter hides is none here: nothing enters, edits, removes or copies
        // an account the user cannot see, and the app hears the corrected selection.
        let hidden = v.selected.filter(|s| !rows.contains(s));
        let shown;
        let v = if hidden.is_some() {
            acts.push(PwmAct::Select(pwm::select_after_filter(&rows, v.selected)));
            shown = PwmView {
                accounts: v.accounts,
                filter: v.filter,
                selected: None,
                buttons: Buttons { default_on: false, secondary_on: false, edit_on: false, remove_on: false, ..v.buttons.clone() },
                busy: v.busy,
                gear: v.gear.clone(),
                panel: v.panel,
                alert: v.alert,
            };
            &shown
        } else {
            v
        };
        let Self { host, search, two_factor, broadcast, panel, settings, focus_password, focus_search, .. } = self;
        host.paint(|ui| {
            let ctx = ui.ctx().clone();
            let modal = v.busy || v.panel.is_some() || v.alert.is_some();
            // A menu that is open takes Return and Esc for itself (Esc closes the menu only).
            if !modal && !egui::Popup::is_any_open(&ctx) {
                keys(&ctx, v, &rows, &chords, &mut acts);
                for c in &chords {
                    if *c == 'b' && v.buttons.broadcast_on {
                        *broadcast = !*broadcast;
                        acts.push(PwmAct::Broadcast(*broadcast));
                    }
                }
            }
            if *focus_search && v.gear.authenticated {
                ctx.memory_mut(|m| m.request_focus(egui::Id::new(SEARCH_ID)));
                *focus_search = false;
            }
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(ui.visuals().panel_fill).inner_margin(20)).show(ui, |ui| {
                main(ui, v, &rows, search, two_factor, broadcast, &mut acts);
            });
            // Return and Esc go only to the topmost modal: the scrim, then an alert, then the panel.
            if let (Some(p), Some(f)) = (v.panel, panel.as_mut()) {
                panel_modal(&ctx, p, f, shaking, focus_password, !v.busy && v.alert.is_none(), &mut acts);
            }
            if let Some(a) = v.alert {
                alert_modal(&ctx, a, settings, !v.busy, &mut acts);
            }
            if v.busy {
                busy_modal(&ctx, &mut acts);
            }
        });
        // Closing clears the 2FA field (`W:2339-2344`).
        if acts.iter().any(|a| matches!(a, PwmAct::Close)) {
            self.two_factor.clear();
        }
        let fetching = v.panel.is_some_and(|p| p.fetching);
        if v.busy || fetching || shaking.is_some() {
            self.host.request_redraw();
        }
        acts
    }

    /// Follows the view: a new panel reseeds the typed fields, a closed one drops them (their
    /// password wiped), and so for a Settings sheet's values.
    fn sync(&mut self, v: &PwmView) {
        match v.panel {
            Some(p) if self.panel.as_ref().is_some_and(|f| f.serial == p.serial) => {}
            Some(p) => {
                let password = match self.pending_password.take() {
                    Some((serial, pw)) if serial == p.serial => pw,
                    Some(newer) if newer.0 > p.serial => {
                        self.pending_password = Some(newer);
                        Secret::new(String::new())
                    }
                    _ => Secret::new(String::new()),
                };
                self.panel = Some(PanelFields {
                    serial: p.serial,
                    name: p.name.clone(),
                    user: p.user.clone(),
                    password,
                    toggle: p.toggle.as_ref().is_some_and(|t| t.default_value),
                    first: true,
                });
                self.shake = None;
                self.focus_password = false;
            }
            None => self.panel = None,
        }
        match v.alert {
            Some(a) if !a.fields.is_empty() => {
                if self.settings.as_ref().is_none_or(|(serial, _)| *serial != a.serial) {
                    let values = a
                        .fields
                        .iter()
                        .map(|(f, val)| if f.is_secret { SettingValue::Secret(val.duplicate(), false) } else { SettingValue::Plain(val.expose().to_string()) })
                        .collect();
                    self.settings = Some((a.serial, values));
                }
            }
            _ => self.settings = None,
        }
        if self.search != v.filter {
            self.search = v.filter.to_string();
        }
    }
}

/// The default button's action (`Buttons::default_act`).
/// Whether a page-opened manager drops `e`: every key except the ones that move (arrows, Home,
/// End, Page Up and Down) and Escape, so Return, Space, Tab, Delete, Ctrl+C and the Win+U key
/// never act, and every input-method event. Pointer and focus events pass.
fn pointer_only_drops(e: &WindowEvent) -> bool {
    match e {
        WindowEvent::KeyboardInput { event, .. } => !pointer_only_key_allowed(&event.logical_key),
        WindowEvent::Ime(_) => true,
        _ => false,
    }
}

fn pointer_only_key_allowed(k: &Key) -> bool {
    use winit::keyboard::NamedKey as K;
    matches!(k, Key::Named(K::ArrowUp | K::ArrowDown | K::ArrowLeft | K::ArrowRight | K::Home | K::End | K::PageUp | K::PageDown | K::Escape))
}

fn default_act(b: &Buttons) -> PwmAct {
    match b.default_act {
        pwm::DefaultAct::EnterUserName => PwmAct::EnterUserName,
        pwm::DefaultAct::EnterPassword => PwmAct::EnterPassword,
    }
}

fn has_focus(ctx: &egui::Context, id: &str) -> bool {
    ctx.memory(|m| m.has_focus(egui::Id::new(id)))
}

/// A text field with a non-empty selection keeps Ctrl+C for itself.
fn field_selection(ctx: &egui::Context, id: &str) -> bool {
    let id = egui::Id::new(id);
    ctx.memory(|m| m.has_focus(id)) && egui::TextEdit::load_state(ctx, id).and_then(|s| s.cursor.char_range()).is_some_and(|r| !r.is_empty())
}

/// The window's keys with no panel, alert or scrim up: Return (the default button), Esc
/// (Close), Up and Down from the search field or the table, Delete and Backspace in the table
/// ("-"), Tab to the 2FA field (`tab_to_two_factor`), Ctrl+C and Win+C (copy the selected
/// row's password), Win+U (Enter User Name). Win+B is the caller's (it flips the check box).
fn keys(ctx: &egui::Context, v: &PwmView, rows: &[usize], chords: &[char], acts: &mut Vec<PwmAct>) {
    use egui::{Key, Modifiers};
    let b = &v.buttons;
    let search = has_focus(ctx, SEARCH_ID);
    let table = has_focus(ctx, TABLE_ID);
    let tab = ctx.input(|i| i.key_pressed(Key::Tab) && i.modifiers.is_none());
    if tab && b.two_factor_on && pwm::tab_to_two_factor(table, search, rows.len()) {
        ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Tab));
        ctx.memory_mut(|m| {
            m.move_focus(egui::FocusDirection::None);
            m.request_focus(egui::Id::new(TWO_FACTOR_ID));
        });
    }
    if search || table {
        let up = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
        let down = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
        let at = v.selected.and_then(|s| rows.iter().position(|&r| r == s));
        let next = match (up, down, at) {
            (true, _, Some(p)) => Some(p.saturating_sub(1)),
            (_, true, Some(p)) => Some((p + 1).min(rows.len().saturating_sub(1))),
            (true, _, None) if !rows.is_empty() => Some(rows.len() - 1),
            (_, true, None) if !rows.is_empty() => Some(0),
            _ => None,
        };
        if let Some(p) = next.filter(|&p| Some(rows[p]) != v.selected) {
            acts.push(PwmAct::Select(Some(rows[p])));
        }
    }
    if table && b.remove_on {
        let del = ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete) || i.consume_key(Modifiers::NONE, Key::Backspace));
        if del {
            acts.push(PwmAct::Remove);
        }
    }
    if ctx.input(|i| i.key_pressed(Key::Enter) && i.modifiers.is_none()) && b.default_on {
        acts.push(default_act(b));
    }
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        acts.push(PwmAct::Close);
    }
    let copy = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy)))
        && !field_selection(ctx, SEARCH_ID)
        && !field_selection(ctx, TWO_FACTOR_ID);
    if let (true, Some(s)) = (copy || chords.contains(&'c'), v.selected) {
        acts.push(PwmAct::CopyPassword(s));
    }
    if chords.contains(&'u') && b.secondary_shown && b.secondary_on {
        acts.push(PwmAct::EnterUserName);
    }
}

/// The search row, the table and the bottom row.
fn main(ui: &mut egui::Ui, v: &PwmView, rows: &[usize], search: &mut String, two_factor: &mut String, broadcast: &mut bool, acts: &mut Vec<PwmAct>) {
    let b = &v.buttons;
    ui.horizontal(|ui| {
        let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, tab: false, escape: false };
        let r = ui.add(
            egui::TextEdit::singleline(search)
                .id(egui::Id::new(SEARCH_ID))
                .hint_text(pwm::PLACEHOLDER_SEARCH)
                .event_filter(filter)
                .return_key(None)
                .desired_width(ui.available_width() - 36.0),
        );
        if r.changed() {
            acts.push(PwmAct::Filter(search.clone()));
            let now: Vec<usize> = (0..v.accounts.len()).filter(|&i| pwm::matches(&v.accounts[i], search)).collect();
            let next = pwm::select_after_filter(&now, v.selected);
            if next != v.selected {
                acts.push(PwmAct::Select(next));
            }
        }
        gear_button(ui, &v.gear, acts);
    });
    ui.add_space(8.0);
    let bottom = 34.0;
    let table_h = (ui.available_height() - bottom).max(HEADER_H + ROW_H);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), table_h), egui::Sense::hover());
    table(ui, rect, v, rows, acts);
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let small = egui::vec2(25.0, 22.0);
        if ui.add_enabled(b.add_on, egui::Button::new(pwm::TITLE_ADD).min_size(small)).clicked() {
            acts.push(PwmAct::Add);
        }
        if ui.add_enabled(b.remove_on, egui::Button::new(pwm::TITLE_REMOVE).min_size(small)).clicked() {
            acts.push(PwmAct::Remove);
        }
        let edit = ui.add_enabled(b.edit_on, egui::Button::new(pwm::TITLE_EDIT).min_size(egui::vec2(95.0, 22.0))).clicked();
        if let (true, Some(s)) = (edit, v.selected) {
            acts.push(PwmAct::Edit(s));
        }
        let r = ui
            .add_enabled(
                b.two_factor_on,
                egui::TextEdit::singleline(two_factor).id(egui::Id::new(TWO_FACTOR_ID)).hint_text(pwm::PLACEHOLDER_TWO_FACTOR).return_key(None).desired_width(100.0),
            )
            .on_hover_text(pwm::TOOLTIP_TWO_FACTOR);
        if r.changed() {
            acts.push(PwmAct::TwoFactor(two_factor.clone()));
        }
        if ui.add_enabled(b.broadcast_on, egui::Checkbox::new(broadcast, crate::shortcut_key::mode().show(pwm::TITLE_BROADCAST))).changed() {
            acts.push(PwmAct::Broadcast(*broadcast));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let wide = egui::vec2(0.0, 26.0);
            if ui.add_enabled(b.default_on, egui::Button::new(b.default_title).min_size(wide)).clicked() {
                acts.push(default_act(b));
            }
            if b.secondary_shown {
                let r = ui
                    .add_enabled(b.secondary_on, egui::Button::new(pwm::TITLE_ENTER_USER_NAME).min_size(wide))
                    .on_hover_text(crate::shortcut_key::mode().show(pwm::TOOLTIP_ENTER_USER_NAME))
                    .on_disabled_hover_text(crate::shortcut_key::mode().show(pwm::TOOLTIP_ENTER_USER_NAME));
                if r.clicked() {
                    acts.push(PwmAct::EnterUserName);
                }
            }
            if ui.add(egui::Button::new(pwm::TITLE_CLOSE).min_size(wide)).clicked() {
                acts.push(PwmAct::Close);
            }
        });
    });
}

/// A menu entry with a check mark column.
fn menu_entry<T: Clone>(ui: &mut egui::Ui, e: &Entry<T>) -> Option<T> {
    use egui::AtomExt;
    match e {
        Entry::Separator => {
            ui.separator();
            None
        }
        Entry::Item { title, checked, enabled, act } => {
            let mark = egui::RichText::new(if *checked { "\u{2713}" } else { "" }).atom_size(egui::vec2(14.0, 14.0));
            let clicked = ui.add_enabled(*enabled, egui::Button::new((mark, title.as_str())).frame_when_inactive(false)).clicked();
            if clicked {
                ui.close();
                return Some(act.clone());
            }
            None
        }
    }
}

/// The gear pull-down (`WX:243-314`), validated by `pwm::gear_menu`.
fn gear_button(ui: &mut egui::Ui, g: &Gear, acts: &mut Vec<PwmAct>) {
    ui.menu_button("\u{2699}", |ui| {
        ui.set_min_width(330.0);
        for e in pwm::gear_menu(g) {
            if let Some(item) = menu_entry(ui, &e) {
                acts.push(PwmAct::Gear(item));
            }
        }
    });
}

/// The accounts table: the column headers, alternating rows, single selection, a double-click
/// by `pwm::double_click`, and the row menu on a right click.
fn table(ui: &mut egui::Ui, rect: egui::Rect, v: &PwmView, rows: &[usize], acts: &mut Vec<PwmAct>) {
    let table_id = egui::Id::new(TABLE_ID);
    let focus = ui.interact(rect, table_id, egui::Sense::click());
    if focus.clicked() {
        focus.request_focus();
    }
    if focus.has_focus() {
        let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, tab: false, escape: false };
        ui.memory_mut(|m| m.set_focus_lock_filter(table_id, filter));
    }
    let visuals = ui.visuals().clone();
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, visuals.extreme_bg_color);
    painter.rect_stroke(rect, 0.0, visuals.widgets.noninteractive.bg_stroke, egui::StrokeKind::Inside);
    let total: f32 = COLUMNS.iter().sum();
    let widths: Vec<f32> = COLUMNS.iter().map(|w| w / total * rect.width()).collect();
    let col_x = |c: usize| rect.left() + widths[..c].iter().sum::<f32>();
    let text = visuals.text_color();
    let font = egui::TextStyle::Body.resolve(ui.style());
    let header = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), HEADER_H));
    painter.rect_filled(header, 0.0, visuals.faint_bg_color);
    for (c, title) in [pwm::COLUMN_ACCOUNT_NAME, pwm::COLUMN_USER_NAME, pwm::COLUMN_PASSWORD].into_iter().enumerate() {
        let cell = egui::Rect::from_min_size(egui::pos2(col_x(c), rect.top()), egui::vec2(widths[c], HEADER_H));
        ui.painter_at(cell).text(cell.left_center() + egui::vec2(5.0, 0.0), egui::Align2::LEFT_CENTER, title, font.clone(), visuals.weak_text_color());
        if c > 0 {
            painter.vline(cell.left(), header.y_range(), visuals.widgets.noninteractive.bg_stroke);
        }
    }
    let body = egui::Rect::from_min_max(egui::pos2(rect.left(), header.bottom()), rect.max);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body.shrink2(egui::vec2(1.0, 0.0))));
    child.set_clip_rect(body);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(&mut child, ROW_H, rows.len(), |ui, range| {
        for n in range {
            let i = rows[n];
            let a = &v.accounts[i];
            let (row, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), egui::Sense::click());
            let selected = v.selected == Some(i);
            let fill = if selected {
                Some(visuals.selection.bg_fill)
            } else if n % 2 == 1 {
                Some(visuals.faint_bg_color)
            } else {
                None
            };
            if let Some(f) = fill {
                ui.painter().rect_filled(row, 0.0, f);
            }
            let color = if selected { visuals.selection.stroke.color } else { text };
            let name = pwm::row_name(a);
            for (c, s) in [name.as_str(), a.user_name.as_str(), pwm::PASSWORD_CELL].into_iter().enumerate() {
                let cell = egui::Rect::from_min_size(egui::pos2(col_x(c), row.top()), egui::vec2(widths[c], ROW_H));
                ui.painter_at(cell.shrink2(egui::vec2(4.0, 0.0))).text(cell.left_center() + egui::vec2(5.0, 0.0), egui::Align2::LEFT_CENTER, s, font.clone(), color);
            }
            if resp.clicked() || resp.secondary_clicked() {
                ui.memory_mut(|m| m.request_focus(table_id));
            }
            if resp.clicked() && !selected {
                acts.push(PwmAct::Select(Some(i)));
            }
            if resp.double_clicked() {
                let x = resp.interact_pointer_pos().map_or(0.0, |p| p.x);
                let column = (0..3).rev().find(|&c| x >= col_x(c)).unwrap_or(0);
                match pwm::double_click(column) {
                    pwm::Double::Edit => acts.push(PwmAct::Edit(i)),
                    pwm::Double::Default => acts.push(default_act(&v.buttons)),
                }
            }
            resp.context_menu(|ui| {
                for e in pwm::row_menu(a) {
                    match menu_entry(ui, &e) {
                        Some(RowItem::AppendOtp) => acts.push(PwmAct::AppendOtp(i)),
                        Some(RowItem::Reveal) => acts.push(PwmAct::Reveal(i)),
                        Some(RowItem::Copy) => acts.push(PwmAct::CopyPassword(i)),
                        None => {}
                    }
                }
            });
        }
    });
}

/// The New Account / Edit Account panel (`W:710-792`): 330 wide, labels on the right of a
/// common column, the toggle row with its note when adding with a source that has one, a
/// spinner in the password field's place while an edit fetches, OK (Return; off without a
/// name or while fetching) and Cancel (Esc).
fn panel_modal(ctx: &egui::Context, p: &AccountPanel, f: &mut PanelFields, shaking: Option<f32>, focus_password: &mut bool, top: bool, acts: &mut Vec<PwmAct>) {
    let dx = shaking.map_or(0.0, |t| 12.0 * (t / SHAKE_SECS * 3.0 * std::f32::consts::TAU).sin() * (1.0 - t / SHAKE_SECS));
    let area = egui::Modal::default_area(egui::Id::new("pwm-panel")).anchor(egui::Align2::CENTER_CENTER, egui::vec2(dx, 0.0));
    egui::Modal::new(egui::Id::new("pwm-panel")).area(area).show(ctx, |ui| {
        let content = p.width() - 2.0 * 18.0;
        ui.set_width(content);
        ui.set_min_height(p.height() - 60.0);
        ui.strong(p.title());
        ui.add_space(6.0);
        let label = |ui: &mut egui::Ui, s: &str| {
            ui.allocate_ui_with_layout(egui::vec2(74.0, 20.0), egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(s));
        };
        egui::Grid::new("pwm-panel-grid").num_columns(2).spacing(egui::vec2(6.0, 6.0)).show(ui, |ui| {
            label(ui, pwm::LABEL_ACCOUNT);
            let r = ui.add(egui::TextEdit::singleline(&mut f.name).id(egui::Id::new(PANEL_NAME_ID)).hint_text(pwm::PLACEHOLDER_REQUIRED).return_key(None).desired_width(content - 80.0));
            if f.first {
                r.request_focus();
                f.first = false;
            }
            ui.end_row();
            label(ui, pwm::LABEL_USER_NAME);
            ui.add(egui::TextEdit::singleline(&mut f.user).return_key(None).desired_width(content - 80.0));
            ui.end_row();
            label(ui, pwm::LABEL_PASSWORD);
            ui.horizontal(|ui| {
                let field_w = content - 80.0 - 30.0;
                if p.fetching {
                    ui.allocate_ui(egui::vec2(field_w, 20.0), |ui| ui.add(egui::Spinner::new().size(16.0)));
                } else {
                    let id = egui::Id::new(PANEL_PASSWORD_ID);
                    crate::secret_field::secret_field(ui, id, &mut f.password, p.password_on, p.placeholder, field_w, false);
                    if std::mem::take(focus_password) {
                        ui.memory_mut(|m| m.request_focus(id));
                    }
                }
                let dice = ui.add_enabled(p.dice_on(), egui::Button::new("\u{1F3B2}")).on_hover_text(pwm::TOOLTIP_GENERATE_PASSWORD);
                if dice.clicked() {
                    acts.push(PwmAct::Generate { alnum: ui.input(|i| i.modifiers.alt) });
                }
            });
            ui.end_row();
            if let Some(t) = &p.toggle {
                ui.label("");
                ui.vertical(|ui| {
                    ui.checkbox(&mut f.toggle, t.label.as_str());
                    if let Some(note) = t.note.as_deref().filter(|n| !n.is_empty()) {
                        ui.add(egui::Label::new(egui::RichText::new(note).small().weak()).wrap());
                    }
                });
                ui.end_row();
            }
        });
        ui.add_space(10.0);
        let ok_on = p.ok_on(&f.name);
        let bar = egui::vec2(ui.available_width(), ui.spacing().interact_size.y.max(24.0));
        ui.allocate_ui_with_layout(bar, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let ok = ui.add_enabled(ok_on, egui::Button::new(pwm::TITLE_OK).min_size(egui::vec2(53.0, 24.0))).clicked();
            let enter = top && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.is_none());
            if (ok || enter) && ok_on {
                acts.push(PwmAct::PanelOk {
                    name: f.name.clone(),
                    user: f.user.clone(),
                    password: f.password.duplicate(),
                    toggle: p.toggle.as_ref().map(|_| f.toggle),
                });
            }
            let cancel = ui.add(egui::Button::new(pwm::TITLE_CANCEL).min_size(egui::vec2(76.0, 24.0))).clicked();
            if cancel || (top && ui.input(|i| i.key_pressed(egui::Key::Escape))) {
                acts.push(PwmAct::PanelCancel);
            }
        });
    });
}

/// An alert (`NSAlert`): the heading, the text, Reveal's password, an adapter Settings sheet's
/// rows (a Show toggle beside each secret field, the note under it), and the buttons with the
/// first on the right. Return is the first button; Esc is a button titled Cancel.
fn alert_modal(ctx: &egui::Context, a: &Alert, settings: &mut Option<(u64, Vec<SettingValue>)>, top: bool, acts: &mut Vec<PwmAct>) {
    egui::Modal::new(egui::Id::new("pwm-alert")).show(ctx, |ui| {
        let width = if a.fields.is_empty() { ALERT_WIDTH } else { SETTINGS_WIDTH };
        ui.set_width(width);
        ui.strong(a.heading.as_str());
        if !a.text.is_empty() {
            ui.add_space(4.0);
            ui.add(egui::Label::new(a.text.as_str()).wrap());
        }
        if let Some(s) = &a.secret {
            ui.add_space(4.0);
            ui.add(egui::Label::new(egui::RichText::new(s.expose()).monospace()).selectable(false));
        }
        if let (false, Some((_, values))) = (a.fields.is_empty(), settings.as_mut()) {
            ui.add_space(12.0);
            for (n, ((field, _), value)) in a.fields.iter().zip(values.iter_mut()).enumerate() {
                ui.horizontal(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(SETTINGS_LABEL, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| ui.label(field.label.as_str()));
                    let hint = field.placeholder.as_deref().unwrap_or("");
                    match value {
                        SettingValue::Plain(s) => {
                            ui.add(egui::TextEdit::singleline(s).hint_text(hint).return_key(None).desired_width(width - SETTINGS_LABEL - 8.0));
                        }
                        SettingValue::Secret(s, shown) => {
                            let id = egui::Id::new(("pwm-setting", n));
                            crate::secret_field::secret_field(ui, id, s, true, Some(hint), width - SETTINGS_LABEL - 8.0 - 60.0, *shown);
                            ui.toggle_value(shown, pwm::TITLE_SHOW);
                        }
                    }
                });
                if let Some(note) = field.note.as_deref() {
                    ui.horizontal(|ui| {
                        ui.add_space(SETTINGS_LABEL + 8.0);
                        ui.label(egui::RichText::new(note).small().weak());
                    });
                }
                ui.add_space(6.0);
            }
        }
        ui.add_space(12.0);
        let mut chosen = None;
        let bar = egui::vec2(ui.available_width(), ui.spacing().interact_size.y.max(24.0));
        ui.allocate_ui_with_layout(bar, egui::Layout::right_to_left(egui::Align::Center), |ui| {
            for (n, title) in a.buttons.iter().enumerate() {
                if ui.add(egui::Button::new(title.as_str()).min_size(egui::vec2(76.0, 24.0))).clicked() {
                    chosen = Some(n);
                }
            }
        });
        if top && ui.input(|i| i.key_pressed(egui::Key::Enter) && i.modifiers.is_none()) && !a.buttons.is_empty() {
            chosen = chosen.or(Some(0));
        }
        if top && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            chosen = chosen.or(a.buttons.iter().position(|b| b == pwm::TITLE_CANCEL));
        }
        match (chosen, settings.as_ref()) {
            (Some(0), Some((_, values))) if !a.fields.is_empty() => {
                let out = a
                    .fields
                    .iter()
                    .zip(values)
                    .map(|((f, _), v)| {
                        let value = match v {
                            SettingValue::Plain(s) => Secret::new(s.clone()),
                            SettingValue::Secret(s, _) => s.duplicate(),
                        };
                        (f.key.clone(), value)
                    })
                    .collect();
                acts.push(PwmAct::Settings(out));
            }
            (Some(n), _) => acts.push(PwmAct::AlertButton(n)),
            (None, _) => {}
        }
    });
}

/// The busy scrim (`WX:340-361`): "Working\u{2026}", a spinner and Cancel (Esc) over the window.
fn busy_modal(ctx: &egui::Context, acts: &mut Vec<PwmAct>) {
    egui::Modal::new(egui::Id::new("pwm-busy")).show(ctx, |ui| {
        ui.set_min_width(231.0 - 16.0);
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new().size(16.0));
            ui.label(pwm::BUSY_WORKING);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add(egui::Button::new(pwm::TITLE_CANCEL).min_size(egui::vec2(76.0, 24.0))).clicked() {
                    acts.push(PwmAct::CancelBusy);
                }
            });
        });
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            acts.push(PwmAct::CancelBusy);
        }
    });
}

/// What the password gate window answered.
pub enum GateResult {
    Open,
    Cancel,
    /// The typed password, moved out of the field.
    Ok(Secret),
}

/// Asks for the account password before the manager opens (Linux): one masked field, OK and
/// Cancel. The typed password is a `Secret` from the first key press until it is handed over.
pub struct GateWindow {
    host: EguiHost,
    user: String,
    reason: String,
    password: Secret,
    /// Shown under the field after a wrong answer.
    note: Option<String>,
    /// The check is running: the field and buttons wait.
    checking: bool,
    focus: bool,
    opened: Option<u64>,
}

const GATE_FIELD: f32 = 320.0;
const GATE_WIDTH: f32 = GATE_FIELD + 40.0;
/// The first guess at the height, before the content has been measured.
const GATE_START_H: f32 = 150.0;

/// The gate's window. Linux: a dialog with its own frame (`dialog_frame`). Elsewhere it stays the
/// window it was before Linux needed that (round 1 of the Linux laptop fixes): fixed size, framed by the
/// system, a close button only; its height fits the content like every dialog's. (The gate opens only where `GATE_IN_APP`, Linux, today.)
fn gate_attributes() -> winit::window::WindowAttributes {
    let (w, h) = (f64::from(GATE_WIDTH), f64::from(GATE_START_H));
    if crate::dialog_frame::OWN_FRAME {
        crate::dialog_frame::attributes("Termurion", w, h)
    } else {
        crate::platform::window::attributes()
            .with_title("Termurion")
            .with_inner_size(winit::dpi::LogicalSize::new(w, h))
            .with_resizable(false)
            .with_enabled_buttons(winit::window::WindowButtons::CLOSE)
            // Fitted to its content before it shows (`paint_dialog`).
            .with_visible(!crate::dialog_frame::FIT)
    }
}

/// What a frame of the gate asked for.
#[derive(Default)]
struct GateUi {
    ok: bool,
    cancel: bool,
}

/// The gate's content (its frame and title row are `dialog_frame`'s): the prompt, the field, the
/// note and OK and Cancel.
#[allow(clippy::too_many_arguments)]
fn gate_body_with(ui: &mut egui::Ui, user: &str, reason: &str, password: &mut Secret, note: Option<&str>, checking: bool, focus: &mut bool, opened: &mut Option<u64>) -> GateUi {
    let mut out = GateUi::default();
    ui.label(format!("{reason} Enter the password for {user}."));
    ui.add_space(8.0);
    let id = egui::Id::new("pwm-gate-password");
    crate::secret_field::secret_field(ui, id, password, !checking, Some("Password"), GATE_FIELD, false);
    if std::mem::take(focus) {
        ui.memory_mut(|m| m.request_focus(id));
    }
    ui.add_space(4.0);
    if checking {
        ui.label("Checking...");
    } else if let Some(n) = note {
        ui.colored_label(ui.visuals().error_fg_color, n);
    }
    ui.add_space(10.0);
    let first = *opened.get_or_insert_with(|| ui.ctx().cumulative_frame_nr());
    let (enter, escape) = crate::settings_ai::modal_keys(ui, first, &[id]);
    ui.horizontal(|ui| {
        out.ok = ui.add_enabled(!checking, egui::Button::new("OK").min_size(egui::vec2(76.0, 24.0))).clicked() || (enter && !checking);
        out.cancel |= ui.add(egui::Button::new("Cancel").min_size(egui::vec2(76.0, 24.0))).clicked() || escape;
    });
    out
}

impl GateWindow {
    pub fn open(event_loop: &ActiveEventLoop, gpu: &crate::gpu_shared::GpuShared, user: &str) -> Result<GateWindow, String> {
        Self::open_with(event_loop, gpu, user, "Termurion wants to open the password manager.")
    }

    pub fn open_with(event_loop: &ActiveEventLoop, gpu: &crate::gpu_shared::GpuShared, user: &str, reason: &str) -> Result<GateWindow, String> {
        let host = EguiHost::open_with(event_loop, gpu, gate_attributes())?;
        host.track_taskbar();
        let host = host.as_dialog("Termurion", f64::from(GATE_START_H));
        Ok(GateWindow { host, user: user.to_string(), reason: reason.to_string(), password: Secret::new(String::new()), note: None, checking: false, focus: true, opened: None })
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    pub fn event(&mut self, event: &WindowEvent) -> bool {
        self.host.event(event)
    }

    /// The answer is being checked: nothing can be typed or pressed until it comes back.
    pub fn checking(&mut self) {
        self.checking = true;
        self.host.request_redraw();
    }

    /// The check failed: say so, empty the field and take typing again.
    pub fn retry(&mut self, note: &str) {
        self.checking = false;
        self.note = Some(note.to_string());
        self.password.clear();
        self.focus = true;
        self.host.request_redraw();
    }

    pub fn redraw(&mut self) -> GateResult {
        let (user, reason, password, note, checking, focus, opened) = (&self.user, self.reason.as_str(), &mut self.password, self.note.as_deref(), self.checking, &mut self.focus, &mut self.opened);
        let mut got = GateUi::default();
        self.host.paint_dialog(|ui| got = gate_body_with(ui, user, reason, password, note, checking, focus, opened));
        let (ok, cancel) = (got.ok, got.cancel);
        if cancel {
            GateResult::Cancel
        } else if ok && !self.password.is_empty() {
            GateResult::Ok(self.password.duplicate())
        } else {
            GateResult::Open
        }
    }
}

/// What the passphrase window answered.
pub enum PassphraseResult {
    Open,
    Cancel,
    /// The passphrase and, when the window asks twice, its confirmation, moved out of the fields.
    Ok(Secret, Secret),
}

/// Asks for the passphrase of a passwords file (`ModalPasswordAlert`): masked fields, an
/// explanation or the last attempt's reason under the prompt, OK and Cancel. It needs no password
/// manager window. Both fields are `Secret`s from the first key press until handed over.
pub struct PassphraseWindow {
    host: EguiHost,
    prompt: String,
    detail: String,
    first: Secret,
    confirm: Secret,
    /// Ask twice (a new passphrase).
    twice: bool,
    focus: bool,
    opened: Option<u64>,
}

#[derive(Default)]
struct PassphraseUi {
    ok: bool,
    cancel: bool,
}

#[allow(clippy::too_many_arguments)]
fn passphrase_body(ui: &mut egui::Ui, prompt: &str, detail: &str, first: &mut Secret, confirm: &mut Secret, twice: bool, focus: &mut bool, opened: &mut Option<u64>) -> PassphraseUi {
    let mut out = PassphraseUi::default();
    ui.label(prompt);
    if !detail.is_empty() {
        ui.label(detail);
    }
    ui.add_space(8.0);
    let (id, id2) = (egui::Id::new("pwm-passphrase"), egui::Id::new("pwm-passphrase-confirm"));
    crate::secret_field::secret_field(ui, id, first, true, Some("Passphrase"), GATE_FIELD, false);
    if twice {
        ui.add_space(4.0);
        crate::secret_field::secret_field(ui, id2, confirm, true, Some("Confirm passphrase"), GATE_FIELD, false);
    }
    if std::mem::take(focus) {
        ui.memory_mut(|m| m.request_focus(id));
    }
    ui.add_space(10.0);
    let frame = *opened.get_or_insert_with(|| ui.ctx().cumulative_frame_nr());
    let ids: Vec<egui::Id> = if twice { vec![id, id2] } else { vec![id] };
    let (enter, escape) = crate::settings_ai::modal_keys(ui, frame, &ids);
    ui.horizontal(|ui| {
        out.ok = ui.add(egui::Button::new("OK").min_size(egui::vec2(76.0, 24.0))).clicked() || enter;
        out.cancel |= ui.add(egui::Button::new("Cancel").min_size(egui::vec2(76.0, 24.0))).clicked() || escape;
    });
    out
}

impl PassphraseWindow {
    pub fn open(event_loop: &ActiveEventLoop, gpu: &crate::gpu_shared::GpuShared, prompt: &str, detail: &str, twice: bool) -> Result<PassphraseWindow, String> {
        let host = EguiHost::open_with(event_loop, gpu, gate_attributes())?;
        host.track_taskbar();
        let host = host.as_dialog("Termurion", f64::from(GATE_START_H));
        Ok(PassphraseWindow { host, prompt: prompt.to_string(), detail: detail.to_string(), first: Secret::new(String::new()), confirm: Secret::new(String::new()), twice, focus: true, opened: None })
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    pub fn event(&mut self, event: &WindowEvent) -> bool {
        self.host.event(event)
    }

    /// The answer was not accepted: say why, empty the fields and take typing again.
    pub fn retry(&mut self, detail: &str) {
        self.detail = detail.to_string();
        self.first.clear();
        self.confirm.clear();
        self.focus = true;
        self.opened = None;
        self.host.request_redraw();
    }

    pub fn redraw(&mut self) -> PassphraseResult {
        let (prompt, detail, twice) = (&self.prompt, &self.detail, self.twice);
        let (first, confirm, focus, opened) = (&mut self.first, &mut self.confirm, &mut self.focus, &mut self.opened);
        let mut got = PassphraseUi::default();
        self.host.paint_dialog(|ui| got = passphrase_body(ui, prompt, detail, first, confirm, twice, focus, opened));
        if got.cancel {
            PassphraseResult::Cancel
        } else if got.ok {
            PassphraseResult::Ok(self.first.duplicate(), self.confirm.duplicate())
        } else {
            PassphraseResult::Open
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gate_body(ui: &mut egui::Ui, user: &str, password: &mut Secret, note: Option<&str>, checking: bool, focus: &mut bool, opened: &mut Option<u64>) -> GateUi {
        gate_body_with(ui, user, "Termurion wants to open the password manager.", password, note, checking, focus, opened)
    }

    /// Off Linux the gate is the fixed-size, close-only, system-framed window it was before Linux
    /// needed its own frame; on Linux it has no system frame.
    #[test]
    fn the_gate_window_is_the_old_one_off_linux() {
        let a = gate_attributes();
        // Linux fixes its size once measured (`paint_dialog`); elsewhere it is fixed from the start.
        assert_eq!(a.resizable, cfg!(target_os = "linux"));
        assert_eq!(a.inner_size, Some(winit::dpi::Size::Logical(winit::dpi::LogicalSize::new(f64::from(GATE_WIDTH), f64::from(GATE_START_H)))));
        if cfg!(target_os = "linux") {
            assert!(!a.decorations);
        } else {
            assert!(a.decorations);
            assert_eq!(a.enabled_buttons, winit::window::WindowButtons::CLOSE);
            assert!(!a.visible, "hidden until measured");
        }
    }

    /// Escape is the gate's Cancel (and so is its own close button, as a window close).
    #[test]
    fn escape_cancels_the_gate() {
        let ctx = egui::Context::default();
        let (mut password, mut focus, mut opened) = (Secret::new(String::new()), false, None);
        let mut cancel = false;
        for frame in 0..3 {
            let mut input = egui::RawInput::default();
            if frame == 2 {
                input.events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
            }
            let mut out = ctx.run_ui(input, |ui| {
                cancel |= gate_body(ui, "me", &mut password, None, false, &mut focus, &mut opened).cancel;
            });
            out.textures_delta.clear();
        }
        assert!(cancel);
    }

    /// Escape is the passphrase window's Cancel, and the window never holds a passphrase it was not
    /// typed.
    #[test]
    fn escape_cancels_the_passphrase_window() {
        let ctx = egui::Context::default();
        let (mut a, mut b, mut focus, mut opened) = (Secret::new(String::new()), Secret::new(String::new()), false, None);
        let mut cancel = false;
        for frame in 0..3 {
            let mut input = egui::RawInput::default();
            if frame == 2 {
                input.events.push(egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() });
            }
            let mut out = ctx.run_ui(input, |ui| {
                cancel |= passphrase_body(ui, "Choose a passphrase", "", &mut a, &mut b, true, &mut focus, &mut opened).cancel;
            });
            out.textures_delta.clear();
        }
        assert!(cancel && a.is_empty() && b.is_empty());
    }

    /// R13x77-3: a manager a page opened has no keyboard default. Return, Space, Tab, Delete,
    /// Ctrl+C and the typed `u` of Win+U never reach it; only moving and Escape do; the Win+U chord
    /// from the hook is dropped for it, and for any guarded window until its guard is armed.
    #[test]
    fn a_page_opened_manager_takes_no_keyboard_default() {
        use winit::keyboard::NamedKey as K;
        for k in [Key::Named(K::Enter), Key::Named(K::Space), Key::Named(K::Tab), Key::Named(K::Delete), Key::Named(K::Backspace), Key::Character(" ".into()), Key::Character("u".into()), Key::Character("c".into())] {
            assert!(!pointer_only_key_allowed(&k), "{k:?} must not reach a page-opened manager");
        }
        for k in [Key::Named(K::ArrowDown), Key::Named(K::ArrowUp), Key::Named(K::PageDown), Key::Named(K::Escape)] {
            assert!(pointer_only_key_allowed(&k), "{k:?} moves or closes");
        }
        assert!(pointer_only_drops(&WindowEvent::Ime(winit::event::Ime::Enabled)));
        assert!(!pointer_only_drops(&WindowEvent::Focused(true)) && !pointer_only_drops(&WindowEvent::RedrawRequested));
        let src = include_str!("pwm_ui.rs");
        let prod = &src[..src.find("#[cfg(test)]").unwrap()];
        let ev = &prod[prod.find("pub fn event(&mut self, e: &WindowEvent)").unwrap()..];
        assert!(ev[..ev.find("match e {").unwrap()].contains("if self.pointer_only && pointer_only_drops(e) {"));
        assert!(prod.contains("self.pointer_only = true;"));
    }

    #[test]
    fn acts_never_print_secrets() {
        let act = PwmAct::PanelOk { name: "github".into(), user: "me".into(), password: Secret::new("hunter2".into()), toggle: Some(true) };
        let s = format!("{act:?}");
        assert!(s.contains("github") && s.contains("Secret(<redacted>)") && !s.contains("hunter2"));
        let act = PwmAct::Settings(vec![("master".into(), Secret::new("s3cret".into()))]);
        assert!(!format!("{act:?}").contains("s3cret"));
    }
}
