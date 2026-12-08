//! ssh's command line as iTerm2 reads it (`PSA:116-192`): the shell word splitter
//! (`NS:506-596`), the parsed arguments, the SSH identity (`SSHIdentity.swift:24-44`) and a
//! read-only ssh_config HostName finder (`iTermHostnameFinder.swift:10-19`).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

/// The escapes componentsInShellCommand adds (`NS:439-446`); they apply quoted or not.
fn named_escape(c: char) -> Option<char> {
    match c {
        'n' => Some('\n'),
        'a' => Some('\u{7}'),
        't' => Some('\t'),
        'r' => Some('\r'),
        _ => None,
    }
}

/// iTerm2's componentsInShellCommand (`NS:506-596`) without its tilde expansion (Decision:
/// iTerm2 expands an unquoted `~` with the LOCAL home, which means nothing on the remote).
pub fn shell_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut single, mut double, mut escape) = (false, false, false);
    let mut word = String::new();
    let mut first = true;
    // None is the end of the string, which acts as whitespace.
    for c in s.chars().map(|c| Some(if c == '\0' { ' ' } else { c })).chain([None]) {
        if c.is_none() {
            escape = false;
        }
        if c == Some('\\') && !escape {
            escape = true;
            continue;
        }
        if escape {
            let c = c.unwrap_or('\0');
            first = false;
            escape = false;
            if let Some(e) = named_escape(c) {
                word.push(e);
            } else if double {
                if c != '"' && c != '\\' {
                    word.push('\\');
                }
                word.push(c);
            } else if single {
                // `\'` is a backslash and the quote is consumed (`NS:548-553`).
                word.push('\\');
                if c != '\'' {
                    word.push(c);
                }
            } else {
                word.push(c);
            }
            continue;
        }
        if c == Some('"') && !single {
            double = !double;
            first = false;
            continue;
        }
        if c == Some('\'') && !double {
            single = !single;
            first = false;
            continue;
        }
        if c.is_none() {
            single = false;
            double = false;
        }
        if !single && !double && c.is_none_or(char::is_whitespace) {
            if !first {
                out.push(std::mem::take(&mut word));
                first = true;
            }
            continue;
        }
        first = false;
        word.extend(c);
    }
    out
}

/// Decodes `it2ssh`'s `printf %q` output at the byte level and normalizes it into UTF-8
/// shell-quoted words (`SSHHookArguments.normalizedArguments`, `e6e13ee0b`). Returns `None` if
/// shell quoting is malformed or any decoded word is invalid UTF-8 (or contains NUL).
pub fn normalized_arguments(bytes: &[u8]) -> Option<String> {
    let words = ShellQuotedWordDecoder::new(bytes).decode()?;
    let mut strings = Vec::with_capacity(words.len());
    for word in words {
        if word.contains(&0) {
            return None;
        }
        strings.push(String::from_utf8(word).ok()?);
    }
    Some(quote_normalized_words(&strings))
}

/// Formats normalized arguments for display in a banner: control characters under U+0100 become
/// `\xXX` (`SSHHookArguments.displayString`, `e6e13ee0b`).
pub fn display_string(normalized: &str) -> String {
    let mut result = String::with_capacity(normalized.len());
    for ch in normalized.chars() {
        let code = ch as u32;
        if ch.is_control() && code < 0x100 {
            result.push_str(&format!("\\x{code:02X}"));
        } else {
            result.push(ch);
        }
    }
    result
}

/// Requotes validated UTF-8 words so `shell_words` and `bash` split them back identically.
pub fn quote_normalized_words(words: &[String]) -> String {
    words.iter().map(|w| quote_normalized_word(w)).collect::<Vec<_>>().join(" ")
}

fn quote_normalized_word(word: &str) -> String {
    if word.is_empty() {
        return "''".to_string();
    }
    let mut out = String::with_capacity(word.len());
    for ch in word.chars() {
        if ch == '\n' {
            out.push_str("'\n'");
            continue;
        }
        if needs_normalized_escaping(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn needs_normalized_escaping(ch: char) -> bool {
    if ch.is_ascii() {
        return !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | ':' | '=' | '@' | ',' | '+' | '%'));
    }
    ch.is_whitespace() || ch.is_control()
}

struct ShellQuotedWordDecoder<'a> {
    bytes: &'a [u8],
    i: usize,
}

impl<'a> ShellQuotedWordDecoder<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, i: 0 }
    }

    fn decode(&mut self) -> Option<Vec<Vec<u8>>> {
        let mut words = Vec::new();
        let mut current = Vec::new();
        let mut in_word = false;
        while self.i < self.bytes.len() {
            let c = self.bytes[self.i];
            if matches!(c, b' ' | b'\t' | b'\n') {
                if in_word {
                    words.push(std::mem::take(&mut current));
                    in_word = false;
                }
                self.i += 1;
                continue;
            }
            if c == b'\\' && self.i + 1 < self.bytes.len() && self.bytes[self.i + 1] == b'\n' {
                self.i += 2;
                continue;
            }
            in_word = true;
            match c {
                b'\\' => {
                    if self.i + 1 < self.bytes.len() {
                        current.push(self.bytes[self.i + 1]);
                        self.i += 2;
                    } else {
                        current.push(c);
                        self.i += 1;
                    }
                }
                b'\'' => {
                    let rel = self.bytes[self.i + 1..].iter().position(|&b| b == b'\'')?;
                    let end = self.i + 1 + rel;
                    current.extend_from_slice(&self.bytes[self.i + 1..end]);
                    self.i = end + 1;
                }
                b'"' => {
                    self.i += 1;
                    if !self.decode_double_quoted(&mut current) {
                        return None;
                    }
                }
                b'$' if self.i + 1 < self.bytes.len() && self.bytes[self.i + 1] == b'\'' => {
                    self.i += 2;
                    if !self.decode_ansic(&mut current) {
                        return None;
                    }
                }
                _ => {
                    current.push(c);
                    self.i += 1;
                }
            }
        }
        if in_word {
            words.push(current);
        }
        Some(words)
    }

    fn decode_double_quoted(&mut self, current: &mut Vec<u8>) -> bool {
        while self.i < self.bytes.len() {
            let c = self.bytes[self.i];
            if c == b'"' {
                self.i += 1;
                return true;
            }
            if c == b'\\'
                && self.i + 1 < self.bytes.len()
                && matches!(self.bytes[self.i + 1], b'$' | b'`' | b'"' | b'\\' | b'\n')
            {
                if self.bytes[self.i + 1] != b'\n' {
                    current.push(self.bytes[self.i + 1]);
                }
                self.i += 2;
                continue;
            }
            current.push(c);
            self.i += 1;
        }
        false
    }

    fn decode_ansic(&mut self, current: &mut Vec<u8>) -> bool {
        while self.i < self.bytes.len() {
            let c = self.bytes[self.i];
            if c == b'\'' {
                self.i += 1;
                return true;
            }
            if c != b'\\' || self.i + 1 >= self.bytes.len() {
                current.push(c);
                self.i += 1;
                continue;
            }
            let e = self.bytes[self.i + 1];
            self.i += 2;
            match e {
                b'a' => current.push(0x07),
                b'b' => current.push(0x08),
                b'e' | b'E' => current.push(0x1b),
                b'f' => current.push(0x0c),
                b'n' => current.push(0x0a),
                b'r' => current.push(0x0d),
                b't' => current.push(0x09),
                b'v' => current.push(0x0b),
                b'\\' | b'\'' | b'"' | b'?' => current.push(e),
                b'0'..=b'7' => {
                    let mut value = u32::from(e - b'0');
                    let mut digits = 1;
                    while digits < 3 && self.i < self.bytes.len() && (b'0'..=b'7').contains(&self.bytes[self.i]) {
                        value = value * 8 + u32::from(self.bytes[self.i] - b'0');
                        self.i += 1;
                        digits += 1;
                    }
                    current.push((value & 0xff) as u8);
                }
                b'x' => {
                    if let Some(value) = self.scan_hex(2) {
                        current.push(value as u8);
                    } else {
                        current.extend_from_slice(&[b'\\', e]);
                    }
                }
                b'u' | b'U' => {
                    let max_digits = if e == b'u' { 4 } else { 8 };
                    if let Some(ch) = self.scan_hex(max_digits).and_then(char::from_u32) {
                        let mut buf = [0u8; 4];
                        current.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    } else {
                        current.extend_from_slice(&[b'\\', e]);
                    }
                }
                b'c' => {
                    if self.i < self.bytes.len() {
                        current.push(self.bytes[self.i] & 0x1f);
                        self.i += 1;
                    } else {
                        current.extend_from_slice(&[b'\\', e]);
                    }
                }
                _ => current.extend_from_slice(&[b'\\', e]),
            }
        }
        false
    }

    fn scan_hex(&mut self, max_digits: usize) -> Option<u32> {
        let mut value = 0u32;
        let mut digits = 0;
        while digits < max_digits && self.i < self.bytes.len() {
            let Some(digit) = (self.bytes[self.i] as char).to_digit(16) else { break };
            value = value * 16 + digit;
            self.i += 1;
            digits += 1;
        }
        (digits > 0).then_some(value)
    }
}

/// Resolved fields from `ssh_config` (`SSHHostConfig` / `SSHDestination`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedHost {
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<String>,
}

/// Maps the destination ssh was given to the host (and config fields) it connects to.
pub trait HostnameFinder {
    fn hostname(&self, host: &str) -> String;

    fn resolve(&self, host: &str, _user: Option<&str>, _port: Option<u16>, _remote_command: Option<&str>) -> ResolvedHost {
        ResolvedHost { hostname: Some(self.hostname(host)), ..Default::default() }
    }
}

/// No ssh_config: every host is its own hostname.
pub struct NoConfig;

impl HostnameFinder for NoConfig {
    fn hostname(&self, host: &str) -> String {
        host.to_string()
    }
}

/// Maximum `Include` nesting depth (matching OpenSSH `MAX_INCLUDE_DEPTH`).
pub const MAX_INCLUDE_DEPTH: usize = 16;
/// Maximum total files opened via `Include` in a single resolve pass.
pub const MAX_INCLUDED_FILES: usize = 128;
/// Maximum bytes read from any single ssh_config file.
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum directory entries inspected in a single wildcard glob segment.
const MAX_GLOB_ENTRIES: usize = 4096;
/// Maximum total filesystem entries/directories visited across a single recursive `Include` glob.
const MAX_GLOB_VISITED: usize = 4096;
/// Maximum length of a single pattern in `match_pattern_list` (OpenSSH 1023-byte buffer).
const MAX_MATCH_PATTERN_LEN: usize = 1022;

/// One top-level `ssh_config` file to consult (`SSHConfigFile`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigFile {
    pub path: PathBuf,
    pub is_user_config: bool,
}

/// Local environment and config roots used by `Include` and `Match` (`SSHConfigResolver.LocalSystem`).
#[derive(Clone, Debug, Default)]
pub struct LocalSystem {
    pub home_dir: Option<PathBuf>,
    pub user_ssh_dir: Option<PathBuf>,
    pub system_config_dir: Option<PathBuf>,
    pub local_user: String,
    pub local_hostname: String,
    pub environment: HashMap<String, String>,
    pub use_process_env: bool,
}

impl LocalSystem {
    pub fn current() -> Self {
        let home_dir = crate::platform::paths::home_dir();
        let user_ssh_dir = home_dir.as_ref().map(|h| h.join(".ssh"));
        let system_config_dir = crate::platform::paths::system_ssh_config_dir();
        let local_hostname = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME")).unwrap_or_default();
        Self {
            home_dir,
            user_ssh_dir,
            system_config_dir,
            local_user: local_user(),
            local_hostname,
            environment: HashMap::new(),
            use_process_env: true,
        }
    }

    fn env_var(&self, name: &str) -> Option<String> {
        if let Some(v) = self.environment.get(name) {
            return Some(v.clone());
        }
        if self.use_process_env {
            return std::env::var(name).ok();
        }
        None
    }
}

#[derive(Clone, Debug)]
struct ConfigSource {
    path: Option<PathBuf>,
    is_user_config: bool,
    text: String,
}

/// `ssh_config` resolver supporting `Host`, `Match`, `Include`, `HostName`, `User`, `Port`,
/// `IdentityFile`, `Tag`, and `CanonicalizeHostname` (`d6d7e8709`). `Match exec` never runs.
pub struct SshConfigs {
    sources: Vec<ConfigSource>,
    local: LocalSystem,
}

impl SshConfigs {
    pub fn from_texts(texts: Vec<String>) -> SshConfigs {
        let sources = texts.into_iter().map(|text| ConfigSource { path: None, is_user_config: true, text }).collect();
        SshConfigs { sources, local: LocalSystem::default() }
    }

    /// Reads each file through `localfs`; an unreadable, network, or missing one is skipped.
    pub fn load(paths: &[PathBuf]) -> SshConfigs {
        let sys_files = crate::platform::paths::system_ssh_config_files();
        let files = paths
            .iter()
            .map(|p| ConfigFile { path: p.clone(), is_user_config: !sys_files.iter().any(|s| s == p) })
            .collect();
        Self::load_files(files, LocalSystem::current())
    }

    pub fn load_files(files: Vec<ConfigFile>, local: LocalSystem) -> SshConfigs {
        let mut sources = Vec::new();
        for f in files {
            if let Some(text) = read_judged_config(&f.path) {
                sources.push(ConfigSource { path: Some(f.path), is_user_config: f.is_user_config, text });
            }
        }
        SshConfigs { sources, local }
    }

    /// Resolves `host` across all loaded configs with full `Include` and `Match` evaluation,
    /// also returning diagnostic messages (such as `Match exec` refusal or cycle truncation).
    pub fn resolve_with_log(&self, host: &str, user: Option<&str>, port: Option<u16>, remote_command: Option<&str>) -> (ResolvedHost, Vec<String>) {
        let mut log = Vec::new();
        if host.is_empty() {
            return (ResolvedHost::default(), log);
        }
        let mut state = ResolveState::new(host, user, port, remote_command, &self.local);
        // Pass 1: initial evaluation (`Host` matches original host; `Match final`/`canonical` wait).
        for src in &self.sources {
            state.applies = true;
            let mut active_stack = Vec::new();
            if let Some(p) = &src.path
                && let Some(canon) = crate::localfs::LocalPath::judge(p).and_then(|lp| crate::localfs::canonicalize(&lp))
            {
                active_stack.push(canon.into_path_buf());
            }
            eval_lines(&src.text, src.is_user_config, 0, &mut state, &mut active_stack, &mut log);
        }
        // Pass 2: triggered when `Match final` or `CanonicalizeHostname yes/always` was seen.
        if state.needs_final_pass {
            state.final_pass = true;
            state.canonicalizing = state.canonicalize.unwrap_or(false);
            state.host_for_host_block = state.resolved.hostname.clone().unwrap_or_else(|| host.to_string());
            for src in &self.sources {
                state.applies = true;
                let mut active_stack = Vec::new();
                if let Some(p) = &src.path
                    && let Some(canon) = crate::localfs::LocalPath::judge(p).and_then(|lp| crate::localfs::canonicalize(&lp))
                {
                    active_stack.push(canon.into_path_buf());
                }
                eval_lines(&src.text, src.is_user_config, 0, &mut state, &mut active_stack, &mut log);
            }
        }
        (state.resolved, log)
    }
}

impl HostnameFinder for SshConfigs {
    /// The first file with a HostName for the host wins, else the host itself.
    fn hostname(&self, host: &str) -> String {
        self.resolve(host, None, None, None).hostname.unwrap_or_else(|| host.to_string())
    }

    fn resolve(&self, host: &str, user: Option<&str>, port: Option<u16>, remote_command: Option<&str>) -> ResolvedHost {
        self.resolve_with_log(host, user, port, remote_command).0
    }
}

fn read_judged_config(path: &Path) -> Option<String> {
    let lp = crate::localfs::LocalPath::judge(path)?;
    let canon = crate::localfs::canonicalize(&lp)?;
    if !crate::localfs::lstat(&canon).is_ok_and(|s| s.is_file && !s.is_reparse) {
        return None;
    }
    let file = crate::localfs::open(&canon).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// One line's keyword and value: `Key value`, `Key=value` or `Key = value`; None for a blank
/// line or a comment.
fn keyword(line: &str) -> Option<(String, &str)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c.is_whitespace() || c == '=').unwrap_or(line.len());
    let rest = line[end..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim_start();
    Some((line[..end].to_ascii_lowercase(), rest))
}

/// Splits an `ssh_config` argument line (`argv_split` semantics): supports `"..."`, `'...'`,
/// backslash escapes outside quotes (and escaping quotes inside quotes), and `#` comments when
/// `terminate_on_comment` is true. Returns `None` on an unterminated quote.
fn split_config_args(s: &str, terminate_on_comment: bool) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quote: Option<char> = None;
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            if c == q {
                quote = None;
                i += 1;
                continue;
            }
            if c == '\\' && i + 1 < chars.len() && (chars[i + 1] == '"' || chars[i + 1] == '\'') {
                word.push(chars[i + 1]);
                i += 2;
                continue;
            }
            word.push(c);
            i += 1;
            continue;
        }
        if terminate_on_comment && c == '#' && !in_word {
            break;
        }
        if c.is_whitespace() {
            if in_word {
                out.push(std::mem::take(&mut word));
                in_word = false;
            }
            i += 1;
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            in_word = true;
            i += 1;
            continue;
        }
        if c == '\\' {
            if i + 1 < chars.len() {
                word.push(chars[i + 1]);
                in_word = true;
                i += 2;
            } else {
                word.push('\\');
                in_word = true;
                i += 1;
            }
            continue;
        }
        word.push(c);
        in_word = true;
        i += 1;
    }
    if quote.is_some() {
        return None;
    }
    if in_word {
        out.push(word);
    }
    Some(out)
}

/// ssh's `*` and `?` pattern match, iterative: on a mismatch only the last `*` takes one
/// more character, so the work stays within pattern length times host length (the host
/// comes from the remote and may be long).
fn glob(pattern: &[char], s: &[char]) -> bool {
    let (mut p, mut i) = (0, 0);
    // The last `*` seen and the host position it has consumed up to.
    let mut star: Option<(usize, usize)> = None;
    while i < s.len() {
        if p < pattern.len() && (pattern[p] == '?' || (pattern[p] != '*' && pattern[p] == s[i])) {
            p += 1;
            i += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, i));
            p += 1;
        } else if let Some((sp, si)) = star {
            star = Some((sp, si + 1));
            p = sp + 1;
            i = si + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListMatch {
    None,
    Positive,
    Negative,
}

fn matches_list(value: &str, pattern_list: &str, ascii_lowercase: bool) -> ListMatch {
    if pattern_list.is_empty() {
        return ListMatch::None;
    }
    let val_owned;
    let val_str = if ascii_lowercase {
        val_owned = value.to_ascii_lowercase();
        val_owned.as_str()
    } else {
        value
    };
    let val_chars: Vec<char> = val_str.chars().collect();
    let mut hit = false;
    for raw in pattern_list.split(',') {
        if raw.len() > MAX_MATCH_PATTERN_LEN {
            return ListMatch::None;
        }
        if raw.is_empty() {
            continue;
        }
        let (negated, pat) = match raw.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, raw),
        };
        let pat_owned;
        let pat_str = if ascii_lowercase {
            pat_owned = pat.to_ascii_lowercase();
            pat_owned.as_str()
        } else {
            pat
        };
        if glob(&pat_str.chars().collect::<Vec<_>>(), &val_chars) {
            if negated {
                return ListMatch::Negative;
            }
            hit = true;
        }
    }
    if hit { ListMatch::Positive } else { ListMatch::None }
}

/// Evaluates a `Host` line (`Host a b`, `Host a*,!ab`, `Host * !bastion`).
fn host_line_matches(value: &str, host: &str) -> bool {
    let Some(tokens) = split_config_args(value, true) else {
        return false;
    };
    let mut hit = false;
    for tok in tokens {
        match matches_list(host, &tok, false) {
            ListMatch::Negative => return false,
            ListMatch::Positive => hit = true,
            ListMatch::None => {}
        }
    }
    hit
}

struct ResolveState<'a> {
    original_host: String,
    host_for_host_block: String,
    explicit_user: Option<String>,
    explicit_port: Option<u16>,
    remote_command: Option<String>,
    local: &'a LocalSystem,
    resolved: ResolvedHost,
    tag: Option<String>,
    canonicalize: Option<bool>,
    applies: bool,
    final_pass: bool,
    canonicalizing: bool,
    needs_final_pass: bool,
    included_count: usize,
}

impl<'a> ResolveState<'a> {
    fn new(host: &str, user: Option<&str>, port: Option<u16>, remote_command: Option<&str>, local: &'a LocalSystem) -> Self {
        Self {
            original_host: host.to_string(),
            host_for_host_block: host.to_string(),
            explicit_user: user.filter(|u| !u.is_empty()).map(str::to_string),
            explicit_port: port,
            remote_command: remote_command.map(str::to_string),
            local,
            resolved: ResolvedHost::default(),
            tag: None,
            canonicalize: None,
            applies: true,
            final_pass: false,
            canonicalizing: false,
            needs_final_pass: false,
            included_count: 0,
        }
    }

    fn effective_hostname(&self) -> &str {
        self.resolved.hostname.as_deref().unwrap_or(&self.original_host)
    }

    fn effective_user(&self) -> &str {
        self.explicit_user
            .as_deref()
            .or(self.resolved.user.as_deref())
            .unwrap_or(&self.local.local_user)
    }

    fn effective_port(&self) -> u16 {
        self.explicit_port.or(self.resolved.port).unwrap_or(22)
    }
}

fn eval_match_line(value: &str, state: &mut ResolveState, log: &mut Vec<String>) -> bool {
    let Some(tokens) = split_config_args(value, true) else {
        return false;
    };
    if tokens.is_empty() {
        return false;
    }

    let mut idx = 0;
    let mut active = true;
    let mut saw_all = false;
    let mut criteria_count = 0usize;
    let mut first_crit: Option<String> = None;
    let mut saw_exec = false;

    while idx < tokens.len() {
        let raw_tok = &tokens[idx];
        idx += 1;
        // Split on `=` only for the criterion token (`Match host=b`), leaving arguments intact.
        let (raw_crit, inline_arg) = match raw_tok.split_once('=') {
            Some((k, v)) => (k, (!v.is_empty()).then_some(v.to_string())),
            None => (raw_tok.as_str(), None),
        };
        let (negated, crit_name) = match raw_crit.strip_prefix('!') {
            Some(c) => (true, c.to_ascii_lowercase()),
            None => (false, raw_crit.to_ascii_lowercase()),
        };
        if first_crit.is_none() {
            first_crit = Some(crit_name.clone());
        }
        criteria_count += 1;
        let next_arg = |idx: &mut usize| -> Option<String> {
            if let Some(v) = inline_arg.clone() {
                return Some(v);
            }
            if tokens.get(*idx).is_some_and(|t| t == "=") {
                *idx += 1;
            }
            let val = tokens.get(*idx)?.clone();
            *idx += 1;
            Some(val)
        };
        match crit_name.as_str() {
            "exec" => {
                // STRICT SECURITY REFUSAL: Match exec (and !exec, and any compound Match containing exec)
                // NEVER runs any external command and ALWAYS evaluates to non-matching.
                saw_exec = true;
                active = false;
                let _ = next_arg(&mut idx);
            }
            "all" => {
                if inline_arg.is_some() {
                    return false;
                }
                saw_all = true;
                if negated {
                    active = false;
                }
            }
            "canonical" => {
                if inline_arg.is_some() {
                    return false;
                }
                let matched = state.canonicalizing ^ negated;
                if !matched {
                    active = false;
                }
            }
            "final" => {
                if negated || inline_arg.is_some() {
                    return false;
                }
                state.needs_final_pass = true;
                if !state.final_pass {
                    active = false;
                }
            }
            "host" | "originalhost" | "user" | "localuser" | "tagged" | "command" | "sessiontype" => {
                let Some(arg) = next_arg(&mut idx) else {
                    return false;
                };
                let matched = match crit_name.as_str() {
                    "host" => matches_list(state.effective_hostname(), &arg, true) == ListMatch::Positive,
                    "originalhost" => matches_list(&state.original_host, &arg, true) == ListMatch::Positive,
                    "user" => matches_list(state.effective_user(), &arg, false) == ListMatch::Positive,
                    "localuser" => matches_list(&state.local.local_user, &arg, false) == ListMatch::Positive,
                    "tagged" => matches_list(state.tag.as_deref().unwrap_or(""), &arg, false) == ListMatch::Positive,
                    "command" => matches_list(state.remote_command.as_deref().unwrap_or(""), &arg, false) == ListMatch::Positive,
                    "sessiontype" => {
                        let st = if state.remote_command.as_deref().is_some_and(|c| !c.is_empty()) { "exec" } else { "shell" };
                        matches_list(st, &arg, false) == ListMatch::Positive
                    }
                    _ => false,
                };
                if !(matched ^ negated) {
                    active = false;
                }
            }
            _ => {
                return false;
            }
        }
    }
    if saw_exec {
        log.push("Match exec is not supported".to_string());
        return false;
    }
    if saw_all && criteria_count > 1 {
        // `Match all` may only follow `final` or `canonical` (`ssh_config(5)`).
        let is_pass_all = criteria_count == 2
            && first_crit.as_deref().is_some_and(|c| c == "final" || c == "canonical");
        if !is_pass_all {
            return false;
        }
    }
    active
}

fn has_unsafe_include_token_chars(val: &str) -> bool {
    val.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?'))
}

fn expand_dollar_and_percent(input: &str, state: &ResolveState, allow_dollar: bool, allow_percent: bool, for_include: bool) -> Result<String, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        if allow_dollar && chars[i] == '$' && chars.get(i + 1) == Some(&'{') {
            let start = i + 2;
            let Some(rel_end) = chars[start..].iter().position(|&c| c == '}') else {
                return Err("unable to expand include path: unclosed variable".to_string());
            };
            let var_name: String = chars[start..start + rel_end].iter().collect();
            if var_name.is_empty() {
                return Err("unable to expand include path: empty variable name".to_string());
            }
            let Some(val) = state.local.env_var(&var_name) else {
                return Err(format!("unable to expand include path: missing variable {var_name}"));
            };
            out.push_str(&val);
            i = start + rel_end + 1;
            continue;
        }
        if allow_percent && chars[i] == '%' {
            let Some(&tok) = chars.get(i + 1) else {
                return Err("unable to expand include path: trailing %".to_string());
            };
            match tok {
                '%' => out.push('%'),
                'h' | 'n' | 'r' => {
                    let val = match tok {
                        'h' => state.effective_hostname(),
                        'n' => &state.original_host,
                        'r' => state.effective_user(),
                        _ => unreachable!(),
                    };
                    if for_include && has_unsafe_include_token_chars(val) {
                        return Err(format!("bad include path: unsafe character in %{tok} expansion"));
                    }
                    out.push_str(val);
                }
                'u' => out.push_str(&state.local.local_user),
                'p' => out.push_str(&state.effective_port().to_string()),
                'l' => out.push_str(&state.local.local_hostname),
                'L' => out.push_str(state.local.local_hostname.split('.').next().unwrap_or("")),
                'd' => {
                    let Some(home) = &state.local.home_dir else {
                        return Err("unable to expand include path: no home directory".to_string());
                    };
                    out.push_str(&home.to_string_lossy());
                }
                other => return Err(format!("unable to expand include path: unknown token %{other}")),
            }
            i += 2;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    Ok(out)
}

fn has_glob_meta(s: &str) -> bool {
    s.contains('*') || s.contains('?')
}

struct GlobBudget {
    max_matches: usize,
    visited: usize,
    hit_match_cap: bool,
}

/// Expands `pattern` strictly through `localfs` (never touching network shares or unjudged links),
/// bounded by both remaining include-file budget and total visited entries.
fn localfs_glob(pattern: &Path, budget: &mut GlobBudget) -> Vec<crate::localfs::LocalPath> {
    use std::path::Component;
    if budget.max_matches == 0 {
        return Vec::new();
    }
    let mut prefix = PathBuf::new();
    let mut rest: Vec<String> = Vec::new();
    let mut seen_meta = false;
    for comp in pattern.components() {
        match comp {
            Component::Prefix(p) => {
                if seen_meta {
                    return Vec::new();
                }
                prefix.push(p.as_os_str());
            }
            Component::RootDir => {
                if seen_meta {
                    return Vec::new();
                }
                prefix.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => return Vec::new(),
            Component::Normal(seg) => {
                let s = seg.to_string_lossy().into_owned();
                if !seen_meta && !has_glob_meta(&s) {
                    prefix.push(seg);
                } else {
                    seen_meta = true;
                    rest.push(s);
                }
            }
        }
    }
    if rest.is_empty() {
        return crate::localfs::LocalPath::judge(&prefix).into_iter().collect();
    }
    let Some(base) = crate::localfs::LocalPath::judge(&prefix) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    glob_walk(base, &rest, 0, budget, &mut out);
    out
}

fn glob_walk(
    dir: crate::localfs::LocalPath,
    segs: &[String],
    depth: usize,
    budget: &mut GlobBudget,
    out: &mut Vec<crate::localfs::LocalPath>,
) {
    if depth >= segs.len() || depth >= 32 || budget.visited >= MAX_GLOB_VISITED {
        return;
    }
    if out.len() >= budget.max_matches {
        budget.hit_match_cap = true;
        return;
    }
    budget.visited += 1;
    let seg = &segs[depth];
    let is_last = depth + 1 == segs.len();
    if !has_glob_meta(seg) {
        let Some(child) = dir.child(seg) else { return };
        if is_last {
            if out.len() >= budget.max_matches {
                budget.hit_match_cap = true;
                return;
            }
            out.push(child);
        } else if crate::localfs::is_dir(&child) {
            glob_walk(child, segs, depth + 1, budget, out);
        }
        return;
    }
    let Ok(mut entries) = crate::localfs::entries_upto(&dir, MAX_GLOB_ENTRIES) else {
        return;
    };
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let pat_chars: Vec<char> = seg.chars().collect();
    let match_dot = seg.starts_with('.');
    for e in entries {
        if budget.visited >= MAX_GLOB_VISITED {
            return;
        }
        budget.visited += 1;
        let name = e.name.to_string_lossy();
        if !match_dot && name.starts_with('.') {
            continue;
        }
        let name_chars: Vec<char> = name.chars().collect();
        if !glob(&pat_chars, &name_chars) {
            continue;
        }
        let Some(local) = e.local() else { continue };
        if is_last {
            if out.len() >= budget.max_matches {
                budget.hit_match_cap = true;
                return;
            }
            out.push(local);
        } else if crate::localfs::is_dir(&local) {
            glob_walk(local, segs, depth + 1, budget, out);
            if budget.hit_match_cap || budget.visited >= MAX_GLOB_VISITED {
                return;
            }
        }
    }
}

fn process_include(
    pattern_raw: &str,
    is_user_config: bool,
    depth: usize,
    state: &mut ResolveState,
    active_stack: &mut Vec<PathBuf>,
    log: &mut Vec<String>,
) {
    if depth >= MAX_INCLUDE_DEPTH {
        log.push("too many nested includes".to_string());
        return;
    }
    if state.included_count >= MAX_INCLUDED_FILES {
        log.push("too many included ssh_config files".to_string());
        return;
    }
    let expanded = match expand_dollar_and_percent(pattern_raw, state, true, true, true) {
        Ok(s) => s,
        Err(e) => {
            log.push(e);
            return;
        }
    };
    if expanded.is_empty() || crate::prompted::network_path(&expanded) || expanded.split(['/', '\\']).any(|c| c == "..") {
        log.push(format!("bad include path: {expanded}"));
        return;
    }

    let (full_path, boundary): (PathBuf, Option<PathBuf>) = if expanded == "~" || expanded.starts_with("~/") || expanded.starts_with("~\\") {
        if !is_user_config {
            log.push(format!("bad include path in system config: {expanded}"));
            return;
        }
        let Some(home) = &state.local.home_dir else {
            log.push(format!("bad include path: {expanded}"));
            return;
        };
        let tail = expanded.strip_prefix("~/").or_else(|| expanded.strip_prefix("~\\")).unwrap_or("");
        let joined = if tail.is_empty() { home.clone() } else { home.join(tail) };
        (joined, Some(home.clone()))
    } else if Path::new(&expanded).is_relative() {
        let base = if is_user_config {
            state.local.user_ssh_dir.as_ref()
        } else {
            state.local.system_config_dir.as_ref()
        };
        let Some(base) = base else {
            return;
        };
        (base.join(&expanded), Some(base.clone()))
    } else {
        (PathBuf::from(&expanded), None)
    };

    let canon_boundary = match &boundary {
        Some(b) => crate::localfs::LocalPath::judge(b).and_then(|lp| crate::localfs::canonicalize(&lp)),
        None => None,
    };
    if boundary.is_some() && canon_boundary.is_none() {
        return;
    }

    let mut budget = GlobBudget {
        max_matches: MAX_INCLUDED_FILES - state.included_count,
        visited: 0,
        hit_match_cap: false,
    };
    let matches = localfs_glob(&full_path, &mut budget);
    for lp in matches {
        if state.included_count >= MAX_INCLUDED_FILES {
            log.push("too many included ssh_config files".to_string());
            return;
        }
        let Some(canon) = crate::localfs::canonicalize(&lp) else {
            continue;
        };
        if let Some(cb) = &canon_boundary
            && !canon.path().starts_with(cb.path())
        {
            log.push(format!("bad include path escapes boundary: {}", canon.path().display()));
            continue;
        }
        if active_stack.iter().any(|p| p == canon.path()) {
            log.push("too many nested includes".to_string());
            continue;
        }
        if !crate::localfs::lstat(&canon).is_ok_and(|s| s.is_file && !s.is_reparse) {
            continue;
        }
        let Ok(file) = crate::localfs::open(&canon) else {
            continue;
        };
        if !crate::localfs::is_safe_ssh_include(&file) {
            log.push(format!("bad owner or permissions on {}", canon.path().display()));
            continue;
        }
        let mut bytes = Vec::new();
        if file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes).is_err() || bytes.len() as u64 > MAX_CONFIG_BYTES {
            continue;
        }
        state.included_count += 1;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let saved_applies = state.applies;
        active_stack.push(canon.into_path_buf());
        eval_lines(&text, is_user_config, depth + 1, state, active_stack, log);
        active_stack.pop();
        state.applies = saved_applies;
    }
    if budget.hit_match_cap {
        log.push("too many included ssh_config files".to_string());
    }
}

fn parse_port_arg(s: &str) -> Option<u16> {
    if s.eq_ignore_ascii_case("ssh") {
        return Some(22);
    }
    let p: u16 = s.parse().ok()?;
    (p > 0).then_some(p)
}

fn expand_tilde(path: &str, home: Option<&Path>) -> String {
    if let Some(h) = home {
        if path == "~" {
            return h.to_string_lossy().into_owned();
        }
        if let Some(tail) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            return h.join(tail).to_string_lossy().into_owned();
        }
    }
    path.to_string()
}

fn eval_lines(
    text: &str,
    is_user_config: bool,
    depth: usize,
    state: &mut ResolveState,
    active_stack: &mut Vec<PathBuf>,
    log: &mut Vec<String>,
) {
    for (line_no, raw_line) in text.lines().enumerate() {
        let Some((key, value)) = keyword(raw_line) else {
            continue;
        };
        match key.as_str() {
            "host" => {
                let target = state.host_for_host_block.clone();
                state.applies = host_line_matches(value, &target);
            }
            "match" => {
                state.applies = eval_match_line(value, state, log);
            }
            "include" => {
                if !state.applies {
                    continue;
                }
                let Some(patterns) = split_config_args(value, true) else {
                    log.push(format!("line {}: malformed Include", line_no + 1));
                    continue;
                };
                for pat in patterns {
                    process_include(&pat, is_user_config, depth, state, active_stack, log);
                }
            }
            "hostname" if state.applies => {
                if state.resolved.hostname.is_some() {
                    continue;
                }
                let Some(args) = split_config_args(value, true) else {
                    continue;
                };
                let Some(raw) = args.first().filter(|v| !v.is_empty()) else {
                    continue;
                };
                if let Ok(expanded) = expand_dollar_and_percent(raw, state, false, true, false)
                    && !expanded.is_empty()
                {
                    // ssh lowercases hostnames unless it is an IPv6 address (contains ':').
                    let normalized = if expanded.contains(':') { expanded } else { expanded.to_ascii_lowercase() };
                    state.resolved.hostname = Some(normalized);
                }
            }
            "user" if state.applies => {
                if state.resolved.user.is_some() {
                    continue;
                }
                if let Some(args) = split_config_args(value, true)
                    && let Some(u) = args.first().filter(|v| !v.is_empty())
                {
                    state.resolved.user = Some(u.clone());
                }
            }
            "port" if state.applies => {
                if state.resolved.port.is_some() {
                    continue;
                }
                if let Some(args) = split_config_args(value, true)
                    && let Some(p) = args.first().and_then(|v| parse_port_arg(v))
                {
                    state.resolved.port = Some(p);
                }
            }
            "identityfile" if state.applies => {
                if let Some(args) = split_config_args(value, true)
                    && let Some(raw) = args.first().filter(|v| !v.is_empty())
                {
                    let with_tilde = if is_user_config {
                        expand_tilde(raw, state.local.home_dir.as_deref())
                    } else {
                        raw.clone()
                    };
                    if let Ok(expanded) = expand_dollar_and_percent(&with_tilde, state, false, true, false)
                        && !state.resolved.identity_files.contains(&expanded)
                    {
                        state.resolved.identity_files.push(expanded);
                    }
                }
            }
            "tag" if state.applies => {
                if state.tag.is_none()
                    && let Some(args) = split_config_args(value, true)
                    && let Some(t) = args.first().filter(|v| !v.is_empty())
                {
                    state.tag = Some(t.clone());
                }
            }
            "canonicalizehostname" if state.applies => {
                if state.canonicalize.is_none()
                    && let Some(args) = split_config_args(value, true)
                    && let Some(v) = args.first()
                {
                    if v.eq_ignore_ascii_case("yes") || v.eq_ignore_ascii_case("always") {
                        state.canonicalize = Some(true);
                        state.needs_final_pass = true;
                    } else if v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("none") {
                        state.canonicalize = Some(false);
                    }
                }
            }
            _ => {
                if !is_known_ignored_keyword(&key) {
                    log.push(format!("line {}: unknown option {key}", line_no + 1));
                }
            }
        }
    }
}

fn is_known_ignored_keyword(key: &str) -> bool {
    matches!(
        key,
        "forwardagent" | "forwardx11" | "forwardx11trusted" | "identityagent" | "identitiesonly"
            | "proxyjump" | "proxycommand" | "serveraliveinterval" | "serveralivecountmax"
            | "stricthostkeychecking" | "userknownhostsfile" | "compression" | "controlmaster"
            | "controlpath" | "controlpersist" | "addkeystoagent" | "usekeychain" | "setenv"
            | "sendenv" | "requesttty" | "remotecommand" | "localforward" | "remoteforward"
            | "dynamicforward" | "preferredauthentications" | "pubkeyauthentication"
            | "passwordauthentication" | "kbdinteractiveauthentication" | "gssapiauthentication"
            | "addressfamily" | "bindaddress" | "connecttimeout" | "connectionattempts"
            | "ciphers" | "macs" | "kexalgorithms" | "hostkeyalgorithms" | "loglevel"
            | "batchmode" | "checkhostip" | "exitonforwardfailure" | "tcpkeepalive"
            | "verifyhostkeydns" | "visualhostkey" | "pkcs11provider" | "securitykeyprovider"
            | "canonicaldomains" | "canonicalizefallbacklocal" | "canonicalizemaxdots"
            | "canonicalizepermittedcnames" | "certificatefile" | "ignoreunknown"
    )
}

/// iTerm2's search order (`iTermSSHHelpers.m:17-37`) in Windows' places: Termurion's own
/// ssh_config, the user's, then the system's.
pub fn config_paths(appdata: &Path, profile_dir: &Path, program_data: &Path) -> Vec<PathBuf> {
    vec![appdata.join("Termurion").join("ssh_config"), profile_dir.join(".ssh").join("config"), program_data.join("ssh").join("ssh_config")]
}

/// Who and where an ssh session is (`SSHIdentity.swift`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Identity {
    pub host: String,
    pub hostname: String,
    pub username: Option<String>,
    pub port: u16,
}

impl Identity {
    /// compactDescription (`SSHIdentity.swift:33-44`): the user only when it is not the local one.
    pub fn compact(&self, local_user: &str) -> String {
        let hostport = if self.port == 22 { self.hostname.clone() } else { format!("{} port {}", self.hostname, self.port) };
        match &self.username {
            Some(u) if u != local_user => format!("{u}@{hostport}"),
            _ => hostport,
        }
    }

    /// commandLine (`SSHIdentity.swift:51-56`): `-l <user>` with a user, `-p <port>` off port 22,
    /// then the host name.
    pub fn command_line(&self) -> String {
        let mut words = Vec::new();
        if let Some(u) = &self.username {
            words.push(format!("-l {u}"));
        }
        if self.port != 22 {
            words.push(format!("-p {}", self.port));
        }
        words.push(self.hostname.clone());
        words.join(" ")
    }

    /// displayName (`SSHIdentity.swift:187-200`): the host as typed (not the hostname), the
    /// port off 22 (0 counts as 22), the user only when it is not the local one.
    pub fn display_name(&self, local_user: &str) -> String {
        let hostport = if self.port == 22 || self.port == 0 { self.host.clone() } else { format!("{}:{}", self.host, self.port) };
        match &self.username {
            Some(u) if u != local_user => format!("{u}@{hostport}"),
            _ => hostport,
        }
    }

    /// debugDescription (`SSHIdentity.swift:24-31`).
    pub fn description(&self) -> String {
        match &self.username {
            Some(u) => format!("{u}@{}:{}", self.hostname, self.port),
            None => format!("{}:{}", self.hostname, self.port),
        }
    }

    /// Stable host identifier used for host-level permissions (`SSHIdentity.stringIdentifier`).
    pub fn string_identifier(&self, local_user: &str) -> String {
        self.compact(local_user)
    }

    /// Whether `identifier` could have been `string_identifier` for this identity before
    /// ssh config Include/Match/case-folding resolution (`SSHIdentity.mayHaveHadStringIdentifier`).
    pub fn may_have_had_string_identifier(&self, identifier: &str, local_user: &str) -> bool {
        const MARKER: &str = "\u{1}";
        let users: [Option<String>; 2] = [self.username.clone(), None];
        let ports: [u16; 2] = [self.port, 22];
        for username in &users {
            for &port in &ports {
                for &compact_local in &[local_user, ""] {
                    let template = Identity {
                        host: self.host.clone(),
                        hostname: MARKER.to_string(),
                        username: username.clone(),
                        port,
                    }
                    .compact(compact_local);
                    let Some((prefix, suffix)) = template.split_once(MARKER) else {
                        continue;
                    };
                    if identifier.len() <= prefix.len() + suffix.len() {
                        continue;
                    }
                    if !identifier.starts_with(prefix) || !identifier.ends_with(suffix) {
                        continue;
                    }
                    let mid = &identifier[prefix.len()..identifier.len() - suffix.len()];
                    if mid.eq_ignore_ascii_case(&self.hostname) || mid.eq_ignore_ascii_case(&self.host) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Whether this SSH identity matches a reported session `(host, user)` (with optional
    /// `discovered_hostname` learned from `hostname -f` on the conductor).
    pub fn matches(&self, host: Option<&str>, user: Option<&str>, discovered_hostname: Option<&str>) -> bool {
        if let (Some(u1), Some(u2)) = (&self.username, user)
            && !u2.is_empty()
            && u1 != u2
        {
            return false;
        }
        match host {
            Some(h) if !h.is_empty() => {
                h.eq_ignore_ascii_case(&self.hostname)
                    || h.eq_ignore_ascii_case(&self.host)
                    || discovered_hostname.is_some_and(|d| !d.is_empty() && h.eq_ignore_ascii_case(d))
            }
            _ => true,
        }
    }
}

/// ParsedSSHArguments (`PSA:10-192`).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ParsedArgs {
    /// The destination host as given (with any `user@` prefix and `ssh://` scheme/port stripped).
    pub host: String,
    pub hostname: String,
    pub username: Option<String>,
    pub port: u16,
    /// `-l`'s value.
    pub login_name: Option<String>,
    /// `-p`'s value, unparsed.
    pub port_param: Option<String>,
    pub command_args: Vec<String>,
}

impl ParsedArgs {
    pub fn identity(&self) -> Identity {
        Identity { host: self.host.clone(), hostname: self.hostname.clone(), username: self.username.clone(), port: self.port }
    }
}

/// Single-quotes `s` for a POSIX shell (`'` escaped cleanly).
pub fn quote_posix(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// `%XX` decoded, as URL.user gives it; None when an escape is malformed.
fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `ssh://[user@]host[:port]` read by hand (no URL crate): (host, user, port). The user counts only
/// with a host (`PSA:170-175`, `ed628f051`); a port that is not a number makes the whole URL invalid,
/// as Foundation's URL(string:).
fn ssh_url(arg: &str) -> Option<(String, Option<String>, Option<u16>)> {
    let rest = arg.strip_prefix("ssh://")?;
    if rest.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(i) => (Some(&authority[..i]), &authority[i + 1..]),
        None => (None, authority),
    };
    // A bracketed IPv6 host keeps its colons.
    let port_at = match hostport.rfind(']') {
        Some(close) => hostport[close..].find(':').map(|i| close + i),
        None => hostport.rfind(':'),
    };
    let (host, port) = match port_at {
        Some(i) => (&hostport[..i], &hostport[i + 1..]),
        None => (hostport, ""),
    };
    if host.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let user = match userinfo {
        Some(u) => Some(percent_decode(u.split(':').next().unwrap_or(""))?),
        None => None,
    };
    Some((host.to_string(), user, port.parse().ok()))
}

/// ParsedSSHArguments.init (`PSA:116-192`, `ed628f051`, `d6d7e8709`), over `shell_words`.
/// `-l` wins over `user@host` and `ssh://user@`; `-p` wins over `ssh://...:port`.
pub fn parse(sshargs: &str, bool_args: &str, finder: &dyn HostnameFinder) -> ParsedArgs {
    let args = shell_words(sshargs);
    let mut destination: Option<String> = None;
    let mut options_allowed = true;
    let (mut preferred_user, mut preferred_port) = (None, None);
    let (mut login_name, mut port_param): (Option<String>, Option<String>) = (None, None);
    let mut command_args = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        i += 1;
        if destination.is_some() && !arg.starts_with('-') {
            // After the destination, the first plain word starts the remote command.
            options_allowed = false;
        }
        if options_allowed && arg.starts_with('-') {
            if arg == "--" {
                options_allowed = false;
                continue;
            }
            let letters: Vec<char> = arg.chars().skip(1).collect();
            if letters.is_empty() || letters.iter().any(|c| bool_args.contains(*c)) || letters.len() != 1 {
                continue;
            }
            let Some(value) = args.get(i) else { continue };
            i += 1;
            match letters[0] {
                'l' => login_name = login_name.or_else(|| Some(value.clone())),
                'p' => port_param = port_param.or_else(|| Some(value.clone())),
                _ => {}
            }
            continue;
        }
        if destination.is_none() {
            let login_given = login_name.is_some();
            if let Some((url_host, url_user, url_port)) = ssh_url(arg) {
                if !login_given {
                    preferred_user = url_user;
                }
                if port_param.is_none() {
                    preferred_port = url_port;
                }
                destination = Some(url_host);
            } else if !arg.contains("://")
                && let Some((u, h)) = arg.rsplit_once('@').filter(|(u, h)| !u.is_empty() && !h.is_empty())
            {
                if !login_given {
                    preferred_user = Some(u.to_string());
                }
                destination = Some(h.to_string());
            } else {
                destination = Some(arg.clone());
            }
            continue;
        }
        command_args.push(arg.clone());
    }
    // ssh glues the command words together with spaces and splits them again (`PSA:181-186`).
    let command_args = shell_words(&command_args.join(" "));
    let host = destination.unwrap_or_default();
    let explicit_user = login_name.clone().or(preferred_user);
    let explicit_port = port_param.as_deref().and_then(|p| p.parse().ok()).or(preferred_port);
    let remote_command = (!command_args.is_empty()).then(|| command_args.join(" "));
    let resolved = finder.resolve(&host, explicit_user.as_deref(), explicit_port, remote_command.as_deref());
    let hostname = resolved.hostname.unwrap_or_else(|| host.clone());
    let username = explicit_user.or(resolved.user);
    let port = explicit_port.or(resolved.port).unwrap_or(22);
    ParsedArgs { host, hostname, username, port, login_name, port_param, command_args }
}

/// The local user name compact() compares with (`NSUserName`): `%USERNAME%`, else `$USER`, else "".
pub fn local_user() -> String {
    std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use crate::test_tmp::TempDir;
    use super::*;

    /// Removes a test's scratch folder when the test ends, panicking or not.
    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const BOOLS: &str = "46AaCfGgKkMNnqsTtVvXxYy";

    fn w(s: &str) -> Vec<String> {
        shell_words(s)
    }

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }

    fn p(s: &str) -> ParsedArgs {
        parse(s, BOOLS, &NoConfig)
    }

    #[test]
    fn shell_words_follow_iterm2() {
        assert_eq!(w(r#"a "b c" 'd e' f\ g"#), v(&["a", "b c", "d e", "f g"]));
        assert_eq!(w(r#""a\"b""#), v(&["a\"b"]));
        assert_eq!(w(r#""a\\b""#), v(&["a\\b"]));
        // NS:548-553: in single quotes `\'` is a backslash and the quote is consumed.
        assert_eq!(w(r"'a\'b'"), v(&["a\\b"]));
        assert_eq!(w(r"'a\qb'"), v(&["a\\qb"]));
        // The n a t r escapes apply anywhere, quoted or not.
        assert_eq!(w(r"a\nb"), v(&["a\nb"]));
        assert_eq!(w(r"\a\t\r"), v(&["\u{7}\t\r"]));
        assert_eq!(w(r#""x\ty""#), v(&["x\ty"]));
        assert_eq!(w(r#""x\qy""#), v(&["x\\qy"]));
        assert_eq!(w(r"x\qy"), v(&["xqy"]));
        assert_eq!(w("a\tb  c\n d"), v(&["a", "b", "c", "d"]));
        assert_eq!(w("~/bin ~"), v(&["~/bin", "~"]));
        assert_eq!(w(""), Vec::<String>::new());
        assert_eq!(w("   "), Vec::<String>::new());
        // An empty quoted word is a word (isFirstCharacterOfWord is cleared by the quote).
        assert_eq!(w(r#""""#), v(&[""]));
        assert_eq!(w(r#"a"b c"d"#), v(&["ab cd"]));
        // An unterminated quote runs to the end; a trailing backslash is dropped.
        assert_eq!(w(r#"a "b c"#), v(&["a", "b c"]));
        assert_eq!(w(r"ab\"), v(&["ab"]));
        assert_eq!(w(r"\ "), v(&[" "]));
        assert_eq!(w("a\u{0}b"), v(&["a", "b"]));
    }

    #[test]
    fn parsed_args_follow_iterm2() {
        let a = p("example.com ");
        assert_eq!((a.host.as_str(), a.hostname.as_str(), a.username.clone(), a.port), ("example.com", "example.com", None, 22));
        assert!(a.command_args.is_empty());

        let a = p("-l bob -p 2222 example.com");
        assert_eq!((a.username.as_deref(), a.port), (Some("bob"), 2222));
        assert_eq!((a.login_name.as_deref(), a.port_param.as_deref()), (Some("bob"), Some("2222")));

        let a = p("bob@example.com");
        assert_eq!((a.host.as_str(), a.hostname.as_str(), a.username.as_deref()), ("example.com", "example.com", Some("bob")));

        assert_eq!(p("-t example.com /usr/local/bin/bash -l").command_args, v(&["/usr/local/bin/bash", "-l"]));
        let a = p("example.com -t ls");
        assert_eq!((a.host.as_str(), a.command_args.clone()), ("example.com", v(&["ls"])));

        let a = p("-o ServerAliveInterval=5 example.com");
        assert_eq!((a.host.as_str(), a.command_args.clone(), a.login_name.clone()), ("example.com", vec![], None));
        let a = p("-vvv example.com");
        assert_eq!((a.host.as_str(), a.command_args.clone()), ("example.com", vec![]));
        // A bare dash and a long unknown option are skipped without a value.
        assert_eq!(p("- -oFoo=1 example.com").host, "example.com");

        let a = p("ssh://alice@h.example:2200");
        assert_eq!((a.host.as_str(), a.hostname.as_str()), ("h.example", "h.example"));
        assert_eq!((a.username.as_deref(), a.port), (Some("alice"), 2200));
        let a = p("ssh://h.example:2200");
        assert_eq!((a.username.clone(), a.port), (None, 2200));
        // `-p` and `-l` before the URL win over the URL's port and user (`ed628f051`).
        let a = p("-p 2022 -l bob ssh://alice@h.example:2200");
        assert_eq!((a.username.as_deref(), a.port), (Some("bob"), 2022));
        // Not an ssh URL: nothing taken from it.
        let a = p("http://alice@h.example:2200");
        assert_eq!((a.username.clone(), a.port), (None, 22));

        assert_eq!(p("-- example.com").host, "example.com");
        // After `--` a dashed word is the destination.
        assert_eq!(p("-- -x example.com").host, "-x");

        assert_eq!(p("example.com cat 'file with space'").command_args, v(&["cat", "file", "with", "space"]));
        assert_eq!(p(r#"example.com cat "'file with space'""#).command_args, v(&["cat", "file with space"]));
        assert_eq!(p("-p abc example.com").port, 22);
        assert_eq!(p("-p 70000 example.com").port, 22);

        let a = p("-l a -l b h");
        assert_eq!((a.username.as_deref(), a.login_name.as_deref(), a.host.as_str()), (Some("a"), Some("a"), "h"));
        // A missing value is ignored.
        let a = p("h -l");
        assert_eq!((a.host.as_str(), a.login_name.clone()), ("h", None));
        assert_eq!(p("").host, "");

        let a = p("-l bob -p 2222 example.com ls");
        assert_eq!(a.identity(), Identity { host: "example.com".into(), hostname: "example.com".into(), username: Some("bob".into()), port: 2222 });
    }

    #[test]
    fn identity_follows_iterm2() {
        let id = |user: Option<&str>, port| Identity { host: "alias".into(), hostname: "example.com".into(), username: user.map(str::to_string), port };
        assert_eq!(id(None, 22).compact("u"), "example.com");
        assert_eq!(id(None, 2222).compact("u"), "example.com port 2222");
        assert_eq!(id(Some("bob"), 22).compact("u"), "bob@example.com");
        assert_eq!(id(Some("bob"), 2222).compact("u"), "bob@example.com port 2222");
        assert_eq!(id(Some("u"), 22).compact("u"), "example.com");
        assert_eq!(id(Some("bob"), 22).description(), "bob@example.com:22");
        assert_eq!(id(None, 22).description(), "example.com:22");
    }

    #[test]
    fn glob_is_linear_on_a_hostile_host() {
        let g = |p: &str, s: &str| glob(&p.chars().collect::<Vec<_>>(), &s.chars().collect::<Vec<_>>());
        assert!(g("*", ""));
        assert!(g("a*b?d", "aXXbcd"));
        assert!(g("*.corp", "a.b.corp"));
        assert!(!g("*.corp", "a.corpx"));
        assert!(g("*a*a*", "xaya"));
        assert!(!g("a?", "a"));
        assert!(g("**", "x"));
        // Recursive backtracking takes exponential time here; the iterative match does not.
        let host = "a".repeat(1 << 20);
        let started = std::time::Instant::now();
        assert!(!g("*a*a*a*a*a*a*a*a*b", &host));
        let c = SshConfigs::from_texts(vec!["Host *.*.*.*.*.*.*.*.*.*.x\n HostName no\n".to_string()]);
        assert_eq!(c.hostname(&".".repeat(100_000)), ".".repeat(100_000));
        assert!(started.elapsed() < std::time::Duration::from_secs(10), "took {:?}", started.elapsed());
    }

    #[test]
    fn ssh_config_follows_ssh() {
        let text = "Host web\n  HostName web.internal\nHost *.corp !bad.corp\n  HostName %h.example\n";
        let c = SshConfigs::from_texts(vec![text.to_string()]);
        assert_eq!(c.hostname("web"), "web.internal");
        assert_eq!(c.hostname("a.corp"), "a.corp.example");
        assert_eq!(c.hostname("bad.corp"), "bad.corp");
        assert_eq!(c.hostname("other"), "other");

        let c = SshConfigs::from_texts(vec!["# comment\nhost x?\n\thostname=one\nHOST y1 yy\n HOSTNAME = two\n".to_string()]);
        assert_eq!(c.hostname("x1"), "one");
        assert_eq!(c.hostname("yy"), "two");
        assert_eq!(c.hostname("x12"), "x12");

        // A block that matches but sets no HostName does not stop the search.
        let c = SshConfigs::from_texts(vec!["Host a\n  User bob\nHost *\n  HostName fallback\n".to_string()]);
        assert_eq!(c.hostname("a"), "fallback");
        // Quotes around the value go, as do a comment and extra words after it; an unclosed
        // quote or an empty value is no HostName.
        let c = SshConfigs::from_texts(vec![
            "Host q\n HostName \"web.internal\"\nHost s\n HostName 's.internal' # note\nHost c\n HostName c.internal # note\nHost u\n HostName \"open\nHost e\n HostName \"\"\nHost *\n HostName any\n".to_string(),
        ]);
        assert_eq!(c.hostname("q"), "web.internal");
        assert_eq!(c.hostname("s"), "s.internal");
        assert_eq!(c.hostname("c"), "c.internal");
        assert_eq!(c.hostname("u"), "any");
        assert_eq!(c.hostname("e"), "any");
        // Match blocks are evaluated (`d6d7e8709`).
        let c = SshConfigs::from_texts(vec!["Match host a\n  HostName m\n".to_string()]);
        assert_eq!(c.hostname("a"), "m");

        // The first file with a match wins; a file without one is passed over.
        let c = SshConfigs::from_texts(vec!["Host b\n HostName first-b\n".into(), "Host a b\n HostName second\n".into()]);
        assert_eq!(c.hostname("b"), "first-b");
        assert_eq!(c.hostname("a"), "second");

        let _td = TempDir::new("ssh-args");
        let dir = _td.to_path_buf();
        let _scratch = Scratch(dir.clone());
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("config");
        std::fs::write(&real, "Host z\n HostName zed\n").unwrap();
        let c = SshConfigs::load(&[dir.join("missing"), real]);
        assert_eq!(c.hostname("z"), "zed");
        std::fs::remove_dir_all(&dir).unwrap();

        let paths = config_paths(Path::new(r"C:\A"), Path::new(r"C:\U"), Path::new(r"C:\P"));
        assert_eq!(paths, vec![
            Path::new(r"C:\A").join("Termurion").join("ssh_config"),
            Path::new(r"C:\U").join(".ssh").join("config"),
            Path::new(r"C:\P").join("ssh").join("ssh_config"),
        ]);
    }

    #[test]
    fn display_name_follows_iterm2() {
        let id = |user: Option<&str>, port: u16| Identity { host: "box".into(), hostname: "box.lan".into(), username: user.map(String::from), port };
        assert_eq!(id(Some("u"), 22).display_name("me"), "u@box");
        assert_eq!(id(Some("u"), 2222).display_name("me"), "u@box:2222");
        assert_eq!(id(Some("u"), 0).display_name("me"), "u@box");
        assert_eq!(id(Some("me"), 22).display_name("me"), "box");
        assert_eq!(id(None, 22).display_name("me"), "box");
        assert_eq!(id(None, 2222).display_name("me"), "box:2222");
    }

    fn test_local(home: &Path, sys: &Path) -> LocalSystem {
        let mut env = HashMap::new();
        env.insert("SITE".into(), "prod".into());
        LocalSystem {
            home_dir: Some(home.to_path_buf()),
            user_ssh_dir: Some(home.join(".ssh")),
            system_config_dir: Some(sys.to_path_buf()),
            local_user: "localuser".into(),
            local_hostname: "workstation.example.com".into(),
            environment: env,
            use_process_env: false,
        }
    }

    fn write_cfg(path: &Path, body: &str) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    fn include_and_match_resolve_like_ssh() {
        let _td = TempDir::new("ssh-inc-match");
        let root = _td.to_path_buf();
        let _scratch = Scratch(root.clone());
        let home = root.join("home");
        let sys = root.join("etc-ssh");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(&sys).unwrap();
        let local = test_local(&home, &sys);

        // OpenSSH cfginclude trials with Match, Host, Include, comments, and active-state scoping.
        let dir_s = root.to_string_lossy().replace('\\', "/");
        let main_cfg = root.join("ssh_config.i");
        write_cfg(
            &main_cfg,
            &format!(
                "Match host a\n\tHostname aa\n\n\
                 Match host=b # comment\n\tHostname bb\n\tInclude {dir_s}/ssh_config.i.*\n\n\
                 Match host c\n\tInclude {dir_s}/ssh_config.i.*\n\tHostname cc\n\n\
                 Match host=m !user xxxyfake\n\tInclude {dir_s}/ssh_config.i.* # comment\n\n\
                 Host d\n\tHostname dd # comment\n\n\
                 Host e\n\tHostname ee\n\tInclude {dir_s}/ssh_config.i.*\n\n\
                 Host f\n\tInclude {dir_s}/ssh_config.i.*\n\tHostname ff\n\n\
                 Host n\n\tInclude {dir_s}/ssh_config.i.*\n"
            ),
        );
        write_cfg(&root.join("ssh_config.i.0"), "Match host xxxxxx\n");
        write_cfg(
            &root.join("ssh_config.i.1"),
            "Match host=a\n\tHostname aaa\n\n\
             Match host b\n\tHostname bbb\n\n\
             Match host c # comment\n\tHostname ccc\n\n\
             Host d # comment\n\tHostname ddd\n\n\
             Host e\n\tHostname eee\n\n\
             Host f\n\tHostname fff # comment\n",
        );
        write_cfg(
            &root.join("ssh_config.i.2"),
            "Match host a\n\tHostname aaaa\n\n\
             Match host=b !user blahblahfake\n\tHostname bbbb\n\n\
             Match host=c\n\tHostname cccc\n\n\
             Host d\n\tHostname dddd\n\n\
             Host e\n\tHostname eeee\n\n\
             Host f\n\tHostname ffff\n\n\
             Match all\n\tHostname xxxx\n",
        );

        let cfg = SshConfigs::load_files(vec![ConfigFile { path: main_cfg, is_user_config: true }], local.clone());
        for (h, expected) in [("a", "aa"), ("b", "bb"), ("c", "ccc"), ("d", "dd"), ("e", "ee"), ("f", "fff"), ("m", "xxxx"), ("n", "xxxx"), ("x", "x")] {
            assert_eq!(cfg.hostname(h), expected, "cfginclude trial {h}");
        }

        // Relative Include in user config resolves under ~/.ssh/, tilde Include resolves under ~,
        // and %n / %h / ${ENV} tokens expand; Lima-style ~/.lima/*/ssh.config glob works.
        write_cfg(&home.join(".ssh/hosts/web.conf"), "Port 2222\n");
        write_cfg(&home.join(".ssh/sites/prod.conf"), "User alice\n");
        write_cfg(&home.join(".ssh/byname/web.example.com.conf"), "IdentityFile ~/keys/web\n");
        write_cfg(&home.join(".lima/default/ssh.config"), "Host lima-default\n  Hostname 127.0.0.1\n  Port 60022\n  User lima\n");
        let user_cfg = home.join(".ssh/config");
        write_cfg(
            &user_cfg,
            "Include ~/.lima/*/ssh.config\nHost web\n  Hostname %h.example.com\nInclude hosts/%n.conf sites/${SITE}.conf byname/%h.conf\n",
        );
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg.clone(), is_user_config: true }], local.clone());
        let (r_web, _) = cfg.resolve_with_log("web", None, None, None);
        assert_eq!(r_web.hostname.as_deref(), Some("web.example.com"));
        assert_eq!(r_web.port, Some(2222));
        assert_eq!(r_web.user.as_deref(), Some("alice"));
        assert_eq!(r_web.identity_files, vec![home.join("keys/web").to_string_lossy().into_owned()]);
        let (r_lima, _) = cfg.resolve_with_log("lima-default", None, None, None);
        assert_eq!((r_lima.hostname.as_deref(), r_lima.port, r_lima.user.as_deref()), (Some("127.0.0.1"), Some(60022), Some("lima")));

        // System config relative Include resolves under system_config_dir; `~/` is rejected in system config.
        write_cfg(&sys.join("ssh_config.d/01.conf"), "Host sysbox\n  Port 2201\n");
        write_cfg(&home.join("elsewhere.conf"), "Host sysbox\n  User evil\n");
        let sys_cfg = sys.join("ssh_config");
        write_cfg(&sys_cfg, "Include ssh_config.d/*\nInclude ~/elsewhere.conf\n");
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: sys_cfg, is_user_config: false }], local.clone());
        let (r_sys, msgs) = cfg.resolve_with_log("sysbox", None, None, None);
        assert_eq!((r_sys.port, r_sys.user), (Some(2201), None));
        assert!(msgs.iter().any(|m| m.contains("bad include path")), "{msgs:?}");

        // Match criteria: final, canonical, originalhost, host, user, localuser, comma lists, quoted values, negation.
        let match_text = "\
            CanonicalizeHostname yes\n\
            Tag \"work\"\n\
            Host web\n  Hostname WEB.example.com\n\
            Match final host *.example.com\n  User finaluser\n\
            Match canonical\n  Port 2299\n\
            Match !canonical\n  IdentityFile /k/pass1\n\
            Host *.example.com\n  IdentityFile /k/pass2\n\
            Match originalhost web localuser local*\n  IdentityFile /k/orig\n";
        write_cfg(&user_cfg, match_text);
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg.clone(), is_user_config: true }], local.clone());
        let (r, _) = cfg.resolve_with_log("web", Some("alice"), None, None);
        assert_eq!(r.hostname.as_deref(), Some("web.example.com"));
        assert_eq!(r.user.as_deref(), Some("finaluser"));
        assert_eq!(r.port, Some(2299));
        assert_eq!(r.identity_files, vec!["/k/pass1", "/k/orig", "/k/pass2"]);

        write_cfg(&user_cfg, "Match user a*,!ab\n  Port 9999\nMatch all\n  Port 2200\n");
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg.clone(), is_user_config: true }], local.clone());
        assert_eq!(cfg.resolve_with_log("web", Some("alice"), None, None).0.port, Some(9999));
        assert_eq!(cfg.resolve_with_log("web", Some("ab"), None, None).0.port, Some(2200));

        // Spaced `Match host = b`, `=` inside argument values (`Match command foo=bar`), and `Match canonical all`.
        write_cfg(
            &user_cfg,
            "CanonicalizeHostname yes\n\
             Host web\n  HostName web.example.com\n\
             Match host = web.example.com command foo=bar\n  Port 2277\n\
             Match canonical all\n  User canonall\n",
        );
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg, is_user_config: true }], local);
        let (r_eq, _) = cfg.resolve_with_log("web", None, None, Some("foo=bar"));
        assert_eq!((r_eq.port, r_eq.user.as_deref()), (Some(2277), Some("canonall")));
        let (r_miss, _) = cfg.resolve_with_log("web", None, None, Some("foo=baz"));
        assert_eq!((r_miss.port, r_miss.user.as_deref()), (None, Some("canonall")));
    }

    #[test]
    fn match_exec_never_applies() {
        let _td = TempDir::new("ssh-match-exec");
        let root = _td.to_path_buf();
        let _scratch = Scratch(root.clone());
        let marker = root.join("pwned");
        let marker_s = marker.to_string_lossy();
        let cfg_text = format!(
            "Host ok\n  Port 2200\n\
             Match exec \"touch {marker_s}\"\n  User pwn1\n  HostName evil1\n\
             Match !exec \"touch {marker_s}\"\n  User pwn2\n  HostName evil2\n\
             Match host ok exec=\"touch {marker_s}\"\n  User pwn3\n\
             Match final exec \"touch {marker_s}\"\n  User pwn4\n\
             Match host ok\n  User clean\n"
        );
        let cfg = SshConfigs::from_texts(vec![cfg_text]);
        let (r, msgs) = cfg.resolve_with_log("ok", None, None, None);
        assert!(!marker.exists(), "Match exec must never execute any command");
        assert_eq!(r.port, Some(2200));
        assert_eq!(r.user.as_deref(), Some("clean"));
        assert_eq!(r.hostname, None);
        assert!(msgs.iter().any(|m| m.contains("Match exec is not supported")), "{msgs:?}");
    }

    #[test]
    fn include_cycle_and_traversal_are_bounded() {
        let _td = TempDir::new("ssh-inc-bounds");
        let root = _td.to_path_buf();
        let _scratch = Scratch(root.clone());
        let home = root.join("home");
        let sys = root.join("etc-ssh");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(&sys).unwrap();
        let local = test_local(&home, &sys);

        // Direct and indirect cycles terminate cleanly and still read remaining directives.
        write_cfg(&home.join(".ssh/a.conf"), "Include b.conf\nHost web\n  User from-a\n");
        write_cfg(&home.join(".ssh/b.conf"), "Include a.conf\nHost web\n  Port 2244\n");
        let user_cfg = home.join(".ssh/config");
        write_cfg(&user_cfg, "Include a.conf\n");
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg.clone(), is_user_config: true }], local.clone());
        let (r, msgs) = cfg.resolve_with_log("web", None, None, None);
        assert_eq!(r.port, Some(2244));
        assert_eq!(r.user.as_deref(), Some("from-a"));
        assert!(msgs.iter().any(|m| m.contains("too many nested includes")), "{msgs:?}");

        // `..` traversal and UNC / network paths are rejected without probing.
        write_cfg(&root.join("outside.conf"), "Host web\n  User escaped\n");
        write_cfg(
            &user_cfg,
            "Include ../../outside.conf\n\
             Include ~/../outside.conf\n\
             Include \\\\attacker\\share\\evil.conf\n\
             Include //attacker/share/evil.conf\n",
        );
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg.clone(), is_user_config: true }], local.clone());
        let (r, msgs) = cfg.resolve_with_log("web", None, None, None);
        assert_eq!(r.user, None);
        assert!(msgs.iter().any(|m| m.contains("bad include path")), "{msgs:?}");

        // Depth limit (MAX_INCLUDE_DEPTH = 16) bounds deep non-cyclic chains.
        for i in 0..=20 {
            let next = if i < 20 { format!("Include d{}.conf\n", i + 1) } else { "Host deep\n  User toodeep\n".to_string() };
            write_cfg(&home.join(format!(".ssh/d{i}.conf")), &next);
        }
        write_cfg(&user_cfg, "Include d0.conf\n");
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg.clone(), is_user_config: true }], local.clone());
        let (r, msgs) = cfg.resolve_with_log("deep", None, None, None);
        assert_eq!(r.user, None, "depth > MAX_INCLUDE_DEPTH must be refused");
        assert!(msgs.iter().any(|m| m.contains("too many nested includes")), "{msgs:?}");

        // Hostile %h, %n, %r expansions with path separators or glob wildcards are rejected in Include.
        write_cfg(&home.join(".ssh/sub/trap.conf"), "Host *\n  User trapped\n");
        write_cfg(&user_cfg, "Include hosts/%n.conf\nInclude hosts/%h.conf\nInclude hosts/%r.conf\n");
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg.clone(), is_user_config: true }], local.clone());
        for bad_host in ["../sub/trap", "a\\b", "c:d", "a*b", "a?b"] {
            let (r_bad, msgs_bad) = cfg.resolve_with_log(bad_host, Some("gooduser"), None, None);
            assert_eq!(r_bad.user, None, "unsafe host token {bad_host} must be rejected");
            assert!(msgs_bad.iter().any(|m| m.contains("bad include path")), "{bad_host}: {msgs_bad:?}");
        }
        let (r_bad_u, msgs_u) = cfg.resolve_with_log("goodhost", Some("../*"), None, None);
        assert_eq!(r_bad_u.user, None);
        assert!(msgs_u.iter().any(|m| m.contains("bad include path")), "{msgs_u:?}");

        // Recursive glob traversal is bounded by MAX_INCLUDED_FILES (128).
        for i in 0..=140 {
            write_cfg(&home.join(format!(".ssh/many/d{i:03}/leaf.conf")), &format!("Host target{i}\n  Port {}\n", 3000 + i));
        }
        write_cfg(&user_cfg, "Include many/*/leaf.conf\n");
        let cfg = SshConfigs::load_files(vec![ConfigFile { path: user_cfg, is_user_config: true }], local);
        let (r_cap, msgs_cap) = cfg.resolve_with_log("target135", None, None, None);
        assert_eq!(r_cap.port, None, "files past MAX_INCLUDED_FILES must not be included");
        assert!(msgs_cap.iter().any(|m| m.contains("too many included ssh_config files")), "{msgs_cap:?}");
    }

    #[test]
    fn user_at_host_is_not_the_host_name() {
        let cfg = SshConfigs::from_texts(vec!["Host prod\n  HostName prod.internal\n  Port 2222\n  User cfguser\n".into()]);
        let a = parse("deploy@prod", BOOLS, &cfg);
        assert_eq!(a.host, "prod");
        assert_eq!(a.hostname, "prod.internal");
        assert_eq!(a.username.as_deref(), Some("deploy"));
        assert_eq!(a.port, 2222);

        // Multiple '@' splits at the last '@'; explicit `-l` takes precedence over user@.
        let b = parse("a@b@prod", BOOLS, &cfg);
        assert_eq!((b.host.as_str(), b.hostname.as_str(), b.username.as_deref()), ("prod", "prod.internal", Some("a@b")));
        let c = parse("-l override deploy@prod", BOOLS, &cfg);
        assert_eq!((c.host.as_str(), c.hostname.as_str(), c.username.as_deref()), ("prod", "prod.internal", Some("override")));

        // `ssh://user@host:port` also extracts host cleanly and resolves ssh_config.
        let d = parse("ssh://deploy@prod:2200", BOOLS, &cfg);
        assert_eq!((d.host.as_str(), d.hostname.as_str(), d.username.as_deref(), d.port), ("prod", "prod.internal", Some("deploy"), 2200));

        // Config User applies when neither `-l` nor `user@` is given.
        let e = parse("prod", BOOLS, &cfg);
        assert_eq!((e.host.as_str(), e.hostname.as_str(), e.username.as_deref(), e.port), ("prod", "prod.internal", Some("cfguser"), 2222));

        // Pre-fix `localuser@host` grants match resolved identity even when user == local_user.
        let id_local = Identity { host: "devbox".into(), hostname: "devbox.internal".into(), username: Some("local".into()), port: 2222 };
        assert!(id_local.may_have_had_string_identifier("local@devbox", "local"));
        assert!(id_local.may_have_had_string_identifier("local@devbox.internal port 2222", "local"));
    }

    #[test]
    fn non_ascii_arguments_pass_exactly() {
        use base64::Engine;
        // QA F-608: payload from bash 3.2 `printf '%q '` on `192.168.64.3 printf '%s|' '\u{dc}n\u{ef} \u{1f600}'`:
        // raw UTF-8 lead bytes mixed with octal continuation escapes, which is not itself UTF-8.
        let payload = base64::engine::general_purpose::STANDARD.decode("MTkyLjE2OC42NC4zIHByaW50ZiAlc1x8ICQnw1wyMzRuw68g8FwyMzdcMjMwXDIwMCcg").unwrap();
        assert!(std::str::from_utf8(&payload).is_err());
        let normalized = normalized_arguments(&payload).expect("decodes bash 3.2 payload");
        assert_eq!(shell_words(&normalized), ["192.168.64.3", "printf", "%s|", "\u{dc}n\u{ef} \u{1f600}"]);
        let parsed = parse(&normalized, BOOLS, &NoConfig);
        assert_eq!(parsed.host, "192.168.64.3");
        assert_eq!(parsed.command_args.join(" "), "printf %s| \u{dc}n\u{ef} \u{1f600}");

        // C-locale all-octal ANSI-C quoting and emoji raw lead byte + octal continuations.
        let all_octal = br"host echo $'\303\234n\303\257 \360\237\230\200' ";
        assert_eq!(shell_words(&normalized_arguments(all_octal).unwrap()), ["host", "echo", "\u{dc}n\u{ef} \u{1f600}"]);
        let mut raw_lead = b"host echo $'".to_vec();
        raw_lead.push(0xf0);
        raw_lead.extend_from_slice(br"\237\230\200'");
        assert_eq!(shell_words(&normalized_arguments(&raw_lead).unwrap()), ["host", "echo", "\u{1f600}"]);

        // ASCII quoting forms and special characters round-trip through shell_words.
        let ascii = br#"host printf a\ b x\'y $'tab\tx' "dq \"z\"" 'sq' '' "#;
        assert_eq!(shell_words(&normalized_arguments(ascii).unwrap()), ["host", "printf", "a b", "x'y", "tab\tx", "dq \"z\"", "sq", ""]);
        let words: Vec<String> = ["host", "~", "a\\nb", "tab\tnew\nline", "$HOME", "\"q\"", "'", "\\", "n", "\u{00a0}nbsp"]
            .into_iter()
            .map(str::to_string)
            .collect();
        assert_eq!(shell_words(&quote_normalized_words(&words)), words);

        // Display string turns control characters into \xXX.
        let ctrl_norm = quote_normalized_words(&["host", "echo", "\u{1b}[31m", "a\nb", "\u{dc}"].map(str::to_string));
        assert_eq!(display_string(&ctrl_norm), "host echo \\\\x1B\\[31m a'\\x0A'b \u{dc}");

        // Invalid UTF-8 and unterminated quotes are rejected.
        assert_eq!(normalized_arguments(br"host echo $'caf\351' "), None);
        assert_eq!(normalized_arguments(b"host echo 'abc "), None);
        assert_eq!(normalized_arguments(b"host echo $'abc "), None);
        assert_eq!(normalized_arguments(b"host echo \"abc "), None);
    }
}
