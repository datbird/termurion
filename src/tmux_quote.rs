//! One quoting rule for every tmux command that carries text (iTerm2 c9f1ca0f0): a name, a
//! title or a folder stays one argument of one command, and where tmux expands formats in
//! it, `#(cmd)` never runs.

/// Newlines (NSCharacterSet's newline set: U+000A to U+000D, U+0085, U+2028, U+2029) become one space each, every `'` closes the quote
/// and reopens it around `"'"`, and the result is wrapped in `'...'`. Backslash and `"`
/// are literal inside single quotes.
pub fn single_quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}' => out.push(' '),
            '\'' => out.push_str("'\"'\"'"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// Every run of `#` not followed by `[` is doubled (iTerm2's `#++(?!\[)` replaced by `$0$0`);
/// a run before `[` stays, because tmux 3.2 and later copy it unchanged.
pub fn escape_formats(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '#' {
            out.push(c);
            continue;
        }
        let mut run = 1;
        while it.peek() == Some(&'#') {
            it.next();
            run += 1;
        }
        let keep = it.peek() == Some(&'[');
        let times = if keep { 1 } else { 2 };
        for _ in 0..run * times {
            out.push('#');
        }
    }
    out
}

/// Whether tmux expands formats in a name. Before 2.4 tmux does not report a version, so
/// `None` and anything under 2.4 are unknown and count as expanding (a doubled `#` is
/// harmless, a run command is not); 2.4 to 2.6 do not expand; 2.7 and later do.
pub fn expands_formats(version: Option<f64>) -> bool {
    version.is_none_or(|v| !(2.4..2.7).contains(&v))
}

/// A name or title as one single-quoted argument, format-escaped where tmux expands them.
pub fn quoted_name(name: &str, version: Option<f64>) -> String {
    if expands_formats(version) {
        single_quoted(&escape_formats(name))
    } else {
        single_quoted(name)
    }
}

/// For a profile's own folder template: an odd run of `#` just before a `\(` gets one more,
/// so the value that follows can never pair with it into `#(` (iTerm2
/// `directoryFormatByPairingHashesBeforeExpressions`). Other text keeps its `#`s.
pub fn pair_hashes_before_expressions(format: &str) -> String {
    let c: Vec<char> = format.chars().collect();
    let mut out = String::with_capacity(format.len() + 2);
    let mut i = 0;
    let mut run = 0usize;
    while i < c.len() {
        if c[i] == '\\' && c.get(i + 1) == Some(&'(') {
            if run % 2 == 1 {
                out.push('#');
            }
            out.push_str("\\(");
            i += 2;
            run = 0;
        } else if c[i] == '\\' && i + 1 < c.len() {
            // An escaped character: `\\(` is a backslash and then text, not an expression.
            out.push(c[i]);
            out.push(c[i + 1]);
            i += 2;
            run = 0;
        } else {
            run = if c[i] == '#' { run + 1 } else { 0 };
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

/// A custom folder as the value to quote: the profile's template, its own text as written
/// (tmux formats such as `#S` still work) except that `#`s before an expression are paired,
/// and each `\( )` value format-escaped so it can never begin a format. `eval` evaluates one
/// `\( )` expression; one that fails gives None, so no `-c` is sent (upstream completes nil).
pub fn custom_dir(template: &str, eval: &dyn Fn(&str) -> Result<String, String>) -> Option<String> {
    let paired = pair_hashes_before_expressions(template);
    let mut out = String::new();
    let mut pending = String::new();
    for (is_expr, text) in crate::expr::template_pieces(&paired) {
        if !is_expr {
            pending.push_str(&text);
            continue;
        }
        // A `#` made by an escape (`#`) also needs its pair.
        let run = pending.chars().rev().take_while(|c| *c == '#').count();
        if run % 2 == 1 {
            pending.push('#');
        }
        out.push_str(&std::mem::take(&mut pending));
        match eval(&format!("\\({text})")) {
            Ok(v) => out.push_str(&escape_formats(&v)),
            Err(_) => return None,
        }
    }
    out.push_str(&pending);
    Some(out)
}

#[cfg(test)]
pub(crate) fn tmux_unquote_for_test(s: &str) -> String {
    // tmux's argument rules: '...' is literal, "..." takes backslash escapes, parts join.
    let c: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '\'' => {
                i += 1;
                while i < c.len() && c[i] != '\'' {
                    out.push(c[i]);
                    i += 1;
                }
                i += 1;
            }
            '"' => {
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        i += 1;
                    }
                    out.push(c[i]);
                    i += 1;
                }
                i += 1;
            }
            ch => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// Splits a command line the way tmux does: `;` outside quotes ends a command, whitespace
/// outside quotes ends an argument.
#[cfg(test)]
pub(crate) fn tmux_split_for_test(line: &str) -> Vec<Vec<String>> {
    let mut cmds = vec![vec![]];
    let mut cur = String::new();
    let mut open = false;
    let mut quote: Option<char> = None;
    let c: Vec<char> = line.chars().collect();
    let mut i = 0;
    let mut flush = |cmds: &mut Vec<Vec<String>>, cur: &mut String, open: &mut bool| {
        if *open {
            cmds.last_mut().unwrap().push(tmux_unquote_for_test(cur));
            cur.clear();
            *open = false;
        }
    };
    while i < c.len() {
        match (quote, c[i]) {
            (None, ' ') => flush(&mut cmds, &mut cur, &mut open),
            (None, ';') => {
                flush(&mut cmds, &mut cur, &mut open);
                cmds.push(vec![]);
            }
            (None, q @ ('\'' | '"')) => {
                quote = Some(q);
                open = true;
                cur.push(q);
            }
            (Some('"'), '\\') if i + 1 < c.len() => {
                cur.push('\\');
                cur.push(c[i + 1]);
                i += 1;
            }
            (Some(q), ch) if ch == q => {
                quote = None;
                cur.push(ch);
            }
            (_, ch) => {
                open = true;
                cur.push(ch);
            }
        }
        i += 1;
    }
    flush(&mut cmds, &mut cur, &mut open);
    cmds.retain(|c| !c.is_empty());
    cmds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_quote_is_closed_and_reopened() {
        assert_eq!(single_quoted("a'b"), r#"'a'"'"'b'"#);
    }
    #[test]
    fn newlines_become_spaces() {
        assert_eq!(single_quoted("a\nb\r\nc"), "'a b  c'");
        assert_eq!(single_quoted("a\u{2028}b\u{2029}c"), "'a b c'");
    }
    #[test]
    fn backslash_and_double_quote_stay_literal() {
        assert_eq!(single_quoted(r#"a\"b"#), r#"'a\"b'"#);
    }
    #[test]
    fn a_quote_before_a_combining_mark_still_closes() {
        for mark in ["\u{301}", "\u{FE0F}", "\u{20E3}", "\u{200D}"] {
            let s = format!("a'{mark}; kill-server; '");
            assert_eq!(single_quoted(&s).as_bytes(), format!("'a'\"'\"'{mark}; kill-server; '\"'\"''").as_bytes());
        }
    }
    #[test]
    fn hash_runs_double_except_before_bracket() {
        assert_eq!(escape_formats("#(rm x)"), "##(rm x)");
        assert_eq!(escape_formats("a##b"), "a####b");
        assert_eq!(escape_formats("##[fg=red]"), "##[fg=red]");
    }
    #[test]
    fn hashes_before_bracket_follow_upstream_cases() {
        for (i, o) in [("a#[b", "a#[b"), ("a##[b", "a##[b"), ("a###[b", "a###[b"), ("#[#(id)]", "#[##(id)]"), ("##[#{x}##(id)#", "##[##{x}####(id)##"), ("#x#[", "##x#[")] {
            assert_eq!(escape_formats(i), o, "{i}");
        }
    }
    #[test]
    fn unknown_version_escapes_formats() {
        assert_eq!(quoted_name("#(id)", None), "'##(id)'");
    }
    #[test]
    fn tmux_2_6_does_not_expand() {
        assert_eq!(quoted_name("#(id)", Some(2.6)), "'#(id)'");
    }
    #[test]
    fn version_edges_follow_upstream() {
        assert_eq!(quoted_name("#1", Some(2.4)), "'#1'");
        assert_eq!(quoted_name("#1", Some(2.7)), "'##1'");
        assert_eq!(quoted_name("#1", Some(2.3)), "'##1'", "below 2.4 is a guess");
    }
    #[test]
    fn names_are_quoted_and_not_expanded() {
        let name = "a\"; kill-server; '$HOME\\\n#(id) ##(id)";
        assert_eq!(quoted_name(name, Some(3.4)), "'a\"; kill-server; '\"'\"'$HOME\\ ##(id) ####(id)'");
    }
    #[test]
    fn quoted_name_round_trips_hostile_text() {
        let hostile = "x'\"; kill-server; #(touch /tmp/p) \\ ##[a]\nz";
        let q = quoted_name(hostile, Some(3.4));
        assert!(q.starts_with('\'') && q.ends_with('\''));
        assert_eq!(tmux_unquote_for_test(&q), escape_formats(&hostile.replace('\n', " ")));
        let line = format!("rename-window -t @1 {q}");
        let cmds = tmux_split_for_test(&line);
        assert_eq!(cmds.len(), 1, "{cmds:?}");
        assert_eq!(cmds[0].len(), 4);
    }
    #[test]
    fn hashes_pair_only_before_expressions() {
        assert_eq!(pair_hashes_before_expressions(r"~/#\(user.name)"), r"~/##\(user.name)");
        assert_eq!(pair_hashes_before_expressions(r"~/##\(x)"), r"~/##\(x)");
        assert_eq!(pair_hashes_before_expressions(r"~/###\(x)"), r"~/####\(x)");
        assert_eq!(pair_hashes_before_expressions("~/#plain"), "~/#plain");
        assert_eq!(pair_hashes_before_expressions(r"~/#\\(x)"), r"~/#\\(x)", "an escaped backslash is not an expression");
    }

    fn dir(template: &str, value: &str) -> String {
        let eval = |e: &str| crate::interp::evaluate_lax(e, &|n: &str| (n == "mypath").then(|| value.to_string()), &[], true);
        single_quoted(&custom_dir(template, &eval).unwrap())
    }

    #[test]
    fn directory_is_quoted_and_not_expanded() {
        assert_eq!(dir(r"\(mypath)", "/a'; kill-server; '#(id)"), r#"'/a'"'"'; kill-server; '"'"'##(id)'"#);
    }
    #[test]
    fn directory_keeps_its_own_tmux_formats() {
        assert_eq!(dir("#{pane_current_path}/x", ""), "'#{pane_current_path}/x'");
        assert_eq!(dir("~/src/#S", ""), "'~/src/#S'");
        assert_eq!(dir(r"#(pwd)/#S/\(mypath)", "x"), "'#(pwd)/#S/x'");
    }
    #[test]
    fn values_in_a_directory_are_not_expanded() {
        assert_eq!(dir(r"#{pane_current_path}/\(mypath)", "#(id)"), "'#{pane_current_path}/##(id)'");
        assert_eq!(dir(r#"#S/\("a\(mypath)")"#, "#(id)"), "'#S/a##(id)'");
        assert_eq!(dir(r"#S/\(mypath?)", "#(id)"), "'#S/##(id)'");
    }
    #[test]
    fn a_hash_before_a_value_does_not_begin_a_format() {
        assert_eq!(dir(r"#S/issue#\(mypath)", "(id)"), "'#S/issue##(id)'");
        assert_eq!(dir(r"#S/issue#\(mypath)", "#(id)"), "'#S/issue####(id)'");
        assert_eq!(dir(r"#S/issue##\(mypath)", "(id)"), "'#S/issue##(id)'");
        assert_eq!(dir(r"#S/issue###\(mypath)", "(id)"), "'#S/issue####(id)'");
        assert_eq!(dir(r"\(mypath)\(mypath)", "#"), "'####'");
        assert_eq!(dir(r"#S/#\(mypath)", "(id)"), "'#S/##(id)'");
    }
    #[test]
    fn a_failed_expression_gives_no_folder() {
        let eval = |_: &str| -> Result<String, String> { Err("no".into()) };
        assert_eq!(custom_dir(r"#(id)\(x)", &eval), None);
        assert_eq!(custom_dir(r"~/plain", &eval).as_deref(), Some("~/plain"), "no expression, nothing to fail");
    }
    #[test]
    fn every_newline_character_is_one_space() {
        for c in ['\n', '\u{b}', '\u{c}', '\r', '\u{85}', '\u{2028}', '\u{2029}'] {
            assert_eq!(single_quoted(&format!("a{c}b")), "'a b'", "{:?}", c);
        }
        assert_eq!(single_quoted("a\r\nb"), "'a  b'");
        assert_eq!(single_quoted("a\tb"), "'a\tb'", "a tab is not a newline");
    }
}

/// Real tmux, on a throwaway socket: the commands we send reach it as one argument each.
#[cfg(all(test, unix))]
mod live {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn tmux(sock: &str, args: &[&str]) -> Option<String> {
        let o = Command::new("tmux").arg("-L").arg(sock).args(args).output().ok()?;
        Some(String::from_utf8_lossy(&o.stdout).trim_end().to_string())
    }

    #[test]
    fn real_tmux_keeps_hostile_names_and_folders_as_text() {
        if Command::new("tmux").arg("-V").output().is_err() {
            eprintln!("real_tmux_keeps_hostile_names_and_folders_as_text: tmux was not found; skipped");
            return;
        }
        let sock = format!("tq{}", std::process::id());
        let tmp = crate::test_tmp::TempDir::new("tmuxq");
        let pwn = tmp.file("pwn");
        let folder = tmp.file("it's #(x)");
        std::fs::create_dir_all(&folder).unwrap();
        tmux(&sock, &["new-session", "-d", "-s", "s", "sleep 60"]).unwrap();
        let version = tmux(&sock, &["display-message", "-p", "#{version}"]).and_then(|v| v.trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<f64>().ok());
        let name = format!("a'b\"c #(touch {}) d; kill-server", pwn.display());
        let cmds = format!(
            "rename-window -t s:0 {}\nnew-window -d -c {} sleep 60\nrename-session -t s {}\n",
            quoted_name(&name, version),
            single_quoted(&escape_formats(&folder.to_string_lossy())),
            quoted_name("it's #(touch x)", version)
        );
        let mut c = Command::new("tmux").args(["-L", &sock, "-C", "attach", "-t", "s"]).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
        c.stdin.as_mut().unwrap().write_all(cmds.as_bytes()).unwrap();
        // The session rename is the last command: once it shows, the others have landed.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut sessions = None;
        while std::time::Instant::now() < until {
            sessions = tmux(&sock, &["list-sessions", "-F", "#{session_name}"]);
            if sessions.as_deref() == Some("it's #(touch x)") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let names = tmux(&sock, &["list-windows", "-t", "$0", "-F", "#{window_name}"]);
        let paths = tmux(&sock, &["list-panes", "-s", "-t", "$0", "-F", "#{pane_current_path}"]);
        // Positive control: tmux runs `#()` jobs later, on its own. One left unescaped on purpose,
        // sent after the names, must run; by then a wrongly expanded name's job would have run too.
        let ctl = tmp.file("ctl");
        c.stdin.as_mut().unwrap().write_all(format!("display-message -p '#(touch {})'\n", ctl.display()).as_bytes()).unwrap();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !ctl.exists() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let ran = ctl.exists();
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(c.stdin.take());
        let _ = c.kill();
        tmux(&sock, &["kill-server"]);
        assert!(ran, "tmux ran no #() job at all, so the check below would prove nothing");
        assert!(!pwn.exists(), "a window name ran a command");
        assert!(names.as_deref().is_some_and(|n| n.lines().any(|l| l == name)), "window names {names:?}");
        assert!(paths.as_deref().is_some_and(|p| p.lines().any(|l| l == folder.to_string_lossy())), "paths {paths:?}");
        assert_eq!(sessions.as_deref(), Some("it's #(touch x)"));
    }
}
