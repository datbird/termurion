//! Loading PowerShell shell integration automatically (iTerm2's `ShellIntegrationInjection`,
//! `SII:81-129`, `SII:238-243`). Termurion's shells with an integration script are PowerShell
//! (`powershell`, `pwsh`): the injection appends `-NoExit -Command` with an
//! `Invoke-Expression` of the script's text, which runs after the user's `$PROFILE` (so the
//! script's guard and its capture of `prompt` work) and is not a script file, so the
//! execution policy never applies and is never changed. A command line Termurion cannot extend
//! safely is left alone (iTerm2 leaves a shell it cannot inject alone).

use std::path::{Path, PathBuf};

/// Where Termurion keeps local Unix shell integration scripts (`<config_base>/Termurion/shell_integration`
/// or `termurion/shell_integration`).
pub fn unix_script_dir(config_base: &Path) -> PathBuf {
    config_base.join(crate::platform::paths::APP_FOLDER).join("shell_integration")
}

/// Writes the bundled Unix shell integration files into the `localfs`-judged directory `dir`,
/// creating missing subdirectories (`fish/vendor_conf.d`) and refreshing any file whose bytes differ.
pub fn write_unix_scripts(dir: &crate::localfs::LocalPath) -> std::io::Result<()> {
    if !crate::localfs::is_dir(dir) {
        crate::localfs::create_dir_all(dir)?;
    }
    for f in &crate::ssh_inject::FILES {
        let target_dir = if f.subdir.is_empty() {
            dir.clone()
        } else {
            let mut cur = dir.clone();
            for comp in f.subdir.split('/').filter(|c| !c.is_empty()) {
                cur = cur.child(comp).ok_or_else(crate::localfs::refused)?;
                if !crate::localfs::is_dir(&cur) {
                    crate::localfs::create_dir_all(&cur)?;
                }
            }
            cur
        };
        let file = target_dir.child(f.name).ok_or_else(crate::localfs::refused)?;
        if crate::localfs::read(&file).ok().as_deref() != Some(f.bytes) {
            crate::localfs::write(&file, f.bytes)?;
        }
    }
    Ok(())
}

/// Whether `cmdline` starts a local Unix shell that supports automatic injection (`nu`, `zsh`,
/// `fish`, `xonsh`, or injectable `bash`; on macOS `/bin/bash` is un-injectable bash 3.2.57).
pub fn unix_shell_supported(cmdline: &str, allow_system_bash: bool) -> bool {
    let Ok(words) = crate::posix_words::split(cmdline) else { return false };
    let Some(shell) = words.first() else { return false };
    let lowered = crate::ssh_inject::last_component(shell).to_lowercase();
    let name = lowered.strip_prefix('-').unwrap_or(&lowered);
    match name {
        "nu" | "zsh" | "fish" | "xonsh" => true,
        "bash" => allow_system_bash || shell != "/bin/bash",
        _ => false,
    }
}

fn quote_posix(word: &str) -> String {
    if word.is_empty() {
        return "''".to_string();
    }
    if word.bytes().all(|b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-')) {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// Computes environment delta (`NAME=VALUE` and `-NAME` removals) and an optional rewritten
/// command line for local Unix shell auto-injection (`nu` via `NU_VENDOR_AUTOLOAD_DIR`, plus
/// `zsh`/`bash`/`fish`/`xonsh`). Returns `None` when the shell is unsupported or non-interactive.
pub fn unix_inject(cmdline: &str, dir: &str, home: &str, env: &[(String, String)], allow_system_bash: bool) -> Option<(Vec<String>, Option<String>)> {
    if !unix_shell_supported(cmdline, allow_system_bash) {
        return None;
    }
    let words = crate::posix_words::split(cmdline).ok()?;
    let (shell, argv) = (words.first()?, &words[1..]);
    let (new_env, new_argv) = crate::ssh_inject::modify_remote(dir, home, env, shell, argv);
    if new_env == env && new_argv == argv {
        return None;
    }
    let mut delta = Vec::new();
    for (k, _) in env {
        if !new_env.iter().any(|(nk, _)| nk == k) {
            delta.push(format!("-{k}"));
        }
    }
    for (k, v) in &new_env {
        if env.iter().find(|(ek, _)| ek == k).is_none_or(|(_, ev)| ev != v) {
            delta.push(format!("{k}={v}"));
        }
    }
    let rewritten = (new_argv != argv).then(|| {
        std::iter::once(shell.as_str())
            .chain(new_argv.iter().map(String::as_str))
            .map(quote_posix)
            .collect::<Vec<_>>()
            .join(" ")
    });
    Some((delta, rewritten))
}

/// Builds the effective environment pairs (inherited process environment plus session overrides)
/// so local Unix injection preserves existing `ZDOTDIR`, `XONSHRC`, `ENV`, or `HISTFILE`.
pub fn inherited_and_session_env(session_env: &[String]) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = std::env::vars().collect();
    for entry in session_env {
        if let Some(gone) = entry.strip_prefix('-').filter(|n| !n.is_empty() && !n.contains('=')) {
            pairs.retain(|(k, _)| k != gone);
        } else if let Some((k, v)) = entry.split_once('=') {
            match pairs.iter_mut().find(|(ek, _)| ek == k) {
                Some(pair) => pair.1 = v.to_string(),
                None => pairs.push((k.to_string(), v.to_string())),
            }
        }
    }
    pairs
}

/// Applies `delta` (`NAME=VALUE` or `-NAME`) onto the session's `env` entry list.
pub fn apply_env_delta(session_env: &mut Vec<String>, delta: &[String]) {
    for entry in delta {
        if let Some(gone) = entry.strip_prefix('-').filter(|n| !n.is_empty() && !n.contains('=')) {
            session_env.retain(|e| e.split_once('=').is_none_or(|(k, _)| k != gone) && e != entry);
            session_env.push(entry.clone());
        } else if let Some((k, _)) = entry.split_once('=') {
            session_env.retain(|e| e.split_once('=').is_none_or(|(ek, _)| ek != k) && e.strip_prefix('-') != Some(k));
            session_env.push(entry.clone());
        }
    }
}

/// A shell the injection supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shell {
    PowerShell,
    Pwsh,
}

/// The command line's tokens split at spaces outside double quotes, quotes removed (the
/// Windows command line rule; a backslash before a quote is refused by `balanced`).
fn tokens(cmdline: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut open = false;
    let mut any = false;
    for c in cmdline.chars() {
        match c {
            '"' => {
                open = !open;
                any = true;
            }
            c if c.is_whitespace() && !open => {
                if any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        out.push(cur);
    }
    out
}

/// Whether the quotes close and none is escaped: an odd count leaves an argument open, and a
/// `\"` would swallow the `-Command` appended after it (B6).
fn balanced(cmdline: &str) -> bool {
    cmdline.matches('"').count().is_multiple_of(2) && !cmdline.contains("\\\"")
}

/// The shell a command line starts: its first token, quotes stripped, the file name
/// lowercased without ".exe" (`supportedShellName`, `SII:238-243`).
pub fn shell_of(cmdline: &str) -> Option<Shell> {
    let first = tokens(cmdline).into_iter().next()?;
    let name = first.rsplit(['\\', '/']).next()?.to_lowercase();
    match name.strip_suffix(".exe").unwrap_or(&name) {
        "powershell" => Some(Shell::PowerShell),
        "pwsh" => Some(Shell::Pwsh),
        _ => None,
    }
}

/// The switches that run something or keep the shell open, which PowerShell accepts as any
/// unambiguous prefix (at least two characters), and its one-letter forms.
const BLOCKING: [&str; 4] = ["command", "file", "encodedcommand", "noexit"];
/// The switches that take a value, which is then not the positional script.
const VALUED: [&str; 7] = ["executionpolicy", "windowstyle", "workingdirectory", "configurationname", "version", "outputformat", "inputformat"];

fn prefix_of(name: &str, words: &[&str]) -> bool {
    name.len() >= 2 && words.iter().any(|w| w.starts_with(name))
}

/// Whether the command line already runs something (or cannot take a second command):
/// `-Command`, `-File`, `-EncodedCommand`, `-NoExit` (any unambiguous prefix PowerShell
/// accepts, and the one-letter forms `-c`, `-f`, `-e`, `-ec`), or a positional script. A
/// command Termurion cannot extend is left alone, as iTerm2 leaves a shell it cannot inject
/// (Decision).
pub fn args_block(cmdline: &str) -> bool {
    let mut args = tokens(cmdline).into_iter().skip(1).map(|a| a.to_lowercase());
    while let Some(a) = args.next() {
        let Some(name) = a.strip_prefix('-').or_else(|| a.strip_prefix('/')) else {
            // The first argument that is not a switch is a script path.
            return true;
        };
        // A lone dash reads the commands from standard input.
        if name.is_empty() || matches!(name, "c" | "f" | "e" | "ec") || prefix_of(name, &BLOCKING) {
            return true;
        }
        if prefix_of(name, &VALUED) || matches!(name, "ep" | "wd" | "ws") {
            args.next();
        }
    }
    false
}

/// `<cmdline> -NoExit -Command "Invoke-Expression ([IO.File]::ReadAllText('<script>'))"`.
/// None when the shell is not PowerShell, when `args_block`, when the quotes of the command
/// line do not balance, or when the path cannot sit in the double-quoted argument. The
/// path is a single-quoted PowerShell string: PowerShell reads `'` and U+2018 to U+201B as
/// quotes, so each is doubled (B6).
pub fn inject(cmdline: &str, script: &Path) -> Option<String> {
    shell_of(cmdline)?;
    if args_block(cmdline) || !balanced(cmdline) {
        return None;
    }
    let path = script.to_str()?;
    if path.chars().any(|c| c == '"' || c.is_control()) {
        return None;
    }
    let mut quoted = String::with_capacity(path.len() + 4);
    for c in path.chars() {
        quoted.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            quoted.push(c);
        }
    }
    Some(format!("{} -NoExit -Command \"Invoke-Expression ([IO.File]::ReadAllText('{quoted}'))\"", cmdline.trim_end()))
}

/// Where Termurion keeps the script inside `app_dir`.
pub fn script_path_in(app_dir: &Path) -> PathBuf {
    app_dir.join("shell_integration").join("termurion_shell_integration.ps1")
}

/// Where Termurion keeps the script: `<appdata>\Termurion\shell_integration\
/// termurion_shell_integration.ps1`, the install menu's path.
pub fn script_path(appdata: &Path) -> PathBuf {
    script_path_in(&appdata.join(crate::platform::paths::APP_FOLDER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn injection_follows_iterm2() {
        let p = Path::new(r"C:\A\s.ps1");
        assert_eq!(shell_of("pwsh.exe"), Some(Shell::Pwsh));
        assert_eq!(shell_of(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#), Some(Shell::Pwsh));
        assert_eq!(shell_of("POWERSHELL"), Some(Shell::PowerShell));
        assert_eq!(shell_of(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe -NoProfile"), Some(Shell::PowerShell));
        for no in ["cmd.exe", "wsl.exe", "bash", "pwsh-preview.exe", "", "   "] {
            assert_eq!(shell_of(no), None, "{no:?}");
        }
        for open in ["pwsh -NoProfile", "pwsh", "pwsh -NoLogo -ExecutionPolicy Bypass", "pwsh -WorkingDirectory C:\\x -NoLogo", "pwsh -NoLogo -NoProfile -MTA"] {
            assert!(!args_block(open), "{open}");
        }
        for shut in [
            "pwsh -c dir",
            "pwsh -File x.ps1",
            "powershell -EncodedCommand AA==",
            "pwsh -NoExit",
            "pwsh -Comm dir",
            "pwsh -fi x.ps1",
            "powershell -enc AA==",
            "pwsh x.ps1",
            "pwsh -NoLogo x.ps1",
            "pwsh -NoLogo -ExecutionPolicy Bypass x.ps1",
            "pwsh -E AA==",
            "pwsh -EC AA==",
            "pwsh -COMMAND dir",
            "pwsh -",
        ] {
            assert!(args_block(shut), "{shut}");
        }
        assert_eq!(inject("cmd.exe", p), None);
        assert_eq!(inject("pwsh -c dir", p), None);
        assert_eq!(inject("pwsh x.ps1", p), None);
        assert!(inject("pwsh -NoLogo", p).is_some());
    }

    #[test]
    fn injection_command_line_is_quoted() {
        let script = Path::new(r"C:\Users\o'brien\AppData\Roaming\Termurion\shell_integration\termurion_shell_integration.ps1");
        assert_eq!(
            inject("pwsh.exe -NoLogo", script).as_deref(),
            Some(r#"pwsh.exe -NoLogo -NoExit -Command "Invoke-Expression ([IO.File]::ReadAllText('C:\Users\o''brien\AppData\Roaming\Termurion\shell_integration\termurion_shell_integration.ps1'))""#)
        );
        assert_eq!(script_path(Path::new(r"C:\A")), PathBuf::from(r"C:\A").join(crate::platform::paths::APP_FOLDER).join("shell_integration").join("termurion_shell_integration.ps1"));
        // B6: PowerShell reads U+2018..U+201B as single quotes too: every one is doubled.
        let typo = Path::new("C:\\Users\\O\u{2019}Brien\\x\u{2018}\u{201a}\u{201b}.ps1");
        assert_eq!(
            inject("pwsh", typo).as_deref(),
            Some("pwsh -NoExit -Command \"Invoke-Expression ([IO.File]::ReadAllText('C:\\Users\\O\u{2019}\u{2019}Brien\\x\u{2018}\u{2018}\u{201a}\u{201a}\u{201b}\u{201b}.ps1'))\"")
        );
        // A path that cannot sit inside the double-quoted argument is refused.
        for bad in ["C:\\a\"b.ps1", "C:\\a\u{0}b.ps1", "C:\\a\nb.ps1", "C:\\a\u{7}b.ps1"] {
            assert_eq!(inject("pwsh", Path::new(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn inject_refuses_odd_quotes() {
        let p = Path::new(r"C:\A\s.ps1");
        assert!(inject(r#"pwsh -WorkingDirectory "C:\my dir""#, p).is_some());
        assert_eq!(inject(r#"pwsh -WorkingDirectory "C:\my dir"#, p), None, "an unterminated quote");
        assert_eq!(inject(r#"pwsh -WorkingDirectory "C:\dir\""#, p), None, "an escaped quote ends the argument late");
        assert_eq!(inject(r#""C:\Program Files\PowerShell\7\pwsh.exe" -NoLogo"#, p).as_deref().map(|s| s.ends_with(" -NoExit -Command \"Invoke-Expression ([IO.File]::ReadAllText('C:\\A\\s.ps1'))\"")), Some(true));
    }

    #[test]
    fn local_unix_auto_injection_sets_nu_vendor_autoload_dir() {
        let _td = crate::test_tmp::TempDir::new("unix-inject");
        let dir = unix_script_dir(_td.path());
        let local = crate::localfs::LocalPath::judge(&dir).expect("temp dir is local");
        write_unix_scripts(&local).expect("write scripts");
        let nu_script = local.child("iterm2_shell_integration.nu").expect("nu script child");
        assert!(crate::localfs::is_file(&nu_script));
        let dir_str = local.path().to_str().unwrap();
        let (delta, rewritten) = unix_inject("/opt/homebrew/bin/nu", dir_str, "/home/u", &[], false).expect("nu injects");
        assert_eq!(rewritten, None);
        assert_eq!(delta, vec![format!("NU_VENDOR_AUTOLOAD_DIR={dir_str}")]);
    }

    #[test]
    fn local_unix_auto_injection_handles_posix_shells() {
        let dir = "/tmp/termurion-si";
        let (delta, rewritten) = unix_inject("/bin/zsh", dir, "/home/u", &[("ZDOTDIR".into(), "/home/u/.zsh".into())], false).expect("zsh injects");
        assert_eq!(rewritten, None);
        assert_eq!(delta, vec!["ZDOTDIR=/tmp/termurion-si", "IT2_ORIG_ZDOTDIR=/home/u/.zsh", "ITERM_INJECT_SHELL_INTEGRATION=1"]);

        let (delta, rewritten) = unix_inject("/usr/bin/fish", dir, "/home/u", &[], false).expect("fish injects");
        assert_eq!(rewritten, None);
        assert_eq!(delta, vec!["XDG_DATA_DIRS=/tmp/termurion-si", "IT2_FISH_XDG_DATA_DIRS=/tmp/termurion-si"]);

        let (delta, rewritten) = unix_inject("bash --norc", dir, "/home/u", &[], false).expect("bash injects");
        assert_eq!(rewritten.as_deref(), Some("bash --posix"));
        assert!(delta.contains(&"ENV=/tmp/termurion-si/bash-si-loader".to_string()));
        assert!(delta.contains(&"IT2_BASH_INJECT=1 no-rc".to_string()));

        assert_eq!(unix_inject("/bin/bash", dir, "/home/u", &[], false), None, "macOS system /bin/bash is skipped");
        assert!(unix_inject("/bin/bash", dir, "/home/u", &[], true).is_some(), "Linux /bin/bash is injected");
        assert_eq!(unix_inject("bash -c ls", dir, "/home/u", &[], true), None, "non-interactive bash is untouched");
        assert_eq!(unix_inject("/bin/tcsh", dir, "/home/u", &[], true), None, "tcsh cannot be auto-injected");
    }
}
