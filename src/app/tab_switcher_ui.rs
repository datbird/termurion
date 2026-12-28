//! Control-Tab switcher overlay (`iTermTabSwitcher.swift`, `PTYTabView.m`):
//! floating non-activating `EguiHost` list + multi-pane tab thumbnail preview,
//! working identically on Windows, Linux, and macOS Metal.

use std::collections::HashMap;
use std::time::Instant;

use winit::event::{ElementState, MouseScrollDelta, TouchPhase, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key as WKey, NamedKey};
use winit::window::WindowId;

use super::*;
use crate::egui_host::EguiHost;
use crate::open_quickly_ui::{self, PreviewWindow};
use crate::tab_switcher::{
    self, BADGE_SIZE, BADGE_SPACING, COLOR_STRIPE_VERTICAL_INSET, COLOR_STRIPE_WIDTH,
    COLOR_STRIPE_X, COLUMN_SPACING, ICON_SIZE, ICON_SPACING, LEADING, LINE_SPACING,
    PANEL_CORNER_RADIUS, PANEL_INSET, PREF_KEY, ROW_CORNER_RADIUS, ROW_HEIGHT, SCROLL_STEP,
    SECONDARY_FONT_SIZE, Switcher, SwitcherItem, TITLE_FONT_SIZE, TRAILING, TmuxBadge,
};

/// How long a passed-on key waits for the page switched to to take focus.
const HELD_KEY_BOUND: std::time::Duration = std::time::Duration::from_millis(1000);

/// What waits for a page that is not up yet: the passed-on press and release, or a key event
/// for that page typed after it (Linux, where Termurion hands keys to pages itself).
pub(super) enum PageKeyItem {
    Dispatch(crate::webhost::KeyEvent),
    Winit { physical: winit::keyboard::PhysicalKey, logical: WKey, text: Option<String>, pressed: bool, mods: crate::mouse::Mods },
}

/// A passed-on key as the address field reads one: its key and the text it types (the layout's,
/// else the chord's own character; none with Ctrl, Alt or Win, which type nothing there).
fn field_key_of(chord: &crate::menus::Chord, typed: Option<&str>) -> (WKey, Option<String>) {
    use crate::menus::ChordKey as K;
    let named = |k| WKey::Named(k);
    let logical = match chord.key {
        K::Char(c) => WKey::Character(c.to_string().into()),
        K::Up => named(NamedKey::ArrowUp),
        K::Down => named(NamedKey::ArrowDown),
        K::Left => named(NamedKey::ArrowLeft),
        K::Right => named(NamedKey::ArrowRight),
        K::Home => named(NamedKey::Home),
        K::End => named(NamedKey::End),
        K::PageUp => named(NamedKey::PageUp),
        K::PageDown => named(NamedKey::PageDown),
        K::Delete => named(NamedKey::Delete),
        // The field has no F-key of its own (F6 focuses it, and it has the keyboard already).
        K::F(_) => WKey::Unidentified(winit::keyboard::NativeKey::Unidentified),
        K::Enter => named(NamedKey::Enter),
        K::Tab => named(NamedKey::Tab),
        K::Escape => named(NamedKey::Escape),
        K::Backspace => named(NamedKey::Backspace),
        K::Space => named(NamedKey::Space),
    };
    let text = if chord.ctrl || chord.alt || chord.cmd {
        None
    } else {
        match chord.key {
            K::Char(_) | K::Space => crate::browser_keys::own_char(chord, typed.filter(|t| !t.chars().any(char::is_control))),
            _ => None,
        }
    };
    (logical, text)
}

/// A passed-on key and what queued behind it (`tab_switcher::HeldKey`).
pub(super) type HeldPageKey = tab_switcher::HeldKey<PageKeyItem>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UiAction {
    None,
    Hover(usize),
    Commit(usize),
    Step(bool),
}

struct SwitcherWin {
    host: EguiHost,
    items: Vec<SwitcherItem>,
    selected: usize,
    dark: bool,
    panel_rect: Rect,
    scroll_accum: f32,
    scroll_to_selected: bool,
    icon_textures: HashMap<u64, egui::TextureHandle>,
    last_cursor: Option<(f64, f64)>,
}

impl SwitcherWin {
    fn open(
        event_loop: &ActiveEventLoop,
        gpu: &crate::gpu_shared::GpuShared,
        items: Vec<SwitcherItem>,
        selected: usize,
        dark: bool,
        rect_pt: Rect,
        scale: f32,
    ) -> Result<SwitcherWin, String> {
        let attrs = crate::platform::window::attributes()
            .with_title("Tab Switcher")
            .with_decorations(false)
            .with_resizable(false)
            .with_active(false)
            .with_window_level(winit::window::WindowLevel::AlwaysOnTop)
            .with_visible(false)
            .with_inner_size(winit::dpi::LogicalSize::new(rect_pt.w as f64, rect_pt.h as f64));
        let attrs = crate::platform::window_style::skip_taskbar(attrs);
        let host = EguiHost::open_with(event_loop, gpu, attrs)?;
        open_quickly_ui::install_fonts(host.ctx());
        host.ctx().set_visuals(if dark { egui::Visuals::dark() } else { egui::Visuals::light() });
        crate::platform::window_style::no_activate(&host.window);
        crate::platform::window_style::round_corners(&host.window);
        let mut win = SwitcherWin {
            host,
            items,
            selected,
            dark,
            panel_rect: rect_pt,
            scroll_accum: 0.0,
            scroll_to_selected: true,
            icon_textures: HashMap::new(),
            last_cursor: None,
        };
        win.place_and_show(rect_pt, scale, true);
        Ok(win)
    }

    fn id(&self) -> WindowId {
        self.host.id()
    }

    fn place_and_show(&mut self, rect_pt: Rect, scale: f32, show: bool) {
        self.panel_rect = rect_pt;
        let k = scale as f64;
        self.host.window.set_outer_position(winit::dpi::PhysicalPosition::new(
            (rect_pt.x as f64 * k).round(),
            (rect_pt.y as f64 * k).round(),
        ));
        let _ = self.host.window.request_inner_size(winit::dpi::PhysicalSize::new(
            (rect_pt.w as f64 * k).round().max(1.0) as u32,
            (rect_pt.h as f64 * k).round().max(1.0) as u32,
        ));
        if show {
            crate::platform::window_style::show_no_activate(&self.host.window);
        }
        self.host.request_redraw();
    }

    fn set_selected(&mut self, index: usize) {
        self.selected = index;
        self.scroll_to_selected = true;
        self.host.request_redraw();
    }

    fn update_items(&mut self, items: Vec<SwitcherItem>, selected: usize, rect_pt: Rect, scale: f32) {
        self.items = items;
        self.selected = selected;
        self.scroll_to_selected = true;
        if (self.panel_rect.h - rect_pt.h).abs() > 0.5 || (self.panel_rect.w - rect_pt.w).abs() > 0.5 {
            self.place_and_show(rect_pt, scale, false);
        } else {
            self.host.request_redraw();
        }
    }

    fn event(&mut self, event: &WindowEvent) -> UiAction {
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let moved = self.last_cursor.is_none_or(|(x, y)| (x - position.x).abs() > 0.5 || (y - position.y).abs() > 0.5);
                self.last_cursor = Some((position.x, position.y));
                self.host.event(event);
                if moved {
                    self.host.request_redraw();
                }
                UiAction::None
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let scale = self.host.window.scale_factor() as f32;
                match delta {
                    MouseScrollDelta::LineDelta(_, y) => {
                        if *y != 0.0 {
                            return UiAction::Step(*y < 0.0);
                        }
                    }
                    MouseScrollDelta::PixelDelta(pos) => {
                        if *phase == TouchPhase::Started {
                            self.scroll_accum = 0.0;
                        }
                        self.scroll_accum += pos.y as f32 / scale.max(1.0);
                        if self.scroll_accum.abs() >= SCROLL_STEP {
                            let forwards = self.scroll_accum < 0.0;
                            self.scroll_accum += if forwards { SCROLL_STEP } else { -SCROLL_STEP };
                            return UiAction::Step(forwards);
                        }
                    }
                }
                UiAction::None
            }
            WindowEvent::RedrawRequested => self.redraw(),
            other => {
                self.host.event(other);
                UiAction::None
            }
        }
    }

    fn icon_texture(&mut self, key: u64, pixels: &[u8], size: (u32, u32)) -> egui::TextureHandle {
        self.icon_textures
            .entry(key)
            .or_insert_with(|| {
                let img = egui::ColorImage::from_rgba_unmultiplied([size.0 as usize, size.1 as usize], pixels);
                self.host.ctx().load_texture(format!("tab-switcher-icon-{key}"), img, egui::TextureOptions::LINEAR)
            })
            .clone()
    }

    fn redraw(&mut self) -> UiAction {
        let dark = self.dark;
        let selected = self.selected;
        let shows_icon_column = self.items.iter().any(|it| it.icon.is_some());
        let reveal = std::mem::take(&mut self.scroll_to_selected);
        let now = Instant::now();
        let items = self.items.clone();
        let mut textures: HashMap<u64, egui::TextureHandle> = HashMap::new();
        for it in &items {
            if let Some(crate::scene::TabImage::Picture { key, pixels, size }) = &it.icon {
                let tex = self.icon_texture(*key, pixels, *size);
                textures.insert(*key, tex);
            }
        }

        let mut action = UiAction::None;
        let base_text = if dark {
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 166)
        } else {
            egui::Color32::from_rgba_unmultiplied(0, 0, 0, 166)
        };
        let selected_text = if dark { egui::Color32::WHITE } else { egui::Color32::BLACK };
        let selected_bg = if dark {
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 38)
        } else {
            egui::Color32::from_rgba_unmultiplied(255, 255, 255, 128)
        };
        let panel_bg = if dark {
            egui::Color32::from_rgb(36, 36, 38)
        } else {
            egui::Color32::from_rgb(240, 240, 244)
        };

        self.host.paint(|ui| {
            let frame = egui::Frame::NONE
                .fill(panel_bg)
                .corner_radius(PANEL_CORNER_RADIUS)
                .inner_margin(PANEL_INSET);
            egui::CentralPanel::default().frame(frame).show(ui, |ui| {
                let row_w = ui.available_width();
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (i, item) in items.iter().enumerate() {
                            let is_sel = i == selected;
                            let (rect, resp) = ui.allocate_exact_size(egui::vec2(row_w, ROW_HEIGHT), egui::Sense::click());
                            if reveal && is_sel {
                                resp.scroll_to_me(None);
                            }
                            if resp.clicked() {
                                action = UiAction::Commit(i);
                            } else if resp.hovered() && !is_sel && ui.input(|inp| inp.pointer.delta().length_sq() > 0.0) && matches!(action, UiAction::None) {
                                action = UiAction::Hover(i);
                            }

                            let painter = ui.painter();
                            if is_sel {
                                painter.rect_filled(rect, ROW_CORNER_RADIUS, selected_bg);
                            }
                            if let Some(c) = item.tab_color {
                                let stripe = egui::Rect::from_min_size(
                                    egui::pos2(rect.min.x + COLOR_STRIPE_X, rect.min.y + COLOR_STRIPE_VERTICAL_INSET),
                                    egui::vec2(COLOR_STRIPE_WIDTH, (ROW_HEIGHT - 2.0 * COLOR_STRIPE_VERTICAL_INSET).max(0.0)),
                                );
                                painter.rect_filled(stripe, COLOR_STRIPE_WIDTH / 2.0, egui::Color32::from_rgb(c.r, c.g, c.b));
                            }

                            let mut text_x = rect.min.x + LEADING;
                            if shows_icon_column {
                                let icon_rect = egui::Rect::from_min_size(
                                    egui::pos2(text_x, rect.min.y + (ROW_HEIGHT - ICON_SIZE) / 2.0),
                                    egui::vec2(ICON_SIZE, ICON_SIZE),
                                );
                                match &item.icon {
                                    Some(crate::scene::TabImage::Picture { key, .. }) => {
                                        if let Some(tex) = textures.get(key) {
                                            painter.image(
                                                tex.id(),
                                                icon_rect,
                                                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                                egui::Color32::WHITE,
                                            );
                                        }
                                    }
                                    Some(crate::scene::TabImage::Letter { letter, color }) => {
                                        painter.circle_filled(
                                            icon_rect.center(),
                                            ICON_SIZE / 2.0 - 1.0,
                                            egui::Color32::from_rgb(color.r, color.g, color.b),
                                        );
                                        painter.text(
                                            icon_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            letter,
                                            egui::FontId::new(15.0, open_quickly_ui::bold()),
                                            egui::Color32::WHITE,
                                        );
                                    }
                                    None => {}
                                }
                                text_x += ICON_SIZE + ICON_SPACING;
                            }

                            let text_right = rect.max.x - TRAILING;
                            let color = if is_sel { selected_text } else { base_text };

                            let last_seen = tab_switcher::last_seen_text(item.last_seen, now);
                            let last_seen_galley = last_seen.as_deref().map(|txt| {
                                let mut job = egui::text::LayoutJob::default();
                                job.append(txt, 0.0, egui::TextFormat {
                                    font_id: egui::FontId::proportional(SECONDARY_FONT_SIZE),
                                    color,
                                    ..Default::default()
                                });
                                painter.layout_job(job)
                            });
                            let last_seen_w = last_seen_galley.as_ref().map_or(0.0, |g| g.size().x.ceil());

                            let segs = item.secondary_segments();
                            let has_secondary = !segs.is_empty();
                            let title_h = TITLE_FONT_SIZE + 3.0;
                            let sec_h = SECONDARY_FONT_SIZE + 2.0;
                            let block_h = if has_secondary { title_h + LINE_SPACING + sec_h } else { title_h };
                            let title_y = rect.min.y + (ROW_HEIGHT - block_h) / 2.0;

                            if let Some(g) = last_seen_galley {
                                let ly = title_y + (title_h - g.size().y) / 2.0;
                                painter.galley(egui::pos2(text_right - last_seen_w, ly), g, color);
                            }

                            let mut title_right = if last_seen_w > 0.0 {
                                text_right - last_seen_w - COLUMN_SPACING
                            } else {
                                text_right
                            };

                            if item.tmux_badge != TmuxBadge::None {
                                let badge_rect = egui::Rect::from_min_size(
                                    egui::pos2(title_right - BADGE_SIZE, title_y + (title_h - BADGE_SIZE) / 2.0),
                                    egui::vec2(BADGE_SIZE, BADGE_SIZE),
                                );
                                draw_tmux_badge(painter, badge_rect, item.tmux_badge, color);
                                if let Some(desc) = item.tmux_badge.description() {
                                    ui.interact(badge_rect, ui.id().with(("tmux-badge", i)), egui::Sense::hover())
                                        .on_hover_text(desc);
                                }
                                title_right -= BADGE_SIZE + BADGE_SPACING;
                            }

                            let mut title_x = text_x;
                            if let Some(dot) = item.dot_color {
                                let center = egui::pos2(title_x + BADGE_SIZE / 2.0, title_y + title_h / 2.0);
                                painter.circle_filled(center, 4.0, egui::Color32::from_rgb(dot.r, dot.g, dot.b));
                                title_x += BADGE_SIZE + BADGE_SPACING;
                            } else if let Some(state_icon) = item.state_icon {
                                let glyph = crate::scene::tab_icon_glyph(state_icon);
                                let ir = egui::Rect::from_min_size(
                                    egui::pos2(title_x, title_y + (title_h - BADGE_SIZE) / 2.0),
                                    egui::vec2(BADGE_SIZE, BADGE_SIZE),
                                );
                                painter.text(
                                    ir.center(),
                                    egui::Align2::CENTER_CENTER,
                                    glyph,
                                    egui::FontId::new(12.0, open_quickly_ui::icons()),
                                    color,
                                );
                                title_x += BADGE_SIZE + BADGE_SPACING;
                            }

                            let avail_title_w = (title_right - title_x).max(0.0);
                            if avail_title_w > 1.0 && !item.title.is_empty() {
                                let mut job = egui::text::LayoutJob::default();
                                job.append(&item.title, 0.0, egui::TextFormat {
                                    font_id: egui::FontId::proportional(TITLE_FONT_SIZE),
                                    color,
                                    ..Default::default()
                                });
                                job.wrap = egui::text::TextWrapping {
                                    max_width: avail_title_w,
                                    max_rows: 1,
                                    break_anywhere: true,
                                    overflow_character: Some('\u{2026}'),
                                };
                                let g = painter.layout_job(job);
                                painter.galley(egui::pos2(title_x, title_y), g, color);
                            }

                            if has_secondary {
                                let avail_sec_w = (text_right - text_x).max(0.0);
                                if avail_sec_w > 1.0 {
                                    let mut job = egui::text::LayoutJob::default();
                                    for (seg, seg_color) in segs {
                                        let c = seg_color.map_or(color, |rgb| egui::Color32::from_rgb(rgb.r, rgb.g, rgb.b));
                                        job.append(&seg, 0.0, egui::TextFormat {
                                            font_id: egui::FontId::proportional(SECONDARY_FONT_SIZE),
                                            color: c,
                                            ..Default::default()
                                        });
                                    }
                                    job.wrap = egui::text::TextWrapping {
                                        max_width: avail_sec_w,
                                        max_rows: 1,
                                        break_anywhere: true,
                                        overflow_character: Some('\u{2026}'),
                                    };
                                    let g = painter.layout_job(job);
                                    painter.galley(egui::pos2(text_x, title_y + title_h + LINE_SPACING), g, color);
                                }
                            }
                        }
                    });
            });
        });
        action
    }
}

fn draw_tmux_badge(painter: &egui::Painter, r: egui::Rect, badge: TmuxBadge, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.2, color);
    match badge {
        TmuxBadge::None => {}
        TmuxBadge::Client => {
            // 2x2 split panes icon (`rectangle.split.2x2`).
            let inner = r.shrink(1.5);
            painter.rect_stroke(inner, 2.0, stroke, egui::StrokeKind::Inside);
            let c = inner.center();
            painter.line_segment([egui::pos2(c.x, inner.min.y), egui::pos2(c.x, inner.max.y)], stroke);
            painter.line_segment([egui::pos2(inner.min.x, c.y), egui::pos2(inner.max.x, c.y)], stroke);
        }
        TmuxBadge::Gateway => {
            // Terminal window connected to a line below (`rectangle.connected.to.line.below`).
            let box_r = egui::Rect::from_min_max(
                egui::pos2(r.min.x + 2.0, r.min.y + 1.5),
                egui::pos2(r.max.x - 2.0, r.max.y - 5.0),
            );
            painter.rect_stroke(box_r, 1.5, stroke, egui::StrokeKind::Inside);
            let cx = r.center().x;
            let bar_y = r.max.y - 2.0;
            painter.line_segment([egui::pos2(cx, box_r.max.y), egui::pos2(cx, bar_y)], stroke);
            painter.line_segment([egui::pos2(r.min.x + 2.0, bar_y), egui::pos2(r.max.x - 2.0, bar_y)], stroke);
        }
    }
}

/// How often the modifiers are read while a page has the keyboard during a cycle.
const CYCLE_POLL: std::time::Duration = std::time::Duration::from_millis(30);

/// Per-window Control-Tab switcher state and floating overlay windows (`swap_live`).
pub(super) struct TabSwitcherUi {
    switcher: Switcher,
    window: Option<SwitcherWin>,
    preview: Option<PreviewWindow>,
    /// Captured multi-pane tab thumbnails cached by `tab_id` for the lifetime of this switcher session.
    thumbs: HashMap<u64, (u32, u32, Vec<u8>)>,
    /// Captured browser pane web snapshots cached by `PaneId` for tab compositing.
    browser_shots: HashMap<PaneId, (u32, u32, Vec<u8>)>,
    pub(super) pending_browser: std::collections::HashSet<PaneId>,
    /// True while closing a tab from inside the switcher so selecting its neighbor keeps the switcher open.
    removing_tab: bool,
}

impl App {
    pub(super) fn tab_switcher_active(&self) -> bool {
        self.tab_switcher.is_some()
    }

    pub(super) fn tab_switcher_removing_tab(&self) -> bool {
        self.tab_switcher.as_ref().is_some_and(|s| s.removing_tab)
    }

    /// Highlighted tab id for the tab-bar preview outline, only once the overlay is visible.
    pub(super) fn tab_switcher_previewed_tab(&self) -> Option<u64> {
        self.tab_switcher
            .as_ref()
            .filter(|s| s.switcher.is_visible())
            .and_then(|s| s.switcher.highlighted_id())
    }

    /// Starts the Control-Tab switcher if enabled, the window has 2+ tabs, and a modifier is held.
    /// Returns `true` if the switcher took over cycling.
    pub(super) fn try_begin_tab_switcher(&mut self, forward: bool) -> bool {
        if self.tab_switcher.is_some() {
            self.step_tab_switcher(forward);
            return true;
        }
        let enabled = self.globals.bool(PREF_KEY);
        if !enabled || self.tabs.len() < 2 || !tab_switcher::has_cycle_modifier(self.mods) {
            return false;
        }
        let Some(active_id) = self.tabs.get(self.active).map(|t| t.id) else {
            return false;
        };
        let items = self.build_switcher_items();
        let Some(switcher) = Switcher::try_open(enabled, items, active_id, forward, self.mods, Instant::now()) else {
            return false;
        };
        self.tab_switcher = Some(TabSwitcherUi {
            switcher,
            window: None,
            preview: None,
            thumbs: HashMap::new(),
            browser_shots: HashMap::new(),
            pending_browser: std::collections::HashSet::new(),
            removing_tab: false,
        });
        true
    }

    fn build_switcher_items(&self) -> Vec<SwitcherItem> {
        let active_id = self.tabs.get(self.active).map(|t| t.id);
        let html = self.globals.bool("HTMLTabTitles");
        let home = crate::platform::paths::home_dir();

        // Preserve MRU order, appending any tab not yet tracked by `mru.order()` in display order.
        let mut ordered: Vec<&Tab> = Vec::with_capacity(self.tabs.len());
        for &id in self.mru.order() {
            if let Some(t) = self.tabs.iter().find(|t| t.id == id) {
                ordered.push(t);
            }
        }
        for i in self.tab_indices_in_shortcut_order() {
            if let Some(t) = self.tabs.get(i)
                && !ordered.iter().any(|o| o.id == t.id)
            {
                ordered.push(t);
            }
        }

        ordered
            .into_iter()
            .map(|t| {
                let raw_title = crate::tab_layout::tab_title(
                    self.tmux_tab_label(t.focused()),
                    self.tab_title_text(t),
                    || self.session_title(t.focused()),
                );
                let plain = tab_switcher::single_line(&crate::tab_layout::plain_title(&raw_title, html));
                let title = if plain.is_empty() {
                    tab_switcher::single_line(&self.session_title(t.focused()))
                } else {
                    plain
                };
                let (st, patterns) = self.resolved_tab_status(t);
                let look = self.tab_look_with(t, st.as_ref(), &patterns);
                let show_on_tabs = self.globals.bool(crate::status_tool::SUBTITLE_KEY);
                let status_text = st
                    .as_ref()
                    .filter(|_| show_on_tabs)
                    .and_then(|s| s.status.as_deref())
                    .map(crate::status_tool::display_status)
                    .map(|s| tab_switcher::single_line(&s))
                    .filter(|s| !s.is_empty());
                let status_color = st
                    .as_ref()
                    .filter(|_| show_on_tabs && status_text.is_some())
                    .and_then(|s| s.display_text_color(&patterns));
                let detail = st
                    .as_ref()
                    .and_then(|s| s.detail.as_deref())
                    .map(tab_switcher::single_line)
                    .filter(|s| !s.is_empty());
                let (directory, hostname) = self
                    .panes
                    .get(&t.focused())
                    .map(|p| {
                        let own = p.own();
                        let sh = own.shell();
                        let dir = sh
                            .cwd
                            .as_deref()
                            .map(|c| tab_switcher::single_line(&tab_switcher::abbreviate_home(c, home.as_deref())))
                            .filter(|s| !s.is_empty());
                        let host = if !super::statusbar_content::is_this_machine(sh.host.as_deref(), sh.machine_id.as_deref()) {
                            sh.host.as_deref().map(tab_switcher::single_line).filter(|s| !s.is_empty())
                        } else {
                            None
                        };
                        (dir, host)
                    })
                    .unwrap_or((None, None));
                let tmux_badge = if t.layout.panes().iter().any(|p| self.is_tmux_gateway(*p)) {
                    TmuxBadge::Gateway
                } else if t.tmux_node.is_some() || self.panes.get(&t.focused()).is_some_and(|p| p.tmux_io().is_some()) {
                    TmuxBadge::Client
                } else {
                    TmuxBadge::None
                };
                SwitcherItem {
                    tab_id: t.id,
                    title,
                    icon: look.icon_image,
                    status_text,
                    status_color,
                    detail,
                    directory,
                    hostname,
                    tab_color: look.color,
                    state_icon: look.icon,
                    dot_color: look.dot,
                    tmux_badge,
                    last_seen: (Some(t.id) != active_id).then_some(t.last_selected).flatten(),
                }
            })
            .collect()
    }

    pub(super) fn step_tab_switcher(&mut self, forward: bool) {
        let Some(ui) = self.tab_switcher.as_mut() else {
            return;
        };
        let index = ui.switcher.step(forward);
        let visible = ui.switcher.is_visible();
        if let Some(win) = ui.window.as_mut() {
            win.set_selected(index);
        }
        if visible {
            self.update_tab_switcher_preview();
            self.invalidate_for_tab_switcher();
        }
    }

    fn set_tab_switcher_index(&mut self, index: usize) {
        let Some(ui) = self.tab_switcher.as_mut() else {
            return;
        };
        if !ui.switcher.select_index(index) {
            return;
        }
        let visible = ui.switcher.is_visible();
        if let Some(win) = ui.window.as_mut() {
            win.set_selected(index);
        }
        if visible {
            self.update_tab_switcher_preview();
            self.invalidate_for_tab_switcher();
        }
    }

    fn invalidate_for_tab_switcher(&mut self) {
        if let Some(g) = self.gpu.as_ref() {
            g.scene.invalidate();
        }
        self.redraw();
    }

    /// Drives the 120 ms `show_delay` before opening the floating switcher overlay.
    /// Zero wakeups once visible or when inactive.
    pub(super) fn tick_tab_switcher(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        let ui = self.tab_switcher.as_mut()?;
        if ui.switcher.is_visible() {
            return None;
        }
        let now = Instant::now();
        if ui.switcher.tick(now) {
            self.show_tab_switcher(event_loop);
            return None;
        }
        ui.switcher.show_deadline()
    }

    fn tab_switcher_geometry(&self, item_count: usize, image: Option<(u32, u32)>) -> (Rect, Rect, f32, bool) {
        let scale = self.scale().max(1.0);
        let (work_px, _) = self.monitor_rects().unwrap_or((
            Rect { x: 0.0, y: 0.0, w: 1440.0 * scale, h: 900.0 * scale },
            Rect { x: 0.0, y: 0.0, w: 1440.0 * scale, h: 900.0 * scale },
        ));
        let to_pt = |r: Rect| Rect { x: r.x / scale, y: r.y / scale, w: r.w / scale, h: r.h / scale };
        let work_pt = to_pt(work_px);

        let anchor_px = self
            .gpu
            .as_ref()
            .and_then(|g| {
                let pos = g.window.outer_position().ok()?;
                let sz = g.window.outer_size();
                Some(Rect { x: pos.x as f32, y: pos.y as f32, w: sz.width as f32, h: sz.height as f32 })
            })
            .unwrap_or(work_px);
        let anchor_pt = to_pt(anchor_px);

        let avoiding_px = self
            .gpu
            .as_ref()
            .and_then(|g| {
                let bar = self.tab_bar_rect()?;
                let origin = g.window.inner_position().or_else(|_| g.window.outer_position()).ok()?;
                Some(Rect { x: origin.x as f32 + bar.x, y: origin.y as f32 + bar.y, w: bar.w, h: bar.h })
            })
            .unwrap_or(Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 });
        let avoiding_pt = to_pt(avoiding_px);

        let preview_space = open_quickly_ui::PREVIEW_GAP + open_quickly_ui::PREVIEW_W;
        let shows_preview = tab_switcher::shows_preview(work_pt.w, preview_space);
        let panel_w = tab_switcher::panel_width(work_pt.w);
        let panel_h = tab_switcher::panel_height(item_count);
        let preview_h = if shows_preview {
            open_quickly_ui::preview_height(work_pt, image)
        } else {
            0.0
        };
        let group_size = (panel_w + if shows_preview { preview_space } else { 0.0 }, panel_h.max(preview_h));
        let (gx, gy) = tab_switcher::group_origin(group_size, anchor_pt, avoiding_pt, work_pt);
        (Rect { x: gx, y: gy, w: panel_w, h: panel_h }, work_pt, scale, shows_preview)
    }

    fn show_tab_switcher(&mut self, event_loop: &ActiveEventLoop) {
        let Some(highlighted_id) = self.tab_switcher.as_ref().and_then(|s| s.switcher.highlighted_id()) else {
            return;
        };
        let thumb_size = self.ensure_tab_thumbnail(highlighted_id);
        let item_count = self.tab_switcher.as_ref().map_or(0, |s| s.switcher.items().len());
        let (panel_pt, work_pt, scale, shows_preview) = self.tab_switcher_geometry(item_count, thumb_size);

        let dark = self.dark();
        let Some(g) = self.gpu.as_ref() else {
            return;
        };
        let shared = g.shared();
        let (items, selected) = match self.tab_switcher.as_ref() {
            Some(ui) => (ui.switcher.items().to_vec(), ui.switcher.selected_index()),
            None => return,
        };
        match SwitcherWin::open(event_loop, &shared, items, selected, dark, panel_pt, scale) {
            Ok(win) => {
                if let Some(ui) = self.tab_switcher.as_mut() {
                    ui.window = Some(win);
                }
            }
            Err(e) => {
                self.banners.set("window", format!("Could not open tab switcher: {e}"));
                return;
            }
        }
        if shows_preview && self.tab_switcher.as_ref().is_some_and(|ui| ui.preview.is_none()) {
            match PreviewWindow::open(event_loop, &shared, dark) {
                Ok(p) => {
                    if let Some(ui) = self.tab_switcher.as_mut() {
                        ui.preview = Some(p);
                    }
                }
                Err(e) => {
                    self.banners.set("window", format!("Could not open tab preview: {e}"));
                }
            }
        }
        self.place_tab_switcher_preview(panel_pt, work_pt, scale, shows_preview);
        self.invalidate_for_tab_switcher();
    }

    fn update_tab_switcher_preview(&mut self) {
        let Some(highlighted_id) = self.tab_switcher.as_ref().and_then(|s| s.switcher.highlighted_id()) else {
            return;
        };
        let thumb_size = self.ensure_tab_thumbnail(highlighted_id);
        let item_count = self.tab_switcher.as_ref().map_or(0, |s| s.switcher.items().len());
        let panel_pt = self
            .tab_switcher
            .as_ref()
            .and_then(|s| s.window.as_ref())
            .map(|w| w.panel_rect);
        let (fallback_pt, work_pt, scale, shows_preview) = self.tab_switcher_geometry(item_count, thumb_size);
        self.place_tab_switcher_preview(panel_pt.unwrap_or(fallback_pt), work_pt, scale, shows_preview);
    }

    fn place_tab_switcher_preview(&mut self, panel_pt: Rect, work_pt: Rect, scale: f32, shows_preview: bool) {
        let Some(ui) = self.tab_switcher.as_mut() else {
            return;
        };
        let Some(p) = ui.preview.as_mut() else {
            return;
        };
        if !shows_preview {
            p.hide();
            return;
        }
        let Some(item) = ui.switcher.highlighted() else {
            p.hide();
            return;
        };
        let img = ui.thumbs.get(&item.tab_id).map(|(w, h, px)| (*w, *h, px.as_slice()));
        let img_size = img.map(|(w, h, _)| (w, h));
        let r = open_quickly_ui::preview_rect(panel_pt, work_pt, img_size);
        let detail = item.location().unwrap_or_default();
        p.set(item.tab_id, &item.title, &detail, img);
        p.place(Rect { x: r.x * scale, y: r.y * scale, w: r.w * scale, h: r.h * scale });
    }

    /// Captures a multi-pane thumbnail for `tab_id` once and caches it on `TabSwitcherUi`.
    fn ensure_tab_thumbnail(&mut self, tab_id: u64) -> Option<(u32, u32)> {
        if let Some((w, h, _)) = self.tab_switcher.as_ref().and_then(|ui| ui.thumbs.get(&tab_id)) {
            return Some((*w, *h));
        }
        if let Some(tab) = self.tabs.iter().find(|t| t.id == tab_id).cloned() {
            for pane in tab.layout.panes() {
                if self.is_browser_pane(pane) {
                    let need = self.tab_switcher.as_ref().is_some_and(|ui| {
                        !ui.browser_shots.contains_key(&pane) && !ui.pending_browser.contains(&pane)
                    });
                    if need && self.request_browser_preview_png(pane)
                        && let Some(ui) = self.tab_switcher.as_mut()
                    {
                        ui.pending_browser.insert(pane);
                    }
                }
            }
        }
        let shot = self.capture_tab_thumbnail(tab_id)?;
        let size = (shot.0, shot.1);
        if let Some(ui) = self.tab_switcher.as_mut() {
            ui.thumbs.insert(tab_id, shot);
        }
        Some(size)
    }

    pub(super) fn tab_switcher_browser_snapshot_ready(&mut self, pane: PaneId, img: (u32, u32, Vec<u8>)) {
        let refresh = {
            let Some(ui) = self.tab_switcher.as_mut() else { return };
            ui.browser_shots.insert(pane, img);
            let affected: Vec<u64> = self
                .tabs
                .iter()
                .filter(|t| t.layout.panes().contains(&pane))
                .map(|t| t.id)
                .collect();
            for tid in &affected {
                ui.thumbs.remove(tid);
            }
            ui.switcher.is_visible() && ui.switcher.highlighted_id().is_some_and(|id| affected.contains(&id))
        };
        if refresh {
            self.update_tab_switcher_preview();
            self.invalidate_for_tab_switcher();
        }
    }

    fn capture_tab_thumbnail(&mut self, tab_id: u64) -> Option<(u32, u32, Vec<u8>)> {
        let tab = self.tabs.iter().find(|t| t.id == tab_id)?.clone();
        let area = self.content_area();
        let max_side = self.gpu.as_ref()?.win.max_texture_side();
        let w = (area.w.round() as u32).clamp(1, max_side);
        let h = (area.h.round() as u32).clamp(1, max_side);
        let local_area = Rect { x: 0.0, y: 0.0, w: area.w, h: area.h };
        let draw_default = self.draw_prefs();
        let divider_bg = crate::palette::rgb(89, 89, 89);
        let mut frame = Frame {
            clear: scene::rgba(divider_bg, 1.0),
            gap_underlines: !draw_default.solid_underlines,
            ..Default::default()
        };
        let visible = self.visible(&tab);
        for (pane_id, raw_rect) in &visible {
            let rect = Rect { x: raw_rect.x - area.x, y: raw_rect.y - area.y, ..*raw_rect };
            let (bg, fx_rules) = {
                let Some(p) = self.panes.get(pane_id) else {
                    continue;
                };
                (p.screen().palette.bg, p.fx_rules.clone())
            };
            frame.quads.push(scene::Quad { rect, color: scene::rgba(bg, 1.0) });
            if let Some((image, mode, blend)) = self.background_of(*pane_id) {
                let pieces = crate::bgimage::quads(mode, image.size, rect, rect);
                scene::background(&mut frame, rect, &pieces, &image, bg, blend);
            }
            if !self.is_browser_pane(*pane_id) {
                let cell = self.pane_cell(*pane_id);
                let face = self.pane_face(*pane_id);
                let mut draw = self.draw_prefs_for(face);
                draw.fx_rules = Some(fx_rules);
                let inner = self.text_rect(*pane_id, rect);
                if let Some(p) = self.panes.get(pane_id) {
                    let s = p.screen();
                    let hl = super::screenshot_ui::picture_highlights();
                    let look = crate::cursor_look::CursorLook::shown(false);
                    scene::pane_with(&mut frame, &s, inner, cell, false, &look, &draw, Some(&hl), face, None);
                }
            }
        }
        if tab.zoomed.is_none() {
            scene::dividers(&mut frame, &tab.layout.dividers(local_area, self.gap()), self.divider_color());
        }
        let gpu = self.gpu.as_mut()?;
        let mut px = gpu.win.capture(&frame, None, w, h).ok()?;
        for (pane_id, raw_rect) in &visible {
            if self.is_browser_pane(*pane_id)
                && let Some((sw, sh, srgba)) = self.tab_switcher.as_ref().and_then(|ui| ui.browser_shots.get(pane_id))
            {
                let rect = Rect { x: raw_rect.x - area.x, y: raw_rect.y - area.y, ..*raw_rect };
                blit_rgba_scaled(&mut px, w, h, (*sw, *sh, srgba), rect);
            }
        }
        Some((w, h, px))
    }

    pub(super) fn commit_tab_switcher(&mut self) {
        let Some(ui) = self.tab_switcher.take() else {
            return;
        };
        let was_visible = ui.switcher.is_visible();
        let chosen = ui.switcher.highlighted_id();
        drop(ui);
        let before = self.tabs.get(self.active).map(|t| t.id);
        self.switcher_kept_tab = chosen.is_none() || chosen == before;
        if was_visible && let Some(g) = self.gpu.as_ref() {
            g.scene.invalidate();
        }
        if let Some(idx) = chosen.and_then(|id| self.tabs.iter().position(|t| t.id == id)) {
            self.select_tab(idx);
        } else if let Some(t) = self.tabs.get(self.active) {
            self.mru.touch(t.id);
        }
        self.relayout();
        self.redraw();
    }

    pub(super) fn cancel_tab_switcher(&mut self) {
        let Some(ui) = self.tab_switcher.take() else {
            return;
        };
        let was_visible = ui.switcher.is_visible();
        drop(ui);
        if was_visible && let Some(g) = self.gpu.as_ref() {
            g.scene.invalidate();
        }
        if let Some(t) = self.tabs.get(self.active) {
            self.mru.touch(t.id);
        }
        self.relayout();
        self.redraw();
    }

    pub(super) fn cancel_tab_switcher_without_reselect(&mut self) {
        let Some(ui) = self.tab_switcher.take() else {
            return;
        };
        let was_visible = ui.switcher.is_visible();
        drop(ui);
        if was_visible && let Some(g) = self.gpu.as_ref() {
            g.scene.invalidate();
        }
        self.redraw();
    }

    /// Reloads the switcher list when tabs are added or closed while it is open.
    pub(super) fn sync_tab_switcher(&mut self) {
        if self.tab_switcher.is_none() {
            return;
        }
        let items = self.build_switcher_items();
        let keep = self
            .tab_switcher
            .as_mut()
            .is_some_and(|ui| ui.switcher.reload(items));
        if !keep {
            self.cancel_tab_switcher();
            return;
        }
        let Some((items, selected, visible, highlighted_id)) = self.tab_switcher.as_ref().map(|ui| {
            (
                ui.switcher.items().to_vec(),
                ui.switcher.selected_index(),
                ui.switcher.is_visible(),
                ui.switcher.highlighted_id(),
            )
        }) else {
            return;
        };
        if visible {
            let thumb_size = highlighted_id.and_then(|id| self.ensure_tab_thumbnail(id));
            let (rect_pt, _, scale, _) = self.tab_switcher_geometry(items.len(), thumb_size);
            if let Some(win) = self.tab_switcher.as_mut().and_then(|ui| ui.window.as_mut()) {
                win.update_items(items, selected, rect_pt, scale);
            }
            self.update_tab_switcher_preview();
            self.invalidate_for_tab_switcher();
        }
    }

    pub(super) fn tab_switcher_modifiers_changed(&mut self) {
        let held = self.cycle_held_now();
        if self.tab_switcher.as_ref().is_some_and(|ui| ui.switcher.modifiers_released(held)) {
            self.commit_tab_switcher();
        }
    }

    /// The modifiers a cycle under way goes by: the system's where they can be read (a web view
    /// with the keyboard leaves winit reporting none), else winit's.
    pub(super) fn cycle_held_now(&self) -> Mods {
        let cycle = self.tab_switcher.as_ref().map(|u| u.switcher.cycle_mods()).or(self.mru_mods);
        let live = cycle.and_then(|c| self.live_held(c));
        tab_switcher::cycle_mods_held(self.mods, live)
    }

    /// The modifier sides held now: the system's where it says them, else winit's last.
    fn live_sides(&self) -> crate::keyproto::Sides {
        crate::platform::keys::live_sides().unwrap_or(self.phys_sides)
    }

    /// The system's modifiers as the cycle chord `cycle` reads them, remapped when Remap modifiers
    /// globally is off, as every key reader sees them; None where the system cannot be read.
    fn live_held(&self, cycle: Mods) -> Option<Mods> {
        let s = crate::platform::keys::live_mods()?;
        let held = Mods { shift: s.shift_key(), alt: s.alt_key(), ctrl: s.control_key(), cmd: s.super_key() };
        let tags = self.remap_in_app_on().then(|| crate::remap::Tags::from_globals(&self.globals));
        Some(tab_switcher::live_cycle_mods(held, crate::platform::keys::CMD_IS_A_KEY, cycle.cmd, tags.as_ref(), self.live_sides()))
    }

    /// Reads the modifiers from the system while a cycle is under way: a web view with the
    /// keyboard takes their release (iTerm2 9a61dea7c). A release seen here ends the cycle.
    pub(super) fn flush_cycle_release(&mut self) {
        if !tab_switcher::cycle_under_way(self.cycle_watch, self.mru_mods, self.tab_switcher.is_some()) {
            return;
        }
        let Some(s) = crate::platform::keys::live_mods() else { return };
        let raw = Mods { shift: s.shift_key(), alt: s.alt_key(), ctrl: s.control_key(), cmd: s.super_key() };
        let cycle = self.tab_switcher.as_ref().map(|u| u.switcher.cycle_mods()).or(self.mru_mods);
        let uses_cmd = cycle.is_some_and(|c| c.cmd);
        self.phys_mods = tab_switcher::cmd_read(raw, crate::platform::keys::CMD_IS_A_KEY, uses_cmd);
        self.apply_remapped_mods();
        // The cycle goes by the same reading as `cycle_held_now`.
        let tags = self.remap_in_app_on().then(|| crate::remap::Tags::from_globals(&self.globals));
        let held = tab_switcher::live_cycle_mods(raw, crate::platform::keys::CMD_IS_A_KEY, uses_cmd, tags.as_ref(), self.live_sides());
        let poll = tab_switcher::settle_cycle(self.tab_switcher.as_ref().map(|u| &u.switcher), &mut self.mru_mods, &mut self.mru, held);
        self.cycle_watch = poll.watch;
        if poll.commit_switcher {
            self.commit_tab_switcher();
        }
    }

    pub(super) fn tick_cycle_release(&mut self) -> Option<Instant> {
        self.flush_cycle_release();
        let on = tab_switcher::cycle_under_way(self.cycle_watch, self.mru_mods, self.tab_switcher.is_some());
        (on && crate::platform::keys::live_mods().is_some()).then(|| Instant::now() + CYCLE_POLL)
    }

    pub(super) fn run_switcher_key(&mut self, key: tab_switcher::SwitcherKey, event_loop: &ActiveEventLoop) {
        use tab_switcher::SwitcherKey;
        match key {
            SwitcherKey::Cancel => self.cancel_tab_switcher(),
            SwitcherKey::Commit => self.commit_tab_switcher(),
            SwitcherKey::Next => self.step_tab_switcher(true),
            SwitcherKey::Previous => self.step_tab_switcher(false),
            SwitcherKey::Close => self.close_switcher_highlighted_tab(event_loop),
        }
    }

    fn close_switcher_highlighted_tab(&mut self, event_loop: &ActiveEventLoop) {
        let Some(id) = self.tab_switcher.as_ref().and_then(|ui| ui.switcher.highlighted_id()) else {
            return;
        };
        let Some(idx) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        if let Some(ui) = self.tab_switcher.as_mut() {
            ui.removing_tab = true;
        }
        self.close_tab_at(idx, event_loop);
        if let Some(ui) = self.tab_switcher.as_mut() {
            ui.removing_tab = false;
        }
    }

    /// Handles a key press while the switcher is active (`PTYTabView.m:switcherHandleKeyDown`).
    /// Returns `true` if the key was consumed, `false` to pass through to the terminal.
    pub(super) fn tab_switcher_key(&mut self, ev: &KeyEvent, event_loop: &ActiveEventLoop) -> bool {
        if self.tab_switcher.is_none() || ev.state != ElementState::Pressed || labels_ui::is_modifier_key(&ev.logical_key) {
            return false;
        }
        if self.tab_switcher.as_ref().is_some_and(|ui| ui.switcher.modifiers_released(self.mods)) {
            self.commit_tab_switcher();
            return false;
        }
        let stroke = keystroke::from_key_event(ev, self.mods);
        if let Some(ref s) = stroke {
            // Cycle Tabs again: let `route_press` -> `run_key_action` step the switcher.
            let current_route = self.with_route(|ctx| keyroute::route(ctx, &keyroute::Press { stroke: s.clone(), digit: None }));
            if let keyroute::Route::Binding(b) = current_route
                && (b.action == 32 || b.action == 39)
            {
                return false;
            }
            // Any key bound in the destination tab's profile commits and passes through to it.
            if let Some(dest_id) = self.tab_switcher.as_ref().and_then(|ui| ui.switcher.highlighted_id())
                && self.destination_tab_has_binding(dest_id, s)
            {
                self.commit_tab_switcher();
                return false;
            }
        }
        use tab_switcher::SwitcherKey;
        let is_w = matches!(&ev.key_without_modifiers(), WKey::Character(c) if c.eq_ignore_ascii_case("w"));
        let key = match ev.logical_key {
            _ if is_w => Some(SwitcherKey::Close),
            WKey::Named(NamedKey::Backspace | NamedKey::Delete) => Some(SwitcherKey::Close),
            WKey::Named(NamedKey::Escape) => Some(SwitcherKey::Cancel),
            WKey::Named(NamedKey::Enter) => Some(SwitcherKey::Commit),
            WKey::Named(NamedKey::ArrowDown) => Some(SwitcherKey::Next),
            WKey::Named(NamedKey::ArrowUp) => Some(SwitcherKey::Previous),
            _ => None,
        };
        match key {
            Some(key) => {
                self.run_switcher_key(key, event_loop);
                true
            }
            // Any other key commits and goes to the tab switched to.
            None => {
                self.commit_tab_switcher();
                // Where Termurion hands keys to pages itself (Linux), the page switched to is past
                // `browser_winit_key` already, and the terminal route below never reaches a page:
                // the key is passed on as a page-raised one is, held until the page has focus.
                // A page whose address field has the keyboard gets it typed there, on every OS.
                let field = self.focused_id().filter(|p| self.is_browser_pane(*p) && self.browser_views.get(p).is_some_and(|b| b.bar.keys));
                if (crate::platform::browser::handles_winit_input() && self.focused_id().is_some_and(|p| self.browser_page_owns_key(p))) || field.is_some() {
                    let vk = u32::from(crate::platform::keys::vk_of(ev.physical_key));
                    let mods = crate::browser_keys::of_mods(self.mods);
                    if let Some(chord) = crate::browser_keys::chord_of(vk, mods) {
                        self.switcher_pass_on(&chord, vk, mods, ev.text.as_deref(), None, Some(vk), event_loop);
                        return true;
                    }
                    // A key with no chord (a character the chord table has no key for) still types.
                    if let Some(pane) = field {
                        let mods = self.mods;
                        return self.browser_field_key(pane, &ev.logical_key, ev.text.as_deref(), mods);
                    }
                }
                false
            }
        }
    }

    /// The profile key map of tab `tab_id`'s session.
    fn tab_key_map(&self, tab_id: u64) -> Option<&toml::Table> {
        let tab = self.tabs.iter().find(|t| t.id == tab_id)?;
        self.panes
            .get(&tab.focused())
            .and_then(|p| self.store.get(&p.profile))
            .and_then(|pr| {
                pr.values
                    .get("Keyboard Map")
                    .or_else(|| crate::schema::find("Keyboard Map").and_then(|s| s.default.as_ref()))
            })
            .and_then(|v| v.as_table())
    }

    pub(super) fn destination_tab_has_binding(&self, tab_id: u64, stroke: &keystroke::Keystroke) -> bool {
        let agnostic = self.globals.bool("LanguageAgnosticKeyBindings");
        self.tab_key_map(tab_id).is_some_and(|map| tab_switcher::binding_in(map, stroke, agnostic).is_some())
    }

    /// The highlighted tab, while the switcher is open (the web key gate follows it).
    pub(super) fn tab_switcher_highlight(&self) -> Option<u64> {
        self.tab_switcher.as_ref().and_then(|ui| ui.switcher.highlighted_id())
    }

    pub(super) fn tab_switcher_gate(&self) -> Option<tab_switcher::SwitcherGate> {
        Some(tab_switcher::SwitcherGate::new(&self.tab_switcher.as_ref()?.switcher))
    }

    /// A key a web page raised while the switcher is open. True when it was the switcher's to
    /// handle; false for Cycle Tabs and for keys it leaves to the usual route.
    pub(super) fn tab_switcher_page_key(&mut self, vk: u32, mods: u8, typed: Option<&str>, bare: Option<&str>, event_loop: &ActiveEventLoop) -> bool {
        let Some(highlighted) = self.tab_switcher_highlight() else { return false };
        let chord = crate::browser_keys::chord_of(vk, mods);
        let press = chord.as_ref().map(crate::keyroute::press_from_chord);
        let cycles = press.as_ref().is_some_and(|p| matches!(self.with_route(|ctx| keyroute::route(ctx, p)), keyroute::Route::Binding(b) if b.action == 32 || b.action == 39));
        let binds = press.as_ref().is_some_and(|p| self.destination_tab_has_binding(highlighted, &p.stroke));
        match (tab_switcher::page_switcher_act(cycles, binds, vk), chord) {
            (Some(tab_switcher::PageAct::PassOn), Some(chord)) => {
                self.commit_tab_switcher();
                if binds {
                    self.run_chord(&chord, event_loop);
                } else {
                    self.switcher_pass_on(&chord, vk, mods, typed, bare, None, event_loop);
                }
            }
            (Some(tab_switcher::PageAct::Key(key)), _) => self.run_switcher_key(key, event_loop),
            _ => return false,
        }
        true
    }

    /// A key the switcher passed on that the tab switched to does not bind: a global binding or a
    /// menu chord runs; otherwise a web page gets the key, and a session gets it through the
    /// terminal's key encoder (F-keys, Home and other keys that type nothing too).
    /// `release_of`: the key code whose release Termurion will still hear and must not pass on twice
    /// (the committing key on Linux).
    fn switcher_pass_on(&mut self, chord: &crate::menus::Chord, vk: u32, mods: u8, typed: Option<&str>, bare: Option<&str>, release_of: Option<u32>, event_loop: &ActiveEventLoop) {
        let press = crate::keyroute::press_from_chord(chord);
        let shortcuts = self.route_snapshot.read().unwrap().profile_shortcuts.clone();
        let routed = !matches!(self.with_route(|ctx| keyroute::route(ctx, &press)), keyroute::Route::Terminal)
            || !matches!(keyroute::terminal_chord(&shortcuts, chord), keyroute::ChordAction::Nothing);
        let field = self.focused_id().is_some_and(|p| self.browser_views.get(&p).is_some_and(|b| b.bar.keys));
        match tab_switcher::pass_on(routed, self.focused_is_browser(), field) {
            tab_switcher::PassOn::Chord => self.run_chord(chord, event_loop),
            tab_switcher::PassOn::Field => {
                let Some(pane) = self.focused_id() else { return };
                // The page's modifiers, as for a session below: winit's can be stale here.
                let held = tab_switcher::page_chord_mods(mods, crate::platform::keys::CMD_IS_A_KEY);
                let (logical, text) = field_key_of(chord, typed);
                let before = self.mods;
                self.mods = held;
                self.browser_field_key(pane, &logical, text.as_deref(), held);
                self.mods = before;
            }
            tab_switcher::PassOn::Page => self.switcher_key_to_page(chord, vk, mods, typed, release_of),
            tab_switcher::PassOn::Terminal => {
                // The page's own modifiers: winit reports none held while the page has the keyboard.
                let (key, shifted, held, text) = tab_switcher::passed_on_press(chord, mods, crate::platform::keys::CMD_IS_A_KEY, typed.map(str::to_string), bare.map(str::to_string));
                // The Alt side too: winit's last one can be stale while the page has the keyboard.
                let side = if self.live_sides().ralt { AltSide::Right } else { AltSide::Left };
                let before = (self.mods, self.alt_side);
                (self.mods, self.alt_side) = (held, side);
                let bytes = self.key_bytes(&key, Some(&key), shifted.as_ref(), text.as_deref(), false);
                self.to_terminal(&key, Some(&key), bytes, event_loop);
                (self.mods, self.alt_side) = before;
            }
        }
    }

    /// Hands a passed-on key to the focused page, down and up.
    fn switcher_key_to_page(&mut self, chord: &crate::menus::Chord, vk: u32, mods: u8, typed: Option<&str>, release_of: Option<u32>) {
        if let Err(u) = crate::platform::browser::page_key_dispatch() {
            crate::dlog!("{} {} not available on {} yet", u.feature, u.verb(), crate::platform::OS_NAME);
            self.banners.set("window", u.to_string());
            return;
        }
        let Some(pane) = self.focused_id() else { return };
        let (key, code) = crate::browser_keys::dom_key_of(&chord.key, chord.shift);
        let plain = mods & !crate::browser_keys::SHIFT == 0;
        let text = typed.map(str::to_string).filter(|t| plain && !t.chars().any(char::is_control));
        let down = crate::webhost::KeyEvent { kind: if text.is_some() { crate::webhost::KeyKind::Down } else { crate::webhost::KeyKind::RawDown }, key: key.clone(), code: code.clone(), vk, text, mods };
        let up = crate::webhost::KeyEvent { kind: crate::webhost::KeyKind::Up, key, code, vk, text: None, mods };
        // The tab switched to is shown and its page focused on the next placement pass, after
        // this: a key sent now reaches a hidden page, which drops it. It is held until the page
        // is up (`held_page_key_tick`), and later keys for the page wait behind it. A switch back
        // to the page's own tab changes nothing for it, so it is up at once.
        let up_already = self.switcher_kept_tab && self.browser_page_may_focus(pane) && self.browser_views.get(&pane).is_some_and(|b| b.view.is_some());
        // An earlier held key that is ready goes first; one that is not is dropped for this one.
        self.held_page_key_tick();
        if let Some(h) = self.held_page_key.take() {
            tab_switcher::OwedRelease::owe(&mut self.owed_release, h.owed_release());
            crate::dlog!("tab switcher: an earlier press passed on to a page was dropped for a newer one");
        }
        // A press from Termurion's own keyboard (Linux) gets its real release in its real place,
        // never a made one as well; a press a page raised has its release made here.
        let items = match release_of {
            Some(_) => vec![PageKeyItem::Dispatch(down)],
            None => vec![PageKeyItem::Dispatch(down), PageKeyItem::Dispatch(up)],
        };
        self.held_page_key = Some(tab_switcher::HeldKey::new(pane, items, Instant::now() + HELD_KEY_BOUND, up_already, release_of));
        self.held_page_key_tick();
    }

    /// A key event for the focused page while a passed-on key is held for it (Linux): queued
    /// behind the held press, so the page gets them in order. The release of a dropped passed-on
    /// press is swallowed (`OwedRelease`). True when the hold took it.
    pub(super) fn held_page_key_queue(&mut self, pane: PaneId, ev: &KeyEvent) -> bool {
        let vk = u32::from(crate::platform::keys::vk_of(ev.physical_key));
        let pressed = ev.state == ElementState::Pressed;
        if tab_switcher::OwedRelease::take(&mut self.owed_release, pane, vk, pressed) {
            return true;
        }
        let Some(h) = self.held_page_key.as_mut() else { return false };
        let item = PageKeyItem::Winit { physical: ev.physical_key, logical: ev.logical_key.clone(), text: ev.text.as_ref().map(|t| t.to_string()), pressed, mods: self.mods };
        match h.queue(pane, vk, pressed, item) {
            tab_switcher::Queued::NotMine => false,
            tab_switcher::Queued::Queued => true,
            tab_switcher::Queued::Full => {
                crate::dlog!("tab switcher: presses behind a passed-on one overflowed the hold and were dropped");
                true
            }
        }
    }

    /// Sends the held passed-on key, then what queued behind it, once its page is up, or drops
    /// them all at the bound (`HeldKey::step`). Runs after each placement pass, on a page's focus
    /// event and on every web tick.
    pub(super) fn held_page_key_tick(&mut self) {
        let Some(h) = self.held_page_key.as_ref() else { return };
        let view = self.browser_views.get(&h.pane).filter(|b| b.view.is_some()).map(|b| b.id);
        let reported = view.is_some() && self.web_focus_view == view;
        let frames = view.map(crate::platform::browser::frames_drawn);
        match h.step(Instant::now(), crate::platform::browser::REPORTS_PAGE_FOCUS, reported, frames) {
            tab_switcher::HeldKeyStep::Wait => {}
            tab_switcher::HeldKeyStep::Drop => {
                let debt = self.held_page_key.take().and_then(|h| h.owed_release());
                tab_switcher::OwedRelease::owe(&mut self.owed_release, debt);
                crate::dlog!("tab switcher: a press passed on to a page was dropped: the page did not take focus in time");
            }
            tab_switcher::HeldKeyStep::Send => {
                let Some(h) = self.held_page_key.take() else { return };
                let pane = h.pane;
                // One ordered road to the page: the held press and release, then the queue.
                for item in h.into_items() {
                    match item {
                        PageKeyItem::Dispatch(e) => self.browser_engine_call(pane, &format!("dispatch_key {e:?}"), Box::new(|_, _, _| {}), move |v, t| crate::webhost::WebEngine::dispatch_key(v, &e, t)),
                        PageKeyItem::Winit { physical, logical, text, pressed, mods } => {
                            if let Some(v) = self.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
                                let _ = crate::platform::browser::forward_winit_key(v, physical, logical, text.as_deref(), pressed, mods);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Window events targeting either floating switcher window (`SwitcherWin` or `PreviewWindow`).
    pub(super) fn tab_switcher_event(&mut self, _event_loop: &ActiveEventLoop, id: WindowId, event: &WindowEvent) -> bool {
        let matches_here = self.tab_switcher.as_ref().is_some_and(|ui| {
            ui.window.as_ref().is_some_and(|w| w.id() == id) || ui.preview.as_ref().is_some_and(|p| p.id() == id)
        });
        if !matches_here {
            match self.window_of_tab_switcher(id) {
                Some(owner) if self.enter(owner) => {}
                _ => return false,
            }
        }
        let Some(ui) = self.tab_switcher.as_mut() else {
            return false;
        };
        if let Some(p) = ui.preview.as_mut().filter(|p| p.id() == id) {
            p.event(event);
            return true;
        }
        let Some(w) = ui.window.as_mut().filter(|w| w.id() == id) else {
            return false;
        };
        match w.event(event) {
            UiAction::None => {}
            UiAction::Hover(i) => self.set_tab_switcher_index(i),
            UiAction::Commit(i) => {
                self.set_tab_switcher_index(i);
                self.commit_tab_switcher();
            }
            UiAction::Step(forward) => self.step_tab_switcher(forward),
        }
        true
    }

    fn window_of_tab_switcher(&self, id: WindowId) -> Option<WindowId> {
        self.windows
            .parked()
            .find(|(_, s)| {
                s.tab_switcher.as_ref().is_some_and(|ui| {
                    ui.window.as_ref().is_some_and(|w| w.id() == id) || ui.preview.as_ref().is_some_and(|p| p.id() == id)
                })
            })
            .and_then(|(_, s)| s.gpu.as_ref().map(|g| g.window.id()))
    }
}

fn blit_rgba_scaled(dst: &mut [u8], dst_w: u32, dst_h: u32, src: (u32, u32, &[u8]), rect: Rect) {
    let (sw, sh, srgba) = src;
    if sw == 0 || sh == 0 || dst_w == 0 || dst_h == 0 || rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }
    let rx0 = rect.x.round().max(0.0) as i32;
    let ry0 = rect.y.round().max(0.0) as i32;
    let rx1 = (rect.x + rect.w).round().min(dst_w as f32) as i32;
    let ry1 = (rect.y + rect.h).round().min(dst_h as f32) as i32;
    let rw = (rect.w.round() as i32).max(1);
    let rh = (rect.h.round() as i32).max(1);
    let orig_x = rect.x.round() as i32;
    let orig_y = rect.y.round() as i32;
    for dy in ry0..ry1 {
        let sy = (((dy - orig_y).max(0) as u64 * u64::from(sh)) / rh as u64).min(u64::from(sh - 1)) as usize;
        for dx in rx0..rx1 {
            let sx = (((dx - orig_x).max(0) as u64 * u64::from(sw)) / rw as u64).min(u64::from(sw - 1)) as usize;
            let si = (sy * sw as usize + sx) * 4;
            let di = (dy as usize * dst_w as usize + dx as usize) * 4;
            if si + 4 <= srgba.len() && di + 4 <= dst.len() {
                dst[di..di + 4].copy_from_slice(&srgba[si..si + 4]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// A key passed on to a page whose address field has the keyboard is typed into the field
    /// (iTerm2 hands it to the first responder), on every OS.
    #[test]
    fn a_passed_on_key_types_into_the_address_field_that_has_the_keyboard() {
        use crate::menus::{Chord, ChordKey};
        use winit::keyboard::{Key as WKey, NamedKey};
        let ch = |key, shift, ctrl| Chord { key, cmd: false, alt: false, shift, ctrl };
        assert_eq!(super::field_key_of(&ch(ChordKey::Char('k'), false, false), Some("k")), (WKey::Character("k".into()), Some("k".to_string())));
        assert_eq!(super::field_key_of(&ch(ChordKey::Char('k'), true, false), None), (WKey::Character("k".into()), Some("K".to_string())), "Shift types the capital");
        assert_eq!(super::field_key_of(&ch(ChordKey::Char('1'), true, false), Some("!")).1, Some("!".to_string()), "the layout's text wins");
        assert_eq!(super::field_key_of(&ch(ChordKey::Char('a'), false, true), None), (WKey::Character("a".into()), None), "Ctrl types nothing: the field's own Ctrl keys read the key");
        assert_eq!(super::field_key_of(&ch(ChordKey::Space, false, false), None).1, Some(" ".to_string()));
        assert_eq!(super::field_key_of(&ch(ChordKey::Backspace, false, false), None), (WKey::Named(NamedKey::Backspace), None));
        assert_eq!(super::field_key_of(&ch(ChordKey::Enter, false, false), None), (WKey::Named(NamedKey::Enter), None), "Enter goes, never a typed return");
        assert_eq!(super::field_key_of(&ch(ChordKey::Left, true, false), None).0, WKey::Named(NamedKey::ArrowLeft));
        // The wiring: the pass-on asks whether the field has the keyboard and types there, with
        // the page's modifiers; the Linux committing key takes the same road.
        let src = include_str!("tab_switcher_ui.rs").split("#[cfg(test)]").next().unwrap();
        let pass = &src[src.find("fn switcher_pass_on").unwrap()..src.find("fn switcher_key_to_page").unwrap()];
        assert!(pass.contains("b.bar.keys") && pass.contains("tab_switcher::PassOn::Field =>") && pass.contains("self.browser_field_key(pane, &logical, text.as_deref(), held)"));
        let winit = &src[src.find("pub(super) fn tab_switcher_key(").unwrap()..src.find("/// The highlighted tab").unwrap()];
        assert!(winit.contains("|| field.is_some()") && winit.contains("self.browser_field_key(pane, &ev.logical_key"));
        let app = include_str!("browser_app.rs");
        let key = &app[app.find("pub(super) fn browser_key(").unwrap()..app.find("pub(super) fn browser_field_key(").unwrap()];
        assert!(key.contains("self.browser_field_key(pane, &ev.logical_key, ev.text.as_deref(), mods)"), "typed keys and passed-on keys read alike");
        assert!(key.find("if self.tab_switcher.is_some() {\n            return false;").unwrap() < key.find("self.browser_field_key(").unwrap(), "the open switcher reads a key before the field");
    }

    /// The wiring of the held key (its behavior is tested on `tab_switcher::HeldKey`): never
    /// dispatched where it is passed on, counted before the placement pass shows the page, later
    /// keys queued behind it, and sent by the one tick that the placement pass, a page focus event
    /// and the web tick run.
    #[test]
    fn a_passed_on_key_waits_for_the_page_focus() {
        let src = include_str!("tab_switcher_ui.rs").split("#[cfg(test)]").next().unwrap();
        let body = |s: &'static str, start: &str, end: &str| -> &'static str {
            let i = s.find(start).unwrap();
            let j = i + s[i..].find(end).unwrap();
            &s[i..j]
        };
        let pass = body(src, "fn switcher_key_to_page", "pub(super) fn held_page_key_tick");
        assert!(!pass.contains("dispatch_key"), "no key is sent where it is passed on");
        assert!(pass.contains("self.held_page_key = Some("));
        // Review N1: a keyboard press (Linux) holds the press only; its real release follows.
        assert!(pass.contains("Some(_) => vec![PageKeyItem::Dispatch(down)],"));
        assert!(pass.contains("tab_switcher::OwedRelease::owe(&mut self.owed_release, h.owed_release());"), "a replaced hold owes its release");
        let tick = body(src, "pub(super) fn held_page_key_tick", "/// Window events targeting");
        assert!(tick.contains("let debt = self.held_page_key.take().and_then(|h| h.owed_release());\n                tab_switcher::OwedRelease::owe(&mut self.owed_release, debt);"), "a dropped hold owes its release");
        let queue = body(src, "pub(super) fn held_page_key_queue", "pub(super) fn held_page_key_tick");
        assert!(queue.find("OwedRelease::take(&mut self.owed_release").unwrap() < queue.find("let Some(h) = self.held_page_key").unwrap(), "an owed release is swallowed even with no hold");
        assert!(tick.contains("h.step(Instant::now(), crate::platform::browser::REPORTS_PAGE_FOCUS"), "the one decision (tested in tab_switcher)");
        assert!(tick.contains("for item in h.into_items()"), "the held press, then the queue, on one road");
        // Linux: a key event for the held page queues behind it instead of going at once.
        let input = include_str!("browser_input_app.rs");
        let winit_key = body(input, "pub(super) fn browser_winit_key", "pub(super) fn browser_winit_mouse_press");
        let queued = winit_key.find("self.held_page_key_queue(pane, ev)").expect("the queue");
        assert!(queued < winit_key.find("forward_winit_key(").unwrap(), "queued before it is forwarded");
        // A switch back to the page's own tab: the page is up at once.
        let commit = body(src, "pub(super) fn commit_tab_switcher", "pub(super) fn cancel_tab_switcher");
        assert!(commit.contains("self.switcher_kept_tab = chosen.is_none() || chosen == before;"));
        assert!(pass.contains("self.switcher_kept_tab && self.browser_page_may_focus(pane)"));
        assert_eq!(src.matches("WebEngine::dispatch_key").count(), 1, "the tick is the only sender");
        // Where Termurion forwards keys itself (Linux), the committing key takes the same road.
        let winit = body(src, "pub(super) fn tab_switcher_key(", "/// The highlighted tab");
        let commit = winit.find("            None => {\n                self.commit_tab_switcher();").expect("the committing arm");
        assert!(winit[commit..].contains("handles_winit_input() && self.focused_id().is_some_and(|p| self.browser_page_owns_key(p))") && winit[commit..].contains("self.switcher_pass_on(&chord"), "a page switched to gets the key");
        let app = include_str!("browser_app.rs");
        let place = body(app, "pub(super) fn place_browser_views", "fn show_browser_view");
        let count = place.find("frames_drawn(b.id)").expect("the frames drawn before the show");
        let flag = place.find("h.note_shown(drawn)").expect("the flag");
        let shown = place.find("self.show_browser_view(").unwrap();
        let focus = place.find("v.focus();\n").expect("the focus request");
        let tick_at = place.find("        self.held_page_key_tick();\n    }\n").expect("the pass ends with the tick");
        assert!(count < flag && flag < shown && shown < focus && focus < tick_at, "counted, shown and focused in the pass, then the key may go");
        assert!(tick.contains("view.map(crate::platform::browser::frames_drawn)"), "the frames drawn now go to the decision");
        let web = include_str!("webhost_app.rs");
        let route = body(web, "fn web_route", "let lifecycle");
        assert!(route.contains("if matches!(event, Event::Focus(_, true)) {\n            self.held_page_key_tick();"));
        assert!(body(web, "pub(super) fn web_tick", "for _ in 0..DRAIN_PER_TICK").contains("self.held_page_key_tick();"), "the bound is checked every tick");
    }

    #[test]
    fn tab_switcher_is_in_swap_live() {
        let win = include_str!("windows_ui.rs");
        assert!(win.contains("tab_switcher: Option<super::tab_switcher_ui::TabSwitcherUi>"));
        assert!(win.contains("swap(&mut self.tab_switcher, &mut s.tab_switcher)"));
    }

    #[test]
    fn show_tab_switcher_setting_matches_iterm2() {
        let row = crate::schema::find_global(crate::tab_switcher::PREF_KEY).expect("ShowTabSwitcherWhenCyclingTabs");
        assert_eq!((row.tab.as_str(), row.section.as_str()), ("Appearance", "Tabs"));
        assert_eq!(row.kind, crate::schema::Kind::Bool);
        assert_eq!(row.default, Some(toml::Value::Boolean(false)));
        assert_eq!(row.label, "Show a list of tabs with a preview while cycling through tabs");
        assert!(row.help.contains("Control-Tab") && row.help.contains("most recently used first"));
    }

    #[test]
    fn tab_switcher_invalidates_kept_scene_when_outline_changes() {
        let src = include_str!("tab_switcher_ui.rs").split("#[cfg(test)]").next().unwrap();
        assert!(src.contains("g.scene.invalidate()"));
        assert!(include_str!("requests_ui.rs").contains("previewed: self.tab_switcher_previewed_tab() == Some(t.id)"));
    }

    #[test]
    fn browser_snapshot_composites_into_tab_preview() {
        use base64::Engine as _;
        let img = image::RgbaImage::from_pixel(2, 2, image::Rgba([42, 84, 126, 255]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png);
        let (sw, sh, srgba) = super::super::browser_app::decode_png_rgba(&Ok(b64)).unwrap();
        assert_eq!((sw, sh), (2, 2));
        let mut dst = vec![0u8; 4 * 4 * 4];
        super::blit_rgba_scaled(&mut dst, 4, 4, (sw, sh, &srgba), super::Rect { x: 1.0, y: 1.0, w: 2.0, h: 2.0 });
        assert_eq!(&dst[0..4], &[0, 0, 0, 0]);
        assert_eq!(&dst[(1 * 4 + 1) * 4..(1 * 4 + 1) * 4 + 4], &[42, 84, 126, 255]);
        assert_eq!(&dst[(2 * 4 + 2) * 4..(2 * 4 + 2) * 4 + 4], &[42, 84, 126, 255]);
        assert_eq!(&dst[(3 * 4 + 3) * 4..(3 * 4 + 3) * 4 + 4], &[0, 0, 0, 0]);
        let browser = include_str!("browser_app.rs");
        assert!(browser.contains("self.in_pane_window(pane, |a| a.tab_switcher_browser_snapshot_ready(pane, img))"));
    }
}
