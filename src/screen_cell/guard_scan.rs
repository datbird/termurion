//! Source scans that keep a pane's lock from being taken twice on one thread: a guard (bound by
//! `let`, or alive in an `if let`, `while let`, `match` or `for` head) is followed to the end of
//! its scope, and into the Pane and App methods called there that lock a pane, transitively.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use std::sync::LazyLock;

use regex::Regex;

/// The calls that lock a pane's cell.
const LOCKS: &str = "screen|state|own|own_mut";

/// Names a pane goes by. Everything else that has a `state()` or `screen()` (a conductor, a tab
/// flash, a winit window) is another type; in `pane.rs` every receiver is a pane but a guard.
const PANE_NAMES: [&str; 5] = ["p", "pane", "old", "fresh", "q"];

/// Guard variables: `st.own()` reads a held `ParseState`, it locks nothing.
const GUARD_NAMES: [&str; 3] = ["st", "a", "b"];

pub(super) struct File {
    pub path: PathBuf,
    /// The code with comments, strings and char literals blanked (offsets and lines kept).
    pub code: String,
    /// Where the test module starts (the end of the production code).
    pub prod_end: usize,
}

impl File {
    fn is_pane_rs(&self) -> bool {
        self.path.ends_with("src/pane.rs")
    }

    fn line_of(&self, at: usize) -> usize {
        self.code[..at].matches('\n').count() + 1
    }

    fn short(&self) -> String {
        let p = self.path.to_string_lossy();
        p[p.find("src").unwrap_or(0)..].to_string()
    }
}

/// Every Rust file under `src` but the cell's own.
pub(super) fn files() -> Vec<File> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") && !p.starts_with(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/screen_cell")) && !p.ends_with("screen_cell.rs") {
                out.push(p);
            }
        }
    }
    let mut paths = Vec::new();
    walk(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut paths);
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let code = blank(&std::fs::read_to_string(&path).unwrap());
            let prod_end = code.find("#[cfg(test)]\nmod ").unwrap_or(code.len());
            File { path, code, prod_end }
        })
        .collect()
}

/// `text` with comments, string and char literals turned to spaces; newlines stay.
pub(super) fn blank(text: &str) -> String {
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

/// One lock call: its receiver (spaces dropped) and where it is.
pub(super) struct Lock {
    pub recv: String,
    pub start: usize,
    pub end: usize,
}

fn is_ident(c: u8) -> bool {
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
fn chain_start(b: &[u8], mut i: usize) -> usize {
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
fn last_name(recv: &str) -> &str {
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

/// Whether a lock call on `recv` locks a pane.
pub(super) fn is_pane(file: &File, recv: &str) -> bool {
    let name = last_name(recv);
    if GUARD_NAMES.contains(&name) {
        return false;
    }
    file.is_pane_rs() || recv.contains("panes") || PANE_NAMES.contains(&name)
}

/// The pane locks in `code[from..to]`.
pub(super) fn pane_locks(file: &File, from: usize, to: usize) -> Vec<Lock> {
    let b = file.code.as_bytes();
    let mut out = Vec::new();
    for (k, _) in file.code[from..to].match_indices("()") {
        let close = from + k;
        let mut i = close;
        while i > 0 && is_ident(b[i - 1]) {
            i -= 1;
        }
        let name = &file.code[i..close];
        if i == 0 || b[i - 1] != b'.' || !LOCKS.split('|').any(|l| l == name) {
            continue;
        }
        let start = chain_start(b, i - 1);
        if start == i - 1 {
            continue;
        }
        let recv: String = file.code[start..i - 1].chars().filter(|c| !c.is_whitespace()).collect();
        if is_pane(file, &recv) {
            out.push(Lock { recv, start, end: close + 2 });
        }
    }
    out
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

/// The end of the construct whose head holds `at`: past the block the head opens.
fn head_end(code: &str, at: usize) -> usize {
    let mut depth = 0i32;
    for (i, c) in code[at..].char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ';' if depth <= 0 => return at + i,
            '{' if depth <= 0 => {
                let open = at + i + 1;
                return block_end(code, open);
            }
            _ => {}
        }
    }
    code.len()
}

/// The functions of one kind: name to bodies (a name can be defined more than once).
type Bodies = HashMap<String, Vec<(usize, usize, usize)>>;

/// Every `fn` in the production code: (file index, body start, body end), by the impl it is in
/// (`App`, `Pane`) or none for a free function.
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

/// The names of `bodies` that lock a pane, directly or through calls, to a fixed point.
struct Lockers {
    app: HashSet<String>,
    pane: HashSet<String>,
    free: HashSet<String>,
}

fn lockers(files: &[File]) -> Lockers {
    let (app, pane, free) = functions(files);
    let mut l = Lockers { app: HashSet::new(), pane: HashSet::new(), free: HashSet::new() };
    // Each body's calls, read once: (receiver, callee, whether a pane is among the arguments).
    let calls = |k: usize, a: usize, b: usize| -> Vec<(Option<String>, String, bool)> {
        let code = &files[k].code;
        calls(code, a, b).into_iter().map(|(r, c, at)| (r, c.clone(), hands_over(code, at + c.len(), None))).collect()
    };
    let mut graph: Vec<(usize, String, Vec<(Option<String>, String, bool)>)> = Vec::new();
    // A body locks directly; pane methods only through `self`, the others through any pane.
    for (kind, bodies) in [(0, &app), (1, &pane), (2, &free)] {
        for (name, list) in bodies {
            let direct = list.iter().any(|&(k, a, b)| pane_locks(&files[k], a, b).iter().any(|lk| kind != 1 || lk.recv == "self"));
            if direct {
                [&mut l.app, &mut l.pane, &mut l.free][kind].insert(name.clone());
            }
            let mut all = Vec::new();
            for &(k, a, b) in list {
                all.extend(calls(k, a, b));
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
            let hit = calls.iter().any(|(recv, callee, handed)| match recv.as_deref() {
                Some("self") if *kind == 0 => l.app.contains(callee),
                Some("self") if *kind == 1 => l.pane.contains(callee),
                Some("self") => false,
                Some(r) => PANE_NAMES.contains(&last_name(r)) && l.pane.contains(callee),
                None => *handed && l.free.contains(callee),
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

/// A held guard: on which pane, from where to where.
struct Held {
    recv: Option<String>,
    at: usize,
    end: usize,
}

/// The guards the production code of `file` holds past the statement that takes them.
fn guards(file: &File) -> Vec<Held> {
    let code = &file.code[..file.prod_end];
    static LET_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"let\s+(?:mut\s+)?([a-z_][a-z0-9_]*)\s*(?::[^=]*)?=\s*(&\s*(?:mut\s+)?\*?)?$").unwrap());
    static MAP_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"let\s+(?:mut\s+)?([a-z_][a-z0-9_]*)\s*=.*\.map\(\|[a-z_]+\|\s*$").unwrap());
    static HEAD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:if let|while let|match|for)\b([^|{;]*)$").unwrap());
    static FIELD_ONLY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:\.[a-z_][a-z0-9_]*)*;").unwrap());
    let (let_re, map_re, head_re) = (&*LET_RE, &*MAP_RE, &*HEAD_RE);
    let mut out = Vec::new();
    for lk in pane_locks(file, 0, code.len()) {
        let line_start = code[..lk.start].rfind('\n').map_or(0, |i| i + 1);
        let before = &code[line_start..lk.start];
        let after = code[lk.end..].trim_start();
        let (name, recv, end) = if let Some(c) = let_re.captures(before) {
            let borrowed = c.get(2).is_some();
            // A guard itself, or a borrow of its field the temporary is extended for.
            if !(after.starts_with(';') || (borrowed && FIELD_ONLY.is_match(after))) {
                continue;
            }
            (Some(c[1].to_string()), Some(lk.recv.clone()), block_end(code, lk.end))
        } else if let Some(c) = map_re.captures(before) {
            if !after.starts_with(");") {
                continue;
            }
            (Some(c[1].to_string()), None, block_end(code, lk.end))
        } else if head_re.is_match(before) {
            (None, Some(lk.recv.clone()), head_end(code, lk.end))
        } else {
            continue;
        };
        // An explicit drop at the guard's own depth ends it.
        let end = match &name {
            Some(n) => {
                let drop = format!("drop({n});");
                let mut depth = 0i32;
                let mut stop = end;
                let seg = &code[lk.end..end];
                for (i, c) in seg.char_indices() {
                    match c {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ if depth == 0 && seg[i..].starts_with(&drop) => {
                            stop = lk.end + i;
                            break;
                        }
                        _ => {}
                    }
                }
                stop
            }
            None => end,
        };
        out.push(Held { recv, at: lk.start, end });
    }
    out
}

/// Every place a held guard meets a second lock of a pane: a lock call on the same pane, a
/// Pane method of it that locks, or an App method or free function that locks some pane.
pub(super) fn relocks() -> Vec<String> {
    relocks_in(&files())
}

fn relocks_in(files: &[File]) -> Vec<String> {
    let l = lockers(files);
    let mut bad = Vec::new();
    for file in files {
        let in_app = file.path.to_string_lossy().contains("/src/app/");
        for g in guards(file) {
            let seg_from = file.code[g.at..].find(['\n', ';']).map_or(g.end, |i| g.at + i).min(g.end);
            let mut why = None;
            for lk in pane_locks(file, seg_from, g.end) {
                if g.recv.as_deref().is_none_or(|r| r == lk.recv) {
                    why = Some((lk.start, format!("{}.lock", lk.recv)));
                    break;
                }
            }
            if why.is_none() {
                for (recv, callee, at) in calls(&file.code, seg_from, g.end) {
                    let callee = callee.as_str();
                    let hit = match recv {
                        Some(r) if r == "self" && in_app => l.app.contains(callee),
                        Some(r) if r == "self" && file.is_pane_rs() => g.recv.as_deref() == Some("self") && l.pane.contains(callee),
                        Some(r) => g.recv.as_deref().is_none_or(|g| g == r) && is_pane(file, &r) && l.pane.contains(callee),
                        // A free function is about the guarded pane only when it is handed it.
                        None => l.free.contains(callee) && hands_over(&file.code, at + callee.len(), g.recv.as_deref()),
                    };
                    if hit {
                        why = Some((at, format!("{callee}()")));
                        break;
                    }
                }
            }
            if let Some((at, what)) = why {
                bad.push(format!("{}:{}: the guard on {} is held over {} at line {}", file.short(), file.line_of(g.at), g.recv.as_deref().unwrap_or("a pane"), what, file.line_of(at)));
            }
        }
    }
    bad
}

/// Whether the call whose `(` is at `open` passes `recv` (any pane, for None) among its arguments.
fn hands_over(code: &str, open: usize, recv: Option<&str>) -> bool {
    let b = code.as_bytes();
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
    let args: String = code[open + 1..end].chars().filter(|c| !c.is_whitespace()).collect();
    let words = |w: &str| args.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).any(|x| x == w);
    match recv {
        Some(r) if r.chars().all(|c| c.is_alphanumeric() || c == '_') => words(r),
        Some(r) => args.contains(r),
        None => PANE_NAMES.iter().any(|n| words(n)),
    }
}

/// How many pane locks one line takes (the line scan).
pub(super) fn line_locks(file: &File, line_start: usize, line_end: usize) -> usize {
    pane_locks(file, line_start, line_end).len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(code: &str, name: &str) -> File {
        let code = blank(code);
        File { path: PathBuf::from(format!("/x/src/app/{name}")), prod_end: code.len(), code }
    }

    fn named(code: &str, path: &str) -> File {
        let code = blank(code);
        File { path: PathBuf::from(path), prod_end: code.len(), code }
    }

    /// The scan finds a relock two calls away, through an App method and a Pane method, and
    /// leaves a guard dropped before the call alone.
    #[test]
    fn a_relock_through_calls_is_found() {
        let pane = named("impl Pane {\n    pub fn size(&self) -> usize {\n        self.screen().cols()\n    }\n\n    pub fn width(&self) -> usize {\n        self.size()\n    }\n}\n", "/x/src/pane.rs");
        let app = named(
            "impl App {\n    fn helper(&self, id: u32) -> usize {\n        self.panes.get(&id).map_or(0, |p| p.width())\n    }\n\n    fn bad(&self, p: &Pane) {\n        let s = p.screen();\n        let n = self.helper(1);\n    }\n\n    fn also_bad(&self, p: &Pane) {\n        if let Some(m) = p.screen().mark() {\n            p.width();\n        }\n    }\n\n    fn fine(&self, p: &Pane) {\n        let s = p.screen();\n        drop(s);\n        self.helper(1);\n    }\n}\n",
            "/x/src/app/a.rs",
        );
        let bad = relocks_in(&[pane, app]);
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(bad[0].contains(":7:") && bad[0].contains("helper()"), "{bad:?}");
        assert!(bad[1].contains(":12:") && bad[1].contains("width()"), "{bad:?}");
    }

    #[test]
    fn literals_and_comments_are_blanked() {
        let b = blank("let a = \"p.screen()\"; // p.screen()\nlet c = 'x'; fn f<'a>() {}");
        assert!(!b.contains("screen"), "{b}");
        assert!(b.contains("fn f<'a>()"), "lifetimes stay");
        assert_eq!(b.lines().count(), 2);
    }

    #[test]
    fn only_a_pane_is_locked() {
        let f = file("fn x() { p.screen(); flash.state(); c.state(); self.panes.get(&id)?.own(); }", "x.rs");
        let r: Vec<String> = pane_locks(&f, 0, f.code.len()).into_iter().map(|l| l.recv).collect();
        assert_eq!(r, ["p", "self.panes.get(&id)?"]);
    }

    #[test]
    fn a_guard_ends_at_its_drop_or_its_block() {
        let f = file("fn x() {\n    let s = p.screen();\n    a();\n    drop(s);\n    b();\n}\n", "x.rs");
        let g = guards(&f);
        assert_eq!(g.len(), 1);
        assert!(f.code[g[0].at..g[0].end].contains("a()") && !f.code[g[0].at..g[0].end].contains("b()"));
        let f = file("fn x() {\n    if let Some(m) = p.screen().mark() {\n        a();\n    }\n    b();\n}\n", "x.rs");
        let g = guards(&f);
        assert!(f.code[g[0].at..g[0].end].contains("a()") && !f.code[g[0].at..g[0].end].contains("b()"));
    }
}
