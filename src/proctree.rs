//! The foreground job. Windows has no process groups, so the job is the deepest
//! console program under the pane's shell (iTerm2 takes the deepest foreground process).


use std::collections::{HashMap, HashSet};

/// How deep the walk goes below the shell (iTerm2's cap).
const MAX_DEPTH: usize = 50;

/// Console hosts ConPTY starts; never a job.
const HOSTS: [&str; 2] = ["conhost", "openconsole"];

/// One process in a snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    /// The image name, as Toolhelp gives it ("vim.exe").
    pub name: String,
    /// Creation time (any monotonic unit); a child is never older than its parent.
    pub created: u64,
    /// A Windows-subsystem (GUI) program: not in the terminal, never the job.
    pub gui: bool,
    pub cmdline: Option<String>,
    /// Not in its terminal's foreground process group (Unix); never the job.
    pub background: bool,
}

/// The job a session shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    /// `jobName`: the image name without ".exe".
    pub name: String,
    /// `processTitle`: argv0's file name without ".exe", else the name.
    pub title: String,
    /// `commandLine`: the full line, else the name.
    pub cmdline: String,
    pub pid: u32,
}

/// A name without a trailing ".exe" (any case).
pub fn strip_exe(name: &str) -> &str {
    let n = name.len();
    if n > 4 && name.is_char_boundary(n - 4) && name[n - 4..].eq_ignore_ascii_case(".exe") { &name[..n - 4] } else { name }
}

/// Whether two job names are the same program: case-insensitive, ".exe" optional.
pub fn same_job(a: &str, b: &str) -> bool {
    strip_exe(a.trim()).eq_ignore_ascii_case(strip_exe(b.trim()))
}

/// argv0's file name without ".exe" (quoted or not).
pub fn argv0_title(cmdline: &str) -> &str {
    let s = cmdline.trim_start();
    let argv0 = match s.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(rest),
        None => s.split(char::is_whitespace).next().unwrap_or(s),
    };
    strip_exe(argv0.rsplit(['\\', '/']).next().unwrap_or(argv0))
}

fn is_host(p: &Proc) -> bool {
    HOSTS.iter().any(|h| same_job(h, &p.name))
}

/// The processes under `root`, with their depth, parents before children. A child older
/// than its parent is a reused pid and not a child; a cycle is walked once.
fn walk(procs: &[Proc], root: u32) -> Vec<(&Proc, usize)> {
    let Some(r) = procs.iter().find(|p| p.pid == root) else { return Vec::new() };
    // Each process's children, found once: a remote's list can hold 20000 rows.
    let mut children: HashMap<u32, Vec<&Proc>> = HashMap::new();
    for q in procs {
        children.entry(q.ppid).or_default().push(q);
    }
    let mut seen = HashSet::from([root]);
    let mut out = vec![(r, 0)];
    let mut i = 0;
    while i < out.len() {
        let (parent, depth) = out[i];
        i += 1;
        // A GUI program's children (an editor's helpers) are not in this pane.
        if depth >= MAX_DEPTH || parent.gui {
            continue;
        }
        let mut kids: Vec<&Proc> = children.get(&parent.pid).into_iter().flatten().copied().filter(|q| q.created >= parent.created && !seen.contains(&q.pid)).collect();
        kids.sort_by_key(|q| q.created);
        for k in kids {
            seen.insert(k.pid);
            out.push((k, depth + 1));
        }
    }
    out
}

fn job_of(p: &Proc) -> Job {
    let name = strip_exe(&p.name).to_string();
    let title = p.cmdline.as_deref().map(argv0_title).filter(|t| !t.is_empty()).map_or_else(|| name.clone(), str::to_string);
    Job { title, cmdline: p.cmdline.clone().unwrap_or_else(|| name.clone()), name, pid: p.pid }
}

fn deepest(procs: &[Proc], root: u32) -> Option<&Proc> {
    let walked = walk(procs, root);
    let best = walked.iter().filter(|(p, _)| !p.gui && !is_host(p) && !p.background).max_by_key(|(p, d)| (*d, p.created)).map(|(p, _)| *p);
    // The shell exists, so the job is never None: with nothing in front it is the shell.
    best.or_else(|| walked.first().map(|(p, _)| *p).filter(|p| !p.gui && !is_host(p)))
}

/// The deepest console program under the shell (the shell itself when it has none);
/// the newest wins a tie. None when the shell is gone.
pub fn display_job(procs: &[Proc], root: u32) -> Option<Job> {
    deepest(procs, root).map(job_of)
}

/// `foregroundJobAncestors`: the job and its parents up to the shell (not included),
/// lowercased names without ".exe", deepest first.
pub fn ancestors(procs: &[Proc], root: u32) -> Vec<String> {
    let Some(mut p) = deepest(procs, root) else { return Vec::new() };
    let mut out = Vec::new();
    let mut guard = 0;
    while p.pid != root && guard <= MAX_DEPTH {
        out.push(strip_exe(&p.name).to_lowercase());
        match procs.iter().find(|q| q.pid == p.ppid) {
            Some(q) => p = q,
            None => break,
        }
        guard += 1;
    }
    out
}

/// The shell's own name as the ancestors spell theirs (lowercased, no ".exe"); None when
/// the shell is gone. iTerm2's Job Name chain ends with it (`JOB:109-130`).
pub fn root_name(procs: &[Proc], root: u32) -> Option<String> {
    procs.iter().find(|p| p.pid == root).map(|p| strip_exe(&p.name).to_lowercase())
}

/// Shell programs, by the name a process table gives (lowercased, no ".exe", no login dash).
const SHELLS: [&str; 14] = ["bash", "zsh", "fish", "sh", "dash", "ksh", "tcsh", "csh", "nu", "xonsh", "pwsh", "powershell", "cmd", "elvish"];

fn shell_name(name: &str) -> bool {
    let n = strip_exe(name).trim_start_matches('-').to_lowercase();
    SHELLS.contains(&n.as_str())
}

/// Whether a command line is a shell running something: `-c`, or a script to run. A shell with
/// neither (flags like `-l` and `-i` aside) is one at its prompt. Unknown means interactive.
fn runs_something(cmdline: Option<&str>) -> bool {
    let Some(line) = cmdline else { return false };
    for word in line.split_whitespace().skip(1) {
        if word.starts_with("--") {
            continue;
        }
        match word.strip_prefix('-') {
            Some(flags) if flags.contains('c') => return true,
            Some(_) => {}
            // A word that is no flag is a script to run.
            None => return true,
        }
    }
    false
}

/// The shell the person is typing into: the nearest interactive shell at or above the foreground
/// job (iTerm2 9c83fba6f reads that shell's folder, not the session's first shell's). A nested
/// shell (`bash` inside `zsh`) wins over the one that started it; a shell running a script or `-c`
/// is not one the person is in, and neither is a subshell of a job. The session's own shell when
/// no other qualifies, None when it is gone.
pub fn foreground_shell(procs: &[Proc], root: u32, cmdline: &dyn Fn(&Proc) -> Option<String>) -> Option<u32> {
    let mut p = deepest(procs, root)?;
    let mut guard = 0;
    loop {
        if shell_name(&p.name) && !runs_something(cmdline(p).as_deref()) {
            return Some(p.pid);
        }
        if p.pid == root || guard > MAX_DEPTH {
            break;
        }
        match procs.iter().find(|q| q.pid == p.ppid) {
            Some(q) => p = q,
            None => break,
        }
        guard += 1;
    }
    procs.iter().find(|q| q.pid == root && !q.gui).map(|q| q.pid)
}

/// Every process under the shell (not the shell), for the close prompt.
pub fn descendants(procs: &[Proc], root: u32) -> Vec<&Proc> {
    walk(procs, root).into_iter().skip(1).map(|(p, _)| p).collect()
}

/// Depth cap of `SSHClientProcessLocator`: shell -> subshell/it2ssh -> wrapper -> ssh.
const SSH_LOCATOR_MAX_DEPTH: usize = 6;

fn ssh_word_matches(word: &str, first: bool) -> bool {
    let base = strip_exe(word.rsplit(['\\', '/']).next().unwrap_or(word));
    (first && base.eq_ignore_ascii_case("ssh")) || base.eq_ignore_ascii_case("it2ssh")
}

/// A command line's words, quotes taken off.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in line.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !cur.is_empty() {
                    words.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn is_ssh_client(p: &Proc) -> bool {
    let name = strip_exe(&p.name);
    if name.eq_ignore_ascii_case("ssh") || name.eq_ignore_ascii_case("it2ssh") {
        return true;
    }
    let Some(line) = p.cmdline.as_deref() else { return false };
    words(line).iter().enumerate().any(|(idx, w)| ssh_word_matches(w, idx == 0))
}

/// Whether an `ssh` or `it2ssh` process runs at or under `root` within `SSH_LOCATOR_MAX_DEPTH`
/// (`SSHClientProcessLocator.swift`, `23090b7cd`, `2190c6531`).
pub fn has_ssh_client(procs: &[Proc], root: u32) -> bool {
    if root == 0 {
        return false;
    }
    walk(procs, root).into_iter().filter(|(_, d)| *d <= SSH_LOCATOR_MAX_DEPTH).any(|(p, _)| is_ssh_client(p))
}

/// A word's file name without ".exe", lowercased.
fn base_name(word: &str) -> String {
    strip_exe(word.rsplit(['\\', '/']).next().unwrap_or(word)).to_ascii_lowercase()
}

/// Whether `p` is an it2ssh, by its own name or as the script `bash` or `sh` runs, and whether it
/// is an ssh. Never by another argument: `vim it2ssh` is neither.
fn it2ssh_or_ssh(p: &Proc) -> (bool, bool) {
    let name = base_name(&p.name);
    let words = p.cmdline.as_deref().map(words).unwrap_or_default();
    let arg = |i: usize| words.get(i).map(|w| base_name(w)).unwrap_or_default();
    let it2ssh = name == "it2ssh" || arg(0) == "it2ssh" || (matches!(arg(0).as_str(), "bash" | "sh") && arg(1) == "it2ssh");
    (it2ssh, name == "ssh" || arg(0) == "ssh")
}

/// Whether `p` runs it2ssh, or is the ssh an it2ssh started: that one carries the script it
/// sends the host. For a process whose parent is not there to tell.
pub fn is_it2ssh_connection(p: &Proc) -> bool {
    let (it2ssh, ssh) = it2ssh_or_ssh(p);
    it2ssh || (ssh && p.cmdline.as_deref().is_some_and(|l| l.contains("-- BEGIN CONDUCTOR --")))
}

/// Whether only programs of this computer read the terminal of the shell `root`: no ssh or
/// it2ssh runs in front of it. `wsl` counts as one, since the ssh it may run is in no table of
/// this computer's. False when `root` is not there. An ended process that is still listed reads
/// nothing, but is walked through: what it started may run.
pub fn only_local_readers(procs: &[Proc], root: u32, alive: impl Fn(&Proc) -> bool) -> bool {
    let walked = walk(procs, root);
    let elsewhere = |p: &Proc| {
        let (it2ssh, ssh) = it2ssh_or_ssh(p);
        (!p.background && (it2ssh || ssh)) || base_name(&p.name) == "wsl"
    };
    !walked.is_empty() && !walked.into_iter().any(|(p, _)| elsewhere(p) && alive(p))
}

/// An it2ssh's processes, deepest first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Connection {
    /// What End Connection ends: each it2ssh and each ssh under one.
    pub ends: Vec<u32>,
    /// The rest under an it2ssh: a wrapper, or a fork that is about to become ssh.
    pub others: Vec<u32>,
    /// Whether an ssh is among them.
    pub has_ssh: bool,
}

/// The it2ssh connections under `root` (`SSHClientProcessLocator`, b8d060070). `within` says that
/// `root` itself was started by an it2ssh. Deepest first, so ssh puts the terminal back before the
/// shell has it again. A plain ssh, a process that only names it2ssh among its arguments, and
/// pid 1 are never in it.
pub fn it2ssh_connection(procs: &[Proc], root: u32, within: bool) -> Connection {
    let mut under = HashSet::new();
    let mut out = Connection::default();
    for (p, depth) in walk(procs, root) {
        if depth > SSH_LOCATOR_MAX_DEPTH {
            continue;
        }
        let (it2ssh, ssh) = it2ssh_or_ssh(p);
        let inherited = under.contains(&p.ppid) || (within && p.pid == root);
        if !it2ssh && !inherited {
            continue;
        }
        under.insert(p.pid);
        if p.pid <= 1 {
            continue;
        }
        if it2ssh || ssh { out.ends.push(p.pid) } else { out.others.push(p.pid) }
        out.has_ssh |= ssh;
    }
    out.ends.reverse();
    out.others.reverse();
    out
}

/// `it2ssh_connection`'s `ends`.
#[cfg(test)]
pub fn it2ssh_connection_pids(procs: &[Proc], root: u32) -> Vec<u32> {
    it2ssh_connection(procs, root, false).ends
}

/// What the window knows about one shell's job.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellJob {
    pub job: Option<Job>,
    pub ancestors: Vec<String>,
    /// The shell's own name (`proctree::root_name`); None once it is gone.
    pub root: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, ppid: u32, name: &str, created: u64) -> Proc {
        Proc { pid, ppid, name: name.into(), created, gui: false, cmdline: None, background: false }
    }

    fn line(pid: u32, ppid: u32, name: &str, cmdline: &str) -> Proc {
        Proc { cmdline: Some(cmdline.into()), ..p(pid, ppid, name, u64::from(pid)) }
    }

    #[test]
    fn local_readers_are_all_but_ssh_it2ssh_and_wsl() {
        let shell = || line(10, 1, "bash", "bash -i");
        let with = |p: Proc| only_local_readers(&[shell(), p], 10, |_| true);
        assert!(only_local_readers(&[shell()], 10, |_| true));
        for local in [line(11, 10, "cat", "cat README"), line(11, 10, "cat", "cat /repo/it2ssh"), line(11, 10, "vim", "vim ssh"), line(11, 10, "sshd", "sshd -D")] {
            assert!(with(local.clone()), "{local:?}");
        }
        for away in [line(11, 10, "ssh", "ssh host"), line(11, 10, "ssh.exe", r#""C:\OpenSSH\ssh.exe" host"#), line(11, 10, "it2ssh.exe", "it2ssh.exe host"), line(11, 10, "bash", "bash /opt/u/it2ssh host"), line(11, 10, "wsl.exe", "wsl.exe -d Ubuntu")] {
            assert!(!with(away.clone()), "{away:?}");
        }
        // The profile's own command, and an ssh under a wrapper.
        assert!(!only_local_readers(&[line(10, 1, "ssh", "ssh host")], 10, |_| true));
        assert!(!only_local_readers(&[shell(), line(11, 10, "sh", "sh connect.sh"), line(12, 11, "ssh", "ssh host")], 10, |_| true));
        // A tunnel in the background reads nothing.
        assert!(with(Proc { background: true, ..line(11, 10, "ssh", "ssh -N host") }));
        // An ended process reads nothing, but what it started is still found under it: Git Bash's
        // fork ends once it has become ssh.
        let forked = [shell(), line(11, 10, "bash", "bash"), line(12, 11, "ssh", "ssh host")];
        assert!(!only_local_readers(&forked, 10, |p| p.pid != 11), "a live ssh under an ended bash");
        assert!(only_local_readers(&forked, 10, |p| p.pid != 11 && p.pid != 12), "that ssh ended too");
        // Another shell's ssh, and a shell that is not in the table.
        assert!(only_local_readers(&[shell(), line(20, 1, "ssh", "ssh host")], 10, |_| true));
        assert!(!only_local_readers(&[shell()], 99, |_| true));
    }

    /// iTerm2 b8d060070: it2ssh and its ssh, deepest first; never an ssh it2ssh did not run, nor
    /// anything that only names it2ssh.
    #[test]
    fn end_connection_targets_it2ssh_and_its_ssh_deepest_first() {
        let procs = vec![
            line(100, 1, "login", "login -fp someone"),
            line(110, 100, "zsh", "-zsh"),
            line(120, 110, "bash", "bash /opt/u/it2ssh host"),
            line(130, 120, "ssh", "/usr/bin/ssh -t host"),
            line(140, 110, "git", "git push"),
            line(150, 140, "ssh", "/usr/bin/ssh git@example.com"),
            line(160, 110, "vim", "vim /opt/u/it2ssh"),
            line(170, 110, "sshd-keygen", "/usr/bin/sshd-keygen-wrapper"),
            line(180, 110, "ssh", "ssh git@host"),
        ];
        assert_eq!(it2ssh_connection_pids(&procs, 100), vec![130, 120]);
        assert_eq!(it2ssh_connection_pids(&procs, 0), Vec::<u32>::new());
        // An SSH profile's session runs it2ssh itself.
        assert_eq!(it2ssh_connection_pids(&procs, 120), vec![130, 120]);
        // Its own name (the utilities folder's it2ssh.exe), and a wrapper between it and ssh.
        let windows = vec![
            line(10, 1, "cmd.exe", "cmd.exe"),
            line(11, 10, "it2ssh.exe", r#""C:\u v\it2ssh.exe" host"#),
            line(12, 11, "wrap.exe", "wrap"),
            line(13, 12, "ssh.exe", r#""C:\Windows\System32\OpenSSH\ssh.exe" -t host"#),
            line(14, 13, "conhost.exe", "conhost.exe"),
        ];
        assert_eq!(it2ssh_connection_pids(&windows, 10), vec![13, 11]);
        // A quoted script path with a blank, run by sh; and `-c` naming it2ssh is no script run.
        let quoted = vec![line(10, 1, "zsh", "zsh"), line(11, 10, "sh", "/bin/sh \"/a b/it2ssh\" host"), line(12, 10, "sh", "sh -c it2ssh")];
        assert_eq!(it2ssh_connection_pids(&quoted, 10), vec![11]);
        // What is neither it2ssh nor ssh is told apart, and an ssh under it is the connection's.
        assert_eq!(it2ssh_connection(&windows, 10, false), Connection { ends: vec![13, 11], others: vec![14, 12], has_ssh: true });
        assert_eq!(it2ssh_connection(&windows, 12, true), Connection { ends: vec![13], others: vec![14, 12], has_ssh: true });
        assert_eq!(it2ssh_connection(&windows, 12, false), Connection::default());
        // Six levels below the root, and no deeper.
        let mut deep: Vec<Proc> = (1..=6).map(|i| line(10 + i, 9 + i, "zsh", "zsh")).collect();
        deep.insert(0, line(10, 1, "zsh", "zsh"));
        deep.push(line(17, 16, "it2ssh", "it2ssh h"));
        assert_eq!(it2ssh_connection_pids(&deep, 10), Vec::<u32>::new());
        assert_eq!(it2ssh_connection_pids(&deep, 11), vec![17], "control: six levels");
    }

    /// Without a parent to go by, an it2ssh is told by its name or script, and its ssh by the
    /// line it2ssh sends the host; a plain ssh never is.
    #[test]
    fn a_console_process_is_an_it2ssh_connection_by_its_own_line() {
        for (name, cmdline) in [
            ("it2ssh.exe", "it2ssh host"),
            ("bash.exe", "bash /c/u/it2ssh host"),
            ("ssh.exe", r#"C:\git\usr\bin\ssh.exe -t -- host exec sh -c "x" "read l; [ \"$l\" = \"-- BEGIN CONDUCTOR --\" ]""#),
        ] {
            assert!(is_it2ssh_connection(&line(10, 1, name, cmdline)), "{name} {cmdline}");
        }
        for (name, cmdline) in [("ssh.exe", "ssh host"), ("bash.exe", "bash -i"), ("vim.exe", "vim it2ssh"), ("less.exe", "less \"-- BEGIN CONDUCTOR --\"")] {
            assert!(!is_it2ssh_connection(&line(10, 1, name, cmdline)), "{name} {cmdline}");
        }
    }

    #[test]
    fn end_connection_never_signals_the_shell() {
        for shell in ["-zsh", "bash --norc", "sh -c it2ssh", "pwsh.exe -NoLogo"] {
            let procs = vec![line(10, 1, "shell", shell), line(11, 10, "it2ssh", "it2ssh h"), line(12, 11, "ssh", "ssh h")];
            assert_eq!(it2ssh_connection_pids(&procs, 10), vec![12, 11], "{shell}");
        }
        // pid 1 never, whatever it is called.
        assert_eq!(it2ssh_connection_pids(&[line(1, 0, "it2ssh", "it2ssh h"), line(2, 1, "ssh", "ssh h")], 1), vec![2]);
    }

    #[test]
    fn deepest_console_descendant_wins() {
        let procs = vec![p(10, 1, "pwsh.exe", 100), p(11, 10, "cmd.exe", 110), p(12, 11, "vim.exe", 120), p(13, 10, "git.exe", 130)];
        let j = display_job(&procs, 10).unwrap();
        assert_eq!((j.name.as_str(), j.pid), ("vim", 12));
        let only = display_job(&[p(10, 1, "pwsh.exe", 100)], 10).unwrap();
        assert_eq!(only.name, "pwsh", "no children: the shell is the job");
        let tie = vec![p(10, 1, "pwsh.exe", 100), p(11, 10, "a.exe", 110), p(12, 10, "b.exe", 120)];
        assert_eq!(display_job(&tie, 10).unwrap().name, "b", "the newest wins a tie");
        assert_eq!(display_job(&tie, 99), None, "the shell is gone");
    }

    /// The shell the person is in: a nested shell wins over the one that started it, a shell that
    /// runs a script or -c is not one, and a job's own subshells are skipped.
    #[test]
    fn a_nested_shells_directory_wins() {
        let line = |q: &Proc| q.cmdline.clone();
        // zsh -> bash (nested, at its prompt): bash.
        let nested = vec![p(10, 1, "zsh", 100), p(11, 10, "bash", 110)];
        assert_eq!(foreground_shell(&nested, 10, &line), Some(11));
        // zsh -> bash -> vim: still bash, the shell vim runs under.
        let editing = vec![p(10, 1, "zsh", 100), p(11, 10, "bash", 110), p(12, 11, "vim", 120)];
        assert_eq!(foreground_shell(&editing, 10, &line), Some(11));
        // zsh -> sh -c 'cd /x; cmd': the one-shot shell is no prompt, zsh is.
        let mut one_shot = p(11, 10, "sh", 110);
        one_shot.cmdline = Some("sh -c cd /x; make".into());
        let run = vec![p(10, 1, "zsh", 100), one_shot, p(12, 11, "make", 120)];
        assert_eq!(foreground_shell(&run, 10, &line), Some(10));
        // zsh -> bash script.sh -> sleep: a script is not a shell the person is in.
        let mut script = p(11, 10, "bash", 110);
        script.cmdline = Some("bash script.sh".into());
        let scripted = vec![p(10, 1, "zsh", 100), script, p(12, 11, "sleep", 120)];
        assert_eq!(foreground_shell(&scripted, 10, &line), Some(10));
        // A login shell by name and flags is still a prompt.
        let mut login = p(11, 10, "-bash", 110);
        login.cmdline = Some("-bash -l".into());
        assert_eq!(foreground_shell(&[p(10, 1, "zsh", 100), login], 10, &line), Some(11));
        // A shell running in the background is not in front.
        let mut away = p(11, 10, "bash", 110);
        away.background = true;
        assert_eq!(foreground_shell(&[p(10, 1, "zsh", 100), away], 10, &line), Some(10));
        // The session's shell is gone.
        assert_eq!(foreground_shell(&nested, 99, &line), None);
        // A Windows shell by its image name.
        assert_eq!(foreground_shell(&[p(10, 1, "pwsh.exe", 100), p(11, 10, "cmd.exe", 110)], 10, &line), Some(11));
    }

    #[test]
    fn a_background_job_is_never_the_job() {
        let bg = |mut q: Proc| {
            q.background = true;
            q
        };
        let vim = vec![bg(p(10, 1, "zsh", 100)), p(11, 10, "vim", 110)];
        assert_eq!(display_job(&vim, 10).unwrap().name, "vim");
        let sleeper = vec![p(10, 1, "zsh", 100), bg(p(11, 10, "sleep", 110))];
        assert_eq!(display_job(&sleeper, 10).unwrap().name, "zsh", "a background child is not the job");
        let all_bg = vec![bg(p(10, 1, "zsh", 100)), bg(p(11, 10, "sleep", 110))];
        let j = display_job(&all_bg, 10).expect("the shell exists, so there is a job");
        assert_eq!((j.name.as_str(), j.pid), ("zsh", 10));
        assert_eq!(display_job(&all_bg, 99), None, "the shell is gone");
        let mut gui_root = p(10, 1, "notepad.exe", 100);
        gui_root.gui = true;
        assert_eq!(display_job(&[gui_root], 10), None, "a GUI root is no job, as before");
        assert_eq!(descendants(&all_bg, 10).len(), 1, "the close prompt still sees background jobs");
    }

    #[test]
    fn gui_children_are_not_the_job() {
        let mut np = p(11, 10, "notepad.exe", 110);
        np.gui = true;
        let procs = vec![p(10, 1, "cmd.exe", 100), np, p(12, 10, "conhost.exe", 105), p(13, 10, "OpenConsole.exe", 106)];
        assert_eq!(display_job(&procs, 10).unwrap().name, "cmd");
    }

    #[test]
    fn cycles_and_stale_parents() {
        // 11 and 12 name each other; 13 claims 10 as parent but is older (a reused pid).
        let procs = vec![p(10, 12, "cmd.exe", 100), p(11, 10, "a.exe", 110), p(12, 11, "b.exe", 120), p(13, 10, "old.exe", 50)];
        let j = display_job(&procs, 10).unwrap();
        assert_eq!(j.name, "b");
        let mut deep = vec![p(1000, 1, "sh.exe", 0)];
        for i in 1..200u32 {
            deep.push(p(1000 + i, 1000 + i - 1, "sh.exe", i as u64));
        }
        assert_eq!(display_job(&deep, 1000).unwrap().pid, 1050, "depth stops at 50");
    }

    #[test]
    fn ancestors_exclude_the_root() {
        let procs = vec![p(10, 1, "pwsh.exe", 100), p(11, 10, "CMD.exe", 110), p(12, 11, "Vim.exe", 120)];
        assert_eq!(ancestors(&procs, 10), vec!["vim", "cmd"]);
        assert!(ancestors(&procs[..1], 10).is_empty());
        assert_eq!(root_name(&procs, 10).as_deref(), Some("pwsh"));
        assert_eq!(root_name(&procs, 99), None);
        let names: Vec<&str> = descendants(&procs, 10).iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["CMD.exe", "Vim.exe"]);
    }

    #[test]
    fn exe_is_stripped() {
        assert_eq!(strip_exe("Vim.EXE"), "Vim");
        assert_eq!(strip_exe("python3"), "python3");
        assert_eq!(argv0_title("\"C:\\Program Files\\Git\\usr\\bin\\vim.exe\" a.txt"), "vim");
        assert_eq!(argv0_title("python  -m x"), "python");
        let mut v = p(12, 10, "vim.exe", 120);
        v.cmdline = Some("vim.exe notes.md".into());
        let j = display_job(&[p(10, 1, "cmd.exe", 100), v], 10).unwrap();
        assert_eq!((j.title.as_str(), j.cmdline.as_str()), ("vim", "vim.exe notes.md"));
        assert!(same_job("VIM", "vim.exe") && same_job("vim.exe", "Vim") && !same_job("vi", "vim"));
    }

    #[test]
    fn programs_under_a_gui_program_are_not_the_job() {
        let mut ide = p(11, 10, "code.exe", 110);
        ide.gui = true;
        let procs = vec![p(10, 1, "pwsh.exe", 100), ide, p(12, 11, "git.exe", 120), p(13, 12, "ssh.exe", 130)];
        assert_eq!(display_job(&procs, 10).unwrap().name, "pwsh", "a GUI program's own console helpers are not in this pane");
        assert!(ancestors(&procs, 10).is_empty());
    }
}
