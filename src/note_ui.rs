//! A small window with one editable note: an annotation's text, or the session note.

use winit::event::WindowEvent;
use winit::event_loop::ActiveEventLoop;
use winit::window::WindowId;

use crate::egui_host::EguiHost;

/// The delete button's accessibility description (`PTYNoteView.m:61`).
pub const DELETE_ACCESSIBILITY: &str = "Delete annotation";

pub enum NoteEvent {
    None,
    /// The text changed.
    Changed(String),
    /// The Delete button (annotations only), before any question: the app answers it at once
    /// when the question is silenced, else calls `confirm_delete`.
    RequestDelete,
    /// Delete confirmed with OK, the checkbox `suppress` checked or not.
    Delete { suppress: bool },
    Close,
    /// Escape in the session note: it collapses and the terminal gets the keyboard.
    Collapse,
}

pub struct NoteWindow {
    host: EguiHost,
    body: NoteBody,
}

struct NoteBody {
    text: String,
    /// Offers Delete, with iTerm2's confirmation. False for the session note.
    deletable: bool,
    /// The inline question shows.
    confirming: bool,
    /// Its checkbox.
    suppress: bool,
    first: bool,
}

/// "Really remove annotation?" (`noteDidRequestRemoval:`, `TV:7690-7704`): heading "Confirm",
/// OK or Cancel, permanently silenceable.
pub fn remove_spec() -> crate::warnings::Spec {
    use crate::api_auth::{CANCEL, OK};
    crate::warnings::Spec {
        id: Some("NoSyncConfirmRemoveAnnotation".to_string()),
        kind: crate::warnings::Kind::Permanent,
        heading: "Confirm".to_string(),
        text: "Really remove annotation?".to_string(),
        labels: vec![OK.to_string(), CANCEL.to_string()],
        cancel: Some(1),
        never_remember: Vec::new(),
        link: None,
    }
}

impl NoteWindow {
    pub fn open(
        event_loop: &ActiveEventLoop,
        gpu: &crate::gpu_shared::GpuShared,
        title: &str,
        text: &str,
        deletable: bool,
    ) -> Result<NoteWindow, String> {
        let host = EguiHost::open(event_loop, gpu, title, 320.0, 200.0)?;
        Ok(NoteWindow { host, body: NoteBody { text: text.into(), deletable, confirming: false, suppress: false, first: true } })
    }

    /// Shows the inline question for Delete, its checkbox unchecked.
    pub fn confirm_delete(&mut self) {
        self.body.confirming = true;
        self.body.suppress = false;
        self.host.request_redraw();
    }

    /// Opens without asking for the keyboard (the API shows a note and leaves the terminal's focus).
    pub fn without_focus(mut self) -> NoteWindow {
        self.body.first = false;
        self
    }

    pub fn id(&self) -> WindowId {
        self.host.id()
    }

    pub fn focus(&self) {
        self.host.focus();
    }

    pub fn event(&mut self, event: &WindowEvent) -> bool {
        self.host.event(event)
    }

    /// The note changed elsewhere (the Notes tool edits the same session note): the window
    /// shows it.
    pub fn set_text(&mut self, text: &str) {
        if self.body.text != text {
            self.body.text = text.to_string();
            self.host.request_redraw();
        }
    }

    pub fn redraw(&mut self) -> NoteEvent {
        let mut out = NoteEvent::None;
        let body = &mut self.body;
        self.host.paint(|ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                out = body.paint(ui);
            });
        });
        out
    }
}

impl NoteBody {
    fn paint(&mut self, ui: &mut egui::Ui) -> NoteEvent {
        let mut out = NoteEvent::None;
        let spec = remove_spec();
        if self.deletable {
            ui.horizontal(|ui| {
                if self.confirming {
                    ui.label(&spec.text);
                    if ui.button(&spec.labels[0]).clicked() {
                        out = NoteEvent::Delete { suppress: self.suppress };
                    }
                    if ui.button(&spec.labels[1]).clicked() {
                        self.confirming = false;
                    }
                } else {
                    let r = ui.button("Delete");
                    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, DELETE_ACCESSIBILITY));
                    if r.clicked() {
                        out = NoteEvent::RequestDelete;
                    }
                }
            });
            if self.confirming
                && let Some(label) = crate::warnings::checkbox_label(&spec)
            {
                ui.checkbox(&mut self.suppress, label);
            }
        }
        let r = ui.add_sized(ui.available_size(), egui::TextEdit::multiline(&mut self.text));
        if self.first {
            r.request_focus();
            self.first = false;
        }
        if r.changed() {
            out = NoteEvent::Changed(self.text.clone());
        }
        // Escape ends an annotation's edit; the session note collapses instead. Return, with
        // Shift or not, stays a newline in the field.
        if ui.input(|i| crate::notes::editor_key(i.key_pressed(egui::Key::Escape))) == crate::notes::EditorKey::Collapse {
            out = if self.deletable { NoteEvent::Close } else { NoteEvent::Collapse };
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use crate::warnings::{Kind, checkbox_label};

    /// `noteDidRequestRemoval:` (`TV:7690-7704`).
    #[test]
    fn annotation_removal_follows_iterm2() {
        let s = super::remove_spec();
        assert_eq!((s.heading.as_str(), s.text.as_str()), ("Confirm", "Really remove annotation?"));
        assert_eq!(s.labels, ["OK", "Cancel"]);
        assert_eq!(s.id.as_deref(), Some("NoSyncConfirmRemoveAnnotation"));
        assert_eq!((s.kind, s.cancel), (Kind::Permanent, Some(1)));
        assert_eq!(checkbox_label(&s), Some("Suppress this message permanently"));
    }

    #[test]
    fn shift_return_inserts_newline_and_escape_collapses_or_closes() {
        let ctx = egui::Context::default();
        let mut session = super::NoteBody { text: "a".into(), deletable: false, confirming: false, suppress: false, first: true };
        let run = |body: &mut super::NoteBody, events: Vec<egui::Event>| -> super::NoteEvent {
            let mut ev = super::NoteEvent::None;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(320.0, 200.0))),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                ev = body.paint(ui);
            });
            out.textures_delta.clear();
            ev
        };
        // First pass focuses the multiline TextEdit.
        assert!(matches!(run(&mut session, vec![]), super::NoteEvent::None));
        // Shift+Return inserts a newline into the editor and does not collapse.
        let shift_enter = vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::SHIFT,
        }];
        let ev = run(&mut session, shift_enter);
        assert!(matches!(ev, super::NoteEvent::Changed(ref s) if s == "a\n"));
        assert_eq!(session.text, "a\n");
        // Escape collapses a session note.
        let escape = vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        assert!(matches!(run(&mut session, escape.clone()), super::NoteEvent::Collapse));
        // Escape closes an annotation.
        let mut annotation = super::NoteBody { text: "x".into(), deletable: true, confirming: false, suppress: false, first: true };
        let _ = run(&mut annotation, vec![]);
        assert!(matches!(run(&mut annotation, escape), super::NoteEvent::Close));
    }
}
