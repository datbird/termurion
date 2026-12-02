//! The session title from the profile's Title Components, a port of iTerm2's
//! `iTermSessionTitleBuiltInFunction`.


pub const SESSION_NAME: u32 = 1;
pub const JOB: u32 = 1 << 1;
pub const PWD: u32 = 1 << 2;
pub const TTY: u32 = 1 << 3;
/// Custom: the title comes from the profile's Title Function, a script's title provider.
pub const CUSTOM: u32 = 1 << 4;
pub const PROFILE_NAME: u32 = 1 << 5;
pub const PROFILE_AND_SESSION: u32 = 1 << 6;
pub const USER: u32 = 1 << 7;
pub const HOST: u32 = 1 << 8;
pub const COMMAND_LINE: u32 = 1 << 9;
pub const SIZE: u32 = 1 << 10;
pub const TEMPORARY_NAME: u32 = 1 << 11;
/// AI-generated name: accepted so imported profiles keep working, never drawn (not available on Windows).
pub const AI: u32 = 1 << 12;

/// The components that mean nothing to a browser session (`BST:44-66`): it has no job, tty, host,
/// user, working directory, command line or terminal size, and it is never AI-titled (iTerm2 225c6e2d7).
pub const BROWSER_HIDDEN: u32 = JOB | PWD | TTY | USER | HOST | COMMAND_LINE | SIZE | AI;

/// Separates the title's parts (iTerm2 uses an em dash; Termurion's text uses none).
const SEP: &str = " - ";

/// What a title can show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TitleParts {
    /// A name a program (OSC 0 or 2) or a Set Title trigger gave the session.
    pub explicit: Option<String>,
    pub profile: String,
    /// `processTitle` of the foreground job.
    pub job: String,
    pub cmdline: String,
    pub user: String,
    pub host: String,
    pub path: String,
    pub home: String,
    pub size: (usize, usize),
    /// A tmux pane's `#{pane_title}` (iTerm2's tmuxPaneTitle).
    pub tmux_pane_title: String,
}

/// The path with the home folder shown as `~`.
fn pretty_path(path: &str, home: &str) -> String {
    let h = home.trim_end_matches(['\\', '/']);
    if !h.is_empty() && path.len() >= h.len() && path.is_char_boundary(h.len()) && path[..h.len()].eq_ignore_ascii_case(h) {
        let rest = &path[h.len()..];
        if rest.is_empty() || rest.starts_with(['\\', '/']) {
            return format!("~{rest}");
        }
    }
    path.to_string()
}

/// The profile's Title Function (`PS:22680-22692`, `iTermTuple fromPlistValue:`): the
/// display name and the unique id of its title provider, when the array has both. Each
/// element is `{value = ...}` as iTerm2 and `title_function_value` write it, or a plain
/// string as iTerm2's Python library writes it (`profile.py:4283-4284`).
pub fn title_function(v: Option<&toml::Value>) -> Option<(String, String)> {
    let a = v?.as_array()?;
    let item = |i: usize| match a.get(i)? {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Table(t) => t.get("value")?.as_str().map(str::to_string),
        _ => None,
    };
    Some((item(0)?, item(1)?))
}

/// The Title Function as iTerm2 stores it (`PGP:1434`, `PGP:1487-1489`, `iTermTuple
/// plistValue`, `iTermTuple.m:59-63`): `[{value = display name}, {value = unique id}]`.
pub fn title_function_value(display_name: &str, unique_id: &str) -> toml::Value {
    let item = |v: &str| toml::Value::Table(toml::Table::from_iter([("value".to_string(), toml::Value::String(v.to_string()))]));
    toml::Value::Array(vec![item(display_name), item(unique_id)])
}

/// A tmux client session's title when its Title Components is Custom (`SNC:368-387`): the prefix and
/// the title provider's value `base` when there is a Title Function (`provider` is Some(Some(id))),
/// else the prefix and the tmux window's name; with no Custom at all (`provider` None) it is the
/// prefix and the window's name as well. A gateway is not a tmux client: `tmux_windows::gateway_title` names it.
pub fn tmux_session_title(prefix: &str, provider: Option<Option<&str>>, base: &str, window_name: &str) -> Option<String> {
    // Not Custom (`SNC:381-382`): the window's name too; the built-in components are ignored for a tmux pane.
    let shown = match provider {
        Some(Some(_)) => base,
        Some(None) | None => window_name,
    };
    Some(format!("{prefix}{shown}"))
}

/// The title for `components` (the profile's Title Components bits).
pub fn title(components: u32, p: &TitleParts) -> String {
    // The AI-generated name is not available on Windows: its bit is accepted and draws nothing.
    let components = components & !AI;
    let explicit = p.explicit.as_deref().filter(|e| !e.is_empty());
    if components == 0 {
        return explicit.unwrap_or("Shell").to_string();
    }
    // Custom alone has nothing built in to show (`iTermSessionTitleBuiltInFunction.m:274-277`).
    if components == CUSTOM {
        return String::new();
    }
    // A name set by a program or trigger turns on the temporary name, unless Custom is on or
    // a name component already shows it (enableSessionNameTitleComponentIfPossible,
    // `PS:16090-16107`).
    let c = if explicit.is_some() && components & (CUSTOM | SESSION_NAME | PROFILE_AND_SESSION | TEMPORARY_NAME) == 0 { components | TEMPORARY_NAME } else { components };
    // A tmux pane's title is its session name (iTerm2's tmuxPaneTitle).
    let session = if p.tmux_pane_title.is_empty() { explicit.unwrap_or(&p.profile) } else { p.tmux_pane_title.as_str() };
    let mut out = String::new();
    if c & (SESSION_NAME | TEMPORARY_NAME) != 0 {
        out.push_str(session);
    } else if c & PROFILE_NAME != 0 {
        out.push_str(&p.profile);
    } else if c & PROFILE_AND_SESSION != 0 {
        if session == p.profile { out.push_str(session) } else { out.push_str(&format!("{}: {session}", p.profile)) }
    }
    // A job's name and command line are another program's text (a tmux pane's, a remote's).
    let job = if c & COMMAND_LINE != 0 { crate::inert_files::clean_name(&p.cmdline) } else if c & JOB != 0 { crate::inert_files::shown_name(&p.job) } else { String::new() };
    let job = job.as_str();
    if !job.is_empty() {
        if out.is_empty() { out.push_str(job) } else { out.push_str(&format!(" ({job})")) }
    }
    let user = (c & USER != 0).then_some(p.user.as_str()).filter(|s| !s.is_empty());
    let host = (c & HOST != 0).then_some(p.host.as_str()).filter(|s| !s.is_empty());
    let path = (c & PWD != 0 && !p.path.is_empty()).then(|| pretty_path(&p.path, &p.home));
    let mut uhp = String::new();
    if let Some(u) = user {
        uhp.push_str(u);
    }
    if let Some(h) = host {
        if user.is_some() {
            uhp.push('@');
        }
        uhp.push_str(h);
    }
    if let Some(d) = path {
        if user.is_some() || host.is_some() {
            uhp.push(':');
        }
        uhp.push_str(&d);
    }
    if !uhp.is_empty() {
        if out.is_empty() { out.push_str(&uhp) } else { out.push_str(&format!("{SEP}{uhp}")) }
    }
    if c & SIZE != 0 {
        if !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&format!("{SEP}{}\u{2715}{}", p.size.0, p.size.1));
    }
    if out.is_empty() {
        out.push(' ');
    }
    out
}

/// The Title Function popup's sample title (`PGP:1525-1545`, `STF:246-450`): the built-in function's
/// tab-title path on iTerm2's samples. A port of its own, not `title`, whose explicit-name rules serve
/// live sessions.
pub fn preview(components: u32) -> String {
    if components == CUSTOM {
        return String::new();
    }
    if components == 0 {
        return "\u{201c}Shell\u{201d}".to_string();
    }
    let c = components;
    let mut out = String::new();
    if c & AI != 0 {
        out.push_str("AI");
    } else if c & (TEMPORARY_NAME | SESSION_NAME) != 0 {
        out.push_str("Name");
    } else if c & PROFILE_NAME != 0 {
        out.push_str("Profile");
    } else if c & PROFILE_AND_SESSION != 0 {
        out.push_str("Profile: Name");
    }
    let job = if c & COMMAND_LINE != 0 { "Job+Args" } else if c & JOB != 0 { "Job" } else { "" };
    if !job.is_empty() {
        if out.is_empty() { out.push_str(job) } else { out.push_str(&format!(" ({job})")) }
    }
    let (user, host) = (c & USER != 0, c & HOST != 0);
    let mut uhp = String::new();
    if user {
        uhp.push_str("User");
    }
    if host {
        if user {
            uhp.push('@');
        }
        uhp.push_str("Host");
    }
    if c & PWD != 0 {
        if user || host {
            uhp.push(':');
        }
        uhp.push_str("PWD");
    }
    if !uhp.is_empty() {
        if out.is_empty() { out.push_str(&uhp) } else { out.push_str(&format!("{SEP}{uhp}")) }
    }
    if c & TTY != 0 {
        if out.is_empty() { out.push_str("TTY") } else { out.push_str(&format!("{SEP}TTY")) }
    }
    if c & SIZE != 0 {
        if !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&format!("{SEP}25\u{2715}80"));
    }
    if out.is_empty() {
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `PGP:1525-1545`, `STF:246-450`: the Title Function popup's sample title. Its empty fallback is
    /// iTerm2's icon name with curly quotes, on purpose unlike `title`'s plain "Shell".
    #[test]
    fn title_preview_follows_iterm2() {
        assert_eq!(preview(0), "\u{201c}Shell\u{201d}");
        assert_eq!(preview(JOB), "Job");
        assert_eq!(preview(SESSION_NAME | JOB), "Name (Job)");
        assert_eq!(preview(COMMAND_LINE | JOB), "Job+Args");
        assert_eq!(preview(PROFILE_NAME), "Profile");
        assert_eq!(preview(PROFILE_AND_SESSION), "Profile: Name");
        assert_eq!(preview(TEMPORARY_NAME), "Name");
        assert_eq!(preview(USER | HOST | PWD), "User@Host:PWD");
        assert_eq!(preview(JOB | USER | HOST), "Job - User@Host");
        assert_eq!(preview(TTY), "TTY");
        assert_eq!(preview(JOB | TTY), "Job - TTY");
        assert_eq!(preview(SIZE), "  - 25\u{2715}80");
        assert_eq!(preview(CUSTOM), "");
        assert_eq!(preview(AI), "AI");
    }

    fn parts() -> TitleParts {
        TitleParts {
            explicit: None,
            profile: "Default".into(),
            job: "vim".into(),
            cmdline: "vim notes.md".into(),
            user: "me".into(),
            host: "box".into(),
            path: r"C:\Users\me\src".into(),
            home: r"C:\Users\me".into(),
            size: (80, 24),
            tmux_pane_title: String::new(),
        }
    }

    #[test]
    fn title_components_follow_iterm2() {
        let p = parts();
        assert_eq!(title(JOB, &p), "vim");
        assert_eq!(title(SESSION_NAME | JOB, &p), "Default (vim)", "the session name defaults to the profile's name");
        assert_eq!(title(JOB, &TitleParts { explicit: Some("notes.md".into()), ..parts() }), "notes.md (vim)", "a program's title comes first");
        assert_eq!(title(PROFILE_NAME, &p), "Default");
        assert_eq!(title(PROFILE_AND_SESSION, &TitleParts { explicit: Some("x".into()), ..parts() }), "Default: x");
        assert_eq!(title(PROFILE_AND_SESSION, &p), "Default", "the same name once");
        assert_eq!(title(USER | HOST | PWD, &p), r"me@box:~\src");
        assert_eq!(title(SESSION_NAME | PWD, &p), r"Default - ~\src");
        assert_eq!(title(SESSION_NAME | SIZE, &p), "Default  - 80\u{2715}24");
        assert_eq!(title(USER, &TitleParts { user: String::new(), ..parts() }), " ", "nothing to show: one space");
        assert_eq!(title(0, &p), "Shell");
        assert_eq!(title(0, &TitleParts { explicit: Some("t".into()), ..parts() }), "t");
    }

    /// `PS:22680-22692` reads the Title Function as a two-element array; `title` gives ""
    /// for Custom alone (`iTermSessionTitleBuiltInFunction.m:274-277`).
    #[test]
    fn title_function_follows_iterm2() {
        let arr = |items: &[&str]| toml::Value::Array(items.iter().map(|s| toml::Value::String(s.to_string())).collect());
        assert_eq!(title_function(Some(&arr(&["Hello", "com.ex.t"]))), Some(("Hello".to_string(), "com.ex.t".to_string())));
        assert_eq!(title_function(Some(&arr(&["Hello"]))), None, "one element");
        assert_eq!(title_function(None), None);
        assert_eq!(title_function(Some(&toml::Value::String("Hello".into()))), None, "not an array");
        // iTerm2's own plist form (`iTermTuple plistValue`), as an imported profile has it.
        let table = |v: &str| toml::Value::Table(toml::Table::from_iter([("value".to_string(), toml::Value::String(v.into()))]));
        assert_eq!(title_function(Some(&toml::Value::Array(vec![table("Hello"), table("com.ex.t")]))), Some(("Hello".to_string(), "com.ex.t".to_string())));
        // The popup writes iTerm2's form, which reads back.
        let written = title_function_value("Hello", "com.ex.t");
        assert_eq!(written, toml::Value::Array(vec![table("Hello"), table("com.ex.t")]));
        assert_eq!(title_function(Some(&written)), Some(("Hello".to_string(), "com.ex.t".to_string())));
        // GetProfileProperty answers the stored form, as iTerm2's does.
        assert_eq!(crate::api_profile::json_of("Title Function", &written).as_deref(), Some(r#"[{"value":"Hello"},{"value":"com.ex.t"}]"#));
        assert_eq!(title(CUSTOM, &parts()), "");
        assert_eq!(title(CUSTOM, &TitleParts { explicit: Some("t".into()), ..parts() }), "", "a program's title does not turn on the temporary name");
    }

    #[test]
    fn tmux_pane_titles_use_monitors() {
        let p = TitleParts { tmux_pane_title: "build".into(), ..parts() };
        assert_eq!(title(SESSION_NAME | JOB, &p), "build (vim)", "the pane title is the session name");
        assert_eq!(title(SESSION_NAME, &TitleParts { explicit: Some("x".into()), ..p.clone() }), "build");
        assert_eq!(title(SESSION_NAME, &parts()), "Default");
    }

    /// A job name or command line is shown like any other name: hidden characters dropped,
    /// a long one cut (`inert_files::shown_name`).
    #[test]
    fn job_names_are_sanitized() {
        let p = TitleParts { job: "vi\u{202e}m\u{7}".into(), cmdline: "vim \u{200b}a\u{1b}b".into(), ..parts() };
        assert_eq!(title(JOB, &p), "vim");
        assert_eq!(title(COMMAND_LINE, &p), "vim ab");
        let long = TitleParts { job: "j".repeat(500), ..parts() };
        assert_eq!(title(JOB, &long).chars().count(), crate::inert_files::SHOWN_NAME + 1);
    }

    #[test]
    fn job_alone_or_in_parentheses() {
        let p = parts();
        assert_eq!(title(COMMAND_LINE, &p), "vim notes.md");
        assert_eq!(title(SESSION_NAME | COMMAND_LINE | JOB, &p), "Default (vim notes.md)", "Command Line wins over Job");
        assert_eq!(title(JOB, &TitleParts { job: String::new(), ..parts() }), " ");
    }

    /// Review Focus 10: the AI-generated name bit is accepted and draws nothing.
    #[test]
    fn ai_title_bit_is_inert() {
        let p = parts();
        assert_eq!(AI, 4096);
        assert_eq!(title(JOB | AI, &p), title(JOB, &p));
        assert_eq!(title(AI, &p), title(0, &p));
        assert_eq!(title(AI, &p), "Shell");
    }

    #[test]
    fn tmux_title_prefix_follows_iterm2() {
        let prefix = "\u{21a3} ";
        // Custom with a Title Function: the prefix and the provider's value.
        assert_eq!(tmux_session_title(prefix, Some(Some("id")), "api", "work").as_deref(), Some("\u{21a3} api"));
        // Custom with no Title Function: the prefix and the tmux window's name.
        assert_eq!(tmux_session_title(prefix, Some(None), "", "work").as_deref(), Some("\u{21a3} work"));
        // Not Custom: the prefix and the window's name (`SNC:381-382`); the base is ignored.
        assert_eq!(tmux_session_title(prefix, None, "Shell", "work").as_deref(), Some("\u{21a3} work"));
        // No prefix set: the value or the name alone.
        assert_eq!(tmux_session_title("", Some(None), "", "work").as_deref(), Some("work"));
    }

    #[test]
    fn tmux_builtin_title_follows_iterm2() {
        let prefix = "\u{21a3} ";
        assert_eq!(tmux_session_title(prefix, None, "zsh", "win").as_deref(), Some("\u{21a3} win"));
        assert_eq!(tmux_session_title(prefix, Some(Some("api")), "api", "win").as_deref(), Some("\u{21a3} api"));
        assert_eq!(tmux_session_title(prefix, Some(None), "", "win").as_deref(), Some("\u{21a3} win"));
        assert_eq!(tmux_session_title("", None, "zsh", "win").as_deref(), Some("win"));
    }

    #[test]
    fn preview_checks_ai_before_names() {
        assert_eq!(preview(SESSION_NAME | AI), "AI");
        assert_eq!(preview(TEMPORARY_NAME | AI), "AI");
    }
}
