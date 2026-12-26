//! Per-OS code lives here. App modules call through this layer and never carry a cfg of their own.

use std::fmt;

#[cfg(windows)]
pub mod windows;
#[cfg(unix)]
pub mod unix;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;

pub mod a11y;
pub mod app_events;
pub mod approval_key;
pub mod browser;
pub mod browsers;
pub mod caption;
pub mod chrome;
pub mod clipboard;

/// An AppImage run installs its desktop entry and icon (Linux, `linux::app_entry`); nothing elsewhere.
#[cfg(target_os = "linux")]
pub use linux::app_entry::install_at_startup as install_app_entry;
/// An AppImage run installs its desktop entry and icon (Linux); nothing elsewhere.
#[cfg(not(target_os = "linux"))]
pub fn install_app_entry() {}
/// The AppImage file this run came from (Linux AppImage only).
#[cfg(target_os = "linux")]
pub use linux::app_entry::app_image_path;
/// The AppImage file this run came from: none off Linux.
#[cfg(not(target_os = "linux"))]
pub fn app_image_path() -> Option<std::path::PathBuf> {
    None
}
pub mod clock;
pub mod cmd_help;
pub mod coproc;
pub mod credentials;
pub mod dialog;
pub mod desktops;
pub mod display;
pub mod files;
pub mod handoff;
pub mod hotkey;
pub mod drag;
pub mod http;
pub mod imgls;
pub mod ipc;
pub mod iterm2_prefs;
pub mod log_store;
pub mod input;
pub mod key_record;
pub mod keys;
pub mod mac_input;
pub mod locale;
pub mod mdns;
pub mod user_auth;
pub mod screen_lock;
pub mod secure_input;
pub mod watch;
pub mod metrics;
pub mod gitrun;
pub mod logout;
pub mod net;
pub mod paths;
pub mod notify;
pub mod print;
pub mod privacy;
pub mod provision;
pub mod proc;
pub mod proc_table;
pub mod pty;
pub mod quarantine;
pub mod quit_signal;
pub mod registry;
pub mod shell_extras;
pub mod shell_path;
pub mod sizing;
pub mod shell_open;
pub mod shellfs;
pub mod ssh_secret;
pub mod sysinfo;
pub mod tcp_owner;
pub mod tray;
pub mod trust;
pub mod util_console;
pub mod utilities;
pub mod update_fetch;
pub mod window;
pub mod window_place;
pub mod window_style;

/// Name of the OS this build runs on, for messages.
#[cfg(windows)]
pub const OS_NAME: &str = "Windows";
#[cfg(target_os = "macos")]
pub const OS_NAME: &str = "macOS";
#[cfg(all(unix, not(target_os = "macos")))]
pub const OS_NAME: &str = "Linux";

/// True on Windows; for the odd value that only differs by OS (a test's expectation, a backend list).
pub const IS_WINDOWS: bool = cfg!(windows);

/// Executable filename suffix for the target OS (`".exe"` on Windows, `""` on Unix).
pub const EXE_SUFFIX: &str = std::env::consts::EXE_SUFFIX;

/// Picks the Windows or Unix executable filename at compile time.
pub const fn exe_name(windows: &'static str, unix: &'static str) -> &'static str {
    if IS_WINDOWS { windows } else { unix }
}

/// A test's value that differs by OS: the Windows string byte for byte, or the Unix one.
#[cfg(test)]
pub fn by_os<'a>(windows: &'a str, unix: &'a str) -> &'a str {
    if IS_WINDOWS { windows } else { unix }
}

/// A path a test writes the Windows way, spelled as this OS spells it: unchanged on Windows; on Unix
/// `C:\a\b` becomes `/c/a/b` and other backslashes become slashes. For the assertions of a
/// cross-platform function that a Windows path would otherwise make fail. The app's own folder
/// segment (`\Termurion\`) is spelled as this OS names it (`paths::APP_FOLDER`). The text is leaked (a few
/// bytes per call, test builds only) so it can go wherever a `&str` or `Path` can.
#[cfg(test)]
pub fn w(win: &str) -> &'static str {
    if IS_WINDOWS {
        return Box::leak(win.to_string().into_boxed_str());
    }
    let b = win.as_bytes();
    let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
    let mut out = String::new();
    if drive {
        out.push('/');
        out.push(b[0].to_ascii_lowercase() as char);
    }
    let rest = win[if drive { 2 } else { 0 }..].replace("\\Termurion\\", &format!("\\{}\\", paths::APP_FOLDER));
    out.push_str(&rest.replace('\\', "/"));
    Box::leak(out.into_boxed_str())
}

/// The first line of a test of Windows-only behavior (drive letters, UNC, PATHEXT, the registry):
/// true on Windows; elsewhere it says why the test does not apply and returns false, so the test
/// returns early and the run shows the skip. The scan in `test_tmp` accepts a drive-letter path or
/// `pwsh.exe` only after this gate, inside an `if IS_WINDOWS` block or as a `by_os` / `w` argument.
#[cfg(test)]
pub fn windows_only(what: &str) -> bool {
    if !IS_WINDOWS {
        eprintln!("skipped on this OS: {what} is Windows behavior");
    }
    IS_WINDOWS
}

/// The first line of a test that needs a program the host may not have (PowerShell on a Mac that
/// never installed it): true when `program` starts, else it says so and returns false, so the
/// run shows the skip instead of a pass. Always true on Windows, where a missing one must fail.
#[cfg(test)]
pub fn program_available(program: &str) -> bool {
    // PowerShell 5.1 ships with Windows: there a missing one is a failure, not a skip.
    if IS_WINDOWS {
        return true;
    }
    let ok = std::process::Command::new(program).args(["-NoProfile", "-NoLogo", "-Command", "exit 0"]).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok();
    if !ok {
        eprintln!("skipped: {program} is not installed on this host");
    }
    ok
}

/// A Windows words and the Mac words that replace them, longest first. Only phrases that cannot be
/// read another way: "Windows" alone is also the app's windows, so it is never replaced by itself.
const MAC_WORDS: &[(&str, &str)] = &[
    ("Windows Credential Manager", "macOS Keychain"),
    ("Credential Manager", "Keychain"),
    ("Windows Hello (or your Windows password)", "Touch ID (or your password)"),
    ("Windows Settings", "System Settings"),
    ("Windows shutting down, restarting, or signing out", "macOS shutting down, restarting, or signing out"),
    ("Windows' own shortcuts", "the system's own shortcuts"),
    ("; Windows keeps three-finger gestures for itself", ""),
    ("Win (Command) key", "command (\u{2318}) key"),
    ("Alt (Option) key", "option (\u{2325}) key"),
    ("Left Win key", "Left command (\u{2318}) key"),
    ("Right Win key", "Right command (\u{2318}) key"),
    ("left Win key", "left command (\u{2318}) key"),
    ("right Win key", "right command (\u{2318}) key"),
    ("Left Ctrl key", "Left control (\u{2303}) key"),
    ("Right Ctrl key", "Right control (\u{2303}) key"),
    ("left Ctrl key", "left control (\u{2303}) key"),
    ("right Ctrl key", "right control (\u{2303}) key"),
    ("Left Alt key", "Left option (\u{2325}) key"),
    ("Right Alt key", "Right option (\u{2325}) key"),
    ("left Alt key", "left option (\u{2325}) key"),
    ("right Alt key", "right option (\u{2325}) key"),
    ("Alt key", "Option key"),
    ("Ctrl key", "Control key"),
    ("Left Win", "Left Command"),
    ("Right Win", "Right Command"),
    ("Left Alt", "Left Option"),
    ("Right Alt", "Right Option"),
    ("Shortcut key+Alt+Number", "Option+Command+Number"),
    ("Shortcut key+Number", "Command+Number"),
    ("Alt+Number", "Option+Number"),
    ("Ctrl+Number", "Control+Number"),
    ("Ctrl+Win+letter", "Control+Command+letter"),
    ("(Alt: in a new window)", "(Option: in a new window)"),
    ("Ctrl-Click", "Control-Click"),
    ("non-Win click", "non-Command click"),
    ("Win-click", "Command-click"),
    ("Hold Win to", "Hold Command to"),
    ("Win+Q", "\u{2318}Q"),
    ("Win+C", "\u{2318}C"),
    ("Win+1", "\u{2318}1"),
    ("Exclude from taskbar and Alt+Tab switcher", "Exclude from Dock and \u{2318}-Tab Application Switcher"),
    ("Exclude From Taskbar and Alt+Tab Switcher", "Exclude From Dock and \u{2318}-Tab Application Switcher"),
    ("Taskbar and Alt+Tab Switcher", "Dock and \u{2318}-Tab Application Switcher"),
    ("taskbar and Alt+Tab switcher", "Dock and \u{2318}-Tab application switcher"),
    ("Flash the taskbar button", "Bounce the Dock icon"),
    ("taskbar button\u{2019}s badge", "Dock icon\u{2019}s badge"),
    ("taskbar button\u{2019}s Jump List", "Dock icon\u{2019}s menu"),
    ("taskbar button", "Dock icon"),
    ("taskbar icon", "Dock icon"),
    ("Alt+Tab", "\u{2318}-Tab"),
    ("Taskbar", "Dock"),
    ("taskbar", "Dock"),
    ("Explorer", "Finder"),
];

/// Windows words and the Linux ones, longest first: the credential store, and the Win key, which
/// Linux calls Super.
const LINUX_WORDS: &[(&str, &str)] = &[
    ("Windows keeps the Win key", "The desktop keeps the Super key"),
    ("Left Win key", "Left Super key"),
    ("Right Win key", "Right Super key"),
    ("left Win key", "left Super key"),
    ("right Win key", "right Super key"),
    ("Left Win", "Left Super"),
    ("Right Win", "Right Super"),
    ("the Windows Credential Manager", "the Secret Service"),
    ("Windows Credential Manager", "the Secret Service"),
    ("the Credential Manager", "the Secret Service"),
    ("Credential Manager", "the Secret Service"),
];

/// A text written in Windows words, in the words of this OS: on macOS the Finder, the Keychain, the
/// Dock and the Mac's key names, on Linux the Secret Service; Windows gets it back unchanged.
pub fn native_words(text: &str) -> std::borrow::Cow<'_, str> {
    if cfg!(target_os = "macos") {
        std::borrow::Cow::Owned(mac_words(text))
    } else if cfg!(target_os = "linux") {
        std::borrow::Cow::Owned(linux_words(text))
    } else {
        std::borrow::Cow::Borrowed(text)
    }
}

/// `native_words` for Linux, whatever OS this is (so the table is tested everywhere).
pub fn linux_words(text: &str) -> String {
    let mut s = text.to_string();
    for (from, to) in LINUX_WORDS {
        if s.contains(from) {
            s = s.replace(from, to);
        }
    }
    s
}

/// `native_words` for macOS, whatever OS this is (so the table is tested everywhere).
pub fn mac_words(text: &str) -> String {
    let mut s = text.to_string();
    for (from, to) in MAC_WORDS {
        if s.contains(from) {
            s = s.replace(from, to);
        }
    }
    s
}

/// A test's shortcut text: the Windows and Linux form (Ctrl+Shift+1), or the Mac glyph form on
/// macOS, where Cmd is a key and the labels use the Mac's glyphs.
#[cfg(test)]
pub fn by_cmd<'a>(other: &'a str, mac: &'a str) -> &'a str {
    if keys::CMD_IS_A_KEY { mac } else { other }
}

/// A feature that has no implementation on this OS yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported {
    pub feature: &'static str,
    /// The feature is a plural noun ("Notifications are"), so the verb agrees.
    pub plural: bool,
}

impl Unsupported {
    /// "is" or "are", agreeing with the feature.
    pub fn verb(&self) -> &'static str {
        if self.plural { "are" } else { "is" }
    }
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {} not available on {} yet", self.feature, self.verb(), OS_NAME)
    }
}

impl std::error::Error for Unsupported {}

impl From<Unsupported> for String {
    fn from(u: Unsupported) -> String {
        u.to_string()
    }
}

/// Shorthand for a stub's return value (a singular feature).
pub fn unsupported<T>(feature: &'static str) -> Result<T, Unsupported> {
    Err(Unsupported { feature, plural: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_names_feature_and_os() {
        assert_eq!(
            Unsupported { feature: "Notifications", plural: true }.to_string(),
            format!("Notifications are not available on {} yet", OS_NAME)
        );
        assert_eq!(Unsupported { feature: "Printing", plural: false }.to_string(), format!("Printing is not available on {} yet", OS_NAME));
        assert_eq!(
            Unsupported { feature: "The command line utilities", plural: true }.to_string(),
            format!("The command line utilities are not available on {} yet", OS_NAME)
        );
    }

    /// Every feature named in the source reads with its own verb (no guess from a final "s").
    #[test]
    fn every_unsupported_text_has_its_own_verb() {
        let want = [
            "Bell sound is", "Browser is", "Double-tap hotkeys are", "Dragging out of the window is", "Dropping files into a program is", "Services are", "Trackpad gestures are", "Checking for updates is", "Copy with styles as RTF is", "Disable App Nap is", "Open With is",
            "Finding the process on a connection is", "Keeping a question over its window is",
            "Finding the process on a port is",
            "Notifications are", "Passing a key to a web page is", "Password manager is", "Printing is",
            "Running a command line is", "The automation API is", "Transparency is", "Transparency on this display is", "Window blur is", "The color dialog is",
            "The command line utilities are", "The hotkey window on Wayland is", "The hotkey window without X11 is", "The registry is", "Window blur on this compositor is", "X is",
        ];
        fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(std::fs::read_to_string(&p).unwrap());
                }
            }
        }
        let mut sources = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut sources);
        let mut found = std::collections::BTreeSet::new();
        for src in &sources {
            for part in src.split("Unsupported { feature: \"").skip(1) {
                let Some((feature, rest)) = part.split_once('"') else { continue };
                let Some(plural) = rest.strip_prefix(", plural: ").and_then(|r| r.split(' ').next()) else { continue };
                let u = Unsupported { feature: Box::leak(feature.to_string().into_boxed_str()), plural: plural == "true" };
                found.insert(u.to_string().replace(&format!(" not available on {OS_NAME} yet"), ""));
            }
        }
        assert_eq!(found, want.iter().map(|s| s.to_string()).collect(), "an Unsupported text changed; check its verb");
        // Singular feature ending in "s" that the old guess got wrong, word for word.
        assert_eq!(Unsupported { feature: "Checking for updates", plural: false }.to_string(), format!("Checking for updates is not available on {OS_NAME} yet"));
    }

    #[test]
    fn unsupported_into_string() {
        let s = String::from(Unsupported { feature: "X", plural: false });
        assert!(s.contains("X is not available"));
    }
}

#[cfg(test)]
mod native_words_tests {
    use super::*;

    #[test]
    fn mac_words_name_the_mac_things() {
        assert_eq!(mac_words("Reveal in Explorer"), "Reveal in Finder");
        assert_eq!(mac_words("Keys are stored securely in the Windows Credential Manager."), "Keys are stored securely in the macOS Keychain.");
        assert_eq!(mac_words("Left Win key:"), "Left command (\u{2318}) key:");
        assert_eq!(mac_words("Remap right Alt key to:"), "Remap right option (\u{2325}) key to:");
        assert_eq!(mac_words("Right Win"), "Right Command");
        assert_eq!(mac_words("Exclude From Taskbar and Alt+Tab Switcher"), "Exclude From Dock and \u{2318}-Tab Application Switcher");
        assert_eq!(mac_words("Flash the taskbar button when the bell rings"), "Bounce the Dock icon when the bell rings");
        // Windows alone is the app's windows: never replaced.
        assert_eq!(mac_words("Windows have square corners."), "Windows have square corners.");
        assert_eq!(mac_words("Restore windows to same desktops"), "Restore windows to same desktops");
    }

    #[test]
    fn linux_names_the_secret_service() {
        assert_eq!(linux_words("Keys are stored securely in the Windows Credential Manager."), "Keys are stored securely in the Secret Service.");
        assert_eq!(linux_words("it stores them in Windows Credential Manager, but"), "it stores them in the Secret Service, but");
        assert_eq!(linux_words("removed manually from Credential Manager if"), "removed manually from the Secret Service if");
        assert_eq!(linux_words("Windows Credential Manager"), "the Secret Service");
        // The Win key is the Super key on Linux.
        assert_eq!(linux_words("Left Win key:"), "Left Super key:");
        assert_eq!(linux_words("Right Win"), "Right Super");
        assert_eq!(linux_words("Remap right Win key to:"), "Remap right Super key to:");
        // The Super key is the desktop's on Linux, as the Win key is Windows'.
        assert_eq!(linux_words("Bindings. Windows keeps the Win key, so no shortcut uses it. Ctrl+Alt"), "Bindings. The desktop keeps the Super key, so no shortcut uses it. Ctrl+Alt");
        assert_eq!(linux_words("Windows keeps the Win key for itself, so a shortcut cannot use it."), "The desktop keeps the Super key for itself, so a shortcut cannot use it.");
        // Windows alone is the app's windows, and the Mac words stay out of it.
        assert_eq!(linux_words("Windows have square corners. Reveal in Explorer"), "Windows have square corners. Reveal in Explorer");
        if cfg!(all(unix, not(target_os = "macos"))) {
            assert_eq!(native_words("the Windows Credential Manager"), "the Secret Service");
        }
    }

    #[test]
    fn native_words_leave_windows_and_linux_alone() {
        let text = "Reveal in Explorer, Left Win key, the taskbar";
        if cfg!(target_os = "macos") {
            assert_ne!(native_words(text), text);
        } else if cfg!(target_os = "linux") {
            // Only the Win key gets its Linux name.
            assert_eq!(native_words(text), "Reveal in Explorer, Left Super key, the taskbar");
        } else {
            assert_eq!(native_words(text), text);
        }
    }
}
