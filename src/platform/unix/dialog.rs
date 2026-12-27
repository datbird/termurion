//! Message boxes on Unix: `rfd::MessageDialog`. A native handle cannot be an owner here, so every
//! box is its own. Without zenity on Linux nothing can be drawn: the text goes to stderr instead.

use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};

use super::super::Unsupported;
use super::super::dialog::{Answer, Buttons, Kind, buttons};
use crate::palette::Rgb;
#[cfg(not(target_os = "macos"))]
use crate::palette::rgb;

/// Whether a program can draw a box. macOS has its own; on Linux rfd shells out to zenity and,
/// when that fails, quietly answers Cancel, so look for it once and say so when it is missing.
fn available() -> bool {
    static FOUND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        if cfg!(target_os = "macos") {
            return true;
        }
        let found = std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| crate::localfs::judge(d.join("zenity")).is_some_and(|p| crate::localfs::is_file(&p))));
        if !found {
            eprintln!("Termurion: message boxes are not available on Linux yet (install zenity); their text goes to stderr.");
            crate::dlog!("Message boxes are not available on Linux yet: install zenity");
        }
        found
    })
}

/// Draws the box and waits for the person.
fn show(title: &str, body: &str, kind: Kind) -> Answer {
    let level = match kind {
        Kind::Info | Kind::AskYesNo | Kind::AskOkCancel => MessageLevel::Info,
        Kind::Warning | Kind::ConfirmOkCancel | Kind::ConfirmClose | Kind::ConfirmOkCancelOnTop => MessageLevel::Warning,
        Kind::Error => MessageLevel::Error,
    };
    let row = match buttons(kind) {
        Buttons::Ok => MessageButtons::Ok,
        Buttons::OkCancel => MessageButtons::OkCancel,
        Buttons::YesNo => MessageButtons::YesNo,
    };
    let result = MessageDialog::new().set_title(title).set_description(body).set_level(level).set_buttons(row).show();
    match result {
        MessageDialogResult::Ok => Answer::Ok,
        MessageDialogResult::Yes => Answer::Yes,
        MessageDialogResult::No => Answer::No,
        _ => Answer::Cancel,
    }
}

/// What a question answers when no box can be drawn. A close or quit question says OK so the
/// window can still be closed; the others (an erase, a force detach) take the answer that changes
/// nothing.
fn safe_answer(kind: Kind) -> Answer {
    match kind {
        Kind::ConfirmClose | Kind::ConfirmOkCancelOnTop => Answer::Ok,
        Kind::AskYesNo => Answer::No,
        Kind::AskOkCancel | Kind::ConfirmOkCancel => Answer::Cancel,
        Kind::Info | Kind::Warning | Kind::Error => Answer::Ok,
    }
}

/// The text always goes to stderr and the debug log, drawn or not. An OK-only box is drawn on its
/// own thread so the window keeps running; a question is asked in place because the caller needs
/// the answer, and an Error box too because it is a fatal start message and the process ends right
/// after. With no dialog program a question takes its safe answer.
pub fn message(_owner: Option<isize>, title: &str, body: &str, kind: Kind) -> Answer {
    // Windows words in the text (Explorer, the taskbar) read as the Mac's on macOS.
    let (title, body) = (crate::platform::native_words(title), crate::platform::native_words(body));
    let (title, body) = (title.as_ref(), body.as_ref());
    eprintln!("{title}: {body}");
    crate::dlog!("A message box was asked for; the words went to stderr");
    if !available() {
        if buttons(kind) != Buttons::Ok {
            crate::dlog!("No message box program, so a question took its safe answer");
        }
        return safe_answer(kind);
    }
    if buttons(kind) == Buttons::Ok && kind != Kind::Error {
        let (title, body) = (title.to_string(), body.to_string());
        std::thread::spawn(move || {
            show(&title, &body, kind);
        });
        return Answer::Ok;
    }
    show(title, body, kind)
}

/// There is no disclosure dialog on Unix; the caller asks with a plain box.
pub fn confirm_with_disclosure(_owner: Option<isize>, _topmost: bool, _title: &str, _text: &str, _prompt: &str, _detail: &str) -> Option<bool> {
    None
}

/// The system color picker: zenity's on Linux, `NSColorPanel` on macOS. Neither takes Windows'
/// custom swatches.
pub fn choose_color(_hwnd: isize, initial: Option<Rgb>, _swatches: &[Rgb]) -> Result<Option<Rgb>, Unsupported> {
    #[cfg(target_os = "macos")]
    return Ok(super::super::macos::color_panel::choose(initial));
    #[cfg(not(target_os = "macos"))]
    choose_color_in(initial, &std::env::var_os("PATH").unwrap_or_default())
}

#[cfg(not(target_os = "macos"))]
fn no_color_dialog() -> Unsupported {
    Unsupported { feature: "The color dialog", plural: false }
}

/// `zenity --color-selection` from `path`. Ok(None) on Cancel.
#[cfg(not(target_os = "macos"))]
fn choose_color_in(initial: Option<Rgb>, path: &std::ffi::OsStr) -> Result<Option<Rgb>, Unsupported> {
    use std::process::{Command, Stdio};
    let zenity = super::proc::resolve_in("zenity", path, &[]).map_err(|_| {
        crate::dlog!("The color dialog needs zenity: install it");
        no_color_dialog()
    })?;
    let mut cmd = Command::new(zenity);
    cmd.arg("--color-selection");
    if let Some(Rgb { r, g, b }) = initial {
        cmd.arg(format!("--color=#{r:02x}{g:02x}{b:02x}"));
    }
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let out = super::pty::spawn_gated(|| cmd.spawn()).and_then(|c| c.wait_with_output()).map_err(|_| no_color_dialog())?;
    match out.status.code() {
        Some(0) => Ok(parse_color(&String::from_utf8_lossy(&out.stdout))),
        // 1 is Cancel or a closed window.
        Some(1) => Ok(None),
        _ => Err(no_color_dialog()),
    }
}

/// zenity prints `rgb(r,g,b)`, `rgba(r,g,b,a)`, `#rrggbb` or (older) `#rrrrggggbbbb`.
#[cfg(not(target_os = "macos"))]
fn parse_color(text: &str) -> Option<Rgb> {
    let t = text.trim();
    if let Some(hex) = t.strip_prefix('#') {
        if !matches!(hex.len(), 6 | 12) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let each = hex.len() / 3;
        let at = |i: usize| u8::from_str_radix(&hex[i * each..i * each + 2], 16).ok();
        return Some(rgb(at(0)?, at(1)?, at(2)?));
    }
    let body = t.strip_prefix("rgba(").or_else(|| t.strip_prefix("rgb("))?.strip_suffix(')')?;
    let mut parts = body.split(',').map(|p| p.trim().parse::<u8>().ok());
    Some(rgb(parts.next()??, parts.next()??, parts.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn choose_color_runs_zenity_with_initial() {
        use crate::palette::rgb;
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_tmp::TempDir::new("e7p");
        let zenity = dir.path().join("zenity");
        let log = dir.path().join("args");
        let write = |body: &str| {
            std::fs::write(&zenity, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n{body}\n", log.display())).unwrap();
            std::fs::set_permissions(&zenity, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let path = dir.path().as_os_str();
        write("echo 'rgb(1,2,3)'");
        assert_eq!(choose_color_in(Some(rgb(0xfb, 0x6b, 0x62)), path), Ok(Some(rgb(1, 2, 3))));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "--color-selection\n--color=#fb6b62\n");
        write("echo '#abcd12345678'");
        assert_eq!(choose_color_in(None, path), Ok(Some(rgb(0xab, 0x12, 0x56))));
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "--color-selection\n");
        write("exit 1");
        assert_eq!(choose_color_in(None, path), Ok(None), "Cancel");
        let none = crate::test_tmp::TempDir::new("e7n");
        assert!(choose_color_in(None, none.path().as_os_str()).is_err(), "no zenity");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn zenity_colors_parse() {
        use crate::palette::rgb;
        assert_eq!(parse_color("rgba(10, 20, 30, 0.5)\n"), Some(rgb(10, 20, 30)));
        assert_eq!(parse_color("#010203"), Some(rgb(1, 2, 3)));
        assert_eq!(parse_color("rgb(1,2)"), None);
        assert_eq!(parse_color("#12"), None);
        assert_eq!(parse_color(""), None);
    }

    #[test]
    fn a_question_with_no_box_never_traps_a_close() {
        assert_eq!(safe_answer(Kind::ConfirmClose), Answer::Ok);
        assert_eq!(safe_answer(Kind::ConfirmOkCancelOnTop), Answer::Ok);
        assert_eq!(safe_answer(Kind::AskYesNo), Answer::No);
        assert_eq!(safe_answer(Kind::AskOkCancel), Answer::Cancel);
    }

    #[test]
    fn a_destructive_question_with_no_box_changes_nothing() {
        assert_eq!(safe_answer(Kind::ConfirmOkCancel), Answer::Cancel);
    }
}
