//! What a Claude Code hook `command` refers to (iTerm2 `CCStatusHookCommand`, 7c0477c87, cf33c462d,
//! 911c38938). Claude Code never inspects a hook's command: it hands it to a shell. So people write
//! `$HOME/.config/termurion/cc-status`, `~/...`, or a wrapper such as
//! `[ -x "$HOME/x/cc-status" ] || exit 0; exec "$HOME/x/cc-status"`. This splits a command into
//! words roughly the way sh does and finds the words that run the hook: a path whose last part is
//! `cc-status` (or `cc-status.exe`), and `it2 handle-agent-hook`. Install, uninstall and the health
//! check all ask it, so they agree on which entries are ours.
//!
//! Nothing here runs code: `$(...)` and backticks are never evaluated, a word that needs them
//! cannot be resolved, and an unresolvable hook counts as working (a false alarm at every launch is
//! worse than missing a rare real breakage).

use std::collections::BTreeMap;

const NAME: &str = "cc-status";
const IT2: &str = "it2";
const SUBCOMMAND: &str = "handle-agent-hook";

/// Programs that only test, look up a program, or exit, as in `[ -x ... ] || exit 0`. `fi` ends an
/// `if`, whose other keywords keep command position.
const GUARDS: [&str; 9] = ["[", "[[", "test", "true", "false", ":", "exit", "type", "which"];

#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    Literal(String),
    /// `$NAME` or `${NAME}`.
    Variable(String),
    /// An unquoted `~` at the start of a word, before `/` or the end of the word.
    Home,
    /// Needs the shell but runs nothing: `${...}` with operators, `$@`, `$?`, `~user`.
    Unsupported,
    /// `$(...)` or backticks, which run a command.
    Substitution,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Word {
    parts: Vec<Part>,
    /// The name of the program a simple command runs (not an argument or a redirection target).
    is_command: bool,
    /// Follows a redirection operator, as in `> file`.
    is_redirect_target: bool,
    /// Which simple command the word belongs to.
    command_index: usize,
}

impl Word {
    fn append(&mut self, text: &str) {
        if let Some(Part::Literal(last)) = self.parts.last_mut() {
            last.push_str(text);
        } else {
            self.parts.push(Part::Literal(text.to_string()));
        }
    }

    /// The literal text after the last non-literal part.
    fn literal_tail(&self) -> &str {
        match self.parts.last() {
            Some(Part::Literal(t)) => t,
            _ => "",
        }
    }

    fn is_only(&self, text: &str) -> bool {
        matches!(self.parts.as_slice(), [Part::Literal(t)] if t == text)
    }
}

/// How a word that names the hook resolves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Executable(String),
    /// An absolute path that is not a program, so the hook would fail.
    NotExecutable(String),
    /// Command substitution, an unset variable, a relative path, a name missing from PATH.
    Unresolvable,
}

/// Absolute on any OS: `/x`, `\\h\s`, `C:/x`, `C:\x`.
pub fn is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    p.starts_with('/') || p.starts_with('\\') || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
}

fn base_name(text: &str) -> &str {
    text.rsplit(['/', '\\']).next().unwrap_or(text)
}

fn has_separator(text: &str) -> bool {
    text.contains(['/', '\\'])
}

fn is_hook_name(base: &str) -> bool {
    let b = base.to_ascii_lowercase();
    b == NAME || b == "cc-status.exe"
}

fn is_it2_name(base: &str) -> bool {
    let b = base.to_ascii_lowercase();
    b == IT2 || b == "it2.exe"
}

fn words_in(command: &str) -> Vec<Word> {
    Lexer::new(command).lex()
}

/// Whether the word at `index` refers to the hook: it names cc-status, or it is the program of a
/// simple command that runs it2 with `handle-agent-hook` as its first argument.
fn names_hook(index: usize, words: &[Word]) -> bool {
    let word = &words[index];
    if names_cc_status(word) {
        return true;
    }
    if !word.is_command || word.is_redirect_target || keeps_command_position(word) {
        return false;
    }
    let tail = word.literal_tail();
    let names_it2 = (word.parts.len() == 1 && is_it2_name(tail) && !has_separator(tail)) || (has_separator(tail) && is_it2_name(base_name(tail)));
    if !names_it2 {
        return false;
    }
    words.get(index + 1).is_some_and(|next| next.command_index == word.command_index && !next.is_redirect_target && next.is_only(SUBCOMMAND))
}

fn names_cc_status(word: &Word) -> bool {
    // `> /tmp/cc-status` writes a file of that name; it does not run it.
    if word.is_redirect_target {
        return false;
    }
    let tail = word.literal_tail();
    if word.parts.len() == 1 && !has_separator(tail) && is_hook_name(tail) {
        // A bare name is found through PATH; as an argument (`notify cc-status`) it is only text.
        return word.is_command;
    }
    has_separator(tail) && is_hook_name(base_name(tail))
}

fn hook_words(command: &str) -> Vec<Word> {
    let words = words_in(command);
    (0..words.len()).filter(|i| names_hook(*i, &words)).map(|i| words[i].clone()).collect()
}

/// Whether any word of `command` names the hook.
pub fn refers_to_hook(command: &str) -> bool {
    let words = words_in(command);
    (0..words.len()).any(|i| names_hook(i, &words))
}

/// True when running the hook is all `command` does, apart from the guards in a wrapper. Uninstall
/// removes, and Reinstall replaces, only such commands, so `cc-status && notify` keeps working.
pub fn runs_only_hook(command: &str) -> bool {
    let words = words_in(command);
    if !(0..words.len()).any(|i| names_hook(i, &words)) {
        return false;
    }
    let mut groups: BTreeMap<usize, Vec<Word>> = BTreeMap::new();
    for w in words {
        groups.entry(w.command_index).or_default().push(w);
    }
    groups.values().all(|g| runs_hook_or_guard(g))
}

fn runs_hook_or_guard(words: &[Word]) -> bool {
    // Command substitution outside the hook's own path runs the user's code.
    let substitutes = (0..words.len()).any(|i| !names_hook(i, words) && words[i].parts.contains(&Part::Substitution));
    if substitutes {
        return false;
    }
    let program = words.iter().position(|w| w.is_command && !keeps_command_position(w));
    if let Some(p) = program
        && names_hook(p, words)
    {
        return true;
    }
    // A guard's redirections may only discard output or duplicate a descriptor.
    let writes_file = words.iter().any(|w| w.is_redirect_target && !(w.is_only("/dev/null") || is_descriptor(w)));
    if writes_file {
        return false;
    }
    // Only assignments, redirections and keywords, as in `exec 2>/dev/null`.
    let Some(p) = program else { return true };
    let program = &words[p];
    if program.parts.len() != 1 {
        return false;
    }
    let text = program.literal_tail();
    if p > 0 && words[p - 1].is_only("command") && (text == "-v" || text == "-V") {
        return true;
    }
    GUARDS.contains(&text) || text == "fi"
}

/// True when `command` is a form an installer writes, which a reinstall may replace whatever it
/// points at: one absolute path (quoted or not), or `"<absolute path>" handle-agent-hook`
/// optionally with `--agent codex`.
pub fn is_installer_form(command: &str) -> bool {
    let words = words_in(command);
    if words.len() == 1 && words[0].parts.len() == 1 {
        return matches!(&words[0].parts[0], Part::Literal(t) if is_absolute(t) && !t.chars().any(char::is_control));
    }
    if words.len() < 2 || !words.iter().all(|w| w.command_index == 0 && !w.is_redirect_target && w.parts.len() == 1) {
        return false;
    }
    let Part::Literal(path) = &words[0].parts[0] else { return false };
    if !is_absolute(path) || !command.starts_with(&format!("\"{path}\" ")) || !words[1].is_only(SUBCOMMAND) {
        return false;
    }
    let rest: Vec<&str> = words[2..].iter().map(Word::literal_tail).collect();
    rest.is_empty() || rest == ["--agent", "codex"]
}

fn expanded(word: &Word, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut path = String::new();
    for part in &word.parts {
        match part {
            Part::Literal(t) => path.push_str(t),
            Part::Variable(v) => path.push_str(&env(v)?),
            Part::Home => {
                let home = env("HOME").filter(|h| !h.is_empty()).or_else(|| env("USERPROFILE").filter(|h| !h.is_empty()))?;
                path.push_str(&home);
            }
            Part::Unsupported | Part::Substitution => return None,
        }
    }
    Some(path)
}

fn resolve(word: &Word, env: &dyn Fn(&str) -> Option<String>, is_executable: &dyn Fn(&str) -> bool) -> Resolution {
    let Some(path) = expanded(word, env) else { return Resolution::Unresolvable };
    if !has_separator(&path) && (is_hook_name(&path) || is_it2_name(&path)) {
        // sh searches PATH for a name with no slash. A miss proves nothing: Claude Code's PATH may
        // differ from ours, and an empty or relative entry makes sh search places we cannot check.
        let list = env("PATH").unwrap_or_default();
        let sep = if list.contains(';') { ';' } else { ':' };
        for dir in list.split(sep).filter(|d| is_absolute(d)) {
            let candidate = format!("{}/{path}", dir.trim_end_matches(['/', '\\']));
            if is_executable(&candidate) {
                return Resolution::Executable(candidate);
            }
        }
        return Resolution::Unresolvable;
    }
    // Relative to Claude Code's project folder: unknowable here.
    if !is_absolute(&path) {
        return Resolution::Unresolvable;
    }
    if is_executable(&path) { Resolution::Executable(path) } else { Resolution::NotExecutable(path) }
}

/// The resolution of every word of `command` that names the hook, in order.
pub fn resolutions(command: &str, env: &dyn Fn(&str) -> Option<String>, is_executable: &dyn Fn(&str) -> bool) -> Vec<Resolution> {
    hook_words(command).iter().map(|w| resolve(w, env, is_executable)).collect()
}

fn ends_word(c: char) -> bool {
    " \t\n;|&()<>".contains(c)
}

fn is_name(s: &str) -> bool {
    let mut it = s.chars();
    matches!(it.next(), Some(c) if c == '_' || c.is_ascii_alphabetic()) && it.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn is_digits(p: &Part) -> bool {
    matches!(p, Part::Literal(t) if !t.is_empty() && t.chars().all(|c| c.is_ascii_digit()))
}

/// A redirection target that names a descriptor, as in `2>&1`, or closes one (`>&-`).
fn is_descriptor(w: &Word) -> bool {
    w.is_only("-") || (w.parts.len() == 1 && is_digits(&w.parts[0]))
}

/// Words after which the next word is still the command.
fn keeps_command_position(word: &Word) -> bool {
    let Some(Part::Literal(text)) = word.parts.first() else { return false };
    if word.parts.len() == 1 && ["exec", "command", "if", "then", "elif", "else", "!"].contains(&text.as_str()) {
        return true;
    }
    text.find('=').is_some_and(|e| is_name(&text[..e]))
}

/// `body` is the text of `$((...))` from the first `(` up to, not including, the last `)`. True when
/// it is arithmetic that runs nothing: sh reads `$((` as arithmetic only when it ends with an
/// adjacent `))`, otherwise it is a subshell in a command substitution. Nested parentheses and
/// backticks count as running something, which errs toward keeping a hook.
fn is_plain_arithmetic(body: &str) -> bool {
    let inner: String = body.chars().skip(2).collect();
    if inner.contains('(') || body.contains('`') {
        return false;
    }
    match inner.find(')') {
        Some(close) => close + 1 == inner.len(),
        None => false,
    }
}

struct Lexer {
    chars: Vec<char>,
    i: usize,
    result: Vec<Word>,
    current: Option<Word>,
    expecting_command: bool,
    expecting_redirect_target: bool,
    command_index: usize,
}

impl Lexer {
    fn new(command: &str) -> Lexer {
        Lexer { chars: command.chars().collect(), i: 0, result: Vec::new(), current: None, expecting_command: true, expecting_redirect_target: false, command_index: 0 }
    }

    fn lex(mut self) -> Vec<Word> {
        let n = self.chars.len();
        while self.i < n {
            let c = self.chars[self.i];
            match c {
                ' ' | '\t' => {
                    self.finish_word();
                    self.i += 1;
                }
                // bash's `&>file` redirects stdout and stderr; it is not `&` then `>file`.
                '&' if self.chars.get(self.i + 1) == Some(&'>') => {
                    self.finish_word();
                    self.i += 2;
                    while self.i < n && self.chars[self.i] == '>' {
                        self.i += 1;
                    }
                    self.expecting_redirect_target = true;
                }
                '\n' | ';' | '|' | '&' | '(' => {
                    self.finish_word();
                    self.i += 1;
                    self.command_index += 1;
                    self.expecting_command = true;
                    self.expecting_redirect_target = false;
                }
                ')' => {
                    self.finish_word();
                    self.i += 1;
                    self.command_index += 1;
                    self.expecting_command = false;
                }
                '<' | '>' => {
                    // A descriptor written before the operator (`2>`) is not a command.
                    if let Some(w) = self.current.as_mut()
                        && w.parts.iter().all(is_digits)
                    {
                        w.is_command = false;
                    }
                    self.finish_word();
                    self.i += 1;
                    while self.i < n && "<>&|".contains(self.chars[self.i]) {
                        self.i += 1;
                    }
                    self.expecting_redirect_target = true;
                }
                '#' if self.current.is_none() => {
                    while self.i < n && self.chars[self.i] != '\n' {
                        self.i += 1;
                    }
                }
                '\'' => {
                    self.i += 1;
                    let mut text = String::new();
                    while self.i < n && self.chars[self.i] != '\'' {
                        text.push(self.chars[self.i]);
                        self.i += 1;
                    }
                    self.i += 1;
                    self.append_literal(&text);
                }
                '"' => {
                    self.i += 1;
                    self.lex_double_quoted();
                }
                '\\' => {
                    if self.i + 1 < n {
                        if self.chars[self.i + 1] != '\n' {
                            let next = self.chars[self.i + 1].to_string();
                            self.append_literal(&next);
                        }
                        self.i += 2;
                    } else {
                        self.append_literal("\\");
                        self.i += 1;
                    }
                }
                '~' if self.current.is_none() => {
                    self.i += 1;
                    if self.i == n || self.chars[self.i] == '/' || ends_word(self.chars[self.i]) {
                        self.append_part(Part::Home);
                    } else {
                        self.append_part(Part::Unsupported);
                    }
                }
                '$' => self.lex_dollar(),
                '`' => {
                    self.skip_backticks();
                    self.append_part(Part::Substitution);
                }
                _ => {
                    self.append_literal(&c.to_string());
                    self.i += 1;
                }
            }
        }
        self.finish_word();
        self.result
    }

    fn lex_double_quoted(&mut self) {
        let n = self.chars.len();
        let mut text = String::new();
        while self.i < n && self.chars[self.i] != '"' {
            let c = self.chars[self.i];
            if c == '\\' && self.i + 1 < n && "$`\"\\\n".contains(self.chars[self.i + 1]) {
                if self.chars[self.i + 1] != '\n' {
                    text.push(self.chars[self.i + 1]);
                }
                self.i += 2;
            } else if c == '$' || c == '`' {
                self.append_literal(&text);
                text.clear();
                if c == '$' {
                    self.lex_dollar();
                } else {
                    self.skip_backticks();
                    self.append_part(Part::Substitution);
                }
            } else {
                text.push(c);
                self.i += 1;
            }
        }
        self.i += 1;
        // Always appended, so that "" is still an (empty) word.
        self.append_literal(&text);
    }

    /// On entry `chars[i]` is `$`.
    fn lex_dollar(&mut self) {
        let n = self.chars.len();
        self.i += 1;
        if self.i >= n {
            self.append_literal("$");
            return;
        }
        let c = self.chars[self.i];
        if c == '{' {
            self.i += 1;
            let mut body = String::new();
            while self.i < n && self.chars[self.i] != '}' {
                body.push(self.chars[self.i]);
                self.i += 1;
            }
            self.i += 1;
            if is_name(&body) {
                self.append_part(Part::Variable(body));
            } else if body.contains("$(") || body.contains('`') {
                self.append_part(Part::Substitution);
            } else {
                self.append_part(Part::Unsupported);
            }
        } else if c == '(' {
            let arithmetic = self.chars.get(self.i + 1) == Some(&'(');
            let mut body = String::new();
            let mut depth = 0i32;
            while self.i < n {
                if self.chars[self.i] == '(' {
                    depth += 1;
                } else if self.chars[self.i] == ')' {
                    depth -= 1;
                    if depth == 0 {
                        self.i += 1;
                        break;
                    }
                }
                body.push(self.chars[self.i]);
                self.i += 1;
            }
            self.append_part(if arithmetic && is_plain_arithmetic(&body) { Part::Unsupported } else { Part::Substitution });
        } else if c == '_' || c.is_ascii_alphabetic() {
            let mut name = String::new();
            while self.i < n && (self.chars[self.i] == '_' || self.chars[self.i].is_ascii_alphanumeric()) {
                name.push(self.chars[self.i]);
                self.i += 1;
            }
            self.append_part(Part::Variable(name));
        } else if c.is_ascii_digit() || "?$!#*@-".contains(c) {
            self.i += 1;
            self.append_part(Part::Unsupported);
        } else {
            self.append_literal("$");
        }
    }

    /// On entry `chars[i]` is a backtick. Consumes through the closing one.
    fn skip_backticks(&mut self) {
        let n = self.chars.len();
        self.i += 1;
        while self.i < n && self.chars[self.i] != '`' {
            self.i += if self.chars[self.i] == '\\' { 2 } else { 1 };
        }
        self.i += 1;
    }

    fn word(&mut self) -> &mut Word {
        let (command, target, index) = (self.expecting_command && !self.expecting_redirect_target, self.expecting_redirect_target, self.command_index);
        self.current.get_or_insert_with(|| Word { parts: Vec::new(), is_command: command, is_redirect_target: target, command_index: index })
    }

    fn append_literal(&mut self, text: &str) {
        self.word().append(text);
    }

    fn append_part(&mut self, part: Part) {
        self.word().parts.push(part);
    }

    fn finish_word(&mut self) {
        if let Some(w) = self.current.take() {
            if self.expecting_redirect_target {
                // The target does not change whether a command is still expected.
                self.expecting_redirect_target = false;
            } else if w.is_command {
                // After an assignment (`FOO=bar cmd`) or exec, the next word is still the command.
                self.expecting_command = keeps_command_position(&w);
            }
            self.result.push(w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home_env(name: &str) -> Option<String> {
        match name {
            "HOME" => Some("/home/u".to_string()),
            "PATH" => Some("/usr/bin:/home/u/bin".to_string()),
            _ => None,
        }
    }

    #[test]
    fn the_forms_people_write_are_recognized() {
        for yes in [
            "/opt/t/cc-status",
            "\"/opt/t/cc-status\"",
            "\"C:/Program Files/Termurion/cc-status.exe\"",
            "$HOME/.config/termurion/cc-status",
            "\"$HOME/.config/termurion/cc-status\"",
            "~/.config/termurion/cc-status",
            "${HOME}/x/cc-status",
            "cc-status",
            "[ -x \"$HOME/x/cc-status\" ] || exit 0; exec \"$HOME/x/cc-status\"",
            "\"/opt/t/it2\" handle-agent-hook",
            "\"/opt/t/it2\" handle-agent-hook --agent codex",
            "it2 handle-agent-hook",
        ] {
            assert!(refers_to_hook(yes), "{yes}");
        }
        for no in ["", "echo cc-status", "cc-status-old", "echo done > /tmp/cc-status", "it2 session list", "/opt/it2", "notify cc-status", "ls ~/cc-status.d"] {
            assert!(!refers_to_hook(no), "{no}");
        }
    }

    #[test]
    fn resolution_expands_home_and_variables_and_never_runs_code() {
        let exec = |p: &str| p == "/home/u/.config/termurion/cc-status" || p == "/usr/bin/cc-status";
        assert_eq!(resolutions("$HOME/.config/termurion/cc-status", &home_env, &exec), [Resolution::Executable("/home/u/.config/termurion/cc-status".into())]);
        assert_eq!(resolutions("~/.config/termurion/cc-status", &home_env, &exec), [Resolution::Executable("/home/u/.config/termurion/cc-status".into())]);
        assert_eq!(resolutions("\"/gone/cc-status\"", &home_env, &exec), [Resolution::NotExecutable("/gone/cc-status".into())]);
        assert_eq!(resolutions("cc-status", &home_env, &exec), [Resolution::Executable("/usr/bin/cc-status".into())]);
        assert_eq!(resolutions("cc-status", &home_env, &|_| false), [Resolution::Unresolvable], "a bare name that PATH misses is not proof");
        assert_eq!(resolutions("$(echo /x)/cc-status", &home_env, &exec), [Resolution::Unresolvable]);
        assert_eq!(resolutions("$UNSET/cc-status", &home_env, &exec), [Resolution::Unresolvable]);
        assert_eq!(resolutions("rel/cc-status", &home_env, &exec), [Resolution::Unresolvable]);
        assert!(resolutions("echo hi", &home_env, &exec).is_empty());
    }

    #[test]
    fn a_wrapper_that_only_guards_runs_only_the_hook() {
        assert!(runs_only_hook("[ -x \"$HOME/x/cc-status\" ] || exit 0; exec \"$HOME/x/cc-status\""));
        assert!(runs_only_hook("\"/opt/t/cc-status\""));
        assert!(runs_only_hook("command -v cc-status >/dev/null 2>&1 && cc-status"));
        assert!(runs_only_hook("\"/opt/t/it2\" handle-agent-hook"));
        for more in ["/opt/t/cc-status && say done", "/opt/t/cc-status; notify", "echo done > /tmp/cc-status", "$(notify) /opt/t/cc-status", ": > /tmp/marker; /opt/t/cc-status", "/opt/t/cc-status\nrm -rf /x"] {
            assert!(!runs_only_hook(more), "{more}");
        }
        assert!(runs_only_hook("/opt/t/cc-status \"$@\""), "special parameters run nothing");
        assert!(runs_only_hook("/opt/t/cc-status $((1+2))"), "plain arithmetic runs nothing");
        assert!(!runs_only_hook("/opt/t/cc-status $(date)"));
    }

    #[test]
    fn the_installers_own_forms_are_known() {
        for yes in ["/opt/t/cc-status", "\"/opt/t/cc-status\"", "\"C:/P F/cc-status.exe\"", "\"/opt/t/it2\" handle-agent-hook", "\"/opt/t/it2\" handle-agent-hook --agent codex"] {
            assert!(is_installer_form(yes), "{yes}");
        }
        for no in ["$HOME/x/cc-status", "~/x/cc-status", "\"/opt/t/it2\" handle-agent-hook extra", "/opt/t/cc-status && x", "cc-status", "/opt/t/it2 handle-agent-hook"] {
            assert!(!is_installer_form(no), "{no}");
        }
    }
}
