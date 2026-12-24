//! The browsers "Open With..." offers (TWEAKS 11): what each OS lists, read into one shape.
//! Pure; finding and starting them is `platform::browsers`.

use crate::platform::Unsupported;

/// Where the link goes in a `Launch::Command`: a NUL, which no real argument can hold.
pub const URL_SLOT: &str = "\0";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// An application bundle (macOS), opened with `open -a`.
    App(String),
    /// A program and its arguments; `URL_SLOT` stands for the link.
    Command(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Browser {
    pub name: String,
    pub launch: Launch,
}

impl Launch {
    /// What it starts, as shown beside the name and compared for duplicates.
    pub fn target(&self) -> String {
        match self {
            Launch::App(path) => path.clone(),
            Launch::Command(argv) => argv.iter().filter(|a| *a != URL_SLOT).map(|a| a.replace(URL_SLOT, "")).collect::<Vec<_>>().join(" "),
        }
    }
}

/// One entry a launch target (the first listed wins; a Windows path in any case), by name.
pub fn dedupe(found: Vec<Browser>) -> Vec<Browser> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<Browser> = found
        .into_iter()
        .filter(|b| {
            let t = b.launch.target();
            seen.insert(if t.contains('\\') { t.to_lowercase() } else { t })
        })
        .collect();
    out.sort_by_key(|b| b.name.to_lowercase());
    out
}

/// The arguments with the link in its place.
pub fn fill(argv: &[String], url: &str) -> Vec<String> {
    argv.iter().map(|a| a.replace(URL_SLOT, url)).collect()
}

/// The link a browser may be given: one `web_link` passes unchanged (no credentials, control or
/// bidi character), encoded as for the default browser (`shell_url`).
pub fn browser_url(url: &str) -> Option<String> {
    crate::browser::web_link(url).filter(|clean| clean == url).and_then(|clean| crate::semantic::shell_url(&clean))
}

/// Starts the picked browser: only with a link `browser_url` passes, and only when that very
/// browser is still installed. The error is the banner's text.
pub fn open_picked(b: &Browser, url: &str, installed: Result<Vec<Browser>, Unsupported>, launch: impl FnOnce(&Browser, &str) -> Result<(), String>) -> Result<(), String> {
    let url = browser_url(url).ok_or("Termurion does not open this link.")?;
    if !installed?.contains(b) {
        return Err(format!("Could not open the link: {} is not installed any more.", b.name));
    }
    launch(b, &url).map_err(|e| format!("Could not open the link with {}: {e}", b.name))
}

/// The `\s`, `\n`, `\t`, `\r` and `\\` escapes of a desktop entry's string value.
fn unescape(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            other => {
                out.push('\\');
                out.extend(other);
            }
        }
    }
    out
}

/// An `Exec` line as program and arguments (the Desktop Entry Specification's quoting and field
/// codes). None for an unclosed quote, a link code inside quotes (a shell would read it) or no
/// program.
fn exec_argv(exec: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut slot = false;
    let mut chars = exec.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        if chars.peek().is_none() {
            break;
        }
        let (mut arg, mut quoted, mut kept) = (String::new(), false, false);
        while let Some(c) = chars.next_if(|c| quoted || !c.is_whitespace()) {
            match c {
                '"' => {
                    quoted = !quoted;
                    kept = true;
                }
                '\\' if quoted => arg.push(chars.next()?),
                '%' => match chars.next()? {
                    '%' => arg.push('%'),
                    'u' | 'U' | 'f' | 'F' if !quoted => {
                        arg.push_str(URL_SLOT);
                        slot = true;
                    }
                    'u' | 'U' | 'f' | 'F' => return None,
                    // %i, %c, %k and the retired codes add nothing.
                    _ => {}
                },
                c => arg.push(c),
            }
        }
        if quoted {
            return None;
        }
        if kept || !arg.is_empty() {
            out.push(arg);
        }
    }
    if out.first().is_none_or(|program| program.is_empty() || program.contains(URL_SLOT)) {
        return None;
    }
    if !slot {
        out.push(URL_SLOT.to_string());
    }
    Some(out)
}

/// The browser a `.desktop` file describes, or None when it is not a shown https handler.
pub fn desktop_entry(text: &str) -> Option<Browser> {
    let mut in_entry = false;
    let mut keys = std::collections::HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if let Some((k, v)) = line.split_once('=').filter(|_| in_entry && !line.starts_with('#')) {
            keys.entry(k.trim_end()).or_insert_with(|| v.trim_start());
        }
    }
    let is = |k: &str, v: &str| keys.get(k) == Some(&v);
    let handles = keys.get("MimeType").is_some_and(|m| m.split(';').any(|t| t == "x-scheme-handler/https"));
    if !is("Type", "Application") || !handles || is("Hidden", "true") || is("NoDisplay", "true") {
        return None;
    }
    let name = unescape(keys.get("Name")?);
    let argv = exec_argv(&unescape(keys.get("Exec")?))?;
    Some(Browser { name, launch: Launch::Command(argv) })
}

/// A Windows path on a lettered drive that ends in `.exe`: no share, no bare name searched on the
/// PATH, no batch file (which cmd.exe would read).
fn local_exe(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' && path.to_ascii_lowercase().ends_with(".exe")
}

/// A registry `shell\open\command` line as program and arguments, `%1` and `%L` standing for the
/// link (added at the end when the line has neither). An unquoted program may hold spaces: it
/// ends at its `.exe`.
pub fn windows_command(line: &str) -> Option<Vec<String>> {
    let line = line.trim();
    let (program, rest) = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"')?,
        None => {
            let lower = line.to_ascii_lowercase();
            let end = lower.match_indices(".exe").map(|(at, m)| at + m.len()).find(|&end| lower[end..].chars().next().is_none_or(char::is_whitespace))?;
            line.split_at(end)
        }
    };
    if !local_exe(program) {
        return None;
    }
    let mut out = vec![program.to_string()];
    // The C runtime's rules: 2n backslashes and a quote are n backslashes, one more escapes it.
    let (mut arg, mut quoted, mut any, mut slashes) = (String::new(), false, false, 0);
    for c in rest.chars().chain(Some(' ')) {
        match c {
            '\\' => slashes += 1,
            '"' => {
                arg.extend(std::iter::repeat_n('\\', slashes / 2));
                if slashes % 2 == 1 {
                    arg.push('"');
                } else {
                    quoted = !quoted;
                }
                (slashes, any) = (0, true);
            }
            c => {
                arg.extend(std::iter::repeat_n('\\', slashes));
                any |= slashes > 0;
                slashes = 0;
                if c.is_whitespace() && !quoted {
                    if any || !arg.is_empty() {
                        out.push(std::mem::take(&mut arg));
                    }
                    any = false;
                } else {
                    arg.push(c);
                }
            }
        }
    }
    let mut slot = false;
    for a in out.iter_mut().skip(1) {
        for code in ["%1", "%L", "%l"] {
            if a.contains(code) {
                *a = a.replace(code, URL_SLOT);
                slot = true;
            }
        }
    }
    if !slot {
        out.push(URL_SLOT.to_string());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe(name: &str, path: &str) -> Browser {
        Browser { name: name.into(), launch: Launch::Command(vec![path.into(), URL_SLOT.into()]) }
    }

    #[test]
    fn open_with_lists_installed_browsers() {
        // A fake platform list: one browser registered twice (per machine and per user).
        let fake = vec![exe("Zen", "/usr/bin/zen"), exe("Firefox", "/usr/bin/firefox"), exe("Firefox (user)", "/usr/bin/firefox"), exe("Chromium", "/usr/bin/chromium")];
        let got: Vec<String> = dedupe(fake).into_iter().map(|b| b.name).collect();
        assert_eq!(got, ["Chromium", "Firefox", "Zen"]);
        // Windows paths are one target whatever their case.
        assert_eq!(dedupe(vec![exe("A", r"C:\X\a.exe"), exe("B", r"c:\x\A.EXE")]).len(), 1);
        // Two apps run by one launcher stay two.
        assert_eq!(Launch::Command(vec!["ff".into(), format!("--url={URL_SLOT}")]).target(), "ff --url=");
        let flat = |n: &str| Browser { name: n.into(), launch: Launch::Command(vec!["flatpak".into(), "run".into(), n.into(), URL_SLOT.into()]) };
        assert_eq!(dedupe(vec![flat("a"), flat("b")]).len(), 2);
    }

    #[test]
    fn open_with_goes_through_web_link() {
        let b = exe("Firefox", "/usr/bin/firefox");
        for bad in ["https://u:p@a.test/", "https://a.test/\nx", "https://a.test/\u{202e}x", "javascript:alert(1)", "file:///a.html", "-new-window", ""] {
            let got = open_picked(&b, bad, Ok(vec![b.clone()]), |_, _| panic!("{bad:?} reached a browser"));
            assert!(got.is_err(), "{bad:?}");
        }
        let mut sent = String::new();
        open_picked(&b, "https://a.test/x?q=1&r=\"2\"", Ok(vec![b.clone()]), |_, u| {
            sent = u.to_string();
            Ok(())
        })
        .unwrap();
        assert!(sent.starts_with("https://a.test/x?q=1&r=") && !sent.contains('"'), "{sent}");
    }

    #[test]
    fn open_with_a_missing_browser_reports_it() {
        let gone = exe("Zen", "/usr/bin/zen");
        let other = exe("Firefox", "/usr/bin/firefox");
        let got = open_picked(&gone, "https://a.test/", Ok(vec![other]), |_, _| panic!("another browser was started"));
        assert_eq!(got.unwrap_err(), "Could not open the link: Zen is not installed any more.");
        let got = open_picked(&gone, "https://a.test/", Ok(vec![gone.clone()]), |_, _| Err("No such file".into()));
        assert_eq!(got.unwrap_err(), "Could not open the link with Zen: No such file");
        let none = crate::platform::Unsupported { feature: "Open With", plural: false };
        let got = open_picked(&gone, "https://a.test/", Err(none.clone()), |_, _| panic!("no platform, no start"));
        assert_eq!(got.unwrap_err(), none.to_string());
    }

    #[test]
    fn open_with_reads_desktop_entries() {
        let entry = "[Desktop Entry]\nType=Application\nName=Fire Fox\nName[de]=Feuerfuchs\nExec=\"/opt/fire fox/ff\" --new-tab %u --name=%c %% %i\nMimeType=text/html;x-scheme-handler/https;\n[Desktop Action w]\nName=Window\nExec=other\n";
        let b = desktop_entry(entry).unwrap();
        assert_eq!(b.name, "Fire Fox");
        assert_eq!(b.launch, Launch::Command(["/opt/fire fox/ff", "--new-tab", URL_SLOT, "--name=", "%"].map(String::from).to_vec()));
        assert_eq!(fill(&["ff".into(), format!("--url={URL_SLOT}")], "https://a.test/"), ["ff", "--url=https://a.test/"]);
        // No field code: the link is added.
        let plain = "[Desktop Entry]\nType=Application\nName=P\nExec=p\nMimeType=x-scheme-handler/https\n";
        assert_eq!(desktop_entry(plain).unwrap().launch, Launch::Command(vec!["p".into(), URL_SLOT.into()]));
        for bad in [
            plain.replace("x-scheme-handler/https", "text/html"),
            plain.replace("Type=Application", "Type=Link"),
            format!("{plain}Hidden=true\n"),
            format!("{plain}NoDisplay=true\n"),
            // A field code inside quotes would be read by whatever the quotes hold.
            plain.replace("Exec=p", "Exec=sh -c \"p %u\""),
            plain.replace("Exec=p", "Exec=p \"unclosed"),
            plain.replace("Exec=p", "Exec=%u"),
        ] {
            assert_eq!(desktop_entry(&bad), None, "{bad}");
        }
    }

    #[test]
    fn open_with_reads_windows_open_commands() {
        let c = |s: &str| windows_command(s);
        assert_eq!(c(r#""C:\Program Files\M\ff.exe""#).unwrap(), [r"C:\Program Files\M\ff.exe", URL_SLOT]);
        assert_eq!(c(r#""C:\a b\c.exe" -osint -url "%1""#).unwrap(), [r"C:\a b\c.exe", "-osint", "-url", URL_SLOT]);
        assert_eq!(c(r"C:\Program Files\Internet Explorer\iexplore.exe").unwrap(), [r"C:\Program Files\Internet Explorer\iexplore.exe", URL_SLOT]);
        assert_eq!(c(r"C:\x\b.EXE --one %L").unwrap(), [r"C:\x\b.EXE", "--one", URL_SLOT]);
        // A batch file runs through cmd.exe, and a bare name is looked up on the PATH: neither.
        for bad in [r"C:\x\b.cmd %1", r#""C:\x\b.bat""#, "iexplore.exe %1", "", r#""C:\x\b.exe"#, r"\\srv\share\b.exe"] {
            assert_eq!(c(bad), None, "{bad}");
        }
    }
}
