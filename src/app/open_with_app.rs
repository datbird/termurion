//! "Open With..." of the open-link question (TWEAKS 11): the installed browsers in a list popup.
//! It belongs to no pane or window, so it works when the link's pane has closed.

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::App;
use crate::browser_list::Browser;
use crate::list_popup_ui::{ListPopup, PopupEvent};
use crate::platform::browsers;

const BANNER: &str = "action";

pub(super) struct OpenWith {
    url: String,
    /// The window and the rows it shows, once made.
    shown: Option<(ListPopup, Vec<Browser>)>,
}

impl App {
    /// The answer has no event loop: the list opens on the next pass.
    pub(super) fn open_with_ask(&mut self, url: &str) {
        self.open_with = Some(OpenWith { url: url.to_string(), shown: None });
        self.redraw();
    }

    /// Makes the list asked for.
    pub(super) fn open_with_tick(&mut self, event_loop: &ActiveEventLoop) {
        if self.open_with.as_ref().is_none_or(|w| w.shown.is_some()) {
            return;
        }
        let gpu = self.gpu.as_ref().map(super::Gpu::shared).or_else(|| self.prefs_gpu.clone());
        let Some(gpu) = gpu else { return };
        let Some(mut ask) = self.open_with.take() else { return };
        let found = match browsers::installed() {
            Ok(found) if !found.is_empty() => found,
            Ok(_) => return self.banners.set(BANNER, "No web browser was found on this computer.".to_string()),
            Err(e) => {
                crate::rlog!("Open With is not available on this system");
                return self.banners.set(BANNER, e.to_string());
            }
        };
        let rows = found.iter().map(|b| (b.name.clone(), b.launch.target())).collect();
        match ListPopup::open(event_loop, &gpu, crate::browser::OPEN_WITH, ["Browser", "Program"], rows, None) {
            Ok(window) => {
                window.focus();
                ask.shown = Some((window, found));
                self.open_with = Some(ask);
            }
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// Events for the list. False for other windows.
    pub(super) fn open_with_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        let Some((w, found)) = self.open_with.as_mut().and_then(|o| o.shown.as_mut()).filter(|(w, _)| w.id() == window) else { return false };
        match event {
            WindowEvent::CloseRequested => self.open_with = None,
            WindowEvent::RedrawRequested => match w.redraw() {
                PopupEvent::Pick(i) => {
                    let picked = found.get(i).cloned();
                    let url = self.open_with.take().map(|o| o.url);
                    if let (Some(b), Some(url)) = (picked, url) {
                        self.open_with_picked(&b, &url);
                    }
                }
                PopupEvent::Close => self.open_with = None,
                PopupEvent::None => {}
            },
            other => {
                w.event(other);
            }
        }
        true
    }

    /// Starts the picked browser; one that has gone is reported and nothing else is started.
    fn open_with_picked(&mut self, b: &Browser, url: &str) {
        if let Err(e) = crate::browser_list::open_picked(b, url, browsers::installed(), browsers::open_with) {
            self.banners.set(BANNER, e);
        }
    }
}
