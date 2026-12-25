//! The `/bin/sh` command line made from a template and the values substituted into it: the
//! macOS and Linux side of `semantic::build_cmd_line`. Each value is quoted for the place it
//! lands in, so it reaches the program as written (iTerm2 escapes values the same way).
//!
//! The scanner fails closed: it quotes only where it follows the template with certainty.
//! Anything else (`${x:-...}`, comments, heredocs, subscripts, assignments, any builtin outside
//! `SAFE_COMMANDS`, a command name made by an expansion) takes only a plain word.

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
    /// The word being read, for telling an assignment.
    word: String,
    /// Whether the word being read is an assignment (`NAME=`, `NAME+=`, `NAME[..]=`).
    assignment: bool,
    /// `assignment` of each word a `(` is open inside: `x=$(a {})` assigns what `a` prints.
    around: Vec<bool>,
}

impl Scan {
    fn top(&self) -> Ctx {
        self.stack.last().copied().unwrap_or(Ctx::Plain)
    }

    /// Whether a value here ends up in a variable, which bash may evaluate (`RANDOM=`, `PS4=`).
    fn assigned(&self) -> bool {
        self.assignment || self.around.contains(&true)
    }

    /// Follows words far enough to know which are assignments.
    fn word_char(&mut self, c: char) {
        let unquoted = matches!(self.top(), Ctx::Plain | Ctx::Paren) && !self.escaped;
        match c {
            ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' if unquoted => {
                self.word.clear();
                self.assignment = false;
            }
            '(' if unquoted || (self.dollar && self.top() == Ctx::Double) => {
                self.around.push(self.assignment);
                self.word.clear();
                self.assignment = false;
            }
            ')' if unquoted => self.assignment = self.around.pop().unwrap_or(false),
            '=' => {
                self.assignment |= assignment_name(&self.word);
                self.word.push(c);
            }
            '\'' | '"' | '\\' => {}
            _ => self.word.push(c),
        }
    }

    fn text(&mut self, text: &str) {
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if self.unsure {
                return;
            }
            // A span's spaces end no word, so `x=`a b`` stays one assignment.
            if let Some(span) = self.span {
                self.in_span(span, c);
                continue;
            }
            self.word_char(c);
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
            Span::Arithmetic(true) if c == ')' => {
                self.span = None;
                // Balances the `(` of `$((` that `word_char` saw.
                self.assignment = self.around.pop().unwrap_or(false);
            }
            Span::Arithmetic(false) if c == ')' => self.span = Some(Span::Arithmetic(true)),
            Span::Arithmetic(closing) => self.unsure = closing || !(c.is_ascii_digit() || " \t+-*/%".contains(c)),
        }
    }
}

/// `NAME`, `NAME+` or `NAME[..]`: what stands before the `=` of an assignment.
fn assignment_name(word: &str) -> bool {
    let name = word.strip_suffix('+').unwrap_or(word);
    let name = name.split('[').next().unwrap_or(name);
    name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Stands for a value in the copy of the template the checks below read.
const VALUE: char = '\u{1}';

/// The builtins and keywords that do not evaluate their words again (`printf`, `test` and `[`
/// only without `-v`), with the control words the scanner follows.
const SAFE_COMMANDS: &[&str] = &[
    "echo", "cd", "pwd", "true", "false", ":", "exit", "shift", "printf", "test", "[", "if", "then", "else", "elif", "fi", "for", "in", "do", "done",
    "while", "until", "case", "esac", "{", "}", "!",
];

/// Every builtin and keyword of bash (`enable -a`, `compgen -k`) and dash. Any of these that is
/// not in `SAFE_COMMANDS` may run or evaluate a word it is given.
const SHELL_WORDS: &[&str] = &[
    ".", ":", "[", "alias", "bg", "bind", "break", "builtin", "caller", "cd", "chdir", "command", "compgen", "complete", "compopt", "continue",
    "declare", "dirs", "disown", "echo", "enable", "eval", "exec", "exit", "export", "false", "fc", "fg", "getopts", "hash", "help", "history",
    "jobs", "kill", "let", "local", "logout", "mapfile", "popd", "printf", "pushd", "pwd", "read", "readarray", "readonly", "return", "set",
    "shift", "shopt", "source", "suspend", "test", "times", "trap", "true", "type", "typeset", "ulimit", "umask", "unalias", "unset", "wait",
    "if", "then", "else", "elif", "fi", "case", "esac", "for", "select", "while", "until", "do", "done", "in", "function", "time", "{", "}", "!",
    "[[", "]]", "coproc",
];

/// Variables whose text the shell evaluates, when assigned or when used.
const SPECIAL_NAMES: &[&str] = &[
    "RANDOM", "SRANDOM", "OPTIND", "OPTERR", "HISTCMD", "SECONDS", "LINENO", "MAILCHECK", "BASHPID", "EPOCHSECONDS", "EPOCHREALTIME", "PS0",
    "PS1", "PS2", "PS3", "PS4", "BASH_ENV", "ENV", "PROMPT_COMMAND",
];

/// Whether a command's name is made by an expansion or a value, so it cannot be told. `words`
/// is the template without its quoting. Errs toward yes.
fn built_command_name(words: &str) -> bool {
    // Backticks read as an expansion: `` `printf ev`al ``.
    let mut text = words.replace('`', " $ ");
    // `((` holds numbers here (`evaluates_words` checked that), not a command.
    while let Some((before, rest)) = text.split_once("((")
        && let Some((_, after)) = rest.split_once("))")
    {
        text = format!("{before} 0 {after}");
    }
    let cases = text.contains("case");
    let (mut command, mut target, mut around) = (true, false, Vec::new());
    let mut chars = text.chars().peekable();
    let mut word = String::new();
    loop {
        let c = chars.next();
        if let Some(c) = c
            && !" \t\n;&|()<>".contains(c)
        {
            word.push(c);
            continue;
        }
        if !word.is_empty() {
            let descriptor = matches!(c, Some('<' | '>')) && word.chars().all(|d| d.is_ascii_digit());
            if ["if", "then", "else", "elif", "do", "while", "until", "!", "{"].contains(&word.as_str()) {
                command = true;
            } else if !std::mem::take(&mut target) && !descriptor && command && !word.split_once('=').is_some_and(|(n, _)| assignment_name(n)) {
                if word != "[" && word.contains([VALUE, '$', '*', '?', '{', '[']) {
                    return true;
                }
                command = false;
            }
            word.clear();
        }
        match c {
            None => return false,
            Some('<' | '>') => {
                // `>&`, `>|`, `<>` and `>>` are one operator; its word is a file or descriptor.
                while chars.next_if(|n| "<>&|".contains(*n)).is_some() {}
                target = true;
            }
            Some('(') => {
                around.push(command);
                command = true;
            }
            // In a `case`, the `)` ends a pattern and a command follows.
            Some(')') => command = around.pop().unwrap_or(true) || cases,
            Some(';' | '&' | '|' | '\n') => command = true,
            _ => {}
        }
    }
}

/// Whether the template holds something that could evaluate a value again in this shell: then
/// none is quoted. Read off the text, so it errs toward refusing.
fn evaluates_words(template: &str) -> bool {
    // The shell drops quoting before it looks a command up (`e\val`, `ev''al`).
    let words: String = template.chars().filter(|c| !matches!(c, '\\' | '\'' | '"')).collect();
    // Arithmetic over a name evaluates what the variable holds.
    let arithmetic = template.split("((").skip(1).any(|a| a.split("))").next().is_some_and(|b| !b.chars().all(|c| c == VALUE || c.is_ascii_digit() || " \t+-*/%".contains(c))));
    let tokens = || words.split(|c: char| " \t\n;&|()<>`".contains(c)).filter(|w| !w.is_empty());
    arithmetic
        || template.contains("[[")
        || template.contains("$[")
        || template.contains("\\\n")
        || tokens().any(|w| SHELL_WORDS.contains(&w) && !SAFE_COMMANDS.contains(&w))
        || words.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| SPECIAL_NAMES.contains(&w))
        // `-v`, written or put together, makes `printf` and `test` evaluate a subscript.
        || (takes_dash_v(&words) && tokens().any(|w| w.replace(VALUE, "").contains("-v") || (w.starts_with('-') && w.contains([VALUE, '$', '{', '*', '?']))))
        || built_command_name(&words)
        // A `case` pattern's `)` would be read as closing a `$(`.
        || (tokens().any(|w| w == "case") && template.contains(')'))
}

/// Whether the template uses a builtin that reads `-v` as "evaluate this name".
fn takes_dash_v(words: &str) -> bool {
    words.split(|c: char| " \t\n;&|()<>`".contains(c)).any(|w| matches!(w, "printf" | "test" | "["))
}

/// A word nothing in a shell reads as syntax, wherever it lands.
fn plain(v: &str) -> bool {
    v.chars().all(|c| c.is_alphanumeric() || "_./:,@%+=-".contains(c))
}

/// None (nothing runs) for a value with a control character (a line break would be a second
/// command), or one that needs quoting where the template is not followed.
pub fn build(pieces: &[CmdPiece]) -> Option<String> {
    let template: String = pieces.iter().map(|p| if let CmdPiece::Text(t) = p { t.clone() } else { VALUE.to_string() }).collect();
    // A value that starts with `-` would be an option to `printf`, `test` or `[` (`-v`).
    let options = takes_dash_v(&template.chars().filter(|c| !matches!(c, '\\' | '\'' | '"')).collect::<String>());
    let mut scan = Scan {
        stack: Vec::new(),
        span: None,
        duplicate: None,
        unsure: evaluates_words(&template),
        escaped: false,
        dollar: false,
        word_start: true,
        word: String::new(),
        assignment: false,
        around: Vec::new(),
    };
    let mut out = String::new();
    for p in pieces {
        match p {
            CmdPiece::Text(t) => {
                scan.text(t);
                out.push_str(t);
            }
            CmdPiece::Value(v) if v.chars().any(char::is_control) || (options && v.starts_with('-')) => return None,
            // A value glued to `>&` is part of the word bash expands twice: no value is safe there.
            CmdPiece::Value(_) if scan.duplicate.is_some() => return None,
            // In arithmetic a word is a variable to evaluate: numbers only.
            CmdPiece::Value(v) if matches!(scan.span, Some(Span::Arithmetic(_))) => {
                if !v.chars().all(|c| c.is_ascii_digit()) {
                    return None;
                }
                out.push_str(v);
            }
            // A pending `\` would change the quoting that follows it.
            CmdPiece::Value(v) if scan.unsure || scan.span.is_some() || scan.escaped || scan.assigned() => {
                if !plain(v) {
                    return None;
                }
                scan.escaped = false;
                scan.dollar = false;
                scan.word.push(VALUE);
                out.push_str(v);
            }
            CmdPiece::Value(v) => {
                // A `$` that ends the text before is a literal one, not the start of `$value`.
                if std::mem::take(&mut scan.dollar) {
                    out.insert(out.len() - 1, '\\');
                }
                scan.word.push(VALUE);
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

    /// `template` with each `{}` filled by the next of `values` (the last one repeats).
    fn fill(template: &str, values: &[&str]) -> Option<String> {
        let mut pieces = Vec::new();
        for (i, text) in template.split("{}").enumerate() {
            if i > 0 {
                pieces.push(CmdPiece::Value(values[(i - 1).min(values.len() - 1)].into()));
            }
            pieces.push(CmdPiece::Text(text.into()));
        }
        build(&pieces)
    }

    fn line(template: &str, v: &str) -> Option<String> {
        fill(template, &[v])
    }

    #[test]
    fn a_value_is_quoted_for_where_it_lands() {
        assert_eq!(line("a {}", "Bob's file").as_deref(), Some("a 'Bob'\\''s file'"));
        assert_eq!(line("a \"{}\"", "$x \"y\" `z` \\").as_deref(), Some("a \"\\$x \\\"y\\\" \\`z\\` \\\\\""));
        assert_eq!(line("a '{}'", "it's").as_deref(), Some("a 'it'\\''s'"));
        assert_eq!(line("a \"$(b {})\"", "x;y").as_deref(), Some("a \"$(b 'x;y')\""));
        assert_eq!(line("[ -f {} ] && b ${HOME} $1 \"c$\"", "x;y").as_deref(), Some("[ -f 'x;y' ] && b ${HOME} $1 \"c$\""));
        // A `$` right before a value stays a literal `$`.
        assert_eq!(line("a ${}", "x y").as_deref(), Some("a \\$'x y'"));
        assert_eq!(line("a \"${}\"", "HOME").as_deref(), Some("a \"\\$HOME\""));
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
        // Round 2's re-review: an assignment bash evaluates.
        "RANDOM={}",
        "OPTIND={}",
        "SRANDOM={}",
        "HISTCMD={}",
        "SECONDS={}",
        "X={} true",
        "x+={}",
        "true; X=\"a {}\" true",
        "RANDOM=$(echo {})",
        "x=\"$(echo \"{}\")\"",
        "for RANDOM in {}; do :; done",
        "x=`true a`{}",
        "x=$((1 + 2)){}",
        "x=$(true a){}",
        // An evaluator's name quoted, escaped or built.
        "e\\val {}",
        "ev''al {}",
        "e\"v\"al {}",
        "x=ev; ${x}al {}",
        "$(printf ev)al {}",
        "`printf ev`al {}",
        "x=1 $(printf ev)al {}",
        "x=$(true) ${y}al {}",
        "2>/dev/null $x {}",
        "if true; then $x {}; fi",
        "f() { $x {}; }; f",
        "case a in a) $x {};; esac",
        "e{v,}al {}",
        "tr\\ap {} EXIT",
        "al\\ias x={}\nx",
        "l\\et x={}",
        "dec\\lare -i x={}",
        "re\\ad {}",
        "p\\rintf -v {} x",
        "te\\st -v {}",
        "[ -\\v {} ]",
        // Evaluators a list of names missed.
        "compgen -W {} x",
        "compgen -W {}",
        "compgen -C {} x",
        "complete -C {} x; compgen -C {} x",
        "PS4={}; set -x; true",
        "PS4={}\nset -x\ntrue",
        "x={}; PS4=$x; set -x",
        "BASH_ENV={} bash -c true",
        "ENV={} sh -c true",
        "command eval {}",
        "builtin eval {}",
        "set -- {}; $1",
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
        // stdin closed: a heredoc or a `read` must not wait. bash too, which macOS runs as sh.
        let run = |built: &str| {
            for shell in ["/bin/sh", "/bin/bash"].into_iter().filter(|s| std::path::Path::new(s).exists()) {
                let _ = std::process::Command::new(shell).arg("-c").arg(built).current_dir(dir.path()).stdin(std::process::Stdio::null()).output().unwrap();
                assert!(!mark.exists(), "{shell}: {built}");
            }
        };
        // Two values that together make an option and its operand.
        for t in ["printf {} {} x", "[ {} {} ]", "test {} {}", "[ -n x -a {} {} ]", "printf \"{}\" '{}' x", "printf -{} {} x", "test -{} {}", "{} {}", "x={}; printf $x {}"] {
            for first in ["-v", "v", "eval", "-", ""] {
                for second in &values {
                    let Some(built) = fill(t, &[first, second]) else { continue };
                    run(&built);
                }
            }
        }
        let followed = [
            "printf %s {}", "printf %s \"{}\"", "printf %s '{}'", "printf %s \"$(printf %s {})\"", "(printf %s {})", "[ -n {} ] && true",
            "x=1; printf %s \"${x}{}\"", "printf %s \"a$\"{}", "printf %s `date` {}", "printf %s $((1+1)) {}", "printf %s \"`pwd`\" \"{}\"", "printf %s {} 2>&1 >&2", "printf %s {} >/dev/null 2>&-", "printf %d {}", "exit {}", "shift {}", "cd {}", "for x in {}; do echo \"$x\"; done",
        ];
        let mut ran = 0;
        for t in followed.iter().chain(UNFOLLOWED) {
            for v in &values {
                let Some(built) = line(t, v) else { continue };
                ran += 1;
                run(&built);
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
