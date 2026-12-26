//! Native Linux web popovers: borderless floating winit window (`EguiHost`) drawing
//! streamed `termurion-web-gtk` frames beneath the shared Quick Look / HTML popover chrome.

use std::time::{Duration, Instant};

use winit::event::{ElementState, Ime, MouseScrollDelta, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::{Key, NamedKey};
use winit::window::WindowId;

use super::WebView;
use crate::egui_host::EguiHost;
use crate::layout::Rect;
use crate::mouse::Mods;
use crate::web_popover::{
    Act, BROWSER_BAR_HEIGHT, BridgeLimiter, Kind, Layout, closes_for_foreground, layout,
    paint_chrome_with,
};
use crate::webhost::{self, ViewId};

pub struct WebPopover {
    view: Option<WebView>,
    host: EguiHost,
    kind: Kind,
    layout: Layout,
    view_id: ViewId,
    focused: bool,
    doc: Option<webhost::LocalDoc>,
    pub limiter: BridgeLimiter,
    current: Option<String>,
    opened: Instant,
    close_rect: Option<egui::Rect>,
    cursor_pt: Option<egui::Pos2>,
    mods: Mods,
    frame_tex: Option<((u64, usize), egui::TextureHandle)>,
}

impl WebPopover {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        event_loop: &ActiveEventLoop,
        gpu: &crate::gpu_shared::GpuShared,
        kind: Kind,
        size: (f64, f64),
        at: (f64, f64),
        work: Option<Rect>,
        focus: bool,
    ) -> Result<WebPopover, String> {
        let attrs = crate::status_popover_ui::popover_attributes("Popover", size.0, size.1)
            .with_active(focus)
            .with_window_level(winit::window::WindowLevel::AlwaysOnTop);
        let host = EguiHost::open_with(event_loop, gpu, attrs)?;
        let scale = host.window.scale_factor();
        super::note_monitor_scale(scale);
        let (x, y) = crate::status_popover_ui::place(at, size.0 * scale, size.1 * scale, work);
        host.window
            .set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        host.window.set_ime_allowed(true);
        host.window.set_visible(true);
        if focus {
            super::note_foreground_window(host.view());
        }
        let layout = layout(&kind, size);
        Ok(WebPopover {
            view: None,
            host,
            kind,
            layout,
            view_id: 0,
            focused: false,
            doc: None,
            limiter: BridgeLimiter::default(),
            current: None,
            opened: Instant::now(),
            close_rect: None,
            cursor_pt: None,
            mods: Mods::default(),
            frame_tex: None,
        })
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    pub fn hwnd(&self) -> Option<isize> {
        self.host.view()
    }

    pub fn kind(&self) -> &Kind {
        &self.kind
    }

    pub fn view_id(&self) -> ViewId {
        self.view_id
    }

    pub fn has_view(&self) -> bool {
        self.view.is_some()
    }

    pub fn view(&self) -> Option<&WebView> {
        self.view.as_ref()
    }

    pub fn age(&self) -> Duration {
        self.opened.elapsed()
    }

    pub fn web_rect(&self) -> Rect {
        let size = self.host.window.inner_size();
        let top = (self.layout.web_top * self.host.window.scale_factor()) as f32;
        Rect {
            x: 0.0,
            y: top,
            w: size.width as f32,
            h: (size.height as f32 - top).max(0.0),
        }
    }

    pub fn attach(&mut self, view: WebView, id: ViewId) {
        view.set_bounds(webhost::physical_bounds(self.web_rect()));
        view.set_visible(true);
        self.view = Some(view);
        self.view_id = id;
    }

    pub fn tick(&mut self) -> bool {
        if let Some(v) = &self.view {
            if super::take_frame_dirty(v.id()) {
                self.host.request_redraw();
                return true;
            }
        }
        false
    }

    pub fn set_current(&mut self, url: &str) {
        if let Some(d) = self.doc.as_mut() {
            d.saw_source(url);
        }
        self.current = Some(url.to_string());
        if matches!(self.kind, Kind::BrowserQuickLook { .. }) {
            self.host.request_redraw();
        }
    }

    pub fn set_doc(&mut self, doc: webhost::LocalDoc) {
        self.doc = Some(doc);
    }

    pub fn trusts(&self, source: &str) -> bool {
        self.doc.as_ref().is_some_and(|d| d.trusts(source))
    }

    pub fn answer(&self, token: u64, url: &str) {
        let answer = self
            .doc
            .as_ref()
            .map_or(webhost::Answer::Block, |d| d.answer(url));
        if let Some(v) = &self.view {
            v.answer_request(token, answer);
        }
    }

    pub fn open_in_target(&self) -> Option<String> {
        match &self.kind {
            Kind::QuickLook { url, .. } | Kind::BrowserQuickLook { url, .. } => {
                Some(crate::web_popover::open_in_url(self.current.as_deref(), url))
            }
            Kind::Html { .. } => None,
        }
    }

    pub fn is_foreground(&self) -> bool {
        self.hwnd()
            .is_some_and(|own| super::foreground_root() == Some(own))
    }

    pub fn screen_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let pos = self.host.window.outer_position().ok()?;
        let size = self.host.window.outer_size();
        Some((
            pos.x,
            pos.y,
            pos.x + size.width as i32,
            pos.y + size.height as i32,
        ))
    }

    pub fn lost_foreground(&mut self) -> bool {
        match self.hwnd() {
            Some(own) => closes_for_foreground(own, &mut self.focused, super::foreground_root()),
            None => false,
        }
    }

    fn css_cursor_in_web(&self) -> Option<(f64, f64)> {
        let p = self.cursor_pt?;
        let top = self.layout.web_top;
        if (p.y as f64) < top {
            return None;
        }
        Some((p.x as f64, (p.y as f64) - top))
    }

    pub fn event(&mut self, e: &WindowEvent) -> Act {
        match e {
            WindowEvent::CloseRequested => return Act::Close,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                super::note_monitor_scale(self.host.window.scale_factor());
                self.host.event(e);
                if let Some(v) = &self.view {
                    v.set_bounds(webhost::physical_bounds(self.web_rect()));
                }
                return Act::Keep;
            }
            WindowEvent::Focused(gained) => {
                let own = self.hwnd();
                if *gained {
                    super::note_foreground_window(own);
                } else if own.is_some() && own == super::foreground_root() {
                    super::note_foreground_window(None);
                }
                if let Some(v) = &self.view {
                    super::input::forward_focus(v, *gained);
                }
                return if self.lost_foreground() {
                    Act::Close
                } else {
                    Act::Keep
                };
            }
            WindowEvent::ModifiersChanged(m) => {
                let s = m.state();
                self.mods = Mods {
                    shift: s.shift_key(),
                    ctrl: s.control_key(),
                    alt: s.alt_key(),
                    cmd: s.super_key(),
                };
            }
            WindowEvent::CursorMoved { position, .. } => {
                let s = self.host.window.scale_factor() as f32;
                let p = egui::pos2(position.x as f32 / s, position.y as f32 / s);
                self.cursor_pt = Some(p);
                if let (Some(v), Some((cx, cy))) = (&self.view, self.css_cursor_in_web()) {
                    super::input::forward_mouse_move(v, cx, cy, self.mods);
                }
            }
            WindowEvent::CursorEntered { .. } => {
                self.host.event(e);
                return Act::PointerEntered;
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_pt = None;
                self.host.event(e);
                return Act::PointerLeft;
            }
            WindowEvent::MouseInput { state, button, .. } => {
                self.host.event(e);
                let on_close = *state == ElementState::Pressed
                    && self.cursor_pt.is_some_and(|p| {
                        self.close_rect.map_or_else(
                            || {
                                matches!(self.kind, Kind::BrowserQuickLook { .. })
                                    && p.x <= 40.0
                                    && p.y <= BROWSER_BAR_HEIGHT as f32
                            },
                            |r| r.contains(p),
                        )
                    });
                if !on_close {
                    if let (Some(v), Some((cx, cy))) = (&self.view, self.css_cursor_in_web()) {
                        super::input::forward_mouse_button(
                            v,
                            *button,
                            *state == ElementState::Pressed,
                            cx,
                            cy,
                            1,
                            self.mods,
                        );
                    }
                }
                if *state == ElementState::Pressed {
                    return if on_close { Act::Keep } else { Act::Interacted };
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                if let (Some(v), Some((cx, cy))) = (&self.view, self.css_cursor_in_web()) {
                    let s = self.host.window.scale_factor();
                    let (dx, dy) = match *delta {
                        MouseScrollDelta::LineDelta(x, y) => (f64::from(x) * 40.0, f64::from(y) * 40.0),
                        MouseScrollDelta::PixelDelta(p) => (p.x / s, p.y / s),
                    };
                    super::input::forward_wheel(v, dx, dy, cx, cy, self.mods);
                }
            }
            WindowEvent::KeyboardInput { event: ke, .. } => {
                let pressed = ke.state == ElementState::Pressed;
                if pressed
                    && ke.logical_key == Key::Named(NamedKey::Escape)
                {
                    return Act::Close;
                }
                if let Some(v) = &self.view {
                    super::input::forward_key(
                        v,
                        ke.physical_key,
                        ke.logical_key.clone(),
                        ke.text.as_deref(),
                        pressed,
                        self.mods,
                    );
                }
                self.host.event(e);
                if pressed {
                    return Act::Interacted;
                }
                return Act::Keep;
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                if let Some(v) = &self.view {
                    super::input::forward_text(v, text);
                }
            }
            WindowEvent::RedrawRequested => return self.redraw(),
            _ => {}
        }
        self.host.event(e);
        Act::Keep
    }

    fn redraw(&mut self) -> Act {
        let quad = self.view.as_ref().and_then(|v| v.frame_quad(self.web_rect()));
        let web_top = self.layout.web_top as f32;
        let frame_tex = &mut self.frame_tex;
        paint_chrome_with(
            &mut self.host,
            &self.kind,
            self.layout,
            self.current.as_deref(),
            &mut self.close_rect,
            |ui| {
                let avail = ui.max_rect();
                let area = egui::Rect::from_min_max(
                    egui::pos2(avail.left(), avail.top() + web_top),
                    avail.max,
                );
                if let Some(q) = &quad {
                    // Cairo's pixels are premultiplied, and only a new frame is converted.
                    let img = || egui::ColorImage::from_rgba_premultiplied(
                        [q.size.0 as usize, q.size.1 as usize],
                        &q.pixels,
                    );
                    let handle = match frame_tex {
                        Some((prev_key, h)) if *prev_key == q.key => h,
                        Some((prev_key, h)) => {
                            h.set(img(), egui::TextureOptions::LINEAR);
                            *prev_key = q.key;
                            h
                        }
                        None => {
                            let h = ui.ctx().load_texture(
                                "web-popover-frame",
                                img(),
                                egui::TextureOptions::LINEAR,
                            );
                            *frame_tex = Some((q.key, h));
                            &frame_tex.as_ref().unwrap().1
                        }
                    };
                    let tall = super::frames::drawn_height(area.width(), area.height(), q.size);
                    ui.painter().image(
                        handle.id(),
                        egui::Rect::from_min_size(area.min, egui::vec2(area.width(), tall)),
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        egui::Color32::WHITE,
                    );
                }
            },
        )
    }
}
