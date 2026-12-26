use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use glib::ObjectType;
use termurion_web_ipc::msg::MAX_URL;
use termurion_web_ipc::{EventWire, FromHelper};
use webkit2gtk::{
    Download, DownloadExt, URIRequestExt, URIResponseExt, WebContext, WebContextExt,
};

use crate::conn::Conn;
use crate::view::truncate_bytes;

const MAX_HELD_DOWNLOADS: usize = 32;
const MAX_ACTIVE_DOWNLOADS: usize = 32;
const MAX_FAILED_DOWNLOADS: usize = 64;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

struct ViewDownloadEntry {
    view_id: u64,
    enabled: bool,
}

struct HeldDownload {
    view_id: u64,
    download: Download,
    total: Option<u64>,
}

struct ActiveDownload {
    download: Download,
    total: Option<u64>,
    last_progress: Option<Instant>,
}

pub struct DownloadRegistry {
    connected: bool,
    views: HashMap<usize, ViewDownloadEntry>,
    next_token: u64,
    held: HashMap<u64, HeldDownload>,
    active: HashMap<(u64, u64), ActiveDownload>,
    /// (view, token) of downloads that failed before the app answered.
    failed: VecDeque<(u64, u64)>,
}

impl DownloadRegistry {
    pub fn new() -> Self {
        Self {
            connected: false,
            views: HashMap::new(),
            next_token: 1,
            held: HashMap::new(),
            active: HashMap::new(),
            failed: VecDeque::new(),
        }
    }

    fn alloc_token(&mut self) -> u64 {
        let tok = self.next_token;
        self.next_token = self.next_token.wrapping_add(1).max(1);
        tok
    }

    fn note_failed(&mut self, view_id: u64, token: u64) {
        if self.failed.len() >= MAX_FAILED_DOWNLOADS {
            self.failed.pop_front();
        }
        self.failed.push_back((view_id, token));
    }

    fn take_failed(&mut self, view_id: u64, token: u64) -> bool {
        let at = self.failed.iter().position(|f| *f == (view_id, token));
        at.and_then(|i| self.failed.remove(i)).is_some()
    }

    fn view_count(&self, view_id: u64) -> usize {
        let held = self.held.values().filter(|h| h.view_id == view_id).count();
        let active = self.active.keys().filter(|(v, _)| *v == view_id).count();
        held + active
    }
}

pub fn register_view(
    registry: &Rc<RefCell<DownloadRegistry>>,
    wv_ptr: usize,
    view_id: u64,
    enabled: bool,
) {
    registry
        .borrow_mut()
        .views
        .insert(wv_ptr, ViewDownloadEntry { view_id, enabled });
}

pub fn ensure_connected(
    context: &WebContext,
    registry: &Rc<RefCell<DownloadRegistry>>,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    {
        let mut reg = registry.borrow_mut();
        if reg.connected {
            return;
        }
        reg.connected = true;
    }

    let reg_cb = registry.clone();
    let conn_cb = conn.clone();
    let loop_cb = main_loop.clone();
    context.connect_download_started(move |_ctx, download| {
        let Some(wv) = download.web_view() else {
            download.cancel();
            return;
        };
        let wv_ptr = wv.as_ptr() as usize;
        let check = {
            let reg = reg_cb.borrow();
            match reg.views.get(&wv_ptr) {
                Some(entry) if entry.enabled => {
                    if reg.view_count(entry.view_id) >= MAX_HELD_DOWNLOADS {
                        Err(Some(entry.view_id))
                    } else {
                        Ok(entry.view_id)
                    }
                }
                _ => Err(None),
            }
        };
        let view_id = match check {
            Ok(id) => id,
            Err(Some(id)) => {
                download.cancel();
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: id,
                        ev: EventWire::DownloadRefused,
                    },
                    None,
                );
                return;
            }
            Err(None) => {
                download.cancel();
                return;
            }
        };

        let reg_dec = reg_cb.clone();
        let conn_dec = conn_cb.clone();
        let loop_dec = loop_cb.clone();
        download.connect_decide_destination(move |dl, _suggested| {
            let raw_url = dl
                .response()
                .and_then(|r| r.uri())
                .or_else(|| dl.request().and_then(|r| r.uri()))
                .map(|s| truncate_bytes(&s, MAX_URL))
                .unwrap_or_default();
            let total = dl
                .response()
                .map(|r| r.content_length())
                .filter(|&n| n > 0);

            enum Outcome {
                Hold(u64),
                Refused,
                Cancel,
            }

            let outcome = {
                let mut reg = reg_dec.borrow_mut();
                let still_enabled = reg
                    .views
                    .get(&wv_ptr)
                    .is_some_and(|e| e.view_id == view_id && e.enabled);
                if !still_enabled {
                    Outcome::Cancel
                } else if reg.held.len() >= MAX_HELD_DOWNLOADS
                    || reg.view_count(view_id) >= MAX_HELD_DOWNLOADS
                {
                    Outcome::Refused
                } else {
                    let token = reg.alloc_token();
                    reg.held.insert(
                        token,
                        HeldDownload {
                            view_id,
                            download: dl.clone(),
                            total,
                        },
                    );
                    // One that fails before it is answered is no longer held.
                    let reg_fail = reg_dec.clone();
                    dl.connect_failed(move |_, _| {
                        let gone = {
                            let mut reg = reg_fail.borrow_mut();
                            let gone = reg.held.remove(&token);
                            if gone.is_some() {
                                reg.note_failed(view_id, token);
                            }
                            gone
                        };
                        drop(gone);
                    });
                    Outcome::Hold(token)
                }
            };

            match outcome {
                Outcome::Hold(token) => {
                    crate::send_packet(
                        &conn_dec,
                        &loop_dec,
                        &FromHelper::Event {
                            view: view_id,
                            ev: EventWire::DownloadStarting {
                                token,
                                url: raw_url,
                                total,
                            },
                        },
                        None,
                    );
                    true
                }
                Outcome::Refused => {
                    dl.cancel();
                    crate::send_packet(
                        &conn_dec,
                        &loop_dec,
                        &FromHelper::Event {
                            view: view_id,
                            ev: EventWire::DownloadRefused,
                        },
                        None,
                    );
                    true
                }
                Outcome::Cancel => {
                    dl.cancel();
                    true
                }
            }
        });
    });
}

pub fn answer_download(
    registry: &Rc<RefCell<DownloadRegistry>>,
    view_id: u64,
    token: u64,
    id: u64,
    path: Option<&str>,
    conn: &Rc<RefCell<Conn>>,
    main_loop: &glib::MainLoop,
) {
    let held = {
        let mut reg = registry.borrow_mut();
        if reg.held.get(&token).is_some_and(|h| h.view_id == view_id) {
            reg.held.remove(&token)
        } else {
            None
        }
    };
    let Some(h) = held else {
        // It failed while the person was choosing: say so, or the app shows it running.
        if registry.borrow_mut().take_failed(view_id, token) && path.is_some() && id != 0 {
            crate::send_packet(
                conn,
                main_loop,
                &FromHelper::Event {
                    view: view_id,
                    ev: EventWire::DownloadDone {
                        id,
                        ok: false,
                        why: Some("The download was interrupted".to_string()),
                    },
                },
                None,
            );
        }
        return;
    };

    let valid_path = path.filter(|p| {
        !p.is_empty() && !p.contains('\0') && Path::new(p).is_absolute()
    });
    let Some(dest_path) = valid_path else {
        h.download.cancel();
        return;
    };

    let inserted = if id == 0 {
        false
    } else {
        let mut reg = registry.borrow_mut();
        if reg.active.len() >= MAX_ACTIVE_DOWNLOADS || reg.active.contains_key(&(view_id, id)) {
            false
        } else {
            reg.active.insert(
                (view_id, id),
                ActiveDownload {
                    download: h.download.clone(),
                    total: h.total,
                    last_progress: None,
                },
            );
            true
        }
    };
    if !inserted {
        h.download.cancel();
        return;
    }

    {
        let reg_cb = registry.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        h.download.connect_received_data(move |dl, _delta| {
            let now = Instant::now();
            let emit = {
                let mut reg = reg_cb.borrow_mut();
                let Some(act) = reg.active.get_mut(&(view_id, id)) else {
                    return;
                };
                if act
                    .last_progress
                    .is_some_and(|t| now.saturating_duration_since(t) < PROGRESS_INTERVAL)
                {
                    None
                } else {
                    act.last_progress = Some(now);
                    let total = act
                        .total
                        .or_else(|| dl.response().map(|r| r.content_length()).filter(|&n| n > 0));
                    Some((dl.received_data_length(), total))
                }
            };
            if let Some((received, total)) = emit {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::DownloadProgress {
                            id,
                            received,
                            total,
                        },
                    },
                    None,
                );
            }
        });
    }

    {
        let reg_cb = registry.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        h.download.connect_finished(move |_dl| {
            let removed = reg_cb.borrow_mut().active.remove(&(view_id, id)).is_some();
            if removed {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::DownloadDone {
                            id,
                            ok: true,
                            why: None,
                        },
                    },
                    None,
                );
            }
        });
    }

    {
        let reg_cb = registry.clone();
        let conn_cb = conn.clone();
        let loop_cb = main_loop.clone();
        h.download.connect_failed(move |_dl, _err| {
            let removed = reg_cb.borrow_mut().active.remove(&(view_id, id)).is_some();
            if removed {
                crate::send_packet(
                    &conn_cb,
                    &loop_cb,
                    &FromHelper::Event {
                        view: view_id,
                        ev: EventWire::DownloadDone {
                            id,
                            ok: false,
                            why: Some("The download was interrupted".to_string()),
                        },
                    },
                    None,
                );
            }
        });
    }

    h.download.set_destination(dest_path);
}

pub fn cancel_download(registry: &Rc<RefCell<DownloadRegistry>>, view_id: u64, id: u64) {
    let dl = registry
        .borrow()
        .active
        .get(&(view_id, id))
        .map(|a| a.download.clone());
    if let Some(dl) = dl {
        dl.cancel();
    }
}

pub fn close_view(registry: &Rc<RefCell<DownloadRegistry>>, wv_ptr: usize, view_id: u64) {
    let to_cancel: Vec<Download> = {
        let mut reg = registry.borrow_mut();
        reg.views.remove(&wv_ptr);
        reg.failed.retain(|(v, _)| *v != view_id);
        let held_keys: Vec<u64> = reg
            .held
            .iter()
            .filter_map(|(&tok, h)| (h.view_id == view_id).then_some(tok))
            .collect();
        let active_keys: Vec<(u64, u64)> = reg
            .active
            .keys()
            .filter(|(v, _)| *v == view_id)
            .copied()
            .collect();
        let mut dls = Vec::with_capacity(held_keys.len() + active_keys.len());
        for tok in held_keys {
            if let Some(h) = reg.held.remove(&tok) {
                dls.push(h.download);
            }
        }
        for k in active_keys {
            if let Some(a) = reg.active.remove(&k) {
                dls.push(a.download);
            }
        }
        dls
    };
    for dl in to_cancel {
        dl.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_that_failed_while_held_is_reported_when_it_is_answered() {
        let mut reg = DownloadRegistry::new();
        reg.note_failed(1, 7);
        assert!(!reg.take_failed(2, 7), "another view's answer");
        assert!(reg.take_failed(1, 7));
        assert!(!reg.take_failed(1, 7), "once");
        for token in 0..1000 {
            reg.note_failed(1, token);
        }
        assert!(reg.failed.len() <= MAX_FAILED_DOWNLOADS);
    }
}
