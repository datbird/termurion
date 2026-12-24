//! "Open With..." of the open-link question (TWEAKS 11): the installed browsers in a list popup.
//! It belongs to no pane or window, so it works when the link's pane has closed. Listing and
//! starting a browser read the disk and wait on a process, so both run off the UI thread.

use std::sync::mpsc::{Receiver, TryRecvError};

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use super::App;
use crate::browser_list::{self, Browser};
use crate::list_popup_ui::{ListPopup, PopupEvent};
use crate::platform::{browsers, Unsupported};

const BANNER: &str = "action";

#[derive(Default)]
pub(super) struct State {
    /// The list asked for or showing.
    list: Option<List>,
    /// The picks still starting.
    picks: Vec<Receiver<Result<(), String>>>,
}

struct List {
    url: String,
    found: Receiver<Result<Vec<Browser>, Unsupported>>,
    /// The window and the rows it shows, once the browsers are listed.
    shown: Option<(ListPopup, Vec<Browser>)>,
}

impl App {
    /// Lists the browsers, once for this ask; the popup opens when they are in.
    pub(super) fn open_with_ask(&mut self, url: &str) {
        let notify = self.notify.clone();
        let found = browser_list::in_background(move || notify(), browsers::installed);
        self.open_with.list = Some(List { url: url.to_string(), found, shown: None });
    }

    /// Reports a pick that failed, and opens the list once its browsers are in.
    pub(super) fn open_with_tick(&mut self, event_loop: &ActiveEventLoop) {
        let mut failed = None;
        self.open_with.picks.retain(|pick| match pick.try_recv() {
            Ok(result) => {
                failed = result.err().or(failed.take());
                false
            }
            Err(e) => e == TryRecvError::Empty,
        });
        if let Some(e) = failed {
            self.banners.set(BANNER, e);
            self.redraw();
        }
        if self.open_with.list.as_ref().is_none_or(|l| l.shown.is_some()) {
            return;
        }
        let gpu = self.gpu.as_ref().map(super::Gpu::shared).or_else(|| self.prefs_gpu.clone());
        let Some(gpu) = gpu else { return };
        let Some(mut list) = self.open_with.list.take() else { return };
        let found = match list.found.try_recv() {
            Err(TryRecvError::Empty) => {
                self.open_with.list = Some(list);
                return;
            }
            Ok(Ok(found)) if !found.is_empty() => found,
            Ok(Err(e)) => {
                crate::rlog!("Open With is not available on {} yet", crate::platform::OS_NAME);
                return self.banners.set(BANNER, e.to_string());
            }
            Ok(Ok(_)) | Err(TryRecvError::Disconnected) => return self.banners.set(BANNER, "No web browser was found on this computer.".to_string()),
        };
        let rows = found.iter().map(|b| (b.name.clone(), b.launch.target())).collect();
        match ListPopup::open(event_loop, &gpu, crate::browser::OPEN_WITH, ["Browser", "Program"], rows, None) {
            Ok(window) => {
                window.focus();
                list.shown = Some((window, found));
                self.open_with.list = Some(list);
            }
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// Events for the list. False for other windows.
    pub(super) fn open_with_event(&mut self, window: WindowId, event: &WindowEvent) -> bool {
        let Some((w, found)) = self.open_with.list.as_mut().and_then(|l| l.shown.as_mut()).filter(|(w, _)| w.id() == window) else { return false };
        match event {
            WindowEvent::CloseRequested => self.open_with.list = None,
            WindowEvent::RedrawRequested => match w.redraw() {
                PopupEvent::Pick(i) => {
                    let picked = found.get(i).cloned();
                    let url = self.open_with.list.take().map(|l| l.url);
                    if let (Some(b), Some(url)) = (picked, url) {
                        self.open_with_picked(b, url);
                    }
                }
                PopupEvent::Close => self.open_with.list = None,
                PopupEvent::None => {}
            },
            other => {
                w.event(other);
            }
        }
        true
    }

    /// Starts the picked browser; one that has gone or does not start is reported (`open_with_tick`)
    /// and nothing else is started.
    fn open_with_picked(&mut self, b: Browser, url: String) {
        let notify = self.notify.clone();
        let pick = browser_list::in_background(move || notify(), move || browser_list::open_picked(&b, &url, browser_list::present, browsers::open_with));
        self.open_with.picks.push(pick);
    }
}
