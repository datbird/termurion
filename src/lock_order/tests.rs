//! Source scans for any lock taken twice by one thread: `Mutex`, `RwLock`, `RefCell` and the
//! functions that hand back their guards. The pane screen has its own scans (`screen_cell`).

use crate::screen_cell::guard_scan::{self as scan, File, Lock};
use std::path::{Path, PathBuf};

/// The calls that take a lock of their receiver, and what kind: a shared `borrow` with another
/// shared one is no conflict.
const TAKES: [&str; 5] = ["lock", "read", "write", "borrow_mut", "borrow"];

/// Free functions that hand back a guard: a call takes the lock of its first argument
/// (`locked(&m)`), or its own (`cache()`) when it takes none. With the call's kind, and whether it
/// takes an argument (a call that does not match is another function of the same name).
const GUARD_FNS: [(&str, &str, bool); 8] = [
    ("lock", "lock", true),
    ("locked", "lock", true),
    ("checked", "lock", true),
    ("cache", "lock", false),
    ("keys", "lock", false),
    ("gate", "lock", false),
    ("spawn_gate", "lock", false),
    ("current", "borrow", true),
];

/// Methods that hand back a guard of their receiver besides `TAKES`.
const GUARD_METHODS: [(&str, &str); 1] = [("fs", "borrow")];

/// Functions that return a guard without taking one: (name, why).
const PASS_THROUGH: [(&str, &str); 2] = [("post_if_due", "hands back the queue guard it was given"), ("at_gate", "test only: hands back the queue guard it was given")];

/// Takes the scans may not flag, each provably safe: (file, receiver, why).
const SAFE: [(&str, &str, &str); 1] = [("src/webhost_win.rs", "REPAIRING", "the second take is on the worker thread the first one spawns")];

/// Loops whose head holds a guard over the body, each safe: (file, the head's lock call, why).
const SAFE_LOOPS: [(&str, &str, &str); 2] = [
    ("src/api_server.rs", "self.shared.conns.lock()", "the body only shuts sockets down; nothing in it locks or calls out"),
    ("src/app/parse_thread.rs", "self.shared.lock()", "the body only writes each pane's settings"),
];

/// Every Rust file under `src` but these scans and the guard scan (whose literals are code).
fn sources() -> Vec<File> {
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
            let skip = name == "src/screen_cell/guard_scan.rs" || name.ends_with("/tests.rs") || name.contains("/tests/");
            (!skip).then(|| {
                let text = std::fs::read_to_string(&path).unwrap();
                scan::make(path, name, &text)
            })
        })
        .collect()
}

/// The end of the call whose `(` is at `open`.
fn close_of(b: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, &c) in b.iter().enumerate().skip(open) {
        match c {
            b'(' | b'[' => depth += 1,
            b')' | b']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Past the poison handling a take is read through (`.unwrap()`, `.expect(..)`,
/// `.unwrap_or_else(..)`, `?`): the guard is what is left.
fn past_poison(b: &[u8], mut at: usize) -> usize {
    loop {
        let mut i = at;
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if b.get(i) == Some(&b'?') {
            at = i + 1;
            continue;
        }
        let rest = &b[i..];
        let Some(name) = [".unwrap()", ".expect(", ".unwrap_or_else("].iter().find(|n| rest.starts_with(n.as_bytes())) else { return at };
        if name.ends_with("()") {
            at = i + name.len();
            continue;
        }
        let Some(close) = close_of(b, i + name.len() - 1) else { return at };
        at = close + 1;
    }
}

/// The bodies of test modules nested in production code (`mod tests` inside a platform module).
fn nested_tests(code: &str) -> Vec<(usize, usize)> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    for (at, _) in code.match_indices("#[cfg(test)]") {
        let rest = code[at + "#[cfg(test)]".len()..].trim_start();
        if !rest.starts_with("mod ") {
            continue;
        }
        let Some(open) = code[at..].find('{').map(|i| at + i) else { continue };
        let mut depth = 0;
        let end = b.iter().enumerate().skip(open).find_map(|(i, &c)| {
            match c {
                b'{' => depth += 1,
                b'}' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(i)
        });
        out.push((open, end.unwrap_or(b.len())));
    }
    out
}

/// Every take in the production code of `file`, its end past the poison handling.
fn takes(file: &File) -> Vec<Lock> {
    let tests = nested_tests(&file.code[..file.prod_end]);
    let mut all = all_takes(file);
    all.retain(|t| !tests.iter().any(|(a, b)| t.start > *a && t.start < *b));
    all
}

fn all_takes(file: &File) -> Vec<Lock> {
    let code = &file.code[..file.prod_end];
    let b = code.as_bytes();
    let mut out = Vec::new();
    for (close, _) in code.match_indices("()") {
        let mut i = close;
        while i > 0 && scan::is_ident(b[i - 1]) {
            i -= 1;
        }
        let word = &code[i..close];
        let call = if let Some(t) = TAKES.iter().find(|t| **t == word) {
            *t
        } else if let Some(g) = GUARD_METHODS.iter().find(|g| g.0 == word) {
            g.1
        } else {
            continue;
        };
        if i < 2 || b[i - 1] != b'.' || b[i - 2] == b'.' {
            continue;
        }
        let start = scan::chain_start(b, i - 1);
        let recv: String = code[start..i - 1].chars().filter(|c| !c.is_whitespace()).collect();
        if recv.is_empty() {
            continue;
        }
        let last = scan::last_name(&recv).to_string();
        out.push(Lock { recv, last, call, start, end: past_poison(b, close + 2) });
    }
    for (name, call, with_arg) in GUARD_FNS {
        for (at, _) in code.match_indices(&format!("{name}(")) {
            let open = at + name.len();
            if (at > 0 && (scan::is_ident(b[at - 1]) || b[at - 1] == b'.' || b[at - 1] == b':')) || code[..at].trim_end().ends_with("fn") {
                continue;
            }
            let Some(close) = close_of(b, open) else { continue };
            let args = &code[open + 1..close];
            let first = args.split(',').next().unwrap_or("");
            let arg: String = first.chars().filter(|c| !c.is_whitespace()).collect();
            if arg.is_empty() == with_arg {
                continue;
            }
            let recv = if arg.is_empty() { format!("{name}()") } else { arg.trim_start_matches('&').trim_start_matches("mut").to_string() };
            let last = scan::last_name(&recv).to_string();
            out.push(Lock { recv, last, call, start: at, end: past_poison(b, close + 1) });
        }
    }
    out.sort_by_key(|l| l.start);
    out
}

/// Whether the `{` at `open` opens a closure's body (`|x| {`).
fn closure_body(b: &[u8], open: usize) -> bool {
    let mut i = open;
    while i > 0 && b[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    i > 0 && b[i - 1] == b'|'
}

/// The full statement (or match arm) the take at `at` is in, closure bodies inside it included:
/// every temporary of it lives that long, and a closure in it runs while they do.
fn statement_of(b: &[u8], at: usize) -> (usize, usize) {
    let mut depth = 0i32;
    let mut i = at;
    let mut start = 0;
    while i > 0 {
        i -= 1;
        match b[i] {
            b')' | b']' => depth += 1,
            b'(' | b'[' => depth = (depth - 1).max(0),
            b'}' if depth > 0 => depth += 1,
            b'}' => {
                // A closure's body before this point in the statement is part of it.
                let mut d = 0;
                let mut k = i;
                let open = loop {
                    match b[k] {
                        b'}' => d += 1,
                        b'{' => {
                            d -= 1;
                            if d == 0 {
                                break Some(k);
                            }
                        }
                        _ => {}
                    }
                    if k == 0 {
                        break None;
                    }
                    k -= 1;
                };
                match open {
                    Some(o) if closure_body(b, o) => i = o,
                    _ => {
                        start = i + 1;
                        break;
                    }
                }
            }
            b'{' if depth > 0 => depth -= 1,
            b'{' if closure_body(b, i) => {}
            b'{' | b';' => {
                start = i + 1;
                break;
            }
            _ => {}
        }
    }
    // Forward: the first `;`, block `{` or unmatched closer at depth 0; a match arm ends at its comma.
    let mut depth = 0i32;
    let mut arm = start;
    let mut arrow = false;
    for (i, &c) in b.iter().enumerate().skip(start) {
        match c {
            b'(' | b'[' => depth += 1,
            b'{' if depth > 0 || closure_body(b, i) => depth += 1,
            b')' | b']' | b'}' if depth > 0 => depth -= 1,
            b'=' if depth == 0 && b.get(i + 1) == Some(&b'>') => arrow = true,
            b',' if depth == 0 && arrow => {
                if i < at {
                    arm = i + 1;
                    arrow = false;
                } else {
                    return (arm, i);
                }
            }
            b'{' | b')' | b']' | b'}' | b';' if depth == 0 => return (arm, i),
            _ => {}
        }
    }
    (arm, b.len())
}

/// The names a `let` head binds (`let mut g =`): none for a head that is no `let`.
fn let_names(head: &str) -> Vec<String> {
    let Some(rest) = head.trim_start().strip_prefix("let ") else { return Vec::new() };
    let pattern = rest.split('=').next().unwrap_or("");
    pattern.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty() && !matches!(*w, "mut" | "ref" | "_")).map(str::to_string).collect()
}

/// Whether one of `names` is dropped between `from` and `to` in a block that holds `to` (an arm's
/// `drop(g)` before its own second take).
fn dropped_between(b: &[u8], names: &[String], from: usize, to: usize) -> bool {
    let code = String::from_utf8_lossy(&b[from..to]);
    for n in names {
        for (k, _) in code.match_indices(&format!("drop({n});")) {
            // From the drop to the take, the drop's block never closes.
            let mut depth = 0i32;
            let closed = code[k..].bytes().any(|c| {
                match c {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                depth < 0
            });
            if !closed {
                return true;
            }
        }
    }
    false
}

fn conflict(a: &str, b: &str) -> bool {
    !(a == "borrow" && b == "borrow")
}

/// Every place one thread takes a lock it already holds: within one statement (a guard temporary
/// next to a closure that takes it again counts), or while a `let` or a head (`if let`, `match`,
/// `for`, `while let`) keeps the guard.
fn twice(files: &[File]) -> Vec<String> {
    let mut bad = Vec::new();
    for f in files {
        let all = takes(f);
        let b = &f.code.as_bytes()[..f.prod_end];
        let safe = |recv: &str| SAFE.iter().any(|(file, r, _)| *file == f.name && *r == recv);
        let mut hits: Vec<(usize, String)> = Vec::new();
        for h in scan::held_of(f, all.clone()) {
            let Some(recv) = &h.recv else { continue };
            if !matches!(h.how, "a let" | "a head") || safe(recv) {
                continue;
            }
            let first = all.iter().find(|t| t.start == h.at).expect("a held take");
            let names = let_names(&f.code[scan::stmt_start(b, h.at)..h.at]);
            for t in all.iter().filter(|t| t.start >= h.from && t.start < h.end && t.recv == *recv && conflict(first.call, t.call) && !dropped_between(b, &names, h.from, t.start)) {
                hits.push((h.at, format!("{}:{}: {recv}.{}() held by {} is taken again ({}) at line {}", f.name, f.line_of(h.at), first.call, h.how, t.call, f.line_of(t.start))));
            }
        }
        let stmts: Vec<(usize, usize)> = all.iter().map(|t| statement_of(b, t.start)).collect();
        for i in 0..all.len() {
            for j in i + 1..all.len() {
                if all[j].start >= stmts[i].1 {
                    break;
                }
                let (x, y) = (&all[i], &all[j]);
                if stmts[i] == stmts[j] && x.recv == y.recv && conflict(x.call, y.call) && !safe(&x.recv) {
                    hits.push((x.start, format!("{}:{}: {}.{}() held by its statement is taken again ({}) at line {}", f.name, f.line_of(x.start), x.recv, x.call, y.call, f.line_of(y.start))));
                }
            }
        }
        hits.sort_by_key(|h| h.0);
        bad.extend(hits.into_iter().map(|h| h.1));
    }
    bad
}

/// Every `for` or `while let` whose head takes a lock: the guard lives through the whole loop.
fn loop_heads(files: &[File]) -> Vec<String> {
    let mut bad = Vec::new();
    for f in files {
        let all = takes(f);
        let b = f.code.as_bytes();
        for h in scan::held_of(f, all.clone()) {
            if h.how != "a head" {
                continue;
            }
            let head = f.code[scan::stmt_start(b, h.at)..h.at].trim_start();
            if !(head.starts_with("for ") || head.starts_with("while let ")) {
                continue;
            }
            let take = &f.code[h.at..h.from];
            if SAFE_LOOPS.iter().any(|(file, call, _)| *file == f.name && take.split_whitespace().collect::<String>().starts_with(call)) {
                continue;
            }
            bad.push(format!("{}:{}: the loop holds {} through its body; take the list out first", f.name, f.line_of(h.at), take.split_whitespace().collect::<String>()));
        }
    }
    bad
}

/// The scan's own sample: what it must find and what it must leave.
fn sample(code: &str) -> Vec<String> {
    let f = scan::make("src/x.rs".into(), "src/x.rs".into(), code);
    let mut out = twice(std::slice::from_ref(&f));
    out.extend(loop_heads(std::slice::from_ref(&f)));
    out
}

#[test]
fn no_statement_takes_the_same_lock_twice() {
    let bad = twice(&sources());
    assert!(bad.is_empty(), "one thread takes these locks twice:\n{}", bad.join("\n"));
}

#[test]
fn no_loop_holds_a_guard_over_its_body() {
    let bad = loop_heads(&sources());
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The shapes the scans catch, one per line, and the safe ones beside them.
#[test]
fn the_scans_catch_each_shape() {
    let bad = sample(
        "fn a() {\n    let n = M.lock().unwrap().len() + M.lock().unwrap().len();\n}\n\
         fn b(t: &T) {\n    t.settle(&|x| { M.lock().unwrap().get(x) }, M.lock().unwrap().cursor());\n}\n\
         fn c() {\n    let g = locked(&S.m);\n    let n = S.m.lock().unwrap().len();\n}\n\
         fn d() {\n    for n in std::mem::take(&mut *ORPHANED.lock().unwrap()) {\n        f(n);\n    }\n}\n\
         fn e(c: &RefCell<u8>) {\n    let v = *c.borrow() + *c.borrow_mut();\n}\n\
         fn fine(c: &RefCell<u8>) {\n    let a = *c.borrow() + *c.borrow();\n    let n = M.lock().unwrap().len();\n    let m = M.lock().unwrap().len();\n    let list = std::mem::take(&mut *ORPHANED.lock().unwrap());\n    for n in list {\n        f(n);\n    }\n    let g = M.lock().unwrap();\n    drop(g);\n    M.lock().unwrap().clear();\n    match k {\n        A => M.lock().unwrap().a(),\n        _ => M.lock().unwrap().b(),\n    }\n    let g = gate();\n    match &*g {\n        A => {\n            drop(g);\n            let h = gate();\n        }\n        _ => {}\n    }\n    let keys = |x: &u8| 1;\n    let k = keys(&a) + keys(&a);\n}\n",
    );
    let lines: Vec<&str> = bad.iter().map(|l| l.split(':').nth(1).unwrap()).collect();
    assert_eq!(lines, ["2", "5", "8", "17", "12"], "{bad:#?}");
    assert!(bad[1].contains("M.lock() held by its statement"), "a guard argument beside a closure that takes it: {bad:#?}");
    assert!(bad[2].contains("S.m.lock() held by a let") && bad[2].contains("(lock)"), "a guard from a wrapper is a take: {bad:#?}");
    assert!(bad[4].contains("the loop holds"), "{bad:#?}");
}

/// Every function in `src` that hands back a guard is known to the scans, however its signature
/// is wrapped.
#[test]
fn every_guard_returning_function_is_known() {
    const GUARDS: [&str; 6] = ["MutexGuard", "RwLockReadGuard", "RwLockWriteGuard", "RefMut<", "Ref<", "CheckedGuard"];
    let mut bad = Vec::new();
    for f in sources() {
        for sig in scan::signatures(&f) {
            // The pane screen's guards are the guard scan's (`guard_scan::PRODUCERS`).
            let pane = sig.ret.contains("ScreenRef") || sig.ret.contains("ParseGuard") || f.name == "src/screen_cell.rs";
            if !GUARDS.iter().any(|g| sig.ret.contains(g)) || pane || f.name == "src/lock_check.rs" {
                continue;
            }
            let known = TAKES.contains(&sig.name.as_str()) || GUARD_FNS.iter().any(|g| g.0 == sig.name) || GUARD_METHODS.iter().any(|g| g.0 == sig.name) || PASS_THROUGH.iter().any(|g| g.0 == sig.name);
            if !known {
                bad.push(format!("{}:{}: {} returns a guard but the lock scans do not know it (GUARD_FNS, GUARD_METHODS or PASS_THROUGH)", f.name, sig.line, sig.name));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The allowlists still match something, so a stale entry cannot hide a new hit.
#[test]
fn every_safe_entry_still_matches() {
    let files = sources();
    for (file, call, why) in SAFE_LOOPS {
        let f = files.iter().find(|f| f.name == file).unwrap_or_else(|| panic!("{file}"));
        assert!(f.code.split_whitespace().collect::<String>().contains(&format!("in{call}")), "{file}: {call} ({why}) is gone");
    }
    for (file, recv, why) in SAFE {
        let f = files.iter().find(|f| f.name == file).unwrap_or_else(|| panic!("{file}"));
        assert!(takes(f).iter().any(|t| t.recv == recv), "{file}: {recv} ({why}) is gone");
    }
}
