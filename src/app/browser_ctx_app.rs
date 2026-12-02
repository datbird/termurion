//! The page context menu (milestone 13x2, Task 3): a right-click on a browser pane's page is
//! answered with iTerm2's menu (`browser_ctx`), and a pick runs here. Web content is untrusted: the
//! menu's page-derived text is made inert in `browser_ctx::entries`, every URL a pick opens goes
//! through `browser_page_open`, a copy copies exactly the selection or the page title and nothing a
//! page chose to put there, and no item runs a program.

use super::*;
use crate::browser_ctx::{self, Built, Ctx, Item};
use crate::browser_marks::AddPath;
use crate::webhost::MenuTarget;

impl App {
    /// Which items exist: 13x2 builds Print; 13x4 adds Remove Element and View Source; later plans set theirs.
    pub(super) fn browser_ctx_built(&self) -> Built {
        Built { print: true, remove_element: true, view_source: true, save_page: true, named_marks: true }
    }

    /// A right-click on pane `pane`'s page: the pane becomes the focused one (iTerm2's menu acts on
    /// the clicked session), the menu is built and WebView2 is answered. The helpers and Smart
    /// Selection actions are Task 4's and are empty until then.
    pub(super) fn browser_context_menu(&mut self, pane: PaneId, token: u64, target: MenuTarget) {
        // The helpers and Smart Selection actions are made from the selection exactly as the page gave
        // it (`BCM:72-110`): white space is trimmed for the conversions and kept for the Base64 copy.
        let raw = target.selection.clone().unwrap_or_default();
        let helpers = crate::ctx_help::menu_helpers(&raw);
        let rules = self.panes.get(&pane).and_then(|p| self.store.get(&p.profile)).map(crate::smartsel::rules).unwrap_or_default();
        let (smart_titles, smart_data) = if raw.trim().is_empty() { (Vec::new(), Vec::new()) } else { browser_ctx::smart_entries(&raw, &rules) };
        let engine = browser_ctx::search_engine_name(&self.globals.string("SearchCommand"));
        let zoom = self.panes.get(&pane).and_then(|p| p.browser_io()).map_or(1.0, |io| io.zoom);
        let mut scale = 1.0;
        let mut multiple = false;
        self.in_pane_window(pane, |a| {
            if let Some(t) = a.tabs.iter_mut().find(|t| t.layout.panes().contains(&pane)) {
                t.set_focused(pane);
                multiple = t.layout.panes().len() > 1;
            }
            scale = f64::from(a.scale());
            a.redraw();
        });
        let mut ctx = browser_ctx::ctx_of(&target, scale, zoom);
        ctx.helpers = helpers.iter().map(|h| h.title.clone()).collect();
        ctx.helper_data = helpers;
        ctx.smart_actions = smart_titles;
        ctx.smart_data = smart_data;
        let built = self.browser_ctx_built();
        let items = browser_ctx::items(&ctx, &built, engine, multiple);
        let entries = browser_ctx::entries(&items, &ctx, engine);
        let Some(bv) = self.browser_views.get_mut(&pane) else { return };
        bv.menu = Some((token, ctx, items));
        if let Some(v) = &bv.view {
            v.answer_context_menu(token, entries);
        }
    }

    /// A custom item of the menu with `token` was chosen (`id` is its position plus one).
    pub(super) fn browser_ctx_event(&mut self, pane: PaneId, token: u64, id: u32, event_loop: &ActiveEventLoop) {
        let Some(bv) = self.browser_views.get_mut(&pane) else { return };
        if !bv.menu.as_ref().is_some_and(|(t, _, _)| *t == token) {
            return;
        }
        let Some((_, ctx, items)) = bv.menu.take() else { return };
        let Some(Some(item)) = (id as usize).checked_sub(1).and_then(|i| items.get(i)).copied() else { return };
        self.browser_ctx_picked(pane, item, &ctx, event_loop);
    }

    /// Runs one item. Every pick first makes the pane the focused one: the split and move calls act
    /// on the focused pane.
    pub(super) fn browser_ctx_picked(&mut self, pane: PaneId, item: Item, ctx: &Ctx, event_loop: &ActiveEventLoop) {
        let guid = self.panes.get(&pane).map(|p| p.profile.clone());
        let search = self.globals.string("SearchCommand");
        let (title, url) = {
            let io = self.panes.get(&pane).and_then(|p| p.browser_io());
            let last = self.browser_views.get(&pane).and_then(|b| b.last_title.clone());
            (last.or_else(|| io.map(|i| i.title.clone())).unwrap_or_default(), io.map(|i| i.url.clone()).unwrap_or_default())
        };
        // Save Page As opens a blocking dialog: it runs after the window closure, never inside it.
        let mut save_page = false;
        self.in_pane_window(pane, |a| {
            if let Some(t) = a.tabs.iter_mut().find(|t| t.layout.panes().contains(&pane)) {
                t.set_focused(pane);
            }
            match item {
                Item::SplitVertically => a.split(Axis::Row, guid.as_deref()),
                Item::SplitHorizontally => a.split(Axis::Column, guid.as_deref()),
                Item::MoveToSplitPane => a.start_pane_move(pane, true, event_loop),
                Item::SwapWithSession => a.start_pane_move(pane, false, event_loop),
                Item::MoveToTab => a.move_session_to_tab(),
                Item::MoveToWindow => a.move_session_to_window(),
                Item::SearchWith => {
                    if let Some(sel) = &ctx.selection {
                        let target = crate::browser::search_url(&search, sel);
                        a.browser_page_open(pane, &target, super::browser_scripts_app::PageOpen::Tab, event_loop);
                    }
                }
                Item::Print => {
                    if let Some(v) = a.browser_views.get(&pane).and_then(|b| b.view.as_ref()) {
                        v.print_ui();
                    }
                }
                Item::CopyPageTitle => {
                    if let Some(text) = browser_ctx::copy_title_text(&title, &url) {
                        a.set_clipboard_text(text.clone());
                        a.remember_paste(&text);
                    }
                }
                // A helper copies its text, or its bytes decoded as UTF-8 with what is not lost
                // (`BWV:943-945`), and remembers it.
                Item::Helper(i) => {
                    if let Some(copy) = ctx.helper_data.get(i).and_then(|h| h.copy.as_ref()) {
                        let text = crate::ctx_help::copy_text(copy);
                        a.set_clipboard_text(text.clone());
                        a.remember_paste(&text);
                    }
                }
                Item::SmartAction(i) => {
                    if let Some(pick) = ctx.smart_data.get(i) {
                        a.browser_smart_action(pane, &pick.action, &pick.captures, event_loop);
                    }
                }
                // The click point is already in page coordinates (`ctx_of` divided by the monitor
                // scale and the page scale): passed through, never divided again.
                Item::RemoveElement => a.remove_element(pane, ctx.x, ctx.y),
                // A person's pick: the one caller of `view_page_source`.
                Item::ViewSource => a.view_page_source(pane),
                Item::SavePageAs => save_page = true,
                // The later plans' items.
                // A person's pick: the prompt opens from the event loop (review I2); the gate is the
                // context menu's (`BVC:1170-1188`).
                Item::AddNamedMark => a.browser_add_named_mark(pane, Some((ctx.x, ctx.y)), AddPath::ContextMenu),
                Item::Native => {}
            }
        });
        if save_page {
            self.save_page_as(pane);
        }
    }
}

#[cfg(test)]
mod tests {
    fn prod() -> &'static str {
        let src = include_str!("browser_ctx_app.rs");
        &src[..src.find("#[cfg(test)]").unwrap()]
    }

    /// Every pick makes the pane the focused one before it acts; the page's URLs open only through
    /// the one funnel; nothing here starts a program.
    #[test]
    fn picks_focus_first_and_open_through_the_funnel() {
        let p = prod();
        let from = p.find("pub(super) fn browser_ctx_picked").unwrap();
        // To the end of the function, so every later arm (View Source, Save Page As) is inside the pin.
        let run = &p[from..from + p[from..].find("\n        });\n        if save_page").unwrap()];
        assert!(run.contains("Item::RemoveElement") && run.contains("Item::SavePageAs"), "the pin spans all the arms");
        assert!(run.find("t.set_focused(pane);").unwrap() < run.find("match item").unwrap());
        assert_eq!(run.matches("a.browser_page_open(").count(), 1);
        for banned in ["open_url_in_browser(", "open_link(", "execute(", "execute_with(", "Command::new(", "guard_open(", "shell_open("] {
            assert!(!p.contains(banned), "{banned}");
        }
        // Copy Page Title copies the title or the URL; a helper copies what the menu built for it
        // (never the context's raw text); a Smart Selection action goes to its own function.
        assert_eq!(run.matches("set_clipboard_text(").count(), 2);
        assert!(run.contains("a.browser_smart_action(pane, &pick.action, &pick.captures, event_loop)"));
    }

    /// A pick acts only for the menu that is current and an id that names an item.
    #[test]
    fn a_pick_must_match_the_current_menu() {
        let p = prod();
        let ev = &p[p.find("pub(super) fn browser_ctx_event").unwrap()..p.find("pub(super) fn browser_ctx_picked").unwrap()];
        assert!(ev.contains("*t == token") && ev.contains("checked_sub(1)"));
    }

    /// Remove Element reaches the isolated-world runner with the context's own coordinates (no second
    /// division by the zoom) and the built menu offers it.
    #[test]
    fn remove_element_is_picked() {
        let p = prod();
        let from = p.find("pub(super) fn browser_ctx_picked").unwrap();
        let run = &p[from..from + p[from..].find("Item::RemoveElement").unwrap() + 80];
        assert!(run.contains("Item::RemoveElement => a.remove_element(pane, ctx.x, ctx.y),"));
        assert!(!run.contains("ctx.x /") && !run.contains("zoom"));
        let built = &p[p.find("fn browser_ctx_built").unwrap()..p.find("/// A right-click").unwrap()];
        assert!(built.contains("remove_element: true"));
        let rea = include_str!("browser_reader_app.rs");
        let rea = &rea[..rea.find("#[cfg(test)]").unwrap()];
        let at = rea.find("pub(super) fn remove_element").unwrap();
        let f = &rea[at..at + rea[at..].find("/// The Menu button").unwrap()];
        assert!(f.contains("self.browser_js_call(pane, &body,") && f.contains("reader::remove_element_body(x, y)") && !f.contains("browser_page_call"));
    }

    /// iTerm2 98040bc3f: a page opened by a link or `window.open` is a browser tab of its own, and its
    /// context menu opens in that tab. Nothing is shared with the page that opened it: the tab is a new
    /// pane with its own view id, secrets and scripts, every view event is routed by the view that sent
    /// it, and the menu is answered on that view only, so a right-click in the popup never opens a menu
    /// (or acts) in the opener's view.
    #[test]
    fn a_popup_tabs_context_menu_acts_on_that_tab() {
        let p = prod();
        // The menu is built for, and answered on, the pane the event came from.
        let menu = &p[p.find("pub(super) fn browser_context_menu(").unwrap()..p.find("/// A custom item of the menu").unwrap()];
        assert!(menu.contains("let Some(bv) = self.browser_views.get_mut(&pane) else { return };"));
        assert!(menu.contains("v.answer_context_menu(token, entries)") && menu.contains("bv.menu = Some((token, ctx, items))"));
        assert!(!menu.contains("focused_id()") && !menu.contains("self.active"), "never whichever pane happens to be current");
        // A pick is checked against the token this pane's own menu holds.
        let pick = &p[p.find("pub(super) fn browser_ctx_event(").unwrap()..];
        assert!(pick[..pick.find("\n    }\n").unwrap()].contains("bv.menu.as_ref().is_some_and(|(t, _, _)| *t == token)"));
        // Events are routed by the view that sent them.
        let app = include_str!("browser_app.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap()];
        let route = &app[app.find("pub(super) fn browser_view_event(").unwrap()..];
        assert!(route[..route.find("\n    }\n").unwrap()].contains("self.browser_pane_of(event.view())"));
        let by_view = &app[app.find("fn browser_pane_of(").unwrap()..];
        assert!(by_view[..by_view.find("\n    }\n").unwrap()].contains("b.id == view"));
        assert!(app.contains("Event::ContextMenu { token, target, .. } => self.browser_context_menu(pane, *token, target.clone())"));
        // A popup is a new tab with a view, secrets and scripts of its own, never the opener's.
        let popup = &app[app.find("Event::NewWindow { url, .. } => {").unwrap()..];
        let popup = &popup[..popup.find("Event::ExternalUri").unwrap()];
        assert!(popup.contains("a.new_tab(guid.as_deref())") && popup.contains("nav_gate_tab(url)"));
        let start = &app[app.find("let view = self.next_view_id();").unwrap()..];
        let start = &start[..start.find("self.browser_triggers_init(id);").unwrap()];
        assert!(start.contains("id: view") && start.contains("secret: crate::browser_js::new_secret()") && start.contains("dom_secret: crate::browser_js::new_secret()") && start.contains("triggers: None"), "a fresh view, fresh secrets, scripts made for it");
    }
}
