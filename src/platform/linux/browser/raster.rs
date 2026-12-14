//! Offscreen SVG icon rasterizer on Linux using a hidden `termurion-web-gtk` view.

use std::time::Instant;

use super::{Env, WebView};
use crate::platform::browser::ViewSetup;
use crate::svg_icon;
use crate::webhost::{self, Event, LocalDoc, Sink, ViewId, WebEngine};

const CAPTURE_TOKEN: u64 = 1;

pub struct Rasterizer {
    view: Option<WebView>,
    doc: LocalDoc,
    id: ViewId,
    started: Instant,
    done: bool,
}

impl Rasterizer {
    pub fn start(env: &Env, svg: &str, id: ViewId, sink: Sink) -> Result<Rasterizer, String> {
        if svg_icon::check(svg).is_err() {
            return Err("invalid svg".to_string());
        }
        let doc = svg_icon::wrapper_doc(svg);
        let url = doc.url().to_string();
        let setup = ViewSetup {
            scripts: Vec::new(),
            transparent: true,
            scale: Some(1.0),
            in_private: true,
            guard_local_schemes: true,
            resource_filters: vec!["*".to_string()],
            web_message: true,
            ..Default::default()
        };
        let side = svg_icon::SIDE as i32;
        let view = WebView::create(env, 0, id, (0, 0, side, side), setup, sink);
        view.navigate_termurion(&url);
        Ok(Rasterizer {
            view: Some(view),
            doc,
            id,
            started: Instant::now(),
            done: false,
        })
    }

    pub fn id(&self) -> ViewId {
        self.id
    }

    pub fn started(&self) -> Instant {
        self.started
    }

    pub fn expired(&self) -> bool {
        self.started.elapsed() >= svg_icon::RENDER_TIMEOUT
    }

    pub fn on_event(&mut self, e: &Event) -> Option<Result<Vec<u8>, ()>> {
        if self.done {
            return None;
        }
        if e.view() != self.id {
            return self.limit();
        }
        match e {
            Event::Request { token, url, .. } => {
                if let Some(v) = &self.view {
                    v.answer_request(*token, self.doc.answer(url));
                }
            }
            Event::Navigated { ok: true, url, .. } => {
                self.doc.saw_source(url);
            }
            Event::Message { json, source, .. } if self.doc.trusts(source) => {
                match svg_icon::verdict(json) {
                    Some(true) => {
                        if let Some(v) = &self.view {
                            v.capture_png(CAPTURE_TOKEN);
                        }
                    }
                    Some(false) => return self.end(Err(())),
                    None => {}
                }
            }
            Event::ScriptDone {
                token: CAPTURE_TOKEN,
                json,
                ..
            } => {
                let res = match json {
                    Ok(b64) => capture_base64_png(b64),
                    Err(why) if why == "not implemented yet" => self.fallback_frame_png(),
                    Err(_) => Err(()),
                };
                return self.end(res);
            }
            Event::Failed(..) | Event::Navigated { ok: false, .. } => return self.end(Err(())),
            Event::ProcessFailed { kind, .. }
                if webhost::failure_action(*kind) != webhost::FailAction::Log =>
            {
                return self.end(Err(()));
            }
            _ => {}
        }
        self.limit()
    }

    pub fn limit(&mut self) -> Option<Result<Vec<u8>, ()>> {
        if !self.done && self.expired() {
            self.end(Err(()))
        } else {
            None
        }
    }

    fn end(&mut self, r: Result<Vec<u8>, ()>) -> Option<Result<Vec<u8>, ()>> {
        self.done = true;
        self.view = None;
        Some(r)
    }

    fn fallback_frame_png(&self) -> Result<Vec<u8>, ()> {
        let view = self.view.as_ref().ok_or(())?;
        let (w, h, pixels) = view.latest_rgba().ok_or(())?;
        let mut png = Vec::new();
        {
            use image::ImageEncoder as _;
            let enc = image::codecs::png::PngEncoder::new(&mut png);
            enc.write_image(&pixels, w, h, image::ExtendedColorType::Rgba8)
                .map_err(|_| ())?;
        }
        svg_icon::normalize_png(&png).map_err(|_| ())
    }
}

fn capture_base64_png(b64: &str) -> Result<Vec<u8>, ()> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim_matches('"'))
        .map_err(|_| ())?;
    svg_icon::normalize_png(&bytes).map_err(|_| ())
}
