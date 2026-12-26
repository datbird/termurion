//! The allowlisted resource reads (milestone 13x4 Task 5). `resource_read` is the one door View
//! Source and Save Page As use for reading the frame resource tree and frame resources; it is called
//! by Termurion's own Rust code only, with arguments from Termurion's own resource tree read, and what comes
//! back is page-derived data (size-capped; see `crate::devtools`).

use super::*;
use crate::webhost::{FrameId, FrameResources, WebEngine};

/// A host-initiated read request for a browser pane's loaded resources.
pub(super) enum ResourceReq {
    Tree,
    Content { frame: Option<FrameId>, url: String, cap: usize },
}

/// The decoded, size-capped answer to a `ResourceReq`.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ResourceReply {
    Tree(Vec<FrameResources>),
    Content(Vec<u8>),
}

/// Callback invoked once for every `App::resource_read` request.
pub(super) type ReadDone = Box<dyn FnOnce(&mut App, PaneId, Result<ResourceReply, String>)>;

/// Answers every pending read callback with `Err("view closed")` when a view closes or resets.
pub(super) fn fail_pending_reads<F>(pending: &mut std::collections::HashMap<u64, F>, mut run: impl FnMut(F, Result<ResourceReply, String>)) {
    let dones: Vec<F> = pending.drain().map(|(_, d)| d).collect();
    for done in dones {
        run(done, Err("view closed".into()));
    }
}

impl App {
    /// A host-initiated resource read. Refuses an empty or overlong URL, or a zero cap, before
    /// sending anything; `done` always runs, also when the view is missing or closes (`browser_reset_world`).
    pub(super) fn resource_read(&mut self, pane: PaneId, req: ResourceReq, done: ReadDone) {
        if let ResourceReq::Content { url, cap, .. } = &req
            && (url.is_empty() || url.len() > crate::devtools::MAX_ARG || *cap == 0)
        {
            done(self, pane, Err(crate::devtools::REFUSED.into()));
            return;
        }
        let Some(bv) = self.browser_views.get_mut(&pane) else {
            done(self, pane, Err("no view".into()));
            return;
        };
        if bv.view.is_none() {
            done(self, pane, Err("no view".into()));
            return;
        }
        let token = bv.next_token;
        bv.next_token += 1;
        bv.pending_reads.insert(token, done);
        if let Some(view) = &bv.view {
            match req {
                ResourceReq::Tree => view.resource_tree(token),
                ResourceReq::Content { frame, url, cap } => view.read_frame_resource(frame, &url, cap, token),
            }
        }
    }

    /// Whether `token` is an outstanding `resource_read` on `pane`.
    pub(super) fn browser_owns_read(&self, pane: PaneId, token: u64) -> bool {
        self.browser_views.get(&pane).is_some_and(|b| b.pending_reads.contains_key(&token))
    }

    /// Delivers a `ResourceTree` or `ResourceRead` engine event to its waiting callback.
    pub(super) fn browser_read_done(&mut self, pane: PaneId, token: u64, result: Result<ResourceReply, String>) -> bool {
        let Some(done) = self.browser_views.get_mut(&pane).and_then(|bv| bv.pending_reads.remove(&token)) else {
            return false;
        };
        done(self, pane, result);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{ResourceReply, fail_pending_reads};

    fn prod(src: &str) -> &str {
        src.split("\n#[cfg(test)]").next().unwrap_or(src)
    }

    fn between<'a>(src: &'a str, from: &str, to: &str) -> &'a str {
        let a = src.find(from).unwrap_or_else(|| panic!("missing {from}"));
        let b = a + src[a..].find(to).unwrap_or_else(|| panic!("missing {to}"));
        &src[a..b]
    }

    /// Every source file of the app folder, test modules cut off.
    fn app_sources() -> Vec<(String, String)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("app");
        let mut files: Vec<(String, String)> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "rs"))
            .map(|e| (e.file_name().to_string_lossy().to_string(), prod(&std::fs::read_to_string(e.path()).unwrap()).to_string()))
            .collect();
        files.sort();
        files
    }

    /// Security: `resource_read` is the single door to `resource_tree` and `read_frame_resource`,
    /// checks arguments before sending, and callers carry their stated caps.
    #[test]
    fn resource_read_routes_tree_and_content_through_the_one_door() {
        let me = prod(include_str!("resource_read_app.rs"));
        let f = between(me, "pub(super) fn resource_read", "\n    }\n");
        assert!(f.contains("crate::devtools::REFUSED"), "invalid arguments are refused");
        assert!(f.contains("bv.pending_reads.insert(token, done)"));
        assert!(f.contains("view.resource_tree(token)") && f.contains("view.read_frame_resource(frame, &url, cap, token)"));
        assert_eq!(me.matches("resource_tree(").count(), 1, "one tree read");
        assert_eq!(me.matches("read_frame_resource(").count(), 1, "one content read");
        assert!(include_str!("view_source_app.rs").contains("cap: crate::devtools::MAX_RESOURCE"));
        assert!(include_str!("page_saver_app.rs").contains("cap: page_saver::MAX_REPLY_BYTES"));
    }

    /// Security (B1): a page or isolated-world message cannot reach a resource read. The message
    /// router and every handler take a `Routed`; none names `resource_read` or an engine resource
    /// method, and `resource_read(` is called only from the files of the reads.
    #[test]
    fn only_view_source_and_page_saver_read_resources() {
        let files = app_sources();
        let router = files.iter().find(|(n, _)| n == "browser_scripts_app.rs").unwrap().1.as_str();
        let msg = between(router, "pub(super) fn browser_message", "pub(super) fn browser_page_open");
        for bad in ["resource_read", "resource_tree", "read_frame_resource", "devtools_read", "devtools_send", "browser_devtools", "getResource"] {
            assert!(!msg.contains(bad), "the router names {bad}");
        }
        for (name, src) in &files {
            if src.contains("resource_read(") && !matches!(name.as_str(), "resource_read_app.rs" | "view_source_app.rs" | "page_saver_app.rs") {
                panic!("{name} calls resource_read");
            }
            if (src.contains("resource_tree(") || src.contains("read_frame_resource(")) && name != "resource_read_app.rs" {
                panic!("{name} calls an engine resource read directly");
            }
            // A handler that takes a routed (page or world) message never reaches a reader.
            for chunk in src.split("fn ").skip(1) {
                let (head, _) = chunk.split_once("\n    }\n").unwrap_or((chunk, ""));
                if head.lines().next().is_some_and(|l| l.contains("Routed")) {
                    for bad in ["resource_read", "resource_tree", "read_frame_resource", "devtools_read", "devtools_send", "browser_devtools"] {
                        assert!(!head.contains(bad), "{name}: a Routed handler names {bad}");
                    }
                }
            }
            assert!(!src.contains("\"Page.getResource"), "{name} names a CDP resource read method");
        }
    }

    /// Pure: `browser_reset_world` drains `pending_reads` and answers every pending callback with `Err("view closed")`.
    #[test]
    fn a_closed_view_answers_pending_reads() {
        use std::cell::RefCell;
        use std::collections::HashMap;
        use std::rc::Rc;

        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut pending: HashMap<u64, Box<dyn FnOnce(Result<ResourceReply, String>)>> = HashMap::new();
        for tok in [11u64, 22u64] {
            let s = seen.clone();
            pending.insert(tok, Box::new(move |r| s.borrow_mut().push((tok, r))));
        }
        fail_pending_reads(&mut pending, |done, r| done(r));
        assert!(pending.is_empty());
        let mut got = seen.borrow().clone();
        got.sort_by_key(|(t, _)| *t);
        assert_eq!(got, vec![(11, Err("view closed".into())), (22, Err("view closed".into()))]);

        let scripts = prod(include_str!("browser_scripts_app.rs"));
        let reset = between(scripts, "pub(super) fn browser_reset_world", "// --- Setup ---");
        assert!(reset.contains("bv.pending_reads") && reset.contains("fail_pending_reads("), "browser_reset_world drains pending_reads");
    }
}
