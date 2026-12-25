//! The `/bin/sh` command line made from a template and the values substituted into it: the
//! macOS and Linux side of `semantic::build_cmd_line`. Each value is quoted for the place it
//! lands in, so it reaches the program as written (iTerm2 escapes values the same way).
//!
//! The scanner fails closed: it quotes only where it follows the template with certainty.
//! Anything else (`${x:-...}`, comments, heredocs, subscripts, builtins that evaluate their
//! words, and so on) takes only a plain word, as a refusal list would.

use crate::codecierge::sh_quote;
use crate::semantic::CmdPiece;

/// Where the template stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// The top level.
    Plain,
    /// Inside `$( )` or `( )`: unquoted again.
    Paren,
    Single,
    Double,
}

/// A span followed only while it holds nothing that could change where it ends.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Span {
    /// Between two backticks, words only.
    Backtick,
    /// `$(( ))` over numbers; `true` once its first `)` is read.
    Arithmetic(bool),
}

struct Scan {
    stack: Vec<Ctx>,
    span: Option<Span>,
    /// In the word after `>&` or `<&`; true once it has a digit or `-`. Only a written descriptor
    /// is followed (`2>&1`, `>&-`): bash, which is macOS's `/bin/sh`, expands any other word
    /// there a second time, quoted or not.
    duplicate: Option<bool>,
    /// Something this scanner does not follow: no value is quoted from here on.
    unsure: bool,
    escaped: bool,
    dollar: bool,
    word_start: bool,
}

impl Scan {
    fn top(&self) -> Ctx {
        self.stack.last().copied().unwrap_or(Ctx::Plain)
    }

    fn text(&mut self, text: &str) {
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if self.unsure {
                return;
            }
            if let Some(span) = self.span {
                self.in_span(span, c);
                continue;
            }
            if let Some(digits) = self.duplicate {
                if c.is_ascii_digit() || c == '-' {
                    self.duplicate = Some(true);
                    continue;
                }
                self.duplicate = None;
                // The word ends here and `c` is read as usual, or it is more than a descriptor.
                if !(digits && " \t\n;|&)".contains(c)) {
                    self.unsure = true;
                    continue;
                }
            }
            if std::mem::take(&mut self.escaped) {
                // A line continuation joins what was read apart.
                self.unsure |= c == '\n';
                self.word_start = false;
                continue;
            }
            if std::mem::take(&mut self.dollar) && self.after_dollar(c, &mut chars) {
                continue;
            }
            let word_start = std::mem::replace(&mut self.word_start, false);
            match self.top() {
                Ctx::Single => {
                    if c == '\'' {
                        self.stack.pop();
                    }
                }
                Ctx::Double => match c {
                    '\\' => self.escaped = true,
                    '"' => {
                        self.stack.pop();
                    }
                    '`' => self.span = Some(Span::Backtick),
                    '$' => self.dollar = true,
                    _ => {}
                },
                Ctx::Plain | Ctx::Paren => match c {
                    '\\' => self.escaped = true,
                    '\'' => self.stack.push(Ctx::Single),
                    '"' => self.stack.push(Ctx::Double),
                    '`' => self.span = Some(Span::Backtick),
                    '$' => self.dollar = true,
                    // Where a comment starts depends on the token before it.
                    '#' => self.unsure = true,
                    '(' => {
                        self.unsure |= chars.peek() == Some(&'(');
                        self.stack.push(Ctx::Paren);
                        self.word_start = true;
                    }
                    // A `)` nothing opened is a `case` pattern or an error.
                    ')' => {
                        self.unsure |= self.stack.pop() != Some(Ctx::Paren);
                        self.word_start = true;
                    }
                    // Only the `[` command: any other may open a subscript, which is evaluated.
                    '[' => self.unsure |= !(word_start && matches!(chars.peek(), Some(' ' | '\t'))),
                    '<' | '>' => {
                        self.unsure |= chars.peek() == Some(&'(') || (c == '<' && chars.peek() == Some(&'<'));
                        if chars.next_if_eq(&'&').is_some() {
                            self.duplicate = Some(false);
                        }
                        self.word_start = true;
                    }
                    // `&>` is bash's own redirection.
                    '&' => {
                        self.unsure |= chars.peek() == Some(&'>');
                        self.word_start = true;
                    }
                    ' ' | '\t' | '\n' | ';' | '|' => self.word_start = true,
                    _ => {}
                },
            }
        }
    }

    /// The character after an unescaped `$`: true when it was consumed here.
    fn after_dollar(&mut self, c: char, chars: &mut std::iter::Peekable<std::str::Chars>) -> bool {
        match c {
            '(' => {
                if chars.peek() == Some(&'(') {
                    chars.next();
                    self.span = Some(Span::Arithmetic(false));
                } else {
                    self.stack.push(Ctx::Paren);
                    self.word_start = true;
                }
                true
            }
            // `${name}` alone; an operator or a quote inside the braces is not followed.
            '{' => {
                let mut named = false;
                loop {
                    match chars.next() {
                        Some('}') if named => break,
                        Some(n) if n.is_ascii_alphanumeric() || n == '_' => named = true,
                        _ => {
                            self.unsure = true;
                            break;
                        }
                    }
                }
                true
            }
            c if c.is_ascii_alphanumeric() || "_?!#$*@-".contains(c) => true,
            // A literal `$`; the character is read as usual.
            '"' if self.top() == Ctx::Double => false,
            c if " \t\n/.,:);&|+=%^~".contains(c) => false,
            _ => {
                self.unsure = true;
                true
            }
        }
    }

    fn in_span(&mut self, span: Span, c: char) {
        match span {
            Span::Backtick if c == '`' => self.span = None,
            Span::Backtick => self.unsure = !(c.is_alphanumeric() || " \t_-./:,=+%".contains(c)),
            Span::Arithmetic(true) if c == ')' => self.span = None,
            Span::Arithmetic(false) if c == ')' => self.span = Some(Span::Arithmetic(true)),
            Span::Arithmetic(closing) => self.unsure = closing || !(c.is_ascii_digit() || " \t+-*/%".contains(c)),
        }
    }
}

/// Whether the template holds something that evaluates a value again in this shell, wherever
/// the value was put: then none is quoted. Read off the text, so it errs toward refusing.
fn evaluates_words(template: &str) -> bool {
    let words: Vec<&str> = template.split(|c: char| !(c.is_ascii_alphanumeric() || "_-[".contains(c))).collect();
    let has = |w: &str| words.contains(&w);
    // Arithmetic over a name evaluates what the variable holds.
    let arithmetic = template.split("((").skip(1).any(|a| a.split("))").next().is_some_and(|b| !b.chars().all(|c| c.is_ascii_digit() || " \t+-*/%".contains(c))));
    arithmetic
        || template.contains("[[")
        || template.contains("$[")
        || template.contains("\\\n")
        || ["eval", "let", "declare", "typeset", "local", "export", "readonly", "unset", "read", "mapfile", "readarray", "getopts", "wait", "trap", "alias"].iter().any(|w| has(w))
        || (has("-v") && (has("[") || has("test") || has("printf")))
        // A `case` pattern's `)` would be read as closing a `$(`.
        || (has("case") && template.contains(')'))
}

/// A word nothing in a shell reads as syntax, wherever it lands.
fn plain(v: &str) -> bool {
    v.chars().all(|c| c.is_alphanumeric() || "_./:,@%+=-".contains(c))
}

/// None (nothing runs) for a value with a control character (a line break would be a second
/// command), or one that needs quoting where the template is not followed.
pub fn build(pieces: &[CmdPiece]) -> Option<String> {
    let template: String = pieces.iter().map(|p| if let CmdPiece::Text(t) = p { t.as_str() } else { " " }).collect();
    let mut scan = Scan { stack: Vec::new(), span: None, duplicate: None, unsure: evaluates_words(&template), escaped: false, dollar: false, word_start: true };
    let mut out = String::new();
    for p in pieces {
        match p {
            CmdPiece::Text(t) => {
                scan.text(t);
                out.push_str(t);
            }
            CmdPiece::Value(v) if v.chars().any(char::is_control) => return None,
            // A value glued to `>&` is part of the word bash expands twice: no value is safe there.
            CmdPiece::Value(_) if scan.duplicate.is_some() => return None,
            // In arithmetic a word is a variable to evaluate: numbers only.
            CmdPiece::Value(v) if matches!(scan.span, Some(Span::Arithmetic(_))) => {
                if !v.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                out.push_str(v);
            }
            // A pending `\` or `$` would change the quoting that follows it.
            CmdPiece::Value(v) if scan.unsure || scan.span.is_some() || scan.escaped || scan.dollar => {
                if !plain(v) {
                    return None;
                }
                scan.escaped = false;
                scan.dollar = false;
                out.push_str(v);
            }
            CmdPiece::Value(v) => {
                match scan.top() {
                    Ctx::Plain | Ctx::Paren => out.push_str(&sh_quote(v)),
                    Ctx::Single => out.push_str(&v.replace('\'', "'\\''")),
                    Ctx::Double => {
                        for c in v.chars() {
                            if matches!(c, '\\' | '$' | '`' | '"') {
                                out.push('\\');
                            }
                            out.push(c);
                        }
                    }
                }
                scan.word_start = false;
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(template: &str, v: &str) -> Option<String> {
        let (before, after) = template.split_once("{}").unwrap();
        build(&[CmdPiece::Text(before.into()), CmdPiece::Value(v.into()), CmdPiece::Text(after.into())])
    }

    #[test]
    fn a_value_is_quoted_for_where_it_lands() {
        assert_eq!(line("a {}", "Bob's file").as_deref(), Some("a 'Bob'\\''s file'"));
        assert_eq!(line("a \"{}\"", "$x \"y\" `z` \\").as_deref(), Some("a \"\\$x \\\"y\\\" \\`z\\` \\\\\""));
        assert_eq!(line("a '{}'", "it's").as_deref(), Some("a 'it'\\''s'"));
        assert_eq!(line("a \"$(b {})\"", "x;y").as_deref(), Some("a \"$(b 'x;y')\""));
        assert_eq!(line("[ -f {} ] && b ${HOME} $1 \"c$\"", "x;y").as_deref(), Some("[ -f 'x;y' ] && b ${HOME} $1 \"c$\""));
        // A closed backtick pair or sum is followed past (only numbers or words inside).
        assert_eq!(line("a `date` $((1 + 2)) \"`pwd`\" {}", "x;y").as_deref(), Some("a `date` $((1 + 2)) \"`pwd`\" 'x;y'"));
        for bad in ["a\nb", "a\rb", "a\0b", "a\u{1b}b"] {
            assert_eq!(line("a {}", bad), None, "{bad:?}");
        }
    }

    /// Templates the scanner does not follow (the first two are the re-review's exploits).
    const UNFOLLOWED: &[&str] = &[
        "printf '%s\\n' \"${x:-\"{}\"}\"",
        "(cd /tmp)# don't\nprintf %s {} #'",
        "(true)#'\nprintf %s {} #'",
        "a \"${x#{}}\"",
        "a \"${x%{}}\"",
        "a \"$(echo ${x%)} {})\"",
        "a ${x:-{}}",
        "a ${#x} {}",
        "a # don't\nb {}",
        "a;# '\nb {}",
        "a `b {}`",
        "a `echo '`' {}",
        "a `echo \\` {}` b",
        "a $(({}))",
        "a $((x)) {}",
        "x={}; echo $((x))",
        "(( {} ))",
        "a $[{}]",
        "[[ {} -eq 0 ]]",
        "a[{}]=1",
        "x=1 a[0]=2 b {}",
        "a $'{}'",
        "a $\"{}\"",
        "a ${}",
        "a \\{}",
        "a \\\nb {}",
        "a <<E\n{}\nE",
        "a <<-'E'\n'\nE\nb {}",
        "diff <(a {}) b",
        "a $(case x in x) b {};; esac)",
        "case x in x) a {};; esac",
        "a ) b {}",
        "eval a {}",
        "let x={}",
        "declare -i x={}",
        "test -v {}",
        "[ -v {} ]",
        "printf -v {} x",
        "trap {} EXIT",
        "a >&{}",
        "a 1>&\"{}\"",
        "a >& {}",
        "a &>{}",
        "a <&{}",
        "a >&1{}",
        "a 2>&1{}",
        "read {}",
        "export {}",
    ];

    #[test]
    fn where_quoting_is_not_followed_only_plain_values_go_in() {
        for t in UNFOLLOWED {
            for bad in ["a[$(id)]", "a b", "x;y", "'", "`id`"] {
                // In arithmetic even a word is refused.
                assert_eq!(line(t, bad), None, "{t} {bad}");
            }
        }
        assert_eq!(line("a >&{}", "out.txt"), None, "bash expands the word twice");
        for t in ["a `b {}`", "a ${x:-{}}", "a # c\nb {}"] {
            assert!(line(t, "dir/file-2.txt").is_some(), "{t}");
        }
        assert_eq!(line("a $(({}))", "12").as_deref(), Some("a $((12))"));
        assert_eq!(line("a $(({}))", "x"), None);
    }

    /// Every template above and below run by the real shell with hostile values: whatever the
    /// builder lets through, nothing in a value runs.
    #[cfg(unix)]
    #[test]
    fn a_hostile_value_never_runs() {
        let dir = crate::test_tmp::TempDir::new("shhostile");
        let mark = dir.file("pwned");
        let touch = format!("touch {}", mark.display());
        let values = [
            format!("$({touch})"), format!("`{touch}`"), format!(";{touch};"), format!("';{touch};'"), format!("\";{touch};\""),
            format!("a[$({touch})]"), format!("}}\"; {touch}; \"{{"), format!("){touch}("), format!("\\'; {touch} #"), format!("x\\';{touch};#'\""),
        ];
        let followed = [
            "printf %s {}", "printf %s \"{}\"", "printf %s '{}'", "printf %s \"$(printf %s {})\"", "(printf %s {})", "[ -n {} ] && true",
            "x=1; printf %s \"${x}{}\"", "printf %s \"a$\"{}", "printf %s `date` {}", "printf %s $((1+1)) {}", "printf %s \"`pwd`\" \"{}\"", "printf %s {} 2>&1 >&2", "printf %s {} >/dev/null 2>&-",
        ];
        let mut ran = 0;
        for t in followed.iter().chain(UNFOLLOWED) {
            for v in &values {
                let Some(built) = line(t, v) else { continue };
                ran += 1;
                // stdin closed: a heredoc or a `read` must not wait. bash too, which macOS runs as sh.
                for shell in ["/bin/sh", "/bin/bash"] {
                    let _ = std::process::Command::new(shell).arg("-c").arg(&built).current_dir(dir.path()).stdin(std::process::Stdio::null()).output().unwrap();
                    assert!(!mark.exists(), "{shell}: {built}");
                }
            }
        }
        assert_eq!(ran, followed.len() * values.len(), "the followed templates take every value, the others none");
    }

    /// The line run by the real shell: each value arrives as one argument holding exactly
    /// itself, and nothing in it runs.
    #[cfg(unix)]
    #[test]
    fn values_reach_the_command_literally() {
        let dir = crate::test_tmp::TempDir::new("shline");
        let values = [
            "Bob's file", "Report (1).pdf", "Tom & Jerry", "100%", "$HOME", "$(touch pwned)", "`touch pwned`", "x;touch pwned",
            "a';touch pwned;'", "a\";touch pwned;\"", "a|touch pwned", "a>pwned", "a\\", "\\'; touch pwned #", "*", "~", "!x", "", "a (1)", "a&b", "x;id",
        ];
        for t in ["printf %s {}", "printf %s \"{}\"", "printf %s '{}'", "printf %s \"$(printf %s {})\""] {
            for v in values {
                let built = line(t, v).unwrap_or_else(|| panic!("{t} {v}"));
                let out = std::process::Command::new("/bin/sh").arg("-c").arg(&built).current_dir(dir.path()).output().unwrap();
                assert!(out.status.success(), "{built}: {}", String::from_utf8_lossy(&out.stderr));
                assert_eq!(String::from_utf8_lossy(&out.stdout), v, "{built}");
            }
        }
        assert!(!dir.file("pwned").exists(), "a value ran a command");
    }

    /// The callers' builders (triggers, and through them the one `build_cmd_line`) take this path.
    #[cfg(unix)]
    #[test]
    fn a_trigger_capture_reaches_its_command_literally() {
        for v in ["Bob's file", "Report (1).pdf", "Tom & Jerry", "100%"] {
            let built = crate::triggers::substitute_cmd("printf %s \\1", &[None, Some(v)]).unwrap();
            let out = std::process::Command::new("/bin/sh").arg("-c").arg(&built).output().unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), v, "{built}");
        }
    }
}
