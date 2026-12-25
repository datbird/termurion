//! The `/bin/sh` command line made from a template and the values substituted into it: the
//! macOS and Linux side of `semantic::build_cmd_line`. Each value is quoted for the place it
//! lands in, so it reaches the program as written (iTerm2 escapes values the same way).

use crate::codecierge::sh_quote;
use crate::semantic::CmdPiece;

/// Where the template stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// The top level.
    Plain,
    /// Inside `$( )` or a `( )` there: unquoted again.
    Paren,
    Single,
    Double,
}

struct Scan {
    stack: Vec<Ctx>,
    /// A construct this scanner does not follow (backticks, arithmetic, `[[`, `$'`, a heredoc):
    /// quoting cannot be trusted from here on.
    unsure: bool,
    escaped: bool,
    dollar: bool,
    comment: bool,
    word_start: bool,
}

impl Scan {
    fn top(&self) -> Ctx {
        self.stack.last().copied().unwrap_or(Ctx::Plain)
    }

    fn text(&mut self, text: &str) {
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if self.comment {
                self.comment = c != '\n';
                self.word_start = c == '\n';
                continue;
            }
            if std::mem::take(&mut self.escaped) {
                self.word_start = false;
                continue;
            }
            let after_dollar = std::mem::take(&mut self.dollar);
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
                    '`' => self.unsure = true,
                    '$' if chars.peek() == Some(&'(') => self.open_paren(&mut chars),
                    '$' if chars.peek() == Some(&'[') => self.unsure = true,
                    '$' => self.dollar = true,
                    _ => {}
                },
                Ctx::Plain | Ctx::Paren => match c {
                    '\\' => self.escaped = true,
                    '\'' => {
                        // `$'...'` reads backslashes in its own way.
                        self.unsure |= after_dollar;
                        self.stack.push(Ctx::Single);
                    }
                    '"' => self.stack.push(Ctx::Double),
                    '`' => self.unsure = true,
                    '$' if chars.peek() == Some(&'(') => self.open_paren(&mut chars),
                    '$' if chars.peek() == Some(&'[') => self.unsure = true,
                    '$' => self.dollar = true,
                    '(' if chars.peek() == Some(&'(') => self.unsure = true,
                    '(' => {
                        self.stack.push(Ctx::Paren);
                        self.word_start = true;
                    }
                    ')' => {
                        if self.top() == Ctx::Paren {
                            self.stack.pop();
                        }
                    }
                    '[' if chars.peek() == Some(&'[') => self.unsure = true,
                    '<' if chars.peek() == Some(&'<') => self.unsure = true,
                    '#' if word_start => self.comment = true,
                    ' ' | '\t' | '\n' | ';' | '&' | '|' => self.word_start = true,
                    _ => {}
                },
            }
        }
    }

    /// `$(` opens an unquoted context; `$((` is arithmetic, which runs what quotes hold.
    fn open_paren(&mut self, chars: &mut std::iter::Peekable<std::str::Chars>) {
        chars.next();
        if chars.peek() == Some(&'(') {
            self.unsure = true;
        }
        self.stack.push(Ctx::Paren);
        self.word_start = true;
    }
}

/// A value nothing in a shell reads as syntax, wherever it lands.
fn plain(v: &str) -> bool {
    v.chars().all(|c| c.is_alphanumeric() || " _./:,@%+=-".contains(c))
}

/// None (nothing runs) for a value with a control character (a line break would be a second
/// command), or one that needs quoting where the template's own syntax is not followed.
pub fn build(pieces: &[CmdPiece]) -> Option<String> {
    // A `case` pattern's `)` would be read as closing a `$(`.
    let all: String = pieces.iter().filter_map(|p| if let CmdPiece::Text(t) = p { Some(t.as_str()) } else { None }).collect();
    let mut scan = Scan { stack: Vec::new(), unsure: all.contains("$(") && all.contains("case"), escaped: false, dollar: false, comment: false, word_start: true };
    let mut out = String::new();
    for p in pieces {
        match p {
            CmdPiece::Text(t) => {
                scan.text(t);
                out.push_str(t);
            }
            CmdPiece::Value(v) if v.chars().any(char::is_control) => return None,
            // A pending `\` or `$` would change the quoting that follows it.
            CmdPiece::Value(v) if scan.unsure || scan.escaped || scan.dollar => {
                if !plain(v) {
                    return None;
                }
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
        assert_eq!(line("a # don't\nb {}", "x;y").as_deref(), Some("a # don't\nb 'x;y'"));
        for bad in ["a\nb", "a\rb", "a\0b", "a\u{1b}b"] {
            assert_eq!(line("a {}", bad), None, "{bad:?}");
        }
    }

    #[test]
    fn where_quoting_is_not_followed_only_plain_values_go_in() {
        for t in ["a `b {}`", "a $(({}))", "[[ {} -eq 0 ]]", "a $'{}'", "a ${}", "a \\{}", "a <<E\n{}\nE", "(( {} ))", "a $[{}]", "a $(case x in x) b {};; esac)"] {
            assert_eq!(line(t, "a[$(id)]"), None, "{t}");
            assert!(line(t, "dir/file 2.txt").is_some(), "{t}");
        }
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
