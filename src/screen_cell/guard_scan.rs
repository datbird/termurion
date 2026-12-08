//! Source scans that keep a pane's lock from being taken twice on one thread.
//!
//! Every `.screen()`, `.state()`, `.own()` and `.own_mut()` call is a pane lock unless its
//! receiver is a known other type (`NOT_PANES`) or a held `ParseState` (`st.own()`). Each lock
//! lives somewhere: to the end of its statement (or of the closure it is in), to the end of the
//! block a `let` binds it for (or its `drop`), or through the block an `if let`, `while let`,
//! `match` or `for` head opens. Inside that span the scan fails on a second lock of the same
//! pane, on a Pane method of it that locks, on an App method that locks any pane, and on a free
//! function that locks and is handed the pane. Which functions lock is found to a fixed point.
//! Not covered: a helper reached through a trait object or a function pointer.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// The calls that lock a pane's cell.
const LOCKS: [&str; 4] = ["screen", "state", "own", "own_mut"];

/// Free functions that hand back a pane's guard (`fn f(p: &Pane) -> ScreenRef`): a call is a lock
/// on its first argument, like `p.own()`. A test fails when a function returning a guard is
/// missing here.
pub(super) const PRODUCERS: [&str; 1] = ["access_screen"];

/// Receivers of those calls that are other types: (file, the receiver's own name). The sanity
/// test fails when an entry no longer matches a call.
const NOT_PANES: [(&str, &str); 24] = [
    ("src/alt_infer.rs", "i"),
    ("src/app/browser_scripts_app.rs", "setup"),
    ("src/app/mod.rs", "flash"),
    ("src/app/mod.rs", "m"),
    ("src/app/mod.rs", "tab_flash"),
    ("src/browser_world.rs", "d"),
    ("src/browser_world.rs", "f"),
    ("src/browser_world.rs", "g"),
    ("src/browser_world.rs", "s"),
    ("src/browser_world.rs", "u"),
    ("src/conductor.rs", "c"),
    ("src/conductor.rs", "child"),
    ("src/conductor.rs", "g"),
    ("src/conductor.rs", "grandparent"),
    ("src/conductor.rs", "parent"),
    ("src/conductor_framer.rs", "back"),
    ("src/conductor_framer.rs", "c"),
    ("src/conductor_framer.rs", "parent_of"),
    ("src/osc.rs", "parser"),
    ("src/platform/macos/hotkey.rs", "w"),
    ("src/settings_ui.rs", "m"),
    ("src/shortcut_key.rs", "m"),
    ("src/tab_flash.rs", "f"),
    ("src/webhost_win.rs", "setup"),
];

pub(crate) struct File {
    pub path: PathBuf,
    /// The path from `src`, as `NOT_PANES` names it.
    pub name: String,
    /// The code with comments, strings and char literals blanked (offsets and lines kept).
    pub code: String,
    /// Where the test module starts (the end of the production code).
    pub prod_end: usize,
    /// Names bound to a held `ParseState` (`let st = p.state();`): `st.own()` reads, it does not lock.
    pub states: HashSet<String>,
    /// Plain variables some lock call here is made on: the file's names for a pane.
    pub pane_vars: HashSet<String>,
}

impl File {
    fn is_pane_rs(&self) -> bool {
        self.name == "src/pane.rs"
    }

    fn in_app(&self) -> bool {
        self.name.starts_with("src/app/")
    }

    pub(crate) fn line_of(&self, at: usize) -> usize {
        self.code[..at].matches('\n').count() + 1
    }
}

pub(crate) fn make(path: PathBuf, name: String, text: &str) -> File {
    let code = blank(text);
    let prod_end = code.find("#[cfg(test)]\nmod ").unwrap_or(code.len());
    let mut f = File { path, name, code, prod_end, states: HashSet::new(), pane_vars: HashSet::new() };
    let all = raw_locks(&f, 0, f.code.len());
    f.states = all.iter().filter(|l| l.call == "state").filter_map(|l| let_guard(&f, l).map(|g| g.names)).flatten().collect();
    let vars: HashSet<String> = all.iter().filter(|l| is_lock(&f, l) && l.recv == l.last && l.recv != "self").map(|l| l.recv.clone()).collect();
    f.pane_vars = vars;
    f
}

/// Every Rust file under `src` but the scan's own.
pub(super) fn files() -> Vec<File> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    walk(&root.join("src"), &mut paths);
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            (!name.starts_with("src/screen_cell")).then(|| {
                let text = std::fs::read_to_string(&path).unwrap();
                make(path, name, &text)
            })
        })
        .collect()
}

pub(crate) fn blank(text: &str) -> String {
    let b: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let keep = |c: char| if c == '\n' { '\n' } else { ' ' };
    while i < b.len() {
        let c = b[i];
        let next = b.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < b.len() && b[i] != '\n' {
                out.push(' ');
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            while i < b.len() && !(b[i] == '*' && b.get(i + 1) == Some(&'/')) {
                out.push(keep(b[i]));
                i += 1;
            }
            out.push_str("  ");
            i += 2;
        } else if c == 'r' && (next == Some('"') || next == Some('#')) && !b.get(i.wrapping_sub(1)).is_some_and(|p| p.is_alphanumeric() || *p == '_') {
            // A raw string: r"..." or r#"..."#.
            let mut j = i + 1;
            let mut hashes = 0;
            while b.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if b.get(j) != Some(&'"') {
                out.push(c);
                i += 1;
                continue;
            }
            out.push_str(&" ".repeat(j - i + 1));
            i = j + 1;
            while i < b.len() && !(b[i] == '"' && (0..hashes).all(|k| b.get(i + 1 + k) == Some(&'#'))) {
                out.push(keep(b[i]));
                i += 1;
            }
            out.push_str(&" ".repeat(1 + hashes));
            i += 1 + hashes;
        } else if c == '"' {
            out.push(' ');
            i += 1;
            while i < b.len() && b[i] != '"' {
                if b[i] == '\\' {
                    out.push(' ');
                    i += 1;
                }
                if i < b.len() {
                    out.push(keep(b[i]));
                    i += 1;
                }
            }
            out.push(' ');
            i += 1;
        } else if c == '\'' && (next == Some('\\') || b.get(i + 2) == Some(&'\'')) {
            // A char literal; a lifetime has no closing quote two along.
            out.push(' ');
            i += 1;
            while i < b.len() && b[i] != '\'' {
                if b[i] == '\\' {
                    out.push(' ');
                    i += 1;
                }
                out.push(' ');
                i += 1;
            }
            out.push(' ');
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

pub(crate) fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// Where the `(` or `[` that closes at `close` opens.
fn open_of(b: &[u8], close: usize) -> usize {
    let mut depth = 0;
    let mut i = close + 1;
    while i > 0 {
        i -= 1;
        match b[i] {
            b')' | b']' => depth += 1,
            b'(' | b'[' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    0
}

/// The start of the receiver chain that ends at `end` (`self.panes.get(&id)?`, `p`, `a[0]`).
pub(crate) fn chain_start(b: &[u8], mut i: usize) -> usize {
    loop {
        loop {
            match i.checked_sub(1).map(|k| b[k]) {
                Some(b'?') => i -= 1,
                Some(b')' | b']') => i = open_of(b, i - 1),
                _ => break,
            }
        }
        let after = i;
        while i > 0 && is_ident(b[i - 1]) {
            i -= 1;
        }
        if i == after {
            return after;
        }
        if i > 1 && b[i - 1] == b'.' && b[i - 2] != b'.' {
            i -= 1;
            continue;
        }
        return i;
    }
}

/// Every call in `code[from..to]`: (its receiver if it has one, the callee, where it starts).
fn calls(code: &str, from: usize, to: usize) -> Vec<(Option<String>, String, usize)> {
    const NOT_CALLS: [&str; 8] = ["if", "while", "match", "for", "return", "fn", "in", "as"];
    let b = code.as_bytes();
    let mut out = Vec::new();
    for (k, _) in code[from..to].match_indices('(') {
        let open = from + k;
        let mut i = open;
        while i > 0 && is_ident(b[i - 1]) {
            i -= 1;
        }
        if i == open || b[i].is_ascii_digit() {
            continue;
        }
        let callee = &code[i..open];
        if NOT_CALLS.contains(&callee) || code[..i].trim_end().ends_with("fn") {
            continue;
        }
        let recv = (i > 0 && b[i - 1] == b'.').then(|| {
            let start = chain_start(b, i - 1);
            code[start..i - 1].chars().filter(|c| !c.is_whitespace()).collect::<String>()
        });
        out.push((recv, callee.to_string(), i));
    }
    out
}

/// The receiver's own name: its last path segment, with trailing calls, indexes and `?` dropped.
pub(crate) fn last_name(recv: &str) -> &str {
    let b = recv.as_bytes();
    let mut end = b.len();
    while end > 0 && matches!(b[end - 1], b'?' | b')' | b']') {
        if b[end - 1] == b'?' {
            end -= 1;
            continue;
        }
        let mut depth = 0;
        let mut i = end;
        while i > 0 {
            i -= 1;
            match b[i] {
                b')' | b']' => depth += 1,
                b'(' | b'[' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
        end = i;
    }
    let r = &recv[..end];
    r.rfind('.').map_or(r, |i| &r[i + 1..])
}

/// A function's signature in the production code (from `fn` to the body's `{`, or the `;` of a
/// declaration): its line, its name, and whether it is indented (a method or a nested fn).
pub(crate) struct Sig {
    pub line: usize,
    pub name: String,
    /// What follows the parameter list: the return type and any where clause.
    pub ret: String,
    pub indented: bool,
}

/// Every signature in the production code of `file`, however rustfmt wrapped it.
pub(crate) fn signatures(file: &File) -> Vec<Sig> {
    let code = &file.code[..file.prod_end];
    let b = code.as_bytes();
    let mut out = Vec::new();
    for (at, _) in code.match_indices("fn ") {
        if at > 0 && is_ident(b[at - 1]) {
            continue;
        }
        let name: String = code[at + 3..].trim_start().bytes().take_while(|c| is_ident(*c)).map(char::from).collect();
        if name.is_empty() {
            continue;
        }
        let mut depth = 0i32;
        let mut end = code.len();
        for (i, &c) in b.iter().enumerate().skip(at) {
            match c {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b'{' | b';' if depth == 0 => {
                    end = i;
                    break;
                }
                _ => {}
            }
        }
        let text = &code[at..end];
        // The parameters close at the first `)` back at depth 0 (generics hold no parentheses).
        let mut d = 0i32;
        let close = text.bytes().position(|c| match c {
            b'(' => { d += 1; false }
            b')' => { d -= 1; d == 0 }
            _ => false,
        });
        let ret = close.map_or(String::new(), |c| text[c + 1..].to_string());
        let line_start = code[..at].rfind('\n').map_or(0, |i| i + 1);
        out.push(Sig { line: file.line_of(at), name, ret, indented: at > line_start && b[line_start] == b' ' });
    }
    out
}

/// One lock call: its receiver (spaces dropped), the receiver's own name, the call, and where.
#[derive(Clone)]
pub(crate) struct Lock {
    pub recv: String,
    pub last: String,
    pub call: &'static str,
    pub start: usize,
    pub end: usize,
}

/// Every `.screen()`, `.state()`, `.own()` and `.own_mut()` call in `code[from..to]`, whatever
/// the receiver (an empty receiver is kept: the sanity test reports it).
fn raw_locks(file: &File, from: usize, to: usize) -> Vec<Lock> {
    let b = file.code.as_bytes();
    let mut out = Vec::new();
    for (k, _) in file.code[from..to].match_indices("()") {
        let close = from + k;
        let mut i = close;
        while i > 0 && is_ident(b[i - 1]) {
            i -= 1;
        }
        let Some(call) = LOCKS.iter().find(|l| **l == &file.code[i..close]) else { continue };
        if i == 0 || b[i - 1] != b'.' || (i > 1 && b[i - 2] == b'.') {
            continue;
        }
        let start = chain_start(b, i - 1);
        let recv: String = file.code[start..i - 1].chars().filter(|c| !c.is_whitespace()).collect();
        let last = last_name(&recv).to_string();
        out.push(Lock { recv, last, call, start, end: close + 2 });
    }
    for name in PRODUCERS {
        for (k, _) in file.code[from..to].match_indices(&format!("{name}(")) {
            let at = from + k;
            let open = at + name.len();
            // Not `x.name(`, `fn name(` or part of a longer name.
            let before = file.code[..at].trim_end();
            if (at > 0 && (is_ident(b[at - 1]) || b[at - 1] == b'.')) || before.ends_with("fn") {
                continue;
            }
            let mut depth = 0;
            let close = b[open..].iter().position(|c| match c {
                b'(' | b'[' => { depth += 1; false }
                b')' | b']' => { depth -= 1; depth == 0 }
                _ => false,
            });
            let Some(close) = close.map(|c| open + c) else { continue };
            let arg: String = file.code[open + 1..close].chars().filter(|c| !c.is_whitespace()).collect();
            let recv = arg.trim_start_matches('&').to_string();
            let last = last_name(&recv).to_string();
            out.push(Lock { recv, last, call: name, start: at, end: close + 1 });
        }
    }
    out.sort_by_key(|l| l.start);
    out
}

/// Whether a lock call locks a pane: anything but a known other type or a held `ParseState`.
fn is_lock(file: &File, l: &Lock) -> bool {
    if NOT_PANES.iter().any(|(f, n)| *f == file.name && *n == l.last) {
        return false;
    }
    !(matches!(l.call, "own" | "own_mut") && file.states.contains(&l.recv))
}

/// The pane locks in `code[from..to]`.
pub(super) fn pane_locks(file: &File, from: usize, to: usize) -> Vec<Lock> {
    raw_locks(file, from, to).into_iter().filter(|l| is_lock(file, l)).collect()
}

/// How many pane locks one line takes (the line scan).
pub(super) fn line_locks(file: &File, line_start: usize, line_end: usize) -> usize {
    pane_locks(file, line_start, line_end).len()
}

/// The lock calls no rule could place: no receiver, or a `NOT_PANES` entry that matches nothing.
pub(super) fn unclassified(files: &[File]) -> Vec<String> {
    let mut bad = Vec::new();
    let mut used = HashSet::new();
    for f in files {
        for l in raw_locks(f, 0, f.code.len()) {
            if l.recv.is_empty() || l.last.is_empty() {
                bad.push(format!("{}:{}: a lock call with no receiver the scan can name", f.name, f.line_of(l.start)));
            }
            if let Some(e) = NOT_PANES.iter().find(|(n, r)| *n == f.name && *r == l.last) {
                used.insert(*e);
            }
        }
    }
    for e in NOT_PANES {
        if !used.contains(&e) {
            bad.push(format!("NOT_PANES {e:?} matches no call any more"));
        }
    }
    bad
}

/// Whether `recv` names a pane in `file`: through `panes`, a variable some lock is made on here,
/// or `self` in `pane.rs`.
fn is_pane_recv(file: &File, recv: &str) -> bool {
    recv.contains("panes") || (file.is_pane_rs() && recv == "self") || file.pane_vars.contains(recv)
}

/// Where the statement (or block tail, closure body or match arm) holding `at` starts.
pub(crate) fn stmt_start(b: &[u8], at: usize) -> usize {
    let mut depth = 0;
    let mut i = at;
    while i > 0 {
        i -= 1;
        match b[i] {
            b')' | b']' => depth += 1,
            b'(' | b'[' if depth > 0 => depth -= 1,
            b'}' if depth > 0 => depth += 1,
            b'{' if depth > 0 => depth -= 1,
            b';' | b'{' | b'}' if depth == 0 => return i + 1,
            _ => {}
        }
    }
    0
}

/// Where the `let` statement starting at `from` ends: its `;` at depth 0.
fn let_end(b: &[u8], from: usize) -> usize {
    let mut depth = 0i32;
    for (i, &c) in b.iter().enumerate().skip(from) {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
            }
            b';' if depth == 0 => return i,
            _ => {}
        }
    }
    b.len()
}

/// Whether the lock at `at` is inside a closure that starts after `from`: its innermost open
/// group begins with `|...|` (or `move |`).
fn in_closure(b: &[u8], from: usize, at: usize) -> bool {
    let mut depth = 0;
    let mut i = at;
    while i > from {
        i -= 1;
        match b[i] {
            b')' | b']' | b'}' => depth += 1,
            b'(' | b'[' | b'{' if depth > 0 => depth -= 1,
            b'(' | b'[' | b'{' => {
                let inner = String::from_utf8_lossy(&b[i + 1..at]);
                let t = inner.trim_start();
                let t = t.strip_prefix("move").map_or(t, str::trim_start);
                if t.starts_with('|') {
                    return true;
                }
            }
            b'|' if depth == 0 => {
                // `|x| x.own()` straight in an argument list, or after a comma.
                let before = String::from_utf8_lossy(&b[from..i]);
                if before.matches('|').count() % 2 == 1 {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// A `let` that binds a guard: its names (none for `_`), and the pane: None for a guard taken
/// inside a closure (`.map(|x| x.own())`), which may be any pane.
pub(super) struct LetGuard {
    pub names: Vec<String>,
    pub recv: Option<String>,
    /// The end of the `let` statement.
    pub end: usize,
}

fn let_guard(file: &File, l: &Lock) -> Option<LetGuard> {
    let b = file.code.as_bytes();
    let start = stmt_start(b, l.start);
    let head = file.code[start..l.start].trim_start();
    let rest = head.strip_prefix("let ")?;
    // The `=` at depth 0 that is not part of `==`, `=>`, `<=`, `>=` or `!=`.
    let mut depth = 0;
    let mut eq = None;
    let rb = rest.as_bytes();
    for (i, &c) in rb.iter().enumerate() {
        match c {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' | b'>' => depth -= 1,
            b'=' if depth == 0 && rb.get(i + 1) != Some(&b'=') && rb.get(i + 1) != Some(&b'>') && !matches!(rb.get(i.wrapping_sub(1)), Some(b'=' | b'<' | b'>' | b'!')) => {
                eq = Some(i);
                break;
            }
            _ => {}
        }
    }
    let eq = eq?;
    let pattern = &rest[..eq];
    let value = rest[eq + 1..].trim_start();
    let end = let_end(b, start);
    let after: String = file.code[l.end..end].chars().filter(|c| !c.is_whitespace()).collect();
    let after = after.split("else").next().unwrap_or("").to_string();
    let field_chain = |s: &str| s.split('.').skip(1).all(|seg| !seg.is_empty() && seg.bytes().all(is_ident)) && (s.is_empty() || s.starts_with('.'));
    let recv = if after.trim_end_matches('?').is_empty() {
        if in_closure(b, start, l.start) {
            return None;
        }
        Some(l.recv.clone())
    } else if after.trim_end_matches('?').bytes().all(|c| c == b')') && in_closure(b, start, l.start) {
        // `let s = panes.get(p).map(|x| x.own())?;`: an Option of a guard.
        None
    } else if value.starts_with('&') && field_chain(&after) && !in_closure(b, start, l.start) {
        // `let s = &p.own().shell;`: the temporary lives as long as the borrow.
        Some(l.recv.clone())
    } else {
        return None;
    };
    let names = pattern.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty() && !matches!(*w, "mut" | "ref" | "_") && w.chars().next().is_some_and(|c| c.is_lowercase() || c == '_')).map(str::to_string).collect();
    Some(LetGuard { names, recv, end })
}

/// The end of the block holding `at` (the offset of its closing brace).
fn block_end(code: &str, at: usize) -> usize {
    let mut depth = 0i32;
    for (i, c) in code[at..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return at + i,
            '}' => depth -= 1,
            _ => {}
        }
    }
    code.len()
}

/// The end of the construct whose head holds `at`: past the block the head opens (a `{` inside
/// the head's parentheses, a closure body, does not open it).
fn head_end(code: &str, at: usize) -> usize {
    let b = code.as_bytes();
    let mut depth = 0i32;
    for (i, &c) in b.iter().enumerate().skip(at) {
        match c {
            b'(' | b'[' => depth += 1,
            // The lock may sit inside the head's own parentheses: closing them stays at depth 0.
            b')' | b']' => depth = (depth - 1).max(0),
            b'{' if depth == 0 => return block_end(code, i + 1),
            b'{' => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            b';' if depth == 0 => return i,
            _ => {}
        }
    }
    code.len()
}

/// Where the temporary of a lock that no `let` or head keeps dies: the end of its statement, of
/// the closure or argument group it is in, of its match arm, or the `{` of a plain `if` / `while`.
fn temp_end(b: &[u8], start: usize, at: usize) -> usize {
    let arm = String::from_utf8_lossy(&b[start..at]).contains("=>");
    let mut depth = 0i32;
    for (i, &c) in b.iter().enumerate().skip(at) {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' | b'}' if depth == 0 => return i,
            b')' | b']' | b'}' => depth -= 1,
            b'{' if depth == 0 => return i,
            b'{' => depth += 1,
            b';' if depth == 0 => return i,
            b',' if depth == 0 && arm => return i,
            _ => {}
        }
    }
    b.len()
}

/// The end of the boolean operand of a head holding `at`: the next `&&`, `||` or `{` at depth 0
/// (a let chain drops a bool operand's temporaries before the block, a `let`'s after it).
fn operand_end(b: &[u8], at: usize) -> usize {
    let mut depth = 0i32;
    for (i, &c) in b.iter().enumerate().skip(at) {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' if depth == 0 => return i,
            b')' | b']' => depth -= 1,
            b'{' | b';' if depth == 0 => return i,
            b'&' | b'|' if depth == 0 && b.get(i + 1) == Some(&c) => return i,
            _ => {}
        }
    }
    b.len()
}

/// Whether the lock at the end of `head` sits in a `let` of the head (its scrutinee), not in a
/// boolean operand of a let chain.
fn in_let_operand(head: &str) -> bool {
    let b = head.as_bytes();
    let mut depth = 0i32;
    let mut cut = 0;
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'&' | b'|' if depth == 0 && b.get(i + 1) == Some(&c) => cut = i + 2,
            _ => {}
        }
    }
    let op = head[cut..].trim_start();
    let op = op.strip_prefix("else").map_or(op, str::trim_start);
    let op = op.strip_prefix("if ").or_else(|| op.strip_prefix("while ")).map_or(op, str::trim_start);
    op.starts_with("let ") || cut == 0
}

/// A held lock: its pane (None: any), where it lives, and how it is held.
pub(crate) struct Held {
    pub recv: Option<String>,
    pub at: usize,
    pub from: usize,
    pub end: usize,
    pub how: &'static str,
}

/// Every pane lock of the production code of `file`, with where it lives.
fn held(file: &File) -> Vec<Held> {
    held_of(file, pane_locks(file, 0, file.prod_end))
}

/// Where each of `locks` (taken in the production code of `file`) lives.
pub(crate) fn held_of(file: &File, locks: Vec<Lock>) -> Vec<Held> {
    let code = &file.code[..file.prod_end];
    let b = code.as_bytes();
    let mut out = Vec::new();
    for l in locks {
        let start = stmt_start(b, l.start);
        let head = code[start..l.start].trim_start();
        if let Some(g) = let_guard(file, &l) {
            let mut end = block_end(code, g.end);
            // An explicit drop at the guard's own depth ends it.
            let mut depth = 0i32;
            for (i, c) in code[g.end..end].char_indices() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    'd' if depth == 0 && g.names.iter().any(|n| code[g.end + i..].starts_with(&format!("drop({n});"))) => {
                        end = g.end + i;
                        break;
                    }
                    _ => {}
                }
            }
            out.push(Held { recv: g.recv, at: l.start, from: l.end, end, how: "a let" });
            continue;
        }
        // A head keeps its scrutinee's temporaries for its whole block: `if let`, `while let`,
        // `match`, `for`, a let chain, also inside a `let x = match ...` value.
        let head_kw = ["if let ", "while let ", "match ", "for "].iter().filter_map(|k| head.rfind(k).filter(|&p| p == 0 || !is_ident(head.as_bytes()[p - 1]))).any(|p| !head[p..].contains('{')) || (head.starts_with("if ") && head.contains(" let ") && !head.contains('{'));
        if head_kw && !in_closure(b, start, l.start) {
            let (end, how) = if in_let_operand(head) { (head_end(code, l.end), "a head") } else { (operand_end(b, l.end), "its condition") };
            out.push(Held { recv: Some(l.recv.clone()), at: l.start, from: l.end, end, how });
            continue;
        }
        out.push(Held { recv: Some(l.recv.clone()), at: l.start, from: l.end, end: temp_end(b, start, l.end), how: "its statement" });
    }
    out
}

/// The functions of one kind: name to bodies (file index, body start, body end).
type Bodies = HashMap<String, Vec<(usize, usize, usize)>>;

/// Every `fn` in the production code, by the impl it is in: `App`, `Pane`, or none (a free
/// function at the top level).
fn functions(files: &[File]) -> (Bodies, Bodies, Bodies) {
    let (mut app, mut pane, mut free) = (Bodies::new(), Bodies::new(), Bodies::new());
    for (k, f) in files.iter().enumerate() {
        let code = &f.code[..f.prod_end];
        let mut impls: Vec<(&str, usize, usize)> = Vec::new();
        let mut at = 0;
        for line in code.split_inclusive('\n') {
            let start = at;
            at += line.len();
            for t in ["App", "Pane"] {
                if line.starts_with(&format!("impl {t} {{")) {
                    impls.push((t, start + line.len(), block_end(code, start + line.len())));
                }
            }
            let trimmed = line.trim_start();
            let indent = line.len() - trimmed.len();
            let mut rest = trimmed;
            for p in ["pub(crate) ", "pub(super) ", "pub ", "const ", "async ", "unsafe "] {
                rest = rest.strip_prefix(p).unwrap_or(rest);
            }
            let Some(sig) = rest.strip_prefix("fn ") else { continue };
            let name: String = sig.bytes().take_while(|c| is_ident(*c)).map(char::from).collect();
            if name.is_empty() {
                continue;
            }
            let from = start + indent;
            let Some(open) = code[from..].find(['{', ';']).map(|i| from + i) else { continue };
            if code.as_bytes()[open] == b';' {
                continue;
            }
            let body = (k, open + 1, block_end(code, open + 1));
            match impls.iter().find(|(_, a, b)| from > *a && from < *b) {
                Some(("App", _, _)) => app.entry(name).or_default().push(body),
                Some(_) => pane.entry(name).or_default().push(body),
                None if indent == 0 => free.entry(name).or_default().push(body),
                None => {}
            }
        }
    }
    (app, pane, free)
}

/// Whether the call whose `(` is at `open` hands over `recv` (any pane of the file, for None).
fn hands_over(file: &File, open: usize, recv: Option<&str>) -> bool {
    let b = file.code.as_bytes();
    let mut depth = 0;
    let mut end = open;
    for (i, c) in b[open..].iter().enumerate() {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => {
                depth -= 1;
                if depth == 0 {
                    end = open + i;
                    break;
                }
            }
            _ => {}
        }
    }
    let args: String = file.code[open + 1..end].chars().filter(|c| !c.is_whitespace()).collect();
    let words: Vec<&str> = args.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).collect();
    match recv {
        Some(r) if r.bytes().all(is_ident) => words.contains(&r),
        Some(r) => args.contains(r),
        None => args.contains("panes") || words.iter().any(|w| file.pane_vars.contains(*w) || (file.is_pane_rs() && *w == "self")),
    }
}

/// The App methods, Pane methods and free functions that lock a pane, to a fixed point.
struct Lockers {
    app: HashSet<String>,
    pane: HashSet<String>,
    free: HashSet<String>,
}

/// What one call reaches: a pane's method (on a pane), `self`'s, or a free function handed a pane.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    PaneMethod,
    SelfMethod,
    FreeWithPane,
    Other,
}

fn reach(file: &File, recv: Option<&str>, callee: &str, at: usize) -> Reach {
    match recv {
        Some("self") => Reach::SelfMethod,
        Some(r) if is_pane_recv(file, r) => Reach::PaneMethod,
        Some(_) => Reach::Other,
        None if hands_over(file, at + callee.len(), None) => Reach::FreeWithPane,
        None => Reach::Other,
    }
}

fn lockers(files: &[File]) -> Lockers {
    let (app, pane, free) = functions(files);
    let mut l = Lockers { app: HashSet::new(), pane: HashSet::new(), free: HashSet::new() };
    // (kind: 0 App, 1 Pane, 2 free; name; every call of every body with what it reaches).
    let mut graph: Vec<(usize, String, Vec<(String, Reach)>)> = Vec::new();
    for (kind, bodies) in [(0, &app), (1, &pane), (2, &free)] {
        for (name, list) in bodies {
            let mut direct = false;
            let mut all = Vec::new();
            for &(k, a, b) in list {
                let f = &files[k];
                direct |= !pane_locks(f, a, b).is_empty();
                all.extend(calls(&f.code, a, b).into_iter().map(|(r, c, at)| {
                    let w = reach(f, r.as_deref(), &c, at);
                    (c, w)
                }));
            }
            if direct {
                [&mut l.app, &mut l.pane, &mut l.free][kind].insert(name.clone());
            }
            graph.push((kind, name.clone(), all));
        }
    }
    loop {
        let mut grew = false;
        for (kind, name, calls) in &graph {
            if [&l.app, &l.pane, &l.free][*kind].contains(name) {
                continue;
            }
            let hit = calls.iter().any(|(callee, w)| match w {
                Reach::SelfMethod if *kind == 0 => l.app.contains(callee),
                Reach::SelfMethod if *kind == 1 => l.pane.contains(callee),
                Reach::PaneMethod => l.pane.contains(callee),
                Reach::FreeWithPane => l.free.contains(callee),
                _ => false,
            });
            if hit {
                [&mut l.app, &mut l.pane, &mut l.free][*kind].insert(name.clone());
                grew = true;
            }
        }
        if !grew {
            return l;
        }
    }
}

/// Every place a held lock meets a second lock of its pane: a lock call on it, a Pane method of
/// it that locks, an App method that locks any pane, or a free function that locks and is handed it.
pub(super) fn relocks() -> Vec<String> {
    relocks_in(&files())
}

fn relocks_in(files: &[File]) -> Vec<String> {
    let l = lockers(files);
    let mut bad = Vec::new();
    for file in files {
        for h in held(file) {
            if h.from >= h.end {
                continue;
            }
            let same = |r: &str| match &h.recv {
                Some(g) => g == r,
                None => is_pane_recv(file, r),
            };
            let mut why = pane_locks(file, h.from, h.end).into_iter().find(|lk| same(&lk.recv)).map(|lk| (lk.start, format!("{}.{}()", lk.recv, lk.call)));
            if why.is_none() {
                for (recv, callee, at) in calls(&file.code, h.from, h.end) {
                    let hit = match reach(file, recv.as_deref(), &callee, at) {
                        Reach::SelfMethod if file.in_app() => l.app.contains(&callee),
                        Reach::SelfMethod if file.is_pane_rs() => h.recv.as_deref().is_none_or(|g| g == "self") && l.pane.contains(&callee),
                        Reach::PaneMethod => same(recv.as_deref().unwrap_or("")) && l.pane.contains(&callee),
                        Reach::FreeWithPane => l.free.contains(&callee) && hands_over(file, at + callee.len(), h.recv.as_deref()),
                        _ => false,
                    };
                    if hit {
                        why = Some((at, format!("{callee}()")));
                        break;
                    }
                }
            }
            if let Some((at, what)) = why {
                bad.push(format!("{}:{}: the lock on {} (held by {}) is held over {} at line {}", file.name, file.line_of(h.at), h.recv.as_deref().unwrap_or("a pane"), h.how, what, file.line_of(at)));
            }
        }
    }
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(code: &str, name: &str) -> File {
        make(PathBuf::from(name), name.to_string(), code)
    }

    #[test]
    fn literals_and_comments_are_blanked() {
        let b = blank("let a = \"p.screen()\"; // p.screen()\nlet c = 'x'; fn f<'a>() {}");
        assert!(!b.contains("screen"), "{b}");
        assert!(b.contains("fn f<'a>()"), "lifetimes stay");
        assert_eq!(b.lines().count(), 2);
    }

    /// Every lock call is a lock whatever its receiver's name, but a known other type's and a
    /// held `ParseState`'s.
    #[test]
    fn every_name_is_a_pane_but_the_known_others() {
        let f = named("fn x() { t.screen(); flash.state(); self.panes.get(&id)?.own(); let st = q.state(); st.own(); }", "src/app/mod.rs");
        let r: Vec<String> = pane_locks(&f, 0, f.code.len()).into_iter().map(|l| l.recv).collect();
        assert_eq!(r, ["t", "self.panes.get(&id)?", "q"]);
    }

    /// The guard and head forms, over several lines, and where each ends.
    #[test]
    fn guards_span_lines_and_end_where_rust_drops_them() {
        let code = "fn x() {\n    let s = self\n        .panes\n        .get(p)\n        .map(|x| x.own())?;\n    a();\n    drop(s);\n    b();\n    if let Some(m) =\n        t.screen().mark()\n    {\n        c();\n    }\n    match k.screen().list().iter().map(|z| { z }).next() {\n        _ => d(),\n    }\n    e(u.screen().len());\n    f();\n}\n";
        let f = named(code, "src/app/x.rs");
        let h = held(&f);
        let span = |i: usize| &f.code[h[i].from..h[i].end];
        assert_eq!(h.len(), 4);
        assert!(h[0].recv.is_none() && span(0).contains("a()") && !span(0).contains("b()"), "an Option of a guard, to its drop");
        assert!(span(1).contains("c()"), "a multi-line if let head holds its block");
        assert!(span(2).contains("d()"), "a closure's braces do not end a match head");
        assert!(!span(3).contains("f()"), "a plain temporary dies with its statement");
    }

    /// The scan finds a relock two calls away, through an App method and a Pane method on a pane
    /// of any name, and leaves a guard dropped before the call alone.
    #[test]
    fn a_relock_through_calls_is_found() {
        let pane = named("impl Pane {\n    pub fn size(&self) -> usize {\n        self.screen().cols()\n    }\n\n    pub fn width(&self) -> usize {\n        self.size()\n    }\n}\n", "src/pane.rs");
        let app = named(
            "impl App {\n    fn helper(&self, id: u32) -> usize {\n        self.panes.get(&id).map_or(0, |t| t.width())\n    }\n\n    fn bad(&self, t: &Pane) {\n        let s = t.screen();\n        let n = self.helper(1);\n    }\n\n    fn also_bad(&self, t: &Pane) {\n        if let Some(m) = t.screen().mark() {\n            t.width();\n        }\n    }\n\n    fn fine(&self, t: &Pane) {\n        let s = t.screen();\n        drop(s);\n        self.helper(1);\n    }\n\n    fn chain_fine(&self, x: Option<&Pane>) {\n        if let Some(t) = x && !t.screen().y() {\n            t.width();\n        }\n    }\n\n    fn literal_bad(&self, t: &Pane) -> S {\n        S { a: t.own().b(), c: t.width() }\n    }\n}\n",
            "src/app/a.rs",
        );
        let bad = relocks_in(&[pane, app]);
        assert_eq!(bad.len(), 3, "{bad:?}");
        assert!(bad[0].contains(":7:") && bad[0].contains("helper()"), "{bad:?}");
        assert!(bad[1].contains(":12:") && bad[1].contains("width()"), "{bad:?}");
        // A let chain drops a bool operand's guard before the block; a struct literal keeps its
        // fields' temporaries to the end of the statement.
        assert!(bad[2].contains(":30:") && bad[2].contains("width()"), "{bad:?}");
    }
    /// A wrapper that returns a guard locks like the call inside it: the freeze's two shapes.
    #[test]
    fn a_guard_returning_function_is_a_lock() {
        let f = named("pub(super) fn access_screen(p: &Pane) -> ScreenRef<'_> {\n    p.own()\n}\nfn x(p: &Pane) {\n    t.settle(now, &|a| access_screen(p).text(a), access_screen(p).cursor());\n    let b = access_screen(&p).cursor() - access_screen(&p).line();\n    let s = access_screen(p);\n    s.cursor();\n}\n", "src/app/y.rs");
        let counts: Vec<usize> = f.code.split('\n').scan(0, |at, line| { let n = line_locks(&f, *at, *at + line.len()); *at += line.len() + 1; Some(n) }).collect();
        assert_eq!(counts, [0, 1, 0, 0, 2, 2, 1, 0, 0, 0], "the definition counts one (its own .own()), the call sites as many as they take");
        let h = held(&f);
        assert!(h.iter().any(|h| h.how == "a let"), "a let of the wrapper holds to the block end");
    }

}
