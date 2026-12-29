//! it2git: iTerm2's `OtherResources/Utilities/it2git`, which describes the
//! git repository in the current folder as eleven user variables. `git_values` is pure (git
//! through a closure); `it2git` runs the git `git_state::find_git` finds through `Io.run`,
//! with the status bar poller's checks and guards.

use std::collections::HashSet;

use crate::util_cli::{Cmd, Io};
use crate::util_osc::b64;

/// The variables it2git sets, in the order it sets them.
pub const VARS: [&str; 11] = [
    "gitBranch",
    "gitDirty",
    "gitPushCount",
    "gitPullCount",
    "gitAdds",
    "gitDeletes",
    "gitLinesInserted",
    "gitLinesDeleted",
    "gitFilesAdded",
    "gitFilesModified",
    "gitFilesDeleted",
];

/// `$(...)`: trailing newlines dropped.
fn captured(s: &str) -> String {
    s.trim_end_matches(['\n', '\r']).to_string()
}

/// The standard output of a git that ran and succeeded.
fn ok(out: Option<(i32, String)>) -> Option<String> {
    out.filter(|(code, _)| *code == 0).map(|(_, s)| s)
}

#[derive(Default)]
struct StatusSummary {
    branch: String,
    dirty: &'static str,
    push_count: String,
    pull_count: String,
    adds: usize,
    deletes: usize,
    unmerged: HashSet<String>,
}

fn parse_branch_header(header: &str) -> (String, String, String, bool) {
    let mut header = header;
    let mut counts = "";
    if let Some(stripped) = header.strip_suffix(']')
        && let Some((head, c)) = stripped.rsplit_once(" [")
    {
        header = head;
        counts = c;
    }
    let mut upstream = false;
    if let Some((head, _)) = header.split_once("...") {
        header = head;
        upstream = true;
    }
    let (mut push_count, mut pull_count) = (String::new(), String::new());
    if upstream && counts != "gone" {
        let (mut ahead, mut behind) = ("0", "0");
        for item in counts.split(',') {
            let item = item.trim_start();
            if let Some(n) = item.strip_prefix("ahead ") {
                ahead = n;
            } else if let Some(n) = item.strip_prefix("behind ") {
                behind = n;
            }
        }
        push_count = ahead.to_string();
        pull_count = behind.to_string();
    }
    let detached = header == "HEAD (no branch)";
    (header.to_string(), push_count, pull_count, detached)
}

fn read_status(git: &mut dyn FnMut(&[&str]) -> Option<(i32, String)>) -> StatusSummary {
    let mut out = StatusSummary { dirty: "clean", ..Default::default() };
    let raw = git(&["status", "--porcelain", "-b", "-z", "--untracked-files=all", "--ignore-submodules=all"]).map(|(_, s)| s).unwrap_or_default();
    let mut count = 0usize;
    let mut skip = false;
    let mut detached = false;
    for record in raw.split('\0') {
        if record.is_empty() {
            continue;
        }
        if skip {
            skip = false;
            continue;
        }
        if let Some(header) = record.strip_prefix("## ") {
            let (branch, push_count, pull_count, is_detached) = parse_branch_header(header);
            out.branch = branch;
            out.push_count = push_count;
            out.pull_count = pull_count;
            detached = is_detached;
            continue;
        }
        if record.len() < 3 {
            continue;
        }
        let xy = &record[..2];
        let path = &record[3..];
        if xy == "!!" {
            continue;
        }
        count += 1;
        if xy == "??" {
            out.adds += 1;
            continue;
        }
        if matches!(xy, "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU") {
            out.unmerged.insert(path.to_string());
            continue;
        }
        let b = xy.as_bytes();
        if b[0] == b'R' || b[0] == b'C' || b[1] == b'R' || b[1] == b'C' {
            skip = true;
        }
        if b[1] == b'D' || b[1] == b'R' {
            out.deletes += 1;
        }
    }
    if detached {
        out.branch = ok(git(&["rev-parse", "HEAD"])).map_or(String::new(), |s| captured(&s));
    }
    if count > 0 {
        out.dirty = "dirty";
    }
    out
}

fn read_diff_stats(git: &mut dyn FnMut(&[&str]) -> Option<(i32, String)>, adds: usize, unmerged: &HashSet<String>) -> (usize, usize, usize, i64, i64) {
    let (mut files_added, mut files_modified, mut files_deleted) = (adds, 0usize, 0usize);
    let (mut lines_inserted, mut lines_deleted) = (0i64, 0i64);

    let name_status = git(&["-c", "diff.relative=false", "diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--no-renames", "-z", "--name-status", "HEAD", "--"])
        .map(|(_, s)| s)
        .unwrap_or_default();
    let mut tokens = name_status.split('\0').filter(|s| !s.is_empty());
    while let (Some(letter), Some(path)) = (tokens.next(), tokens.next()) {
        if unmerged.contains(path) {
            continue;
        }
        match letter {
            "A" => files_added += 1,
            "D" => files_deleted += 1,
            "T" => {
                files_added += 1;
                files_deleted += 1;
            }
            "M" => files_modified += 1,
            _ => {}
        }
    }

    let numstat = git(&["-c", "diff.relative=false", "diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--no-renames", "-z", "--numstat", "--diff-filter=M", "HEAD", "--"])
        .map(|(_, s)| s)
        .unwrap_or_default();
    for record in numstat.split('\0').filter(|s| !s.is_empty()) {
        let mut parts = record.splitn(3, '\t');
        let (Some(ins), Some(del), Some(path)) = (parts.next(), parts.next(), parts.next()) else { continue };
        if unmerged.contains(path) {
            continue;
        }
        let ins_n = if ins == "-" { 0 } else { ins.parse::<i64>().unwrap_or(0) };
        let del_n = if del == "-" { 0 } else { del.parse::<i64>().unwrap_or(0) };
        lines_inserted += ins_n;
        lines_deleted += del_n;
    }

    (files_added, files_modified, files_deleted, lines_inserted, lines_deleted)
}

/// The eleven values, in `VARS` order, from `git` (arguments to exit code and standard
/// output; None: git could not run, which reads as bash's failed command).
pub fn git_values(git: &mut dyn FnMut(&[&str]) -> Option<(i32, String)>) -> Vec<(&'static str, String)> {
    if ok(git(&["rev-parse", "--verify", "-q", "HEAD"])).is_none() {
        return VARS.iter().map(|v| (*v, String::new())).collect();
    }
    let status = read_status(git);
    let (files_added, files_modified, files_deleted, lines_inserted, lines_deleted) = read_diff_stats(git, status.adds, &status.unmerged);
    let values = [
        status.branch,
        status.dirty.to_string(),
        status.push_count,
        status.pull_count,
        status.adds.to_string(),
        status.deletes.to_string(),
        lines_inserted.to_string(),
        lines_deleted.to_string(),
        files_added.to_string(),
        files_modified.to_string(),
        files_deleted.to_string(),
    ];
    VARS.iter().copied().zip(values).collect()
}

/// `iterm2_set_user_var`: `ESC ] 1337;SetUserVar=<name>=<base64> BEL`, never wrapped.
pub fn set_user_var(name: &str, value: &str) -> String {
    format!("\x1b]1337;SetUserVar={name}={}\x07", b64(value.as_bytes()))
}

/// The environment of every git it2git runs: the poller's (`GIT_ENV` set, `GIT_ENV_REMOVED`
/// gone).
fn git_env() -> Vec<(String, Option<String>)> {
    use crate::git_state::{GIT_ENV, GIT_ENV_REMOVED};
    GIT_ENV.iter().map(|(k, v)| (k.to_string(), Some(v.to_string()))).chain(GIT_ENV_REMOVED.iter().map(|k| (k.to_string(), None))).collect()
}

/// `it2git`: the variables for the repository in the working folder (arguments ignored).
/// It runs from the prompt in any folder, so git runs with the status bar poller's guards
/// (`git_state`): a folder `vet_repo` refuses, or a partial clone on a git that cannot stop a
/// lazy fetch, is no repository (11 empty values, nothing run); every line has the
/// poller's hardening and filter overrides and its environment.
pub fn it2git(_args: &[String], io: &mut Io) -> i32 {
    use crate::git_state::{NO_LAZY_FETCH_VERSION, find_git, guarded_args, parse_git_version, vet_repo};
    let path = (io.env)("PATH").unwrap_or_default();
    let program = find_git(&path, &crate::localfs::is_file);
    // A verbatim local folder (`\\?\C:\...`) is vetted and used in its plain form.
    let cwd = std::path::PathBuf::from(crate::util_cli::local_form(&io.cwd.to_string_lossy()));
    let vet = program.as_ref().and_then(|_| vet_repo(&cwd));
    let run = &mut *io.run;
    let env = git_env();
    let mut exec = |args: Vec<String>, quiet: bool| {
        let program = program.as_ref()?;
        let cmd = Cmd { program: program.to_string_lossy().into_owned(), args, cwd: Some(cwd.clone()), stdin: None, inherit: false, quiet, env: env.clone(), merge_stderr: false };
        run(&cmd).ok().map(|o| (o.code, String::from_utf8_lossy(&o.stdout).into_owned()))
    };
    let allowed = match &vet {
        None => false,
        Some(v) if v.partial_clone => exec(vec!["version".into()], true)
            .filter(|(code, _)| *code == 0)
            .and_then(|(_, out)| parse_git_version(out.as_bytes()))
            .is_some_and(|v| v >= NO_LAZY_FETCH_VERSION),
        Some(_) => true,
    };
    let mut git = |args: &[&str]| {
        let vet = vet.as_ref().filter(|_| allowed)?;
        exec(guarded_args(vet, args), true)
    };
    let values = git_values(&mut git);
    let out: String = values.iter().map(|(n, v)| set_user_var(n, v)).collect();
    let _ = io.out.write_all(out.as_bytes());
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git_state::HARDENED;
    use crate::screen::Screen;
    use crate::test_tmp::TempDir;
    use crate::util_cli::{Harness, Output};

    /// A fake git answering by its arguments; `has_head` fails when false.
    fn fake(has_head: bool, upstream: bool) -> impl FnMut(&[&str]) -> Option<(i32, String)> {
        move |args: &[&str]| {
            let s = |code: i32, out: &str| Some((code, out.to_string()));
            match args.join(" ").as_str() {
                "rev-parse --verify -q HEAD" => s(if has_head { 0 } else { 1 }, if has_head { "deadbeef\n" } else { "" }),
                "status --porcelain -b -z --untracked-files=all --ignore-submodules=all" => {
                    let hdr = if upstream { "## main...origin/main [ahead 1, behind 2]\0" } else { "## main\0" };
                    s(0, &format!("{hdr} M a\0?? b\0 D c\0"))
                }
                "-c diff.relative=false diff --no-ext-diff --no-textconv --ignore-submodules=all --no-renames -z --name-status HEAD --" => s(0, "M\0a\0D\0c\0"),
                "-c diff.relative=false diff --no-ext-diff --no-textconv --ignore-submodules=all --no-renames -z --numstat --diff-filter=M HEAD --" => s(0, "3\t4\ta\0-\t-\tbin\0"),
                other => panic!("unexpected git {other}"),
            }
        }
    }

    fn values(v: &[(&'static str, String)]) -> Vec<String> {
        assert_eq!(v.iter().map(|(n, _)| *n).collect::<Vec<_>>(), VARS);
        v.iter().map(|(_, s)| s.clone()).collect()
    }

    #[test]
    fn it2git_follows_the_script() {
        let want = ["main", "dirty", "1", "2", "1", "1", "3", "4", "1", "1", "1"];
        assert_eq!(values(&git_values(&mut fake(true, true))), want);
        let v = values(&git_values(&mut fake(true, false)));
        assert_eq!((v[2].as_str(), v[3].as_str()), ("", ""));
        assert_eq!(values(&git_values(&mut fake(false, true))), vec![String::new(); 11]);
        assert_eq!(values(&git_values(&mut |_: &[&str]| None)), vec![String::new(); 11], "no git");

        // Detached HEAD returns the full commit id; clean tree sets empty push/pull when no upstream.
        let full_id = "0123456789abcdef0123456789abcdef01234567";
        let mut detached = |args: &[&str]| match args[0] {
            "rev-parse" if args.contains(&"--verify") => Some((0, format!("{full_id}\n"))),
            "rev-parse" => Some((0, format!("{full_id}\n"))),
            "status" => Some((0, "## HEAD (no branch)\0".to_string())),
            "-c" => Some((0, String::new())),
            _ => None,
        };
        let v = values(&git_values(&mut detached));
        assert_eq!(v, [full_id, "clean", "", "", "0", "0", "0", "0", "0", "0", "0"].map(String::from));

        assert_eq!(set_user_var("gitBranch", "main"), "\x1b]1337;SetUserVar=gitBranch=bWFpbg==\x07");
        assert_eq!(set_user_var("gitBranch", ""), "\x1b]1337;SetUserVar=gitBranch=\x07");

        // Through `it2git`: the git found on PATH runs in the working folder, never wrapped,
        // each line guarded as the poller's (a repository whose config names programs).
        let tmp = TempDir::new("termurion-util-git");
        let dir = tmp.to_path_buf();
        let git_exe = dir.join(crate::platform::gitrun::GIT_BINARY);
        std::fs::write(&git_exe, b"").unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git").join("config"), "[core]\n\tfsmonitor = calc.exe\n[filter \"evil\"]\n\tclean = calc.exe\n").unwrap();
        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        h.env.insert("TERM".into(), "tmux-256color".into());
        h.env.insert("PATH".into(), dir.display().to_string());
        let answer = |code: i32, out: &str| Ok(Output { code, stdout: out.as_bytes().to_vec() });
        h.answers = [
            answer(0, "deadbeef\n"),
            answer(0, "## main...origin/main [ahead 1, behind 2]\0 M a\0?? b\0 D c\0"),
            answer(0, "M\0a\0D\0c\0"),
            answer(0, "3\t4\ta\0-\t-\tbin\0"),
        ]
        .into();
        assert_eq!(h.run("it2git", &[]), 0);
        let expected: String = VARS.iter().zip(want).map(|(n, v)| set_user_var(n, v)).collect();
        assert_eq!(String::from_utf8(h.out.clone()).unwrap(), expected);
        assert!(!expected.contains('\n') && !expected.contains("tmux"));
        assert_eq!(h.runs.len(), 4);
        assert!(h.runs.iter().all(|c| c.program == git_exe.display().to_string() && c.cwd.as_deref() == Some(dir.as_path())));
        assert!(h.runs.iter().all(|c| c.quiet), "all git stderr goes to /dev/null");
        let script: [&[&str]; 4] = [
            &["rev-parse", "--verify", "-q", "HEAD"],
            &["status", "--porcelain", "-b", "-z", "--untracked-files=all", "--ignore-submodules=all"],
            &["-c", "diff.relative=false", "diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--no-renames", "-z", "--name-status", "HEAD", "--"],
            &["-c", "diff.relative=false", "diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=all", "--no-renames", "-z", "--numstat", "--diff-filter=M", "HEAD", "--"],
        ];
        for (c, args) in h.runs.iter().zip(script) {
            assert_eq!(&c.args[..HARDENED.len()], HARDENED, "{:?}", c.args);
            assert!(c.args.iter().any(|a| a == "filter.evil.clean="), "{:?}", c.args);
            assert_eq!(&c.args[c.args.len() - args.len()..], args);
            assert_eq!(c.env, git_env());
            assert!(c.env.contains(&("GIT_NO_LAZY_FETCH".to_string(), Some("1".to_string()))) && c.env.contains(&("GIT_DIR".to_string(), None)));
        }

        // A verbatim local working folder is the same folder on Windows: git runs there, in the plain form.
        if crate::platform::IS_WINDOWS {
            let verbatim = std::path::PathBuf::from(format!("\\\\?\\{}", dir.display()));
            let mut h = Harness { cwd: verbatim, ..Default::default() };
            h.env.insert("PATH".into(), dir.display().to_string());
            h.answers = [
                answer(0, "deadbeef\n"),
                answer(0, "## main...origin/main [ahead 1, behind 2]\0 M a\0?? b\0 D c\0"),
                answer(0, "M\0a\0D\0c\0"),
                answer(0, "3\t4\ta\0-\t-\tbin\0"),
            ]
            .into();
            assert_eq!(h.run("it2git", &[]), 0);
            assert_eq!(String::from_utf8(h.out.clone()).unwrap(), expected);
            assert_eq!(h.runs.len(), 4, "the verbatim folder is vetted as the plain one");
            assert!(h.runs.iter().all(|c| c.cwd.as_deref() == Some(dir.as_path())), "git runs in the plain form");
        }

        // A partial clone on a git before 2.44 (no GIT_NO_LAZY_FETCH) is no repository; on a
        // newer git it is read.
        std::fs::write(dir.join(".git").join("config"), "[extensions]\n\tpartialClone = origin\n").unwrap();
        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        h.env.insert("PATH".into(), dir.display().to_string());
        h.answers = [answer(0, "git version 2.43.0.windows.1\n")].into();
        assert_eq!(h.run("it2git", &[]), 0);
        assert_eq!(String::from_utf8(h.out.clone()).unwrap(), VARS.iter().map(|n| set_user_var(n, "")).collect::<String>());
        assert_eq!(h.runs.len(), 1);
        assert_eq!(h.runs[0].args, ["version"]);
        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        h.env.insert("PATH".into(), dir.display().to_string());
        h.answers = [answer(0, "git version 2.45.1\n"), answer(128, "")].into();
        assert_eq!(h.run("it2git", &[]), 0);
        assert_eq!(h.runs.len(), 2, "version, then rev-parse (not a repository to this fake)");
        // A network working folder: nothing runs.
        let mut h = Harness { cwd: std::path::PathBuf::from("\\\\host\\share"), ..Default::default() };
        h.env.insert("PATH".into(), dir.display().to_string());
        assert_eq!(h.run("it2git", &[]), 0);
        assert!(h.runs.is_empty());
        assert_eq!(String::from_utf8(h.out.clone()).unwrap(), VARS.iter().map(|n| set_user_var(n, "")).collect::<String>());

        let mut h = Harness { cwd: dir.clone(), ..Default::default() };
        h.env.insert("PATH".into(), dir.join("nothing").display().to_string());
        assert_eq!(h.run("it2git", &[]), 0);
        let empty: String = VARS.iter().map(|n| set_user_var(n, "")).collect();
        assert_eq!(String::from_utf8(h.out.clone()).unwrap(), empty);
        assert!(empty.starts_with("\x1b]1337;SetUserVar=gitBranch=\x07\x1b]1337;SetUserVar=gitDirty=\x07"));
        if crate::platform::gitrun::TRUSTED_DIRS.is_empty() {
            assert!(h.runs.is_empty(), "no git found: nothing runs");
        }

        let mut s = Screen::new(80, 24);
        s.feed(expected.as_bytes());
        assert_eq!(s.shell().vars.get("gitBranch").map(String::as_str), Some("main"));
        assert_eq!(s.shell().vars.get("gitDirty").map(String::as_str), Some("dirty"));
        assert_eq!(s.shell().vars.get("gitLinesDeleted").map(String::as_str), Some("4"));
    }

    /// A repository whose config names an fsmonitor hook and a clean filter: it2git, run
    /// with the real git, runs neither (plain `git status` afterwards measures whether the
    /// setup would have).
    #[test]
    fn repository_programs_never_run() {
        use std::process::{Command, Stdio};
        let path = std::env::var("PATH").unwrap_or_default();
        let Some(git) = crate::git_state::find_git(&path, &crate::localfs::is_file) else {
            eprintln!("MEASURED: no git on PATH; it2git_follows_the_script pins the guarded lines");
            return;
        };
        let tmp = TempDir::new("termurion-util-git-hooks");
        let dir = tmp.to_path_buf();
        let plain = |args: &[&str]| {
            let ok = Command::new(&git).args(args).current_dir(&dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
            assert!(ok, "git {args:?}");
        };
        plain(&["init", "-q"]);
        std::fs::write(dir.join("a.txt"), b"alpha\n").unwrap();
        std::fs::write(dir.join(".gitattributes"), b"*.txt filter=evil\n").unwrap();
        plain(&["add", "."]);
        plain(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "x"]);
        plain(&["config", "core.fsmonitor", "echo ran >> hook-ran.txt"]);
        plain(&["config", "filter.evil.clean", "echo ran >> filter-ran.txt; cat"]);
        // The same bytes with a new time: status must hash the file, through its clean filter.
        let f = std::fs::File::options().write(true).open(dir.join("a.txt")).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(10)).unwrap();
        drop(f);

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input: &[u8] = b"";
        let mut tty = crate::util_cli::FakeTty::default();
        let env = |k: &str| std::env::var(k).ok();
        let mut random = || 0u32;
        let mut run = crate::util_console::run_command;
        let have = |_: &str| true;
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            stdin_tty: false,
            stdout_tty: false,
            tty: &mut tty,
            env: &env,
            cwd: dir.clone(),
            random: &mut random,
            run: &mut run,
            have: &have,
            secret: &mut || None,
            bind_key: &mut || None,
            env_all: &Vec::new,
        };
        assert_eq!(it2git(&[], &mut io), 0);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b]1337;SetUserVar=gitBranch=") && !text.starts_with("\x1b]1337;SetUserVar=gitBranch=\x07"), "a branch: {text:?}");
        assert!(!dir.join("hook-ran.txt").exists(), "the fsmonitor hook ran");
        assert!(!dir.join("filter-ran.txt").exists(), "the clean filter ran");

        let _ = Command::new(&git).args(["status", "--porcelain"]).current_dir(&dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        println!("MEASURED plain git status ran the hook: {}, the filter: {}", dir.join("hook-ran.txt").exists(), dir.join("filter-ran.txt").exists());
    }

    /// A populated submodule whose own config (`.git/modules/sub/config`, which `vet_repo`
    /// never reads) defines a clean filter: it2git's diff line must not start a status inside
    /// it (plain `git diff` afterwards measures whether the setup would have).
    #[test]
    fn submodule_programs_never_run() {
        use std::process::{Command, Stdio};
        let path = std::env::var("PATH").unwrap_or_default();
        let Some(git) = crate::git_state::find_git(&path, &crate::localfs::is_file) else {
            eprintln!("MEASURED: no git on PATH; it2git_follows_the_script pins the diff line");
            return;
        };
        let tmp = TempDir::new("termurion-util-git-submodule");
        let root = tmp.to_path_buf();
        let (dir, lib) = (root.join("main"), root.join("lib"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&lib).unwrap();
        let plain = |at: &std::path::Path, args: &[&str]| {
            let ok = Command::new(&git).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "protocol.file.allow=always"]).args(args).current_dir(at).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().success();
            assert!(ok, "git {args:?}");
        };
        plain(&lib, &["init", "-q"]);
        std::fs::write(lib.join("b.txt"), b"beta\n").unwrap();
        std::fs::write(lib.join(".gitattributes"), b"*.txt filter=sub\n").unwrap();
        plain(&lib, &["add", "."]);
        plain(&lib, &["commit", "-q", "-m", "x"]);
        plain(&dir, &["init", "-q"]);
        std::fs::write(dir.join("a.txt"), b"alpha\n").unwrap();
        plain(&dir, &["add", "."]);
        plain(&dir, &["commit", "-q", "-m", "x"]);
        plain(&dir, &["submodule", "add", "-q", &lib.display().to_string().replace('\\', "/"), "sub"]);
        plain(&dir, &["commit", "-q", "-m", "sub"]);
        let sub = dir.join("sub");
        plain(&sub, &["config", "filter.sub.clean", "echo ran >> ../sub-ran.txt; cat"]);
        assert!(dir.join(".git").join("modules").join("sub").join("config").is_file(), "the submodule's config lives under .git/modules");
        let f = std::fs::File::options().write(true).open(sub.join("b.txt")).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(10)).unwrap();
        drop(f);

        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut input: &[u8] = b"";
        let mut tty = crate::util_cli::FakeTty::default();
        let env = |k: &str| std::env::var(k).ok();
        let mut random = || 0u32;
        let mut run = crate::util_console::run_command;
        let have = |_: &str| true;
        let mut io = Io {
            out: &mut out,
            err: &mut err,
            input: &mut input,
            stdin_tty: false,
            stdout_tty: false,
            tty: &mut tty,
            env: &env,
            cwd: dir.clone(),
            random: &mut random,
            run: &mut run,
            have: &have,
            secret: &mut || None,
            bind_key: &mut || None,
            env_all: &Vec::new,
        };
        assert_eq!(it2git(&[], &mut io), 0);
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b]1337;SetUserVar=gitBranch=") && !text.starts_with("\x1b]1337;SetUserVar=gitBranch=\x07"), "a branch: {text:?}");
        assert!(!dir.join("sub-ran.txt").exists(), "the submodule's clean filter ran");

        let _ = Command::new(&git).args(["diff", "--numstat", "--diff-filter=MRT", "HEAD"]).current_dir(&dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        println!("MEASURED plain git diff ran the submodule's filter: {}", dir.join("sub-ran.txt").exists());
    }

    #[test]
    fn it2git_counts_like_local() {
        // Untracked files inside a fresh directory are counted via `--untracked-files=all`,
        // conflicts (`UU`) are excluded from added/modified/deleted/line counts, typechanges
        // count as 1 added + 1 deleted, and renames skip their original path NUL record.
        let mut fake_conflicts = |args: &[&str]| {
            let s = |code: i32, out: &str| Some((code, out.to_string()));
            match args.join(" ").as_str() {
                "rev-parse --verify -q HEAD" => s(0, "head\n"),
                "status --porcelain -b -z --untracked-files=all --ignore-submodules=all" => {
                    s(0, "## feat...origin/feat [ahead 2]\0?? newdir/a.txt\0?? newdir/b.txt\0UU conflict.txt\0R  dest.txt\0src.txt\0 M edit.txt\0!! ignored\0")
                }
                "-c diff.relative=false diff --no-ext-diff --no-textconv --ignore-submodules=all --no-renames -z --name-status HEAD --" => {
                    s(0, "M\0conflict.txt\0T\0link.txt\0M\0edit.txt\0A\0dest.txt\0D\0src.txt\0")
                }
                "-c diff.relative=false diff --no-ext-diff --no-textconv --ignore-submodules=all --no-renames -z --numstat --diff-filter=M HEAD --" => {
                    s(0, "99\t99\tconflict.txt\05\t2\tedit.txt\0")
                }
                other => panic!("unexpected git {other}"),
            }
        };
        let v = values(&git_values(&mut fake_conflicts));
        // adds=2 (untracked), deletes=0 (R in col0, not D/R in col1), ins=5, del=2 (conflict skipped),
        // files_added = 2 untracked + 1 T + 1 A = 4, files_modified = 1 (conflict skipped), files_deleted = 1 T + 1 D = 2.
        assert_eq!(v, ["feat", "dirty", "2", "0", "2", "0", "5", "2", "4", "1", "2"].map(String::from));

        // Unborn repo before first commit: rev-parse --verify HEAD fails -> all 11 empty.
        let mut unborn = |args: &[&str]| match args.join(" ").as_str() {
            "rev-parse --verify -q HEAD" => Some((128, String::new())),
            other => panic!("unexpected git on unborn repo: {other}"),
        };
        assert_eq!(values(&git_values(&mut unborn)), vec![String::new(); 11]);
    }
}
