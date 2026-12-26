//! Annotations in the window: the Marks and Annotations commands, Show Annotations, the
//! note window, and what the scene draws.

use alacritty_terminal::index::Point;

use super::*;
use super::find_ui::{show_line, to_pos};
use crate::find::{Match, Pos};
use crate::note_ui::{NoteEvent, NoteWindow};

impl App {
    /// The annotation commands. Returns false for other selectors.
    pub(super) fn run_note_command(&mut self, selector: &str, event_loop: &ActiveEventLoop) -> bool {
        let Some(id) = self.focused_id() else { return false };
        match selector {
            "addNoteAtCursor:" => self.note_at_cursor(id, event_loop),
            "annotateSelection:" => self.annotate_selection(id, event_loop),
            "nextAnnotation:" | "previousAnnotation:" => self.step_note(id, selector == "nextAnnotation:", event_loop),
            // Show Session Note: an open note hides, anything else (hidden, or collapsed by
            // Escape) shows expanded and takes the keyboard.
            "editSessionNote:" => {
                let mut st = self.session_notes.get(id);
                st.visible = !self.session_note_open(id);
                if st.visible {
                    st.collapsed = false;
                }
                self.session_notes.set(id, st);
                self.sync_session_note(id, event_loop, true);
            }
            "showHideNotes:" => {
                let Some(p) = self.panes.get_mut(&id) else { return true };
                let any_shown = p.own().notes.by_id.values().any(|n| !n.hidden);
                for n in p.own_mut().notes.by_id.values_mut() {
                    n.hidden = any_shown;
                }
                // Show Annotations' check follows.
                self.menus_dirty = true;
            }
            _ => return false,
        }
        self.redraw();
        true
    }

    /// Add Annotation at Cursor: the Smart Selection match at the cursor, else just
    /// before or after it, else the whole line.
    fn note_at_cursor(&mut self, id: PaneId, event_loop: &ActiveEventLoop) {
        let Some(p) = self.panes.get(&id) else { return };
        let cursor = p.screen().term().grid().cursor.point;
        let cols = p.screen().term().grid().columns();
        let mut range = None;
        for dc in [0i32, -1, 1] {
            let col = cursor.column.0 as i32 + dc;
            if col < 0 || col as usize >= cols {
                continue;
            }
            let point = Point::new(cursor.line, Column(col as usize));
            if self.smart_select(id, point, false).is_some() {
                range = self.panes.get(&id).and_then(|p| {
                    let screen = p.screen();
                    let term = screen.term();
                    term.selection.as_ref().and_then(|s| s.to_range(term)).map(|r| (r.start, r.end))
                });
                break;
            }
        }
        let (a, b) = range.unwrap_or((Point::new(cursor.line, Column(0)), Point::new(cursor.line, Column(cols - 1))));
        if let Some(p) = self.panes.get_mut(&id) {
            p.clear_selection();
        }
        self.add_and_open_note(id, a, b, event_loop);
    }

    fn annotate_selection(&mut self, id: PaneId, event_loop: &ActiveEventLoop) {
        let Some(p) = self.panes.get(&id) else { return };
        let range = {
            let screen = p.screen();
            let term = screen.term();
            term.selection.as_ref().and_then(|s| s.to_range(term))
        };
        let Some(r) = range else {
            return self.banners.set("action", "Select the text to annotate first.");
        };
        self.add_and_open_note(id, r.start, r.end, event_loop);
    }

    fn add_and_open_note(&mut self, id: PaneId, a: Point, b: Point, event_loop: &ActiveEventLoop) {
        let Some(p) = self.panes.get_mut(&id) else { return };
        let note = p.screen().add_note(a.line.0, a.column.0, b.line.0, b.column.0, "", false);
        if note != 0 {
            self.menus_dirty = true;
            self.open_note(id, note, event_loop);
        }
    }

    /// Next or Previous Annotation: scrolls to it and opens it.
    fn step_note(&mut self, id: PaneId, forward: bool, event_loop: &ActiveEventLoop) {
        let Some(p) = self.panes.get_mut(&id) else { return };
        let (rows, history, lines) = {
            let screen = p.screen();
            let grid = screen.term().grid();
            (screen.notes_in_order().iter().map(|(l, _, _)| *l).collect::<Vec<i32>>(), grid.history_size() as i32, grid.screen_lines() as i32)
        };
        let from = self.note_pos.get(&id).copied().unwrap_or(if forward { -history - 1 } else { lines });
        let Some(line) = crate::annotations::next_note(&rows, from, forward) else { return };
        show_line(p, line);
        let note = p.screen().notes_in_order().into_iter().find(|(l, _, _)| *l == line).map(|(_, n, _)| n);
        self.note_pos.insert(id, line);
        if let Some(n) = note {
            self.open_note(id, n, event_loop);
        }
    }

    /// The session note window of `pane` is the one open.
    pub(super) fn session_note_open(&self, pane: PaneId) -> bool {
        self.note_win.as_ref().is_some_and(|(_, p, n)| *p == pane && n.is_none())
    }

    /// Closes the note window; a session note it showed is no longer shown.
    fn close_note_window(&mut self) {
        if let Some((_, pane, None)) = self.note_win.take() {
            let mut st = self.session_notes.get(pane);
            st.visible = false;
            self.session_notes.set(pane, st);
        }
        self.session_notes.focused = false;
    }

    /// A note that had the keyboard gives it back to the terminal when it hides or collapses
    /// (`hideSessionNote`); one that did not never moves it.
    pub(super) fn note_return_focus(&mut self, pane: PaneId) {
        if std::mem::take(&mut self.session_notes.focused) {
            self.reveal_pane(pane);
        }
    }

    /// Makes the note window match the pane's note state: open while the note is shown and
    /// expanded, closed otherwise. `take_keys`: showing it gives it the keyboard (the menu does,
    /// the API leaves the terminal's focus alone).
    pub(super) fn sync_session_note(&mut self, pane: PaneId, event_loop: &ActiveEventLoop, take_keys: bool) {
        let want = self.session_notes.get(pane).expanded();
        let open = self.session_note_open(pane);
        let text = self.panes.get(&pane).map(|p| p.session_note.clone()).unwrap_or_default();
        if want && open {
            if let Some((w, _, _)) = self.note_win.as_mut() {
                w.set_text(&text);
            }
        } else if want {
            // One note window at a time: a note of another pane, or an annotation, goes.
            let had_keys = self.focused;
            self.close_note_window();
            if let Some(g) = self.gpu.as_ref() {
                match NoteWindow::open(event_loop, &g.shared(), "Session Note", &text, false) {
                    Ok(w) => self.note_win = Some((if take_keys { w } else { w.without_focus() }, pane, None)),
                    Err(e) => {
                        let mut st = self.session_notes.get(pane);
                        st.visible = false;
                        self.session_notes.set(pane, st);
                        self.banners.set("window", format!("Could not open the window: {e}"));
                    }
                }
            } else if !self.session_notes.reopen.contains(&pane) {
                // Window surface is not built yet: queue reopen for the next loop turn so state
                // (`visible: true, collapsed: false`) never disagrees with the missing window.
                self.session_notes.reopen.push(pane);
            }
            if !take_keys && had_keys {
                self.bring_forward();
            }
        } else if open {
            self.note_win = None;
            self.note_return_focus(pane);
        }
        self.sync_checks();
        self.redraw();
    }

    /// A restored session's note (the arrangement's "Session Note"); the window comes back
    /// when the event loop next turns.
    pub(super) fn restore_session_note(&mut self, pane: PaneId, session: &toml::Value) {
        let Some((text, state)) = crate::notes::from_arrangement(session) else { return };
        if let Some(p) = self.panes.get_mut(&pane) {
            p.session_note = text;
        }
        self.session_notes.set(pane, state);
        if state.expanded() {
            self.session_notes.reopen.push(pane);
        }
    }

    /// Opens the restored note windows: the focused pane's note, else the last; the rest stay
    /// shown but collapsed, as there is one note window.
    pub(super) fn note_reopen(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_none() {
            return;
        }
        let ids: Vec<PaneId> = std::mem::take(&mut self.session_notes.reopen).into_iter().filter(|id| self.panes.contains_key(id)).collect();
        let focused = self.focused_id();
        let Some(pick) = ids.iter().copied().find(|id| Some(*id) == focused).or_else(|| ids.last().copied()) else { return };
        for id in ids.into_iter().filter(|id| *id != pick) {
            let mut st = self.session_notes.get(id);
            st.collapsed = true;
            self.session_notes.set(id, st);
        }
        self.sync_session_note(pick, event_loop, false);
    }

    pub(super) fn open_note(&mut self, pane: PaneId, note: u32, event_loop: &ActiveEventLoop) {
        let text = self.panes.get(&pane).and_then(|p| p.screen().notes.by_id.get(&note).map(|n| n.text.clone())).unwrap_or_default();
        self.close_note_window();
        let Some(g) = self.gpu.as_ref() else { return };
        match NoteWindow::open(event_loop, &g.shared(), "Annotation", &text, true) {
            Ok(w) => self.note_win = Some((w, pane, Some(note))),
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// A plain click on annotated text opens its note. Returns true when it did.
    pub(super) fn click_note(&mut self, id: PaneId, point: Point, event_loop: &ActiveEventLoop) -> bool {
        let Some(note) = self.note_cells(id).into_iter().find(|(m, _, _)| {
            let at = self.panes.get(&id).map(|p| to_pos(&*p.screen(), point));
            at.is_some_and(|at| m.start <= at && at <= m.end)
        }) else {
            return false;
        };
        self.open_note(id, note.1, event_loop);
        true
    }

    /// Each note's cells, id, and text on show.
    pub(super) fn note_cells(&self, id: PaneId) -> Vec<(Match, u32, Option<String>)> {
        let Some(p) = self.panes.get(&id) else { return Vec::new() };
        // Notes belong to the main screen; a full-screen app's screen covers them.
        if p.screen().term().mode().contains(TermMode::ALT_SCREEN) {
            return Vec::new();
        }
        let screen = p.screen();
        let grid = screen.term().primary_grid();
        let hist = grid.history_size() as i32;
        screen
            .notes_in_order()
            .into_iter()
            .map(|(line, nid, n)| {
                let row = (line + hist) as usize;
                let m = Match { start: Pos { row, col: n.start_col }, end: Pos { row: row + n.more_rows, col: n.end_col } };
                (m, nid, (!n.hidden && !n.text.is_empty()).then(|| n.text.clone()))
            })
            .collect()
    }

    /// Handles an event for the note window. False when `window` is not it.
    pub(super) fn note_event(&mut self, window: winit::window::WindowId, event: &WindowEvent) -> bool {
        let Some((w, pane, note)) = self.note_win.as_mut() else { return false };
        if w.id() != window {
            return false;
        }
        let (pane, note) = (*pane, *note);
        match event {
            WindowEvent::CloseRequested => {
                self.close_note_window();
                self.sync_checks();
            }
            WindowEvent::Focused(f) => {
                self.session_notes.focused = *f;
                w.event(event);
            }
            WindowEvent::RedrawRequested => match w.redraw() {
                NoteEvent::None => {}
                NoteEvent::Close => self.close_note_window(),
                // Escape: the note collapses (still shown, its window closed) and the terminal
                // gets the keyboard.
                NoteEvent::Collapse => {
                    let mut st = self.session_notes.get(pane);
                    st.collapsed = true;
                    self.session_notes.set(pane, st);
                    self.note_win = None;
                    self.note_return_focus(pane);
                    self.sync_checks();
                }
                NoteEvent::Changed(text) => {
                    if let Some(p) = self.panes.get_mut(&pane) {
                        match note {
                            Some(n) => {
                                if let Some(entry) = p.screen().notes.by_id.get_mut(&n) {
                                    entry.text = text;
                                }
                            }
                            None => p.session_note = text,
                        }
                    }
                    // The Notes tool's Session mode shows the same note, in every window.
                    if note.is_none() {
                        self.tools_changed();
                        self.redraw_all();
                    }
                    self.redraw();
                }
                // Delete asks "Really remove annotation?" unless its answer is remembered.
                NoteEvent::RequestDelete => match self.warning_preempt(&crate::note_ui::remove_spec()) {
                    crate::warnings::Preempt::Answer(0) => self.remove_annotation(pane, note),
                    _ => {
                        if let Some((w, _, _)) = self.note_win.as_mut() {
                            w.confirm_delete();
                        }
                    }
                },
                NoteEvent::Delete { suppress } => {
                    self.warning_answered(&crate::note_ui::remove_spec(), 0, suppress);
                    self.remove_annotation(pane, note);
                }
            },
            other => {
                w.event(other);
            }
        }
        true
    }

    /// Removes the annotation `note` of `pane` (confirmed or answered) and closes its window.
    fn remove_annotation(&mut self, pane: PaneId, note: Option<u32>) {
        if let (Some(p), Some(n)) = (self.panes.get_mut(&pane), note) {
            p.screen().remove_note(n);
            self.menus_dirty = true;
        }
        self.close_note_window();
        self.redraw();
    }
}

/// Enabled and checked state for `View > Show Annotations`.
pub(super) fn show_annotations_state(has_any: bool, any_visible: bool) -> (bool, bool) {
    (has_any, has_any && any_visible)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sync_session_note_queues_reopen_without_gpu_and_rolls_back_on_error() {
        let src = include_str!("annotations_ui.rs").split("#[cfg(test)]").next().unwrap();
        let f = &src[src.find("fn sync_session_note(").unwrap()..];
        let f = &f[..f.find("\n    ///").unwrap()];
        assert!(f.contains("self.session_notes.reopen.push(pane)"));
        assert!(f.contains("st.visible = false"));
        let reopen = &src[src.find("fn note_reopen(").unwrap()..];
        let reopen = &reopen[..reopen.find("\n    }\n").unwrap()];
        assert!(reopen.find("if self.gpu.is_none()").unwrap() < reopen.find("self.session_notes.reopen").unwrap());
    }

    #[test]
    fn show_annotations_state_follows_annotations() {
        assert_eq!(super::show_annotations_state(false, false), (false, false));
        assert_eq!(super::show_annotations_state(true, false), (true, false));
        assert_eq!(super::show_annotations_state(true, true), (true, true));
        assert_eq!(super::show_annotations_state(false, true), (false, false));

        let menu = include_str!("menu.rs");
        assert!(menu.contains("\"showHideNotes:\"") && menu.contains("show_annotations_state"));
    }
}
