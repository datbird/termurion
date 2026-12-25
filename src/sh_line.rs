//! The `/bin/sh` command line made from a template and the values substituted into it: the
//! macOS and Linux side of `semantic::build_cmd_line`. Each value is quoted for the place it
//! lands in, so it reaches the program as written (iTerm2 escapes values the same way).
//!
//! Threat model: the template is the person's own and trusted; a value comes from terminal
//! output and is not. The guarantee is that, in every POSIX shell, a value is never run as code
//! by a template a reasonable person writes. The evaluator checks below are defense in depth
//! for evaluator builtins named literally or near-literally (quoted, escaped, cased, built from
//! an expansion in the text, or a `~` command word). They do not try to defeat a template that
//! builds a program name from data at run time, such as `echo daer | rev | xargs -I@ env @`, a
//! name read from a file, or a link made under a builtin's name; iTerm2 checks none of this.
//!
//! The scanner fails closed: it quotes only where it follows the template with certainty.
//! Anything else (`${x:-...}`, comments, heredocs, subscripts, assignments, a builtin outside
//! `SAFE_COMMANDS` as a command, a `RUNNABLE` one anywhere, `printf` or `test` with any
//! expansion, a command name made by an expansion) takes only a plain word.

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
/// only under the option rule in `evaluates_words`), with the control words the scanner follows.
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

/// Refused wherever they appear, not only as a command. macOS and Fedora ship `/usr/bin/read`
/// and the rest of POSIX's regular builtins as `/bin/sh` scripts that run `builtin <own name>
/// "$@"` (lowercased on macOS, whose disk ignores case), so `env READ`, `xargs read` or
/// `find -exec /usr/bin/read` reach the bash builtin. `cd` is one of them but evaluates nothing.
/// `builtin`, `exec`, `time` and `coproc` run the words after them.
const RUNNABLE: &[&str] = &[
    "alias", "bg", "command", "fc", "fg", "getopts", "hash", "jobs", "kill", "newgrp", "read", "type", "ulimit", "umask", "unalias", "wait",
    "builtin", "exec", "time", "coproc",
];

/// Builtins with an option that evaluates a name: `printf -v`, `test -v` and `test -R`.
const NAME_OPTIONS: &[&str] = &["printf", "test", "["];

/// Variables whose text the shell evaluates, when assigned or when used.
const SPECIAL_NAMES: &[&str] = &[
    "RANDOM", "SRANDOM", "OPTIND", "OPTERR", "HISTCMD", "SECONDS", "LINENO", "MAILCHECK", "BASHPID", "EPOCHSECONDS", "EPOCHREALTIME", "PS0",
    "PS1", "PS2", "PS3", "PS4", "BASH_ENV", "ENV", "PROMPT_COMMAND", "BASH_ALIASES", "BASH_CMDS",
];

/// The template as the shell reads it when it looks a command up: quoting removed, a quoted
/// character that would be syntax unquoted written as `%`, and each backtick pair as `$( )`. The
/// flag says whether anything outside single quotes expands: `$`, a backtick, a glob, a `~`, or
/// a brace or bracket that is not a word of its own (`{ a; }` and `[ x ]` are commands).
fn unquote(template: &str) -> (String, bool) {
    /// What a `"`, `$(` or backtick opened: inside the last two, commands are read again.
    #[derive(PartialEq)]
    enum Frame {
        Double,
        /// `$(`, with the plain `(` open inside it.
        Sub(u32),
        Tick,
    }
    let chars: Vec<char> = template.chars().collect();
    let edge = |c: Option<&char>| c.is_none_or(|c| " \t\n;&|()".contains(*c));
    let alone = |i: usize| edge(i.checked_sub(1).and_then(|p| chars.get(p))) && edge(chars.get(i + 1));
    let literal = |c: char| if " \t\n;&|()<>`$*?{}~#\\'\"".contains(c) { '%' } else { c };
    let (mut out, mut expands, mut single) = (String::new(), false, false);
    let mut stack = Vec::new();
    let mut i = 0;
    while let Some(&c) = chars.get(i) {
        i += 1;
        if single {
            if c == '\'' {
                single = false;
            } else {
                out.push(literal(c));
            }
            continue;
        }
        let double = stack.last() == Some(&Frame::Double);
        match c {
            // In double quotes a backslash escapes only these; before anything else it is a character.
            '\\' => match chars.get(i) {
                Some(&n) if !double || "$`\"\\\n".contains(n) => {
                    out.push(literal(n));
                    i += 1;
                }
                _ => out.push('%'),
            },
            '"' if double => {
                stack.pop();
            }
            '"' => stack.push(Frame::Double),
            '\'' if !double => single = true,
            '`' => {
                if stack.last() == Some(&Frame::Tick) {
                    stack.pop();
                    out.push_str(")$");
                } else {
                    stack.push(Frame::Tick);
                    out.push_str("$(");
                }
                expands = true;
            }
            '$' => {
                out.push('$');
                expands = true;
                if chars.get(i) == Some(&'(') {
                    i += 1;
                    out.push('(');
                    stack.push(Frame::Sub(0));
                }
            }
            _ if double => out.push(literal(c)),
            '(' => {
                if let Some(Frame::Sub(open)) = stack.last_mut() {
                    *open += 1;
                }
                out.push(c);
            }
            ')' => {
                match stack.last_mut() {
                    Some(Frame::Sub(0)) => {
                        stack.pop();
                    }
                    Some(Frame::Sub(open)) => *open -= 1,
                    _ => {}
                }
                out.push(c);
            }
            '*' | '?' | '~' => {
                out.push(c);
                expands = true;
            }
            '{' | '}' | '[' | ']' => {
                expands |= !alone(i - 1);
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    (out, expands)
}

/// What `evaluates_words` reads off the commands of a template.
struct Commands {
    /// The words in command position.
    names: Vec<String>,
    /// A value comes after an argument that may name a `RUNNABLE` file once expanded, in a
    /// command that may run its arguments (`x=read; env $x {}`).
    runnable_value: bool,
}

/// The commands of `unquote`'s text (assignments and redirections skipped), or None when a
/// command's name is made by an expansion or a value, so it cannot be told. Errs toward calling
/// a word a command.
fn command_words(words: &str) -> Option<Commands> {
    let mut text = words.to_string();
    // `((` holds numbers here (`evaluates_words` checked that), not a command.
    while let Some((before, rest)) = text.split_once("((")
        && let Some((_, after)) = rest.split_once("))")
    {
        text = format!("{before} 0 {after}");
    }
    let cases = text.contains("case");
    let (mut command, mut target, mut around, mut names) = (true, false, Vec::new(), Vec::new());
    // The command word of the simple command being read.
    let mut current: Option<String> = None;
    // `gadget`: the depth of an argument read so far that may name a `RUNNABLE` file, until a
    // separator at that depth ends its command. `pending`: one does once the `$(` at that depth
    // closes (a value inside it is that command's, not the outer one's).
    let (mut gadget, mut pending, mut runnable_value): (Option<usize>, Option<usize>, bool) = (None, None, false);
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
            let is_target = std::mem::take(&mut target);
            if ["if", "then", "else", "elif", "do", "while", "until", "!", "{"].contains(&word.as_str()) {
                command = true;
                current = None;
            } else if !is_target && !descriptor && command && !word.split_once('=').is_some_and(|(n, _)| assignment_name(n)) {
                // A leading `~` with no `/` expands to a whole name (`HOME=eval; ~`).
                if (word != "[" && word.contains([VALUE, '$', '*', '?', '{', '['])) || (word.starts_with('~') && !word.contains('/')) {
                    return None;
                }
                names.push(word.clone());
                current = Some(word.clone());
                command = false;
            } else if !is_target && !descriptor && current.as_deref().is_none_or(|w| !SAFE_COMMANDS.contains(&w)) && may_name_runnable(&word) {
                if c == Some('(') && word.ends_with('$') {
                    pending = Some(around.len());
                } else {
                    gadget = Some(gadget.map_or(around.len(), |g| g.min(around.len())));
                }
            }
            runnable_value |= gadget.is_some() && word.contains(VALUE);
            word.clear();
        }
        match c {
            None => return Some(Commands { names, runnable_value }),
            Some('<' | '>') => {
                // `>&`, `>|`, `<>` and `>>` are one operator; its word is a file or descriptor.
                while chars.next_if(|n| "<>&|".contains(*n)).is_some() {}
                target = true;
            }
            Some('(') => {
                around.push((command, current.take()));
                command = true;
            }
            // In a `case`, the `)` ends a pattern and a command follows.
            Some(')') => {
                let (outer, name) = around.pop().unwrap_or((true, None));
                command = outer || cases;
                current = name;
                if pending == Some(around.len()) {
                    pending = None;
                    gadget = Some(gadget.map_or(around.len(), |g| g.min(around.len())));
                }
            }
            // A new command: an argument of the one before no longer reaches the values after.
            Some(';' | '&' | '|' | '\n') => {
                command = true;
                current = None;
                let depth = around.len();
                gadget = gadget.filter(|&g| g < depth);
                pending = pending.filter(|&p| p < depth);
            }
            _ => {}
        }
    }
}

/// Whether an argument may name one of the `RUNNABLE` files once the shell expands it: each
/// expansion, glob or brace in its last path part stands for any text.
fn may_name_runnable(word: &str) -> bool {
    let last = word.rsplit('/').next().unwrap_or(word);
    if !last.contains(['$', '*', '?', '[', '{', '~']) {
        return false;
    }
    let mut pattern = Vec::new();
    let mut chars = last.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '$' => {
                pattern.push('*');
                if chars.next_if_eq(&'{').is_some() {
                    while chars.next().is_some_and(|n| n != '}') {}
                } else if chars.next_if(|n| "-?#@*$!".contains(*n) || n.is_ascii_digit()).is_none() {
                    while chars.next_if(|n| n.is_ascii_alphanumeric() || *n == '_').is_some() {}
                }
            }
            '{' => {
                let mut open = 1;
                while open > 0
                    && let Some(n) = chars.next()
                {
                    open += i32::from(n == '{') - i32::from(n == '}');
                }
                pattern.push('*');
            }
            '[' => {
                while chars.next().is_some_and(|n| n != ']') {}
                pattern.push('?');
            }
            '*' | '~' | '}' | ']' => pattern.push('*'),
            c => pattern.extend(c.to_lowercase()),
        }
    }
    fn matches(p: &[char], s: &[char]) -> bool {
        match p.split_first() {
            None => s.is_empty(),
            Some(('*', rest)) => (0..=s.len()).any(|i| matches(rest, &s[i..])),
            Some(('?', rest)) => !s.is_empty() && matches(rest, &s[1..]),
            Some((c, rest)) => s.first() == Some(c) && matches(rest, &s[1..]),
        }
    }
    RUNNABLE.iter().any(|name| matches(&pattern, &name.chars().collect::<Vec<_>>()))
}

/// A word's name as a program: the last part of a path, lowercased (macOS's disk ignores case).
fn program_name(word: &str) -> String {
    word.rsplit('/').next().unwrap_or(word).to_lowercase()
}

fn tokens(words: &str) -> impl Iterator<Item = &str> {
    words.split(|c: char| " \t\n;&|()<>".contains(c)).filter(|w| !w.is_empty())
}

/// Whether the template names `printf`, `test` or `[` anywhere (as a command, or a program
/// another one runs).
fn names_options(words: &str) -> bool {
    tokens(words).any(|w| NAME_OPTIONS.contains(&program_name(w).as_str()))
}

/// Whether the template holds something that could evaluate a value again in this shell: then
/// none is quoted. Read off the text, so it errs toward refusing.
///
/// A quoted value reaches its program as one literal word, so it runs only if that program
/// evaluates it. In this shell that is a builtin or keyword, which bash looks up only in command
/// position: there the full list applies. Elsewhere a builtin runs only through a file of its
/// name (`RUNNABLE`), written or made by an expansion. Outside the shell nothing evaluates a word
/// unless the template hands it to a second parser (`sh -c`, `ssh`, `xargs` reading a command),
/// which is the template's own choice, as in iTerm2.
fn evaluates_words(template: &str) -> bool {
    let (words, expands) = unquote(template);
    // Arithmetic over a name evaluates what the variable holds.
    let arithmetic = template.split("((").skip(1).any(|a| a.split("))").next().is_some_and(|b| !b.chars().all(|c| c == VALUE || c.is_ascii_digit() || " \t+-*/%".contains(c))));
    let Some(commands) = command_words(&words) else { return true };
    arithmetic
        || template.contains("[[")
        || template.contains("$[")
        || template.contains("\\\n")
        || commands.names.iter().any(|w| SHELL_WORDS.contains(&w.as_str()) && !SAFE_COMMANDS.contains(&w.as_str()))
        || commands.runnable_value
        || tokens(&words).any(|w| RUNNABLE.contains(&program_name(w).as_str()))
        || words.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| SPECIAL_NAMES.contains(&w))
        // `-v` or `-R`, written, glued to a value or made by any expansion at run time (`${x}v`,
        // `"$@"`, a glob matching a file named `-v`), makes `printf` or `test` evaluate a subscript.
        || (names_options(&words)
            && (expands || tokens(&words).any(|w| w.replace(VALUE, "").contains("-v") || w.replace(VALUE, "").contains("-R") || (w.starts_with('-') && w.contains(VALUE)))))
        // A `case` pattern's `)` would be read as closing a `$(`.
        || (tokens(&words).any(|w| w == "case") && template.contains(')'))
}

/// A word nothing in a shell reads as syntax, wherever it lands.
fn plain(v: &str) -> bool {
    v.chars().all(|c| c.is_alphanumeric() || "_./:,@%+=-".contains(c))
}

/// None (nothing runs) for a value with a control character (a line break would be a second
/// command), or one that needs quoting where the template is not followed.
pub fn build(pieces: &[CmdPiece]) -> Option<String> {
    let template: String = pieces.iter().map(|p| if let CmdPiece::Text(t) = p { t.clone() } else { VALUE.to_string() }).collect();
    let evaluates = evaluates_words(&template);
    // A value that starts with `-` would be an option: `printf -v`, `test -v`, `compgen -C`.
    let options = evaluates || names_options(&unquote(&template).0);
    let mut scan = Scan {
        stack: Vec::new(),
        span: None,
        duplicate: None,
        unsure: evaluates,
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
        assert_eq!(line("[ -f {} ] && b", "x;y").as_deref(), Some("[ -f 'x;y' ] && b"));
        assert_eq!(line("cd {} && b ${HOME} $1 \"c$\"", "x;y").as_deref(), Some("cd 'x;y' && b ${HOME} $1 \"c$\""));
        // A `$` right before a value stays a literal `$`.
        assert_eq!(line("a ${}", "x y").as_deref(), Some("a \\$'x y'"));
        assert_eq!(line("a \"${}\"", "HOME").as_deref(), Some("a \"\\$HOME\""));
        // A closed backtick pair or sum is followed past (only numbers or words inside).
        assert_eq!(line("echo `date` $((1 + 2)) \"`pwd`\" {}", "x;y").as_deref(), Some("echo `date` $((1 + 2)) \"`pwd`\" 'x;y'"));
        // A value inside a `$( )` belongs to its own command, not to the one the output goes to.
        assert_eq!(line("a \"$(b {})\" c", "x;y").as_deref(), Some("a \"$(b 'x;y')\" c"));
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
        // Round 3's re-review: `-v` or `-R` made by an expansion for `printf`, `test` or `[`.
        "x=-; printf ${x}v {} y",
        "x=-; printf \"${x}v\" {} y",
        "x=-; [ ${x}v {} ]",
        "x=-; test \"${x}v\" {}",
        "printf $(echo -)v {} y",
        "printf \"$(echo -)v\" {} y",
        "[ \"$(echo -)v\" {} ]",
        "printf `echo -`v {} y",
        "for o in -; do printf ${o}v {} y; done",
        "x=-; f() { printf ${x}v \"$1\" y; }; f {}",
        "x=-; [ ${x}R {} ]",
        "[ -R {} ]",
        ": -v; printf $_ {} y",
        "set -- -v; printf \"$@\" {} y",
        "f() { printf \"$@\"; }; f -v {} y",
        "f() { printf \"$1$2\" \"$3\" y; }; f - v {}",
        "printf {-v,} {} y",
        "[ {,-v} {} ]",
        "printf -{v,} {} y",
        "printf * {} y",
        "printf [-]v {} y",
        "printf ?v {} y",
        "printf ~-v {} y",
        "'printf' -v {} y",
        "'[' -v {} ]",
        "x=-; env printf ${x}v {} y",
        "x=-; echo x | xargs printf ${x}v {}",
        // A builtin a program runs as a file (macOS's `/usr/bin/read` scripts), in any case or path.
        "echo x | env read {}",
        "echo x | nice read {}",
        "echo x | xargs read {}",
        "echo x | env READ {}",
        "echo x | env Read {}",
        "echo x | READ {}",
        "echo x | /usr/bin/read {}",
        "echo x | env /usr/bin/read {}",
        "echo x | env ./read {}",
        "echo x | env re\\ad {}",
        "find . -name x -exec read {} \\;",
        "timeout 5 read {}",
        "env command printf -v {} x",
        "env COMMAND eval {}",
        "env jobs -x eval {}",
        "env getopts a {}",
        "env wait -p {}",
        "env hash -p /bin/true {}",
        "env type -a {}",
        // A command inside `"$( )"` or backticks in double quotes is still a command.
        "a \"$(eval {})\"",
        "a \"`eval {}`\"",
        "a \"$(b \"$(eval {})\")\"",
        "a \"$( (eval {}) )\"",
        // An argument that names a builtin's file once expanded, before a value.
        "x=read; echo x | env $x {}",
        "echo x | env \"$x\" {}",
        "echo x | env re$y {}",
        "echo x | env ${x}ad {}",
        "echo x | env \"$(echo read)\" {}",
        "echo x | env `echo read` {}",
        "echo x | env /usr/bin/r* {}",
        "echo x | env /usr/bin/rea? {}",
        "echo x | env /usr/bin/[r]ead {}",
        "echo x | env {r,x}ead {}",
        "echo x | env ~ {}",
        "env \"$x\" eval {}",
        "x=command; env $x eval \"$(echo {})\"",
        // Round 4's re-review (C-6): a `~` command word expands to a builtin's name.
        "HOME=eval; ~ {}",
        "OLDPWD=eval; ~- {}",
        "cd /; cd /tmp; OLDPWD=eval; ~- {}",
        "PWD=eval; ~+ {}",
        "HOME=eval; f() { ~ \"$1\"; }; f {}",
        "HOME=read; echo x | ~ {}",
        "HOME=read; echo x | env ~ {}",
        "HOME=printf; ~ -v {} x",
        "HOME=eval; x ; ~ {}",
        "HOME=eval; true && ~ {}",
        "HOME=eval; ( ~ {} )",
        "HOME=eval; echo \"$(~ {})\"",
        "HOME=getopts; ~ a {}",
        "~ {}",
        "~+ {}",
        "~- {}",
        "true | ~ {}",
        "~eval {}",
        // An argument that may name a builtin's file still limits its own command, and a
        // separator inside a `$( )` does not end that command.
        "env $x {}",
        "env $x \"$(true; echo {})\"",
        // A command bash runs from its alias or hash table.
        "BASH_ALIASES[x]=eval\nx {}",
        "BASH_CMDS[x]=/bin/sh\nx -c {}",
    ];

    /// Round 3's ruling: a builtin's name outside command position no longer limits a template,
    /// so the common ones take any value.
    #[test]
    fn a_builtin_name_as_an_argument_takes_any_value() {
        assert_eq!(line("find . -name {}", "a b").as_deref(), Some("find . -name 'a b'"));
        assert_eq!(line("cp {} .", "Bob's file").as_deref(), Some("cp 'Bob'\\''s file' ."));
        assert_eq!(line("grep -r {} . --include=*.rs", "x y").as_deref(), Some("grep -r 'x y' . --include=*.rs"));
        // `~` with a `/` makes a path, never a builtin's name.
        assert_eq!(line("~/bin/tool {}", "x y").as_deref(), Some("~/bin/tool 'x y'"));
        assert_eq!(line("git -C ~/repo show {}", "x y").as_deref(), Some("git -C ~/repo show 'x y'"));
        // An expanded argument limits only its own command.
        assert_eq!(line("ls $x; open {}", "a b").as_deref(), Some("ls $x; open 'a b'"));
        assert_eq!(line("ls $x | wc -l; open {}", "a b").as_deref(), Some("ls $x | wc -l; open 'a b'"));
        assert_eq!(line("ls $x && open {}", "a b").as_deref(), Some("ls $x && open 'a b'"));
        assert_eq!(line("ls $x\nopen {}", "a b").as_deref(), Some("ls $x\nopen 'a b'"));
        // As a command, or a file of its name, it still does.
        for t in [". {}", "env read {}", "/usr/bin/read {}", "READ {}"] {
            assert_eq!(line(t, "a b"), None, "{t}");
        }
    }

    /// The threat model's documented exclusion (see the module comment): a template that builds a
    /// program name from data at run time is the person's own program, and its values are quoted
    /// as usual. This pins the line rather than defending past it.
    #[test]
    fn a_program_name_from_data_is_outside_the_checks() {
        assert_eq!(line("echo daer | rev | xargs -I@ env @ {}", "a b").as_deref(), Some("echo daer | rev | xargs -I@ env @ 'a b'"));
    }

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
        // A value that starts with `-` is an option where the template already evaluates.
        for t in ["compgen {} x", "echo a | mapfile {} -c1 x", "compgen -A function {} x", "eval {}", "printf {}", "[ {} ]"] {
            assert_eq!(line(t, "-Ctouch"), None, "{t}");
        }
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
        for t in [
            "printf {} {} x", "[ {} {} ]", "test {} {}", "[ -n x -a {} {} ]", "printf \"{}\" '{}' x", "printf -{} {} x", "test -{} {}", "{} {}", "x={}; printf $x {}",
            "x=-; printf ${x}{} {} y", "x=-{}; printf \"$x\" {} y", "x=-{}; [ \"$x\" {} ]", "x={}; printf \"-$x\" {} y", ": {}; printf $_ {} y", ": -{}; printf $_ {} y",
        ] {
            for first in ["-v", "v", "eval", "-", "", "-R", "R"] {
                for second in &values {
                    let Some(built) = fill(t, &[first, second]) else { continue };
                    run(&built);
                }
            }
        }
        let followed = [
            "printf %s {}", "printf %s \"{}\"", "printf %s '{}'", "echo \"$(echo {})\"", "(printf %s {})", "[ -n {} ] && true",
            "x=1; echo \"${x}{}\"", "echo \"a$\"{}", "echo `date` {}", "echo $((1+1)) {}", "echo \"`pwd`\" \"{}\"", "printf %s {} 2>&1 >&2", "printf %s {} >/dev/null 2>&-", "printf %d {}", "exit {}", "shift {}", "cd {}", "for x in {}; do echo \"$x\"; done",
            // A builtin's name as an argument, not a command: nothing runs it.
            "find . -name {}", "find . -name {} -print", "cp {} .", "ls -d . {}", "echo eval source {}", "env . {}", "printf '%s\\n' {}",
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
        // With an expansion `printf` takes only plain words (its `-v` could be made at run time).
        for t in ["printf %s {}", "printf %s \"{}\"", "printf %s '{}'", "/bin/echo -n \"$(/bin/echo -n {})\""] {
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
