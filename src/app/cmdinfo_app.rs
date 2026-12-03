//! Command Info in the app (`TVA:616-645`, `CIV`): opening the window for a prompt's command
//! (Win-click on it) and what its buttons do. The command, the directory, the host and the user
//! are text a program wrote between its own prompt marks (B5): the buttons that type into the
//! pane (write, the snippet that is typed later) go through `cmdinfo::writable`, and the one
//! that opens the Composer through `cmdinfo::composer_text`; copies and the URL are clipboard
//! text only.

use super::*;
use crate::cmdinfo::{self, Info};
use crate::cmdinfo_ui::{Act, CmdInfoEvent, CmdInfoWindow};

/// The banner for a session that cannot take text (`13q`: an ended pane takes no input).
pub(super) const ENDED: &str = "The session has ended.";

/// The banner for a session waiting at a password prompt.
pub(super) const PASSWORD_PROMPT: &str = "Termurion did not write this text: the session is at a password prompt.";

impl App {
    /// Win-click on a prompt's command: the Command Info window at the click (`at`, window
    /// pixels). A mark that is gone shows nothing.
    pub(super) fn show_command_info(&mut self, pane: PaneId, mark: u32, at: (f32, f32), event_loop: &ActiveEventLoop) {
        self.show_command_info_from(pane, mark, at, false, event_loop);
    }

    /// The same, opened from the offscreen command line when `from_offscreen` (it then has the
    /// button that disables the line, `CIV:129-131`).
    pub(super) fn show_command_info_from(&mut self, pane: PaneId, mark: u32, at: (f32, f32), from_offscreen: bool, event_loop: &ActiveEventLoop) {
        self.cmdinfo = None;
        let Some((info, started)) = self.command_info(pane, mark) else { return };
        let dark = self.dark();
        let work = self.monitor_rects().map(|(w, _)| w);
        let Some(g) = self.gpu.as_ref() else { return };
        let origin = g.window.inner_position().unwrap_or_default();
        let at = (f64::from(origin.x) + f64::from(at.0), f64::from(origin.y) + f64::from(at.1));
        match CmdInfoWindow::open(event_loop, &g.shared(), pane, info, started, from_offscreen, at, work, dark) {
            Ok(w) => self.cmdinfo = Some(w),
            Err(e) => self.banners.set("window", format!("Could not open the window: {e}")),
        }
    }

    /// What changes while a command runs: its code, its end, and whether its program still runs
    /// (S5: an ended or restarted session leaves a mark with no code and no end, which is not
    /// running). None when the mark or the pane is gone.
    fn command_state(&self, pane: PaneId, mark: u32) -> Option<(Option<i32>, Option<std::time::SystemTime>, bool)> {
        let p = self.panes.get(&pane)?;
        let screen = p.screen();
        let m = screen.command_record(mark)?;
        let running = p.exited.is_none() && !p.ended && m.code.is_none() && screen.command_is_running(mark);
        Some((m.code, m.end, running))
    }

    /// The window's fields for a command mark and its "Started at" text (`TVA:616-645`).
    pub(super) fn command_info(&self, pane: PaneId, mark: u32) -> Option<(Info, Option<String>)> {
        let p = self.panes.get(&pane)?;
        let (code, end, running) = self.command_state(pane, mark)?;
        let remote = self.remote_text(pane);
        // The pane's own shell, also under a view.
        let (own_host, own_machine) = self.own_shell(pane, |s| (s.host.clone(), s.machine_id.clone()))?;
        let screen = p.screen();
        let m = screen.command_mark(mark)?;
        let (output_bytes, output_lines) = cmdinfo::output_stats(screen.output_text(mark).as_deref());
        let local = !remote && super::statusbar_content::is_this_machine(m.host.as_deref(), own_machine.as_deref().filter(|_| own_host == m.host));
        let info = Info {
            mark,
            command: m.command.clone(),
            directory: m.directory.clone(),
            host: m.host.clone(),
            user: m.user.clone(),
            code,
            start: m.start,
            end,
            output_bytes,
            output_lines,
            running,
            local,
        };
        Some((info, m.start.map(started_text)))
    }

    /// Ticks the open window: closes it with its pane or its mark, follows the command to its
    /// end, and asks for the next frame while it ticks (P15). The time the next one is due.
    pub(super) fn cmdinfo_tick(&mut self) -> Option<Instant> {
        let w = self.cmdinfo.as_ref()?;
        let (pane, mark) = (w.pane, w.mark());
        let Some((code, end, running)) = self.command_state(pane, mark) else {
            self.cmdinfo = None;
            return None;
        };
        let changed = {
            let info = self.cmdinfo.as_ref()?.info();
            (info.code, info.end, info.running) != (code, end, running)
        };
        // The output is read once more when the command has ended; never on every frame.
        let output = (changed && !running).then(|| {
            let text = self.panes.get(&pane).and_then(|p| p.screen().output_text(mark));
            cmdinfo::output_stats(text.as_deref())
        });
        let w = self.cmdinfo.as_mut()?;
        if changed {
            w.refresh(code, end, running, output);
        }
        w.tick(Instant::now())
    }

    /// A window event for Command Info. False for other windows.
    pub(super) fn cmdinfo_event(&mut self, window: winit::window::WindowId, event: &WindowEvent) -> bool {
        let Some(w) = self.cmdinfo.as_mut().filter(|w| w.id() == window) else { return false };
        match w.event(event) {
            CmdInfoEvent::None => {}
            CmdInfoEvent::Close => self.cmdinfo = None,
            CmdInfoEvent::Act(act) => self.cmdinfo_act(act),
        }
        self.redraw();
        true
    }

    /// What a button does.
    fn cmdinfo_act(&mut self, act: Act) {
        let Some(w) = self.cmdinfo.as_ref() else { return };
        let (pane, info) = (w.pane, w.info().clone());
        match act {
            Act::WriteCommand => self.cmdinfo_write(pane, &info.command),
            // A network directory is never written (the one rule): the shell would reach for its host.
            Act::WriteDirectory => match info.directory.as_deref().map(crate::pathnav::checked_directory) {
                Some(Ok(d)) => self.cmdinfo_write(pane, d),
                Some(Err(why)) => self.banners.set("action", why),
                None => {}
            },
            Act::CopyCommand => self.cmdinfo_copy(info.command),
            Act::CopyDirectory => {
                if let Some(d) = info.directory {
                    self.cmdinfo_copy(d);
                }
            }
            Act::CopyUrl => self.cmdinfo_copy(cmdinfo::command_url(&info.command, info.directory.as_deref(), info.host.as_deref(), info.user.as_deref(), info.local)),
            Act::CopyOutput => {
                let text = self.panes.get(&pane).and_then(|p| p.screen().output_text(info.mark)).unwrap_or_default();
                self.cmdinfo_copy(text);
            }
            Act::SelectOutput => {
                if let Some(r) = self.panes.get(&pane).and_then(|p| p.screen().output_range_of(info.mark)) {
                    self.select(pane, r);
                }
            }
            Act::DisableOffscreen => {
                self.cmdinfo = None;
                self.disable_offscreen_command_line(pane);
            }
            Act::AddSnippet => {
                self.cmdinfo_add_snippet(&info.command);
            }
            Act::Composer => {
                // An ended session takes no Composer (13q, S6, P11).
                if self.panes.get(&pane).is_some_and(|p| p.exited.is_some() || p.ended) {
                    return self.banners.set("action", ENDED);
                }
                let shell = self.composer_shell(pane);
                match cmdinfo::composer_text(&info.command, info.directory.as_deref(), shell.as_deref()) {
                    Ok(text) => {
                        self.cmdinfo = None;
                        self.open_composer_with(pane, &text, crate::keyaction::Escaping::None);
                    }
                    Err(why) => self.banners.set("action", why),
                }
            }
        }
    }

    /// The shell that will read the Composer's `cd` line: the one shell integration named, else
    /// the program the local session launched; a remote pane that named none is read as a POSIX
    /// shell (a remote host is mostly one). The name is program text and only picks the `cd`
    /// syntax: the union refusal holds for every shell (`pathnav::quote_for`).
    pub(super) fn composer_shell(&self, pane: PaneId) -> Option<String> {
        let p = self.panes.get(&pane)?;
        let remote = self.remote_text(pane) || !self.own_shell(pane, |s| super::statusbar_content::is_this_machine(s.host.as_deref(), s.machine_id.as_deref())).unwrap_or(true);
        let launch = crate::pathnav::launch_program(&p.command);
        crate::ai_terminal::detected_shell(p.own().shell().shell.as_deref(), launch, !remote).or_else(|| remote.then(|| "sh".to_string()))
    }

    /// Types `text` into the pane through the guard (B5): a control character or a very long
    /// text is refused with a banner, an ended session says so (13q).
    pub(super) fn cmdinfo_write(&mut self, pane: PaneId, text: &str) {
        let text = match cmdinfo::writable(text) {
            Ok(t) => t.to_string(),
            Err(why) => return self.banners.set("action", why),
        };
        let Some(p) = self.panes.get_mut(&pane) else { return };
        if p.exited.is_some() || p.ended {
            return self.banners.set("action", ENDED);
        }
        // A password read is never fed program text.
        if p.at_password_prompt() {
            return self.banners.set("action", PASSWORD_PROMPT);
        }
        p.scroll(Scroll::Bottom);
        // Broadcast input applies, as `commandInfoSend` writes to the session; a broadcast
        // target that is ended or at a password prompt is skipped, as the source pane is.
        let skipped = self.program_write(pane, text.as_bytes(), crate::broadcast::Write::SendText);
        if skipped > 0 {
            self.banners.set("action", format!("Skipped {skipped} broadcast pane(s) that are ended or waiting for a password."));
        }
    }

    pub(super) fn cmdinfo_copy(&mut self, text: String) {
        if let Some(cb) = &mut self.clipboard
            && let Err(e) = cb.set_text(text) {
                self.banners.set("clipboard", format!("Copy failed: {e}"));
            }
    }

    /// "Add Command as Snippet" (`CIV:334-341`): a snippet titled and valued with the command,
    /// no tags, nothing escaped. The snippet is typed later by whoever picks it, so its text
    /// passes the same guard as a write.
    pub(super) fn cmdinfo_add_snippet(&mut self, command: &str) -> bool {
        let command = match cmdinfo::writable(command) {
            Ok(c) => c.to_string(),
            Err(why) => {
                self.banners.set("action", why);
                return false;
            }
        };
        let snippet = crate::snippets::Snippet {
            title: command.clone(),
            value: command,
            guid: uuid::Uuid::new_v4().to_string().to_uppercase(),
            tags: Vec::new(),
            escaping: crate::keyaction::Escaping::None,
            version: crate::snippets::VERSION,
        };
        self.snippets.snippets.push(snippet);
        self.save_snippets();
        if let Some(w) = self.cmdinfo.as_mut() {
            w.toast_snippet_added();
        }
        true
    }
}

/// "Started at <time> on <date>" for a command's start (`CIV:266-283`): the Windows user's
/// time format with seconds, the date as `MMM d, yyyy` with English month names (Decision).
fn started_text(start: std::time::SystemTime) -> String {
    let secs = start.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let parts = crate::stamps::local(secs);
    cmdinfo::started_text(&crate::stamps::long_time(&parts), &crate::stamps::month_day_year(&parts))
}

#[cfg(test)]
mod tests {
    const SRC: &str = include_str!("cmdinfo_app.rs");
    const SEMANTIC: &str = include_str!("semantic_ui.rs");

    fn code() -> &'static str {
        &SRC[..SRC.find("#[cfg(test)]").unwrap()]
    }

    /// B5: program text reaches the terminal, the snippets and the Composer only through the guard.
    #[test]
    fn text_reaches_the_terminal_only_through_the_guard() {
        let code = code();
        assert_eq!(code.matches("program_write(").count(), 1, "one write, in cmdinfo_write");
        assert!(!code.contains(".input("));
        let write = &code[code.find("fn cmdinfo_write").unwrap()..];
        let (guard, ended, send) = (write.find("cmdinfo::writable").unwrap(), write.find("ENDED").unwrap(), write.find("program_write(").unwrap());
        assert!(guard < ended && ended < send, "refuse the text, then an ended session, then write");
        assert!(code.find("composer_text(").unwrap() < code.find("open_composer_with(").unwrap());
        let snippet = &code[code.find("fn cmdinfo_add_snippet").unwrap()..];
        assert!(snippet.find("cmdinfo::writable").unwrap() < snippet.find("snippets.snippets.push").unwrap());
    }

    /// Fix round 2: Write directory refuses a network directory before it writes; a quoted launch
    /// path is parsed whole.
    #[test]
    fn write_directory_refuses_a_network_path_and_launch_paths_are_parsed() {
        let arm = &code()[code().find("Act::WriteDirectory =>").unwrap()..];
        assert!(arm.find("checked_directory").unwrap() < arm.find("cmdinfo_write(").unwrap());
        assert!(code().contains("pathnav::launch_program(&p.command)"));
    }

    /// Review fix 2: program text is never typed into a password read.
    #[test]
    fn a_write_refuses_a_password_prompt() {
        let write = &code()[code().find("fn cmdinfo_write").unwrap()..];
        let (guard, send) = (write.find("at_password_prompt()").expect("asks the pane"), write.find("program_write(").unwrap());
        assert!(guard < send && write.contains("PASSWORD_PROMPT"));
    }

    /// Review fix 3: the Composer button in an ended pane says so and opens nothing (S6, P11).
    #[test]
    fn the_composer_button_refuses_an_ended_pane() {
        let arm = &code()[code().find("Act::Composer =>").unwrap()..];
        let (ended, open) = (arm.find("ENDED").expect("says the session has ended"), arm.find("open_composer_with(").unwrap());
        assert!(ended < open);
        assert!(arm.find(".exited.is_some() || ").is_some_and(|i| i < open));
    }

    /// B5: Command Info opens in a pane whose text a remote host wrote; nothing else does.
    #[test]
    fn command_info_is_answered_before_the_remote_route() {
        let body = &SEMANTIC[SEMANTIC.find("fn open_target").unwrap()..];
        assert!(body.find("Target::CommandInfo").unwrap() < body.find("click_route(").unwrap());
        assert!(body.find("show_command_info(").unwrap() < body.find("click_route(").unwrap());
    }

    /// P15: the window asks for frames only while it ticks; the tick reads no buffer rows.
    #[test]
    fn the_tick_scans_no_rows() {
        let tick = &code()[code().find("fn cmdinfo_tick").unwrap()..code().find("fn cmdinfo_event").unwrap()];
        assert!(!tick.contains("command_mark("), "command_mark scans the buffer for its row");
        assert!(tick.contains("command_state("));
    }
}
