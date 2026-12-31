//! The selection tools in the window: Replace Selection, Clear to Start of Selection,
//! Selection Respects Soft Boundaries, and the selection endpoint moves.

use alacritty_terminal::index::Point;
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;

use super::*;
use super::find_ui::{to_point, to_pos};
use crate::find::Pos;
use crate::seltools::{self, End};

/// Menu items with a check mark that milestone 4c adds, by selector.
pub(super) const CHECKED: &[&str] =
    &["toggleLocationLocked:", "browserToggleToolbar:", "toggleSelectionRespectsSoftBoundaries:", "toggleCopyMode:", "toggleShowTimestamps:", "toggleCursorGuide:", "showHideNotes:", "editSessionNote:", "toggleBufferInput:", "toggleEnableTriggersInInteractiveApps:", "toggleNotifyOnStatusChange:", "togglePinHotkeyWindow:", "disableBroadcasting:", "enableSendInputToAllTabs:", "enableSendInputToAllPanes:", "toggleUseBackgroundPatternIndicator:", "toggleBroadcastSource:", "toggleTmuxPausePane:", "toggleAutoCommandHistory:", "toggleShowClippings:", "toggleShowInlineChat:", "toggleToolbeltVisibility:", "toggleAutoComposer:", "toggleFullScreenTabBar:", "toggleUseTransparency:", "toggleDisableTransparencyForActiveWindow:", "toggleLockSplitPaneWidth:", "toggleFloatingPanesHidden:", "debugLogging:", "toggleSecureInput:", "maximizePane:"];

impl App {
    /// Edit > Copy with Styles: plain text, HTML, and RTF in the profile's font and colors.
    pub(super) fn copy_with_styles(&mut self, id: PaneId) {
        self.copy_with_styles_with(id, None);
    }

    /// `copy_with_styles` with the text already extracted, when the caller has it.
    pub(super) fn copy_with_styles_with(&mut self, id: PaneId, text: Option<&str>) {
        if self.copy_porthole_selection(id, super::porthole_ui::CopyAs::Styles) {
            return;
        }
        // The user selects in the screen on show: a Filter or Zoom view while one is up.
        let Some(text) = text.map(str::to_string).or_else(|| self.panes.get(&id).and_then(|p| p.screen().selection_text())) else { return };
        // An empty copy never clears the clipboard with DisallowCopyEmptyString (`PTYTextView.m:4189-4193`).
        if !crate::seltext::copy_decision(&text, self.globals.bool("DisallowCopyEmptyString")) {
            return;
        }
        // The styled copy reaches Paste History as the plain one does (`PTYTextView.m:4210`).
        self.remember_paste(&text);
        let Some(p) = self.panes.get(&id) else { return };
        let bg = p.screen().palette.bg;
        let font = self.profile_of(id).map(|pr| pr.font("Normal Font")).unwrap_or(crate::profile::FontSpec { family: "Cascadia Mono".into(), size_pt: 12.0, features: Default::default() });
        let rows = p.styled_rows();
        let html = crate::styled_copy::cf_html(&crate::styled_copy::html(&rows, &font.family, font.size_pt, bg, crate::styled_copy::StyleOptions::from_globals(&self.globals)));
        let rtf = crate::styled_copy::rtf(&rows, &font.family, font.size_pt, crate::styled_copy::StyleOptions::from_globals(&self.globals));
        if let Err(e) = crate::platform::clipboard::set(&text, &html, &rtf) {
            self.banners.set("clipboard", format!("Copy failed: {e}"));
        }
    }

    /// Shell > Print > Screen, Selection, or Buffer.
    pub(super) fn print(&mut self, id: PaneId, what: crate::print::What) {
        let Some(owner) = self.hwnd().or_else(|| self.view()) else { return };
        let Some(p) = self.panes.get(&id) else { return };
        // The user selects in the screen on show: a Filter or Zoom view while one is up.
        let screen = p.screen();
        if what == crate::print::What::Selection && screen.selection_text().is_none() {
            crate::platform::clock::beep();
            return;
        }
        let mut rows = crate::print::rows(&screen, what);
        let cols = { use alacritty_terminal::grid::Dimensions; screen.term().columns() };
        let title = screen.title().unwrap_or("Termurion").to_string();
        drop(screen);
        let font = self.profile_of(id).map(|pr| pr.font("Normal Font")).unwrap_or(crate::profile::FontSpec { family: "Cascadia Mono".into(), size_pt: 12.0, features: Default::default() });
        // "Black and white" is a box on the print dialog's own page (the print accessory).
        let stored = self.globals.bool("Print In Black And White");
        let mut bw = stored;
        if let Err(e) = crate::platform::print::print(owner as _, &mut self.print_setup, &title, &mut rows, &mut bw, cols, &font.family, font.size_pt) {
            self.banners.set("print", format!("Printing failed: {e}"));
        }
        if bw != stored {
            self.globals.set("Print In Black And White", toml::Value::Boolean(bw));
            self.save_globals();
        }
    }

    /// Whether a checkable menu item shows its check mark.
    pub(super) fn is_checked(&self, selector: &str) -> bool {
        if let Some(on) = self.broadcast_checked(selector) {
            return on;
        }
        match selector {
            "debugLogging:" => crate::dlog::is_on(),
            "toggleSecureInput:" => self.secure_keyboard_checked(),
            "toggleSelectionRespectsSoftBoundaries:" => self.globals.bool("Selection Respects Soft Boundaries"),
            "togglePinHotkeyWindow:" => self.hotkey_pinned(),
            "toggleTmuxPausePane:" => self.tmux_pane_paused(),
            "toggleAutoCommandHistory:" => self.globals.bool("AutoCommandHistory"),
            "toggleShowClippings:" => self.clippings_shown(),
            "toggleShowInlineChat:" => self.inline_shown(),
            "toggleAutoComposer:" => self.auto_composer_checked(),
            "toggleToolbeltVisibility:" => self.belt.visible,
            "toggleUseTransparency:" | "toggleDisableTransparencyForActiveWindow:" => {
                crate::transparency::checks(self.window_uses_transparency(), self.globals.bool(crate::transparency::DISABLE_KEY_WINDOW_KEY)).iter().any(|(s, on)| *s == selector && *on)
            }
            "toggleLockSplitPaneWidth:" => self.width_lock_checked(),
            "toggleFloatingPanesHidden:" => self.tabs.get(self.active).is_some_and(|t| t.floats.hidden),
            "maximizePane:" => self.tabs.get(self.active).is_some_and(super::tmux_tabs_ui::maximize_checked),
            "toggleFullScreenTabBar:" => self.globals.bool("ShowFullScreenTabBar"),
            "toggleCopyMode:" => self.focused_id().is_some_and(|id| self.copy_modes.contains_key(&id) || self.is_browser_copy_mode(id)),
            "toggleShowTimestamps:" => self.focused_id().is_some_and(|id| self.stamps_on(id)),
            "editSessionNote:" => self.focused_id().is_some_and(|id| self.note_win.as_ref().is_some_and(|(_, p, n)| *p == id && n.is_none())),
            "toggleCursorGuide:" => self.focused_id().is_some_and(|id| self.guide_on(id)),
            "showHideNotes:" => self.focused_id().and_then(|id| self.panes.get(&id)).is_some_and(|p| p.own().notes.by_id.values().any(|n| !n.hidden)),
            "toggleBufferInput:" => self.focused_id().and_then(|id| self.panes.get(&id)).is_some_and(|p| p.buffer.on),
            "toggleNotifyOnStatusChange:" => self.status_armed,
            "toggleLocationLocked:" => self.loc_lock.is_some(),
            // Checked while the focused browser pane shows its toolbar (iTerm2 3fdf2ae81).
            "browserToggleToolbar:" => self.focused_id().is_some_and(|id| self.is_browser_pane(id) && !self.browser_toolbar_hidden(id)),
            "toggleEnableTriggersInInteractiveApps:" => self.focused_id().and_then(|id| self.panes.get(&id)).is_some_and(|p| p.own().triggers.prefs.interactive),
            _ => false,
        }
    }

    pub(super) fn selection_pos(&self, id: PaneId) -> Option<(Pos, Pos)> {
        let p = self.panes.get(&id)?;
        let screen = p.screen();
        let term = screen.term();
        let r = term.selection.as_ref()?.to_range(term)?;
        Some((to_pos(&screen, r.start), to_pos(&screen, r.end)))
    }

    fn set_simple_selection(&mut self, id: PaneId, a: Pos, b: Pos) {
        let Some(p) = self.panes.get_mut(&id) else { return };
        let mut sel = Selection::new(SelectionType::Simple, to_point(&*p.screen(), a), Side::Left);
        sel.update(to_point(&*p.screen(), b), Side::Right);
        p.set_selection(Some(sel), crate::seltext::Mode::Character);
    }

    /// The selection tools' menu commands. Returns false for other selectors.
    pub(super) fn run_seltools_command(&mut self, selector: &str) -> bool {
        let Some(id) = self.focused_id() else { return false };
        match selector {
            "replaceSelectionWithPrettyPrintedJSON:" => self.replace_selection(id, seltools::pretty_json),
            "replaceSelectionWithBase64Encoded:" => self.replace_selection(id, |t| Ok(seltools::base64_encode(t))),
            "replaceSelectionWithBase64Decoded:" => self.replace_selection(id, seltools::base64_decode),
            "clearToStartOfSelection:" => self.clear_to_start_of_selection(id),
            "toggleBufferInput:" => {
                if let Some(p) = self.panes.get_mut(&id) {
                    let on = !p.buffer.on;
                    p.set_buffering(on);
                }
            }
            // With a dropdown composer holding the keyboard these do nothing; an Auto
            // Composer forwards them to the terminal's selection (`CTV:348-398`).
            "copyWithStyles:" if self.composer_blocks_styled_copy() => {}
            "copyWithStyles:" => self.copy_with_styles(id),
            "runPageLayout:" => {
                if let Some(owner) = self.hwnd().or_else(|| self.view()) {
                    crate::platform::print::page_setup(owner as _, &mut self.print_setup);
                }
            }
            "copyWithControlSequences:" if self.composer_blocks_styled_copy() => {}
            "copyWithControlSequences:" => {
                if self.copy_porthole_selection(id, super::porthole_ui::CopyAs::ControlSequences) {
                    return true;
                }
                let text = self.panes.get(&id).map(|p| p.sgr_copy());
                if let (Some(text), Some(cb)) = (text, self.clipboard.as_mut())
                    && let Err(e) = cb.set_text(text) {
                        self.banners.set("clipboard", format!("Copy failed: {e}"));
                    }
            }
            "toggleSelectionRespectsSoftBoundaries:" => {
                let on = !self.globals.bool("Selection Respects Soft Boundaries");
                self.globals.set("Selection Respects Soft Boundaries", toml::Value::Boolean(on));
                self.save_globals();
            }
            _ => return false,
        }
        self.sync_checks();
        self.redraw();
        true
    }

    /// The whole lines Replace Selection works on: where they start and end and their text, or why
    /// the selection cannot be replaced (the banner's words).
    fn replace_source(&self, id: PaneId) -> Result<(Point, Point, String), &'static str> {
        const WHOLE: &str = "Replace Selection needs whole lines, from the start of the first.";
        let (a, b) = self.selection_pos(id).ok_or("Select whole lines first.")?;
        let p = self.panes.get(&id).ok_or("Select whole lines first.")?;
        if p.state().live.is_some() {
            return Err("Replace Selection does not work in a Filter or Zoom view.");
        }
        if p.screen().term().mode().contains(TermMode::ALT_SCREEN) {
            return Err("Replace Selection does not work while a full-screen app runs.");
        }
        let screen = p.screen();
        let (pa, pb) = (to_point(&screen, a), to_point(&screen, b));
        let grid = screen.term().grid();
        let cols = grid.columns();
        let row = &grid[pb.line];
        let wraps = row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
        let last_end = (0..cols).rev().find(|&c| row[Column(c)].c != ' ').unwrap_or(0);
        if wraps || !seltools::whole_lines(a, b, last_end) {
            return Err(WHOLE);
        }
        let text = screen.term().bounds_to_string(pa, Point::new(pb.line, Column(cols - 1)));
        // A visual (bidi) selection that skips cells inside its lines is not whole lines.
        if !screen.visual_selection_is_whole_lines(pa, pb) {
            return Err(WHOLE);
        }
        Ok((pa, pb, text))
    }

    /// The replacements the right-click menu offers for the selection (`PTYTextView+ARC.m:1986-2050`,
    /// `SelectionReplacement.swift:56-95`): none unless the selection is whole lines, then
    /// Pretty-Printed JSON for a several-line selection that parses as JSON, Base64-Decoded for text
    /// that decodes, and Base64-Encoded for any text.
    pub(super) fn replacement_kinds(&self, id: PaneId) -> Vec<crate::ctx_menu::Replace> {
        use crate::ctx_menu::Replace;
        let Ok((_, _, text)) = self.replace_source(id) else { return Vec::new() };
        let text = text.trim_end_matches('\n');
        let mut kinds = Vec::new();
        if text.contains('\n') && serde_json::from_str::<serde_json::Value>(text.trim()).is_ok_and(|v| v.is_array() || v.is_object()) {
            kinds.push(Replace::Json);
        }
        if seltools::base64_decode(text).is_ok() {
            kinds.push(Replace::Base64Decode);
        }
        if !text.is_empty() {
            kinds.push(Replace::Base64Encode);
        }
        kinds
    }

    /// Replace Selection: the selected whole lines are replaced in Termurion's buffer (not
    /// sent to the shell), as iTerm2 does.
    pub(super) fn replace_selection(&mut self, id: PaneId, f: impl Fn(&str) -> Result<String, String>) {
        let (pa, pb, text) = match self.replace_source(id) {
            Ok(r) => r,
            Err(why) => return self.banners.set("action", why),
        };
        let Some(p) = self.panes.get_mut(&id) else { return };
        match f(text.trim_end_matches('\n')) {
            Err(e) => self.banners.set("action", e),
            Ok(new) => {
                let lines: Vec<String> = new.lines().map(str::to_string).collect();
                let rows = p.screen().text_rows(&lines);
                p.screen().splice_rows(pa.line.0, pb.line.0, rows);
            }
        }
    }

    /// Clear to Start of Selection: everything above the selection's first line goes.
    fn clear_to_start_of_selection(&mut self, id: PaneId) {
        let Some((a, _)) = self.selection_pos(id) else { return };
        let Some(p) = self.panes.get_mut(&id) else { return };
        let in_view = p.state().live.is_some();
        if in_view || p.screen().term().mode().contains(TermMode::ALT_SCREEN) {
            return self.banners.set("action", "Clear to Start of Selection works on the pane's own screen, not a view or a full-screen app.");
        }
        let first = to_point(&*p.screen(), a).line.0;
        let top = -(p.screen().term().grid().history_size() as i32);
        if first > top {
            p.screen().splice_rows(top, first - 1, Vec::new());
        }
    }

    /// Key actions 45 to 48: one end of the selection moves `count` cells.
    pub(super) fn move_selection_end(&mut self, id: PaneId, action: i64, count: &str) {
        let n = count.trim().parse::<usize>().unwrap_or(1);
        let Some(sel) = self.selection_pos(id) else { return };
        let Some(p) = self.panes.get(&id) else { return };
        let screen = p.screen();
        let grid = screen.term().grid();
        let last_row = grid.history_size() + grid.screen_lines() - 1;
        let (which, left) = match action {
            45 => (End::End, true),
            46 => (End::End, false),
            47 => (End::Start, true),
            _ => (End::Start, false),
        };
        let (a, b) = seltools::move_endpoint(sel, which, left, n, grid.columns(), last_row);
        drop(screen);
        self.set_simple_selection(id, a, b);
        self.copy_on_selection(id);
    }
}
