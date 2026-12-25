//! The browsers "Open With..." offers (TWEAKS 11): what each OS lists, read into one shape.
//! Pure; finding and starting them is `platform::browsers`.

use std::sync::mpsc::Receiver;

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

/// Whether what `b` starts is still there: the app bundle, or the program when it is named by a
/// path (a bare name is looked up on the PATH when it starts).
pub fn present(b: &Browser) -> bool {
    let at = |path: &str, is: fn(&crate::localfs::Stat) -> bool| crate::localfs::judge(path).is_some_and(|p| crate::localfs::stat(&p).is_ok_and(|s| is(&s)));
    match &b.launch {
        Launch::App(path) => at(path, |s| s.is_dir),
        Launch::Command(argv) => argv.first().is_some_and(|program| !program.contains(['/', '\\']) || at(program, |s| s.is_file)),
    }
}

/// The list to show: what is still there, one a launch target.
pub fn available(mut found: Vec<Browser>) -> Vec<Browser> {
    found.retain(present);
    dedupe(found)
}

/// Runs `work` on its own thread; `wake` is called once the answer can be received.
pub fn in_background<T: Send + 'static>(wake: impl FnOnce() + Send + 'static, work: impl FnOnce() -> T + Send + 'static) -> Receiver<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(work());
        wake();
    });
    rx
}

/// Starts the picked browser: only with a link `browser_url` passes, and only when that very
/// browser is still there. The error is the banner's text.
pub fn open_picked(b: &Browser, url: &str, present: impl FnOnce(&Browser) -> bool, launch: impl FnOnce(&Browser, &str) -> Result<(), String>) -> Result<(), String> {
    let url = browser_url(url).ok_or("Termurion does not open this link.")?;
    if !present(b) {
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

/// An `Exec` line as program and arguments, by the Desktop Entry Specification's quoting and field
/// codes. None for an invalid line: an unclosed quote, a code in quotes, an unknown code, `%F`,
/// `%U` or `%i` inside another argument, no program, or only a file code (`%f`, `%F`) where the
/// link would go. A second link code adds nothing: the link goes once.
fn exec_argv(exec: &str, name: &str, icon: Option<&str>) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let (mut slot, mut file_code) = (false, false);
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
                '%' => {
                    let code = chars.next()?;
                    if code == '%' {
                        arg.push('%');
                        continue;
                    }
                    if quoted {
                        return None;
                    }
                    let alone = arg.is_empty() && !kept && chars.peek().is_none_or(|c| c.is_whitespace());
                    match code {
                        'u' | 'U' | 'f' | 'F' => {
                            if matches!(code, 'U' | 'F') && !alone {
                                return None;
                            }
                            if matches!(code, 'f' | 'F') {
                                file_code = true;
                            } else if !slot {
                                arg.push_str(URL_SLOT);
                                slot = true;
                            }
                        }
                        'i' => {
                            if !alone {
                                return None;
                            }
                            if let Some(icon) = icon.filter(|i| !i.is_empty()) {
                                out.extend(["--icon".to_string(), icon.to_string()]);
                            }
                        }
                        'c' => arg.push_str(name),
                        // The entry's own path is not known here, and the rest are retired.
                        'k' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm' => {}
                        _ => return None,
                    }
                }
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
    if out.first().is_none_or(|program| program.is_empty() || program.contains(URL_SLOT)) || (file_code && !slot) {
        return None;
    }
    if !slot {
        out.push(URL_SLOT.to_string());
    }
    Some(out)
}

/// The browser a `.desktop` file describes, or None when it is not a shown https handler or its
/// `TryExec` program does not run (`runs`).
pub fn desktop_entry(text: &str, runs: &dyn Fn(&str) -> bool) -> Option<Browser> {
    // A NUL is the link's place in the arguments: no entry may bring its own.
    if text.contains(URL_SLOT) {
        return None;
    }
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
    if keys.get("TryExec").is_some_and(|program| !runs(&unescape(program))) {
        return None;
    }
    let name = unescape(keys.get("Name")?);
    let icon = keys.get("Icon").map(|i| unescape(i));
    let argv = exec_argv(&unescape(keys.get("Exec")?), &name, icon.as_deref())?;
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
/// `arg` with each `code` replaced by `with`, None when it has none. A code with a letter or digit
/// right after it is a percent escape in a literal argument (`%20`, `%2F`) and stays.
fn replace_code(arg: &str, code: &str, with: &str) -> Option<String> {
    let (mut out, mut rest, mut hit) = (String::new(), arg, false);
    while let Some(at) = rest.find(code) {
        let after = &rest[at + code.len()..];
        out.push_str(&rest[..at]);
        if after.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            out.push_str(code);
        } else {
            out.push_str(with);
            hit = true;
        }
        rest = after;
    }
    out.push_str(rest);
    hit.then_some(out)
}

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
    // "All the arguments" and the second to ninth stand for nothing here: they go.
    let others = ["%*", "%2", "%3", "%4", "%5", "%6", "%7", "%8", "%9"];
    let mut args = out.split_off(1);
    args.retain_mut(|a| {
        let mut coded = false;
        for code in others {
            if let Some(r) = replace_code(a, code, "") {
                (*a, coded) = (r, true);
            }
        }
        !coded || !a.is_empty()
    });
    out.append(&mut args);
    let mut slot = false;
    for a in out.iter_mut().skip(1) {
        for code in ["%1", "%L", "%l"] {
            if let Some(r) = replace_code(a, code, URL_SLOT) {
                (*a, slot) = (r, true);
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
            let got = open_picked(&b, bad, |_| true, |_, _| panic!("{bad:?} reached a browser"));
            assert!(got.is_err(), "{bad:?}");
        }
        let mut sent = String::new();
        open_picked(&b, "https://a.test/x?q=1&r=\"2\"", |_| true, |_, u| {
            sent = u.to_string();
            Ok(())
        })
        .unwrap();
        assert!(sent.starts_with("https://a.test/x?q=1&r=") && !sent.contains('"'), "{sent}");
    }

    #[test]
    fn open_with_a_missing_browser_reports_it() {
        let gone = exe("Zen", "/usr/bin/zen");
        let got = open_picked(&gone, "https://a.test/", |_| false, |_, _| panic!("a gone browser was started"));
        assert_eq!(got.unwrap_err(), "Could not open the link: Zen is not installed any more.");
        let got = open_picked(&gone, "https://a.test/", |_| true, |_, _| Err("No such file".into()));
        assert_eq!(got.unwrap_err(), "Could not open the link with Zen: No such file");
    }

    #[test]
    fn open_with_lists_only_what_is_still_there() {
        let dir = crate::test_tmp::TempDir::new("present");
        let app = dir.file("Here.app");
        std::fs::create_dir(&app).unwrap();
        let program = dir.file("browser.bin");
        std::fs::write(&program, "x").unwrap();
        let bundle = |name: &str, p: &std::path::Path| Browser { name: name.into(), launch: Launch::App(p.to_str().unwrap().into()) };
        let command = |name: &str, p: &std::path::Path| exe(name, p.to_str().unwrap());
        let found = vec![
            bundle("Here", &app),
            bundle("Deleted", &dir.file("Gone.app")),
            bundle("NotABundle", &program),
            command("Program", &program),
            command("NoProgram", &dir.file("nothing")),
            // A bare name is looked up on the PATH when it starts.
            exe("Bare", "flatpak"),
        ];
        let got: Vec<String> = available(found).into_iter().map(|b| b.name).collect();
        assert_eq!(got, ["Bare", "Here", "Program"]);
    }

    #[test]
    fn open_with_works_off_the_callers_thread() {
        let (woke, waited) = std::sync::mpsc::channel();
        let caller = std::thread::current().id();
        let got = in_background(move || woke.send(()).unwrap(), move || std::thread::current().id() != caller);
        waited.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        // The answer is there by the time the loop is woken.
        assert_eq!(got.try_recv(), Ok(true));
    }

    #[test]
    fn open_with_reads_desktop_entries() {
        let entry = "[Desktop Entry]\nType=Application\nName=Fire Fox\nName[de]=Feuerfuchs\nExec=\"/opt/fire fox/ff\" --new-tab %u --name=%c %% %i\nMimeType=text/html;x-scheme-handler/https;\n[Desktop Action w]\nName=Window\nExec=other\n";
        let b = desktop_entry(entry, &|_| true).unwrap();
        assert_eq!(b.name, "Fire Fox");
        assert_eq!(b.launch, Launch::Command(["/opt/fire fox/ff", "--new-tab", URL_SLOT, "--name=Fire Fox", "%"].map(String::from).to_vec()));
        assert_eq!(fill(&["ff".into(), format!("--url={URL_SLOT}")], "https://a.test/"), ["ff", "--url=https://a.test/"]);
        // No field code: the link is added.
        let plain = "[Desktop Entry]\nType=Application\nName=P\nExec=p\nMimeType=x-scheme-handler/https\n";
        assert_eq!(desktop_entry(plain, &|_| true).unwrap().launch, Launch::Command(vec!["p".into(), URL_SLOT.into()]));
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
            assert_eq!(desktop_entry(&bad, &|_| true), None, "{bad}");
        }
    }

    #[test]
    fn open_with_follows_the_desktop_field_codes() {
        let entry = |exec: &str, extra: &str| desktop_entry(&format!("[Desktop Entry]\nType=Application\nName=N\nExec={exec}\nMimeType=x-scheme-handler/https;\n{extra}"), &|p| p == "there");
        let argv = |exec: &str, extra: &str| match entry(exec, extra).map(|b| b.launch) {
            Some(Launch::Command(a)) => Some(a.join("|").replace(URL_SLOT, "URL")),
            _ => None,
        };
        // %i is two arguments when there is an icon, none without; %c is the name, %k unknown.
        assert_eq!(argv("p %i %u", "Icon=pic\n").as_deref(), Some("p|--icon|pic|URL"));
        assert_eq!(argv("p %i %k %d %m %U", "").as_deref(), Some("p|URL"));
        assert_eq!(argv("p --class=%c %u", "").as_deref(), Some("p|--class=N|URL"));
        // The link goes once.
        assert_eq!(argv("p %u --again %U %u", "").as_deref(), Some("p|URL|--again"));
        // Unknown codes, a list code or %i inside another argument, a file-only program, a code
        // in quotes and a NUL make the entry invalid.
        for bad in ["p %x %u", "p --a=%U", "p --a=%F %u", "p x%i %u", "p %f", "p %F", "p \"%c\" %u", "p %u %", "p a\u{0}b"] {
            assert_eq!(argv(bad, ""), None, "{bad:?}");
        }
        assert_eq!(argv("p %u", "TryExec=there\n").as_deref(), Some("p|URL"));
        assert_eq!(argv("p %u", "TryExec=gone\n"), None);
    }

    #[test]
    fn open_with_drops_the_other_windows_codes() {
        let c = |s: &str| windows_command(s).unwrap();
        assert_eq!(c(r#"C:\x\b.exe %* -- "%1" %2 %9"#), [r"C:\x\b.exe", "--", URL_SLOT]);
        assert_eq!(c(r#""C:\x\b.exe" --rest=%*"#), [r"C:\x\b.exe", "--rest=", URL_SLOT]);
        // R-D6c: a percent escape in a literal argument is not a code.
        assert_eq!(c(r#"C:\x\b.exe --page=a%20b%2Fc "%1""#), [r"C:\x\b.exe", "--page=a%20b%2Fc", URL_SLOT]);
        assert_eq!(c(r#"C:\x\b.exe --u=a%1Fb"#), [r"C:\x\b.exe", "--u=a%1Fb", URL_SLOT]);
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
