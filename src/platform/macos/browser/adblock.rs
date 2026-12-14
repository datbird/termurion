//! WebKit content-blocker rule compilation and caching via `WKContentRuleListStore`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_foundation::{NSError, NSString};
use objc2_web_kit::{WKContentRuleList, WKContentRuleListStore};
use sha2::{Digest, Sha256};

use super::delegate::TermurionWebView;

const MAX_CACHED_LISTS: usize = 4;

#[derive(Default)]
struct AdblockState {
    active_id: Option<String>,
    compiling_id: Option<String>,
    cache: HashMap<String, Retained<WKContentRuleList>>,
}

thread_local! {
    static STATE: RefCell<AdblockState> = RefCell::new(AdblockState::default());
}

/// Stable identifier `termurion-adblock-<sha256 prefix>` for a content-blocker JSON list.
pub fn identifier_for_list(json: &str) -> String {
    let digest = Sha256::digest(json.as_bytes());
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        let _ = write!(hex, "{byte:02x}");
    }
    format!("termurion-adblock-{hex}")
}

/// Returns the active compiled `WKContentRuleList` if it is already cached in memory.
pub(crate) fn cached_active_list() -> Option<Retained<WKContentRuleList>> {
    STATE.with(|s| {
        let st = s.borrow();
        let id = st.active_id.as_ref()?;
        st.cache.get(id).cloned()
    })
}

/// Cheap O(1)/bounded pre-check for a candidate content-blocker JSON list: rejects oversized or
/// non-array inputs without parsing JSON or compiling regexes on the main thread.
pub(crate) fn looks_like_rule_list(raw: &str) -> bool {
    raw.len() <= crate::adblock::MAX_LIST_BYTES && raw.trim_start().starts_with('[')
}

/// Pre-checks `json` in bounded time without parsing or compiling regexes, compiles and caches
/// it asynchronously via `WKContentRuleListStore::defaultStore`, and applies it to all
/// browser-pane views with ad blocking enabled. Passing `None` clears the active list and
/// removes rule lists from live views.
pub(crate) fn set_rules(json: Option<&str>, mtm: MainThreadMarker) {
    let Some(raw) = json else {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.active_id = None;
            st.compiling_id = None;
        });
        apply_to_live_views(None);
        return;
    };

    if !looks_like_rule_list(raw) {
        return;
    }

    let id = identifier_for_list(raw);
    let cached = STATE.with(|s| {
        let mut st = s.borrow_mut();
        st.active_id = Some(id.clone());
        if let Some(list) = st.cache.get(&id).cloned() {
            return Ok(Some(list));
        }
        if st.compiling_id.as_deref() == Some(id.as_str()) {
            return Err(());
        }
        st.compiling_id = Some(id.clone());
        Ok(None)
    });

    match cached {
        Ok(Some(list)) => {
            apply_to_live_views(Some(&list));
            return;
        }
        Ok(None) => {}
        Err(()) => return,
    }

    let Some(store) = (unsafe { WKContentRuleListStore::defaultStore(mtm) }) else {
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.compiling_id.as_deref() == Some(id.as_str()) {
                st.compiling_id = None;
            }
        });
        return;
    };

    let ns_id = NSString::from_str(&id);
    let ns_json = NSString::from_str(raw);
    let id_cb = id.clone();
    let block = RcBlock::new(move |rule_list: *mut WKContentRuleList, err: *mut NSError| {
        let retained = (!rule_list.is_null())
            .then(|| unsafe { Retained::retain(rule_list) })
            .flatten();

        let to_apply = STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.compiling_id.as_deref() == Some(id_cb.as_str()) {
                st.compiling_id = None;
            }
            if let Some(ref list) = retained {
                if st.cache.len() >= MAX_CACHED_LISTS {
                    st.cache.clear();
                }
                st.cache.insert(id_cb.clone(), list.clone());
            }
            if st.active_id.as_deref() == Some(id_cb.as_str()) {
                retained.clone()
            } else {
                None
            }
        });

        if !err.is_null() {
            crate::dlog!("adblock: WebKit rule list compilation failed");
        }
        if let Some(list) = to_apply {
            apply_to_live_views(Some(&list));
        }
    });

    unsafe {
        store.compileContentRuleListForIdentifier_encodedContentRuleList_completionHandler(
            Some(&ns_id),
            Some(&ns_json),
            Some(&block),
        );
    }
}

fn apply_to_live_views(list: Option<&WKContentRuleList>) {
    let views: Vec<Retained<TermurionWebView>> = super::LIVE.with(|live| {
        let Ok(live) = live.try_borrow() else {
            return Vec::new();
        };
        live.iter()
            .filter_map(|w| w.upgrade())
            .filter_map(|inner| {
                let i = inner.try_borrow().ok()?;
                i.setup.adblock.then(|| i.web_view.clone()).flatten()
            })
            .collect()
    });

    for wv in views {
        let ucc = unsafe { wv.configuration().userContentController() };
        unsafe {
            ucc.removeAllContentRuleLists();
            if let Some(rule_list) = list {
                ucc.addContentRuleList(rule_list);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adblock_precheck_rejects_oversized_and_non_array_inputs() {
        assert!(looks_like_rule_list("[]"));
        assert!(looks_like_rule_list("  \n\t [{\"trigger\":{\"url-filter\":\".*\"}}]"));
        assert!(!looks_like_rule_list(""));
        assert!(!looks_like_rule_list("   \n\t "));
        assert!(!looks_like_rule_list("{}"));
        assert!(!looks_like_rule_list("not json"));
        assert!(!looks_like_rule_list("\"[]\""));

        let oversized = format!("[{}]", " ".repeat(crate::adblock::MAX_LIST_BYTES));
        assert!(oversized.len() > crate::adblock::MAX_LIST_BYTES);
        assert!(!looks_like_rule_list(&oversized));

        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("src/platform/macos/browser/adblock.rs"),
        )
        .unwrap();
        let prod = src.split("#[cfg(test)]").next().unwrap_or(&src);
        assert!(
            !prod.contains("adblock::compile"),
            "macOS main-thread adblock::set_rules must not call adblock::compile synchronously"
        );
    }
}
