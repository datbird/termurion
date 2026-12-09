//! The Scripts folder and its script tree (iTerm2's `iTermScriptsMenuController` scan and
//! `NSFileManager+iTerm` folder rule): which folder holds the scripts, what in it is a script,
//! and the texts of the scan's questions.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The Scripts folder's name under `%APPDATA%\Termurion` (`FM:248`).
pub const SCRIPTS_DIR: &str = "Scripts";
/// The folder under the Scripts folder whose scripts start with Termurion (`FM:270-276`).
pub const AUTOLAUNCH_DIR: &str = "AutoLaunch";
/// How long a scan runs before it asks whether to go on (`M:473`).
pub const SCAN_LIMIT: Duration = Duration::from_secs(8);
/// How much longer a scan runs after Continue (`M:507`).
pub const SCAN_EXTEND: Duration = Duration::from_secs(5);

/// Segoe Fluent Icons' CheckMark and Warning: the custom folder's valid and invalid marks
/// (iTerm2's CheckMark and WarningSign images, `GP:4218`).
pub const CHECK_GLYPH: char = '\u{E73E}';
pub const WARNING_GLYPH: char = '\u{E7BA}';

/// The slow-scan question (`M:489-509`).
pub const SLOW_HEADING: &str = "Performance Issue";
pub const STOP: &str = "Stop";
pub const CONTINUE: &str = "Continue";
/// The notice after Stop (`M:497-506`).
pub const DISABLED_HEADING: &str = "Scripts Disabled";
pub const DISABLED_TEXT: &str = "Some scripts will not be available until the app has restarted or you change the scripts folder.";
/// The question for an `.its` archive found in the folder (`M:560-568`).
pub const ARCHIVE_HEADING: &str = "Install Script Archive?";
pub const MOVE_TO_TRASH: &str = "Move to Trash";
pub const ARCHIVE_ID: &str = "NoSyncInstallScriptArchive";

pub fn slow_text(root: &Path) -> String {
    format!("It is taking a long time to locate all scripts under {}. Avoid storing many files or using network mounts for the scripts folder.\n\nContinue?", root.display())
}

pub fn archive_text(file: &str) -> String {
    format!("A script archive named \u{201c}{file}\u{201d} was found in the Scripts directory. Would you like to install it?")
}

/// How deep the scan goes below the Scripts folder; links could otherwise nest folders
/// without end.
pub const MAX_DEPTH: usize = 32;

/// What the scan reads from the disk.
pub trait Fs {
    /// The entries of `dir`: each name and whether it is a folder (a link or junction to a
    /// local folder counts), in any order.
    fn list(&self, dir: &Path) -> Vec<(String, bool)>;
    fn is_file(&self, p: &Path) -> bool;
    fn is_dir(&self, p: &Path) -> bool;
    /// The folder's real path with every link resolved, None when it cannot be read.
    fn canonical(&self, dir: &Path) -> Option<PathBuf>;
    /// Where a symbolic link or junction points, read from the link itself (nothing it
    /// names is touched); None when `p` is no link.
    fn read_link(&self, _p: &Path) -> Option<PathBuf> {
        None
    }
}

pub struct RealFs;

impl Fs for RealFs {
    fn list(&self, dir: &Path) -> Vec<(String, bool)> {
        let Some(Ok(entries)) = crate::localfs::LocalPath::judge(dir).map(|d| crate::localfs::entries(&d)) else { return Vec::new() };
        entries
            .into_iter()
            .map(|e| {
                // A link counts as a folder only when the judge passes it and it leads to one.
                let folder = if e.stat.is_reparse { e.local().is_some_and(|l| crate::localfs::is_dir(&l)) } else { e.stat.is_dir };
                (e.name.to_string_lossy().into_owned(), folder)
            })
            .collect()
    }
    fn is_file(&self, p: &Path) -> bool {
        crate::localfs::is_local_file(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        crate::localfs::is_local_dir(p)
    }
    fn canonical(&self, dir: &Path) -> Option<PathBuf> {
        crate::localfs::LocalPath::judge(dir).and_then(|d| crate::localfs::canonicalize(&d)).map(crate::localfs::LocalPath::into_path_buf)
    }
    fn read_link(&self, p: &Path) -> Option<PathBuf> {
        crate::netpath::read_reparse(p)
    }
}

/// Whether any folder or the file of `path` is a Win32 DOS device name (CON, PRN, AUX, NUL, CONIN$,
/// CONOUT$, COM0-9, LPT0-9, with any extension, trailing spaces or colon): Windows opens the device,
/// not a file, and an LPTn or COMn may be redirected to a share.
pub fn is_device_name(path: &Path) -> bool {
    path.components().any(|c| matches!(c, std::path::Component::Normal(name) if crate::inert_files::is_device_name(&name.to_string_lossy())))
}


/// Whether `path` is safe to touch as a file without a person asking: not a network path, not
/// on a mapped drive, and no folder from the root down (nor the file) a link whose chain reaches
/// a network path or a mapped drive (or never ends). Reads only the links themselves.
pub fn stays_local(path: &Path) -> bool {
    stays_local_with(path, &crate::netpath::read_reparse, &*crate::netpath::real_drives())
}

/// `stays_local` with the link reader and the drive types given (the real ones, or a test's).
pub fn stays_local_with(path: &Path, read_link: &dyn Fn(&Path) -> Option<PathBuf>, drives: &dyn crate::netpath::Drives) -> bool {
    ancestors_stay_local_with(path, read_link, drives)
}

/// Whether a folder can be listed without a person asking: `stays_local` for it and for
/// every folder above it, since any of them may be a link or junction to a network path
/// (a Scripts folder, or `%APPDATA%` itself, redirected to a share). Reads only the links.
pub fn ancestors_stay_local(path: &Path, read_link: &dyn Fn(&Path) -> Option<PathBuf>) -> bool {
    ancestors_stay_local_with(path, read_link, &*crate::netpath::real_drives())
}

/// The one local-path rule is `netpath::judge` (the text rule, the device names, the drive type and
/// SUBST letters first so nothing is read for a path that fails them, then every folder ROOT FIRST and
/// every link target's folders again root first, so a junction is read before anything goes through
/// it); this and every wrapper above route to it.
pub fn ancestors_stay_local_with(path: &Path, read_link: &dyn Fn(&Path) -> Option<PathBuf>, drives: &dyn crate::netpath::Drives) -> bool {
    crate::netpath::judge(path, read_link, drives)
}

/// Logged in the app-wide entry when AutoLaunch is skipped because its folder is reached
/// through a link to a network path (Termurion's).
pub fn autolaunch_not_local(folder: &Path) -> String {
    format!("AutoLaunch skipped: {} is reached through a link to a network path.\n", folder.display())
}

/// Logged in the app-wide entry when the Scripts folder is reached through a link to a
/// network path: it is not made, watched, scanned or cleaned up (Termurion's).
pub fn scripts_folder_not_local(folder: &Path) -> String {
    format!("Scripts folder skipped: {} is reached through a link to a network path.\n", folder.display())
}

/// A path Termurion never touches as a file: a network path or a device path. `/` and `\` are
/// alike, as Windows reads them: any two leading separators (`\\host`, `//host`, `\/host`,
/// `/\host`) name a share or a device (`\\?\UNC\`, `\\.\`), and the NT prefix `\??\`
/// reaches the same. Only the long-path forms of a drive, `\\?\C:\` and `\??\C:\`, are
/// ordinary paths.
pub fn is_network_path(text: &str) -> bool {
    let sep = |c: u8| c == b'\\' || c == b'/';
    let b = text.as_bytes();
    let drive_follows = |at: usize| b.len() >= at + 2 && b[at].is_ascii_alphabetic() && b[at + 1] == b':';
    // `\\?\` or `\??\` (either separator): local only before a drive letter.
    let long = b.len() >= 4 && sep(b[0]) && sep(b[3]) && b[2] == b'?' && (sep(b[1]) || b[1] == b'?');
    if long {
        return !drive_follows(4);
    }
    b.len() >= 2 && sep(b[0]) && sep(b[1])
}

/// `%APPDATA%\Termurion\Scripts`, iTerm2's `<Application Support>/iTerm2/Scripts`.
pub fn default_folder(appdata: &Path) -> PathBuf {
    appdata.join(crate::platform::paths::APP_FOLDER).join(SCRIPTS_DIR)
}

/// `stringByExpandingTildeInPath`: a leading `~` alone or before a separator is the home folder.
pub fn expand_tilde(text: &str, home: &Path) -> PathBuf {
    if text == "~" {
        return home.to_path_buf();
    }
    match text.strip_prefix("~\\").or_else(|| text.strip_prefix("~/")) {
        Some(rest) => home.join(rest),
        None => PathBuf::from(text),
    }
}

/// `customScriptsFolderIsValid:` (`FM:228-234`): tilde-expanded, no space, an existing folder.
/// A network or device path (`is_network_path`), or one reached through a link to one
/// (`ancestors_stay_local`), is never probed and never valid.
pub fn custom_folder_valid(text: &str, home: &Path, fs: &dyn Fs) -> bool {
    if text.is_empty() || is_network_path(text) {
        return false;
    }
    let candidate = expand_tilde(text, home);
    !candidate.to_string_lossy().contains(' ') && ancestors_stay_local(&candidate, &|p: &Path| fs.read_link(p)) && fs.is_dir(&candidate)
}

/// `scriptsPath` (`FM:236-252`): the custom folder when it is on and valid, else the default.
pub fn scripts_folder(use_custom: bool, custom: &str, appdata: &Path, home: &Path, fs: &dyn Fs) -> PathBuf {
    if use_custom && custom_folder_valid(custom, home, fs) {
        expand_tilde(custom, home)
    } else {
        default_folder(appdata)
    }
}

/// `autolaunchScriptPath` (`FM:270-272`).
pub fn autolaunch_folder(scripts: &Path) -> PathBuf {
    scripts.join(AUTOLAUNCH_DIR)
}

/// A folder that runs as one script: a uv environment, `.venv` with its interpreter plus the
/// `python-runtime.json` marker (`SR:98-107`, `Scripts\python.exe` on Windows, `bin/python` on Unix). Its main
/// `<dir>\<name>\<name>.py` is not checked here (`checkForMain:NO`, `M:522-525`).
pub fn is_full_environment(dir: &Path, fs: &dyn Fs) -> bool {
    fs.is_file(&crate::script_runtime::venv_python(&dir.join(crate::script_runtime::VENV_DIR))) && fs.is_file(&dir.join("python-runtime.json"))
}

/// One Scripts menu item: a script (a `.py` file or a full environment) or a folder of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Script { name: String, path: PathBuf, full_environment: bool },
    Folder { name: String, path: PathBuf, children: Vec<Node> },
}

impl Node {
    pub fn name(&self) -> &str {
        match self {
            Node::Script { name, .. } | Node::Folder { name, .. } => name,
        }
    }

    fn is_folder(&self) -> bool {
        matches!(self, Node::Folder { .. })
    }
}

/// A scan's findings: the tree, the `.its` archives with whether each is in the AutoLaunch
/// folder, and whether the person stopped it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanResult {
    pub tree: Vec<Node>,
    pub archives: Vec<(PathBuf, bool)>,
    pub stopped: bool,
}

/// `populateScriptItem:` (`M:476-545`) from `root`, sorted. `elapsed` is read before each entry;
/// once it reaches the limit `slow` is asked: true extends the limit to that time plus
/// `SCAN_EXTEND`, false stops, keeping what the finished folders held.
/// A root reached through a link to a network path is never listed: the result is empty.
pub fn scan(root: &Path, fs: &dyn Fs, elapsed: &mut dyn FnMut() -> Duration, slow: &mut dyn FnMut() -> bool) -> ScanResult {
    if !ancestors_stay_local(root, &|p: &Path| fs.read_link(p)) {
        return ScanResult::default();
    }
    let mut walk = Walk { fs, elapsed, slow, limit: SCAN_LIMIT, stopped: false, archives: Vec::new(), walking: Vec::new() };
    let mut tree = walk.folder(root, false, true);
    sort(&mut tree);
    let mut archives = walk.archives;
    archives.sort();
    ScanResult { tree, archives, stopped: walk.stopped }
}

struct Walk<'a> {
    fs: &'a dyn Fs,
    elapsed: &'a mut dyn FnMut() -> Duration,
    slow: &'a mut dyn FnMut() -> bool,
    limit: Duration,
    stopped: bool,
    archives: Vec<(PathBuf, bool)>,
    /// The real paths of the folders being walked, the root first: a link back to one of
    /// them is not entered again.
    walking: Vec<PathBuf>,
}

impl Walk<'_> {
    fn folder(&mut self, dir: &Path, autolaunch: bool, top: bool) -> Vec<Node> {
        let real = self.fs.canonical(dir);
        if self.walking.len() > MAX_DEPTH || real.as_ref().is_some_and(|r| self.walking.contains(r)) {
            return Vec::new();
        }
        self.walking.push(real.unwrap_or_else(|| dir.to_path_buf()));
        let out = self.entries(dir, autolaunch, top);
        self.walking.pop();
        out
    }

    fn entries(&mut self, dir: &Path, autolaunch: bool, top: bool) -> Vec<Node> {
        let mut entries = self.fs.list(dir);
        // The listing's order is the file system's; a fixed order keeps a stopped scan's
        // result the same from run to run.
        entries.sort();
        let mut out = Vec::new();
        for (name, is_folder) in entries {
            let now = (self.elapsed)();
            if now >= self.limit {
                if (self.slow)() {
                    self.limit = now + SCAN_EXTEND;
                } else {
                    self.stopped = true;
                    return out;
                }
            }
            // Hidden entries are skipped and hidden folders never entered (`M:511-517`).
            if name.starts_with('.') {
                continue;
            }
            let path = dir.join(&name);
            if is_folder {
                if is_full_environment(&path, self.fs) {
                    out.push(Node::Script { name, path, full_environment: true });
                    continue;
                }
                let children = self.folder(&path, top && name == AUTOLAUNCH_DIR, false);
                if self.stopped {
                    return out;
                }
                if !children.is_empty() {
                    out.push(Node::Folder { name, path, children });
                }
            } else {
                match path.extension().and_then(|e| e.to_str()) {
                    Some("py") => out.push(Node::Script { name, path, full_environment: false }),
                    Some("its") => self.archives.push((path, autolaunch)),
                    _ => {}
                }
            }
        }
        out
    }
}

/// iTerm2's item order (`M:68-77`): folders first, then names ignoring case.
pub fn sort(nodes: &mut [Node]) {
    nodes.sort_by(|a, b| b.is_folder().cmp(&a.is_folder()).then_with(|| a.name().to_lowercase().cmp(&b.name().to_lowercase())).then_with(|| a.name().cmp(b.name())));
    for n in nodes.iter_mut() {
        if let Node::Folder { children, .. } = n {
            sort(children);
        }
    }
}

/// `allScripts` (`M:197-215`): every script's menu title with its folders, joined by "/".
pub fn all_scripts(nodes: &[Node]) -> Vec<String> {
    let mut out = Vec::new();
    collect(nodes, "", &mut out);
    out
}

fn collect(nodes: &[Node], prefix: &str, out: &mut Vec<String>) {
    for n in nodes {
        match n {
            Node::Script { name, .. } => out.push(format!("{prefix}{name}")),
            Node::Folder { name, children, .. } => collect(children, &format!("{prefix}{name}/"), out),
        }
    }
}

/// The mark beside the custom folder field and its alpha (`GP:4204-4219`): a check when the
/// text is a valid folder, else a warning; full when the setting is on, half when it is off
/// with text, none when it is off and empty.
pub fn folder_glyph(use_custom: bool, text: &str, valid: bool) -> Option<(char, f32)> {
    let alpha = if use_custom {
        1.0
    } else if !text.is_empty() {
        0.5
    } else {
        return None;
    };
    Some((if valid { CHECK_GLYPH } else { WARNING_GLYPH }, alpha))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[derive(Default)]
    struct FakeFs {
        files: BTreeSet<PathBuf>,
        dirs: BTreeSet<PathBuf>,
        /// Folder links: the link's path and the folder it leads to.
        links: std::collections::BTreeMap<PathBuf, PathBuf>,
    }

    impl FakeFs {
        /// Adds a file and every folder above it up to `root`.
        fn file(&mut self, root: &Path, rel: &str) {
            let p = root.join(rel);
            self.folders_above(root, &p);
            self.files.insert(p);
        }
        fn dir(&mut self, root: &Path, rel: &str) {
            let p = root.join(rel);
            self.folders_above(root, &p);
            self.dirs.insert(p);
        }
        fn folders_above(&mut self, root: &Path, p: &Path) {
            let mut up = p.parent();
            while let Some(d) = up {
                self.dirs.insert(d.to_path_buf());
                if d == root {
                    break;
                }
                up = d.parent();
            }
        }
    }

    impl FakeFs {
        /// A path with its first link resolved (the fake's links do not chain).
        fn resolve(&self, p: &Path) -> PathBuf {
            for (link, target) in &self.links {
                if let Ok(rest) = p.strip_prefix(link) {
                    return target.join(rest);
                }
            }
            p.to_path_buf()
        }
    }

    impl Fs for FakeFs {
        fn list(&self, dir: &Path) -> Vec<(String, bool)> {
            let dir = &self.resolve(dir);
            let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
            // Reversed, so the scan's own order is what the tests see.
            let mut out: Vec<(String, bool)> = self.files.iter().filter(|p| p.parent() == Some(dir)).map(|p| (name(p), false)).collect();
            out.extend(self.dirs.iter().filter(|p| p.parent() == Some(dir)).map(|p| (name(p), true)));
            out.extend(self.links.keys().filter(|p| p.parent() == Some(dir)).map(|p| (name(p), true)));
            out.reverse();
            out
        }
        fn is_file(&self, p: &Path) -> bool {
            self.files.contains(&self.resolve(p))
        }
        fn is_dir(&self, p: &Path) -> bool {
            self.dirs.contains(&self.resolve(p))
        }
        fn canonical(&self, dir: &Path) -> Option<PathBuf> {
            let real = self.resolve(dir);
            self.dirs.contains(&real).then_some(real)
        }
        fn read_link(&self, p: &Path) -> Option<PathBuf> {
            self.links.get(p).cloned()
        }
    }

    fn never() -> impl FnMut() -> Duration {
        || Duration::ZERO
    }

    fn script(path: &Path, full: bool) -> Node {
        Node::Script { name: path.file_name().unwrap().to_string_lossy().into_owned(), path: path.to_path_buf(), full_environment: full }
    }

    fn folder(path: &Path, children: Vec<Node>) -> Node {
        Node::Folder { name: path.file_name().unwrap().to_string_lossy().into_owned(), path: path.to_path_buf(), children }
    }

    #[test]
    fn scripts_folder_follows_iterm2() {
        let appdata = Path::new(crate::platform::w(r"C:\Users\u\AppData\Roaming"));
        let home = Path::new(crate::platform::w(r"C:\Users\u"));
        let default = PathBuf::from(crate::platform::w(r"C:\Users\u\AppData\Roaming\Termurion\Scripts"));
        assert_eq!(default_folder(appdata), default);
        let mut fs = FakeFs::default();
        fs.dirs.insert(PathBuf::from(crate::platform::w(r"D:\s")));
        fs.dirs.insert(PathBuf::from(crate::platform::w(r"D:\my s")));
        fs.dirs.insert(PathBuf::from(crate::platform::w(r"C:\Users\u\s")));
        assert!(custom_folder_valid(crate::platform::w(r"D:\s"), home, &fs));
        // A space makes it invalid even when the folder exists.
        assert!(!custom_folder_valid(crate::platform::w(r"D:\my s"), home, &fs));
        assert!(!custom_folder_valid("", home, &fs));
        assert!(!custom_folder_valid(crate::platform::w(r"D:\missing"), home, &fs));
        assert!(custom_folder_valid(crate::platform::w(r"~\s"), home, &fs));
        assert!(custom_folder_valid("~/s", home, &fs));
        assert_eq!(expand_tilde("~", home), home);
        assert_eq!(expand_tilde(crate::platform::w(r"D:\~s"), home), PathBuf::from(crate::platform::w(r"D:\~s")));
        // A network or device path is never probed, whichever separators spell it; the local
        // long-path forms are paths.
        for p in [r"\\host\s", "//host/s", r"\\?\UNC\host\s", r"\\.\D:\s", crate::platform::w(r"\/host/s"), crate::platform::w(r"/\host\s"), crate::platform::w(r"\??\UNC\host\s"), r"\\.\UNC\host\s", r"//?/UNC/host/s", r"\\?\Volume{0}\s", crate::platform::w(r"\??\")] {
            fs.dirs.insert(PathBuf::from(p));
            assert!(!custom_folder_valid(p, home, &fs), "{p}");
            assert!(is_network_path(p), "{p}");
        }
        fs.dirs.insert(PathBuf::from(r"\\?\D:\s"));
        assert!(custom_folder_valid(r"\\?\D:\s", home, &fs));
        assert!(!is_network_path(r"\\?\D:\s") && !is_network_path(crate::platform::w(r"D:\s")));
        assert!(!is_network_path(crate::platform::w(r"\??\D:\s")) && !is_network_path(crate::platform::w(r"\s")) && !is_network_path("s") && !is_network_path(""));
        assert_eq!(scripts_folder(true, crate::platform::w(r"D:\s"), appdata, home, &fs), PathBuf::from(crate::platform::w(r"D:\s")));
        assert_eq!(scripts_folder(true, crate::platform::w(r"~\s"), appdata, home, &fs), PathBuf::from(crate::platform::w(r"C:\Users\u\s")));
        assert_eq!(scripts_folder(false, crate::platform::w(r"D:\s"), appdata, home, &fs), default);
        assert_eq!(scripts_folder(true, crate::platform::w(r"D:\my s"), appdata, home, &fs), default);
        assert_eq!(scripts_folder(true, crate::platform::w(r"D:\missing"), appdata, home, &fs), default);
        assert_eq!(autolaunch_folder(Path::new(crate::platform::w(r"D:\s"))), PathBuf::from(crate::platform::w(r"D:\s\AutoLaunch")));
    }

    #[test]
    fn custom_folder_through_a_network_link_is_never_probed() {
        let home = Path::new(r"C:\Users\u");
        let mut fs = FakeFs::default();
        // The folder itself, or a folder above it, is a link to a share the fake would list.
        fs.links.insert(PathBuf::from(r"D:\s"), PathBuf::from(r"\\h\share"));
        fs.links.insert(PathBuf::from(r"D:\l"), PathBuf::from(r"\\h\x"));
        fs.dirs.insert(PathBuf::from(r"\\h\share"));
        fs.dirs.insert(PathBuf::from(r"\\h\x\sub"));
        assert!(!custom_folder_valid(r"D:\s", home, &fs));
        assert!(!custom_folder_valid(r"D:\l\sub", home, &fs));
        let appdata = Path::new(r"C:\A");
        assert_eq!(scripts_folder(true, r"D:\s", appdata, home, &fs), default_folder(appdata));
        // A link to a local folder stays valid.
        fs.links.insert(PathBuf::from(r"D:\ok"), PathBuf::from(r"E:\real"));
        fs.dirs.insert(PathBuf::from(r"E:\real"));
        assert!(custom_folder_valid(r"D:\ok", home, &fs));
        assert_eq!(scripts_folder_not_local(Path::new(r"C:\S")), "Scripts folder skipped: C:\\S is reached through a link to a network path.\n");
    }

    fn tree_fs(root: &Path, with_marker: bool) -> FakeFs {
        let mut fs = FakeFs::default();
        for f in ["b.py", "A.py", ".hidden.py", "notes.txt", "x.scpt", "pack.its", crate::platform::w(r"zeta\z.py"), crate::platform::w(r"Empty\readme.md"), crate::platform::w(r".git\c.py"), crate::platform::w(r"__pycache__\m.cpython-312.pyc"), crate::platform::w(r"AutoLaunch\run.py"), crate::platform::w(r"AutoLaunch\auto.its"), crate::platform::w(r"Full\Full\Full.py"), crate::platform::w(r"Full\setup.cfg"), crate::platform::by_os(crate::platform::w(r"Full\.venv\Scripts\python.exe"), "Full/.venv/bin/python")] {
            fs.file(root, f);
        }
        if with_marker {
            fs.file(root, crate::platform::w(r"Full\python-runtime.json"));
        }
        fs.dir(root, "Tool.app");
        fs
    }

    #[test]
    fn script_tree_follows_iterm2() {
        let root = Path::new(crate::platform::w(r"C:\S"));
        let fs = tree_fs(root, true);
        let r = scan(root, &fs, &mut never(), &mut || panic!("not slow"));
        let expected = vec![
            folder(&root.join("AutoLaunch"), vec![script(&root.join(crate::platform::w(r"AutoLaunch\run.py")), false)]),
            folder(&root.join("zeta"), vec![script(&root.join(crate::platform::w(r"zeta\z.py")), false)]),
            script(&root.join("A.py"), false),
            script(&root.join("b.py"), false),
            script(&root.join("Full"), true),
        ];
        assert_eq!(r.tree, expected);
        assert_eq!(r.archives, vec![(root.join(crate::platform::w(r"AutoLaunch\auto.its")), true), (root.join("pack.its"), false)]);
        assert!(!r.stopped);
        assert_eq!(all_scripts(&r.tree), ["AutoLaunch/run.py", "zeta/z.py", "A.py", "b.py", "Full"]);
        assert_eq!(r.tree[4].name(), "Full");

        // Without its marker the environment is gone: its folders are scanned as folders.
        let fs = tree_fs(root, false);
        let r = scan(root, &fs, &mut never(), &mut || false);
        let full = folder(&root.join("Full"), vec![folder(&root.join(crate::platform::w(r"Full\Full")), vec![script(&root.join(crate::platform::w(r"Full\Full\Full.py")), false)])]);
        assert_eq!(r.tree[1], full);
        assert_eq!(all_scripts(&r.tree), ["AutoLaunch/run.py", "Full/Full/Full.py", "zeta/z.py", "A.py", "b.py"]);

        // An `.its` in a folder named AutoLaunch below the top is not the AutoLaunch folder's.
        let mut fs = FakeFs::default();
        fs.file(root, crate::platform::w(r"sub\AutoLaunch\deep.its"));
        let r = scan(root, &fs, &mut never(), &mut || false);
        assert_eq!(r.archives, vec![(root.join(crate::platform::w(r"sub\AutoLaunch\deep.its")), false)]);
        assert!(r.tree.is_empty());
    }

    #[test]
    fn links_are_followed_without_loops() {
        let root = Path::new(crate::platform::w(r"C:\S"));
        let mut fs = FakeFs::default();
        fs.file(root, crate::platform::w(r"real\r.py"));
        fs.dirs.insert(root.to_path_buf());
        // A link to a folder is entered as the folder is (`M:519-529`); a link back to a
        // folder being walked is not entered again.
        fs.links.insert(root.join("alias"), root.join("real"));
        fs.links.insert(root.join(crate::platform::w(r"real\up")), root.to_path_buf());
        let r = scan(root, &fs, &mut never(), &mut || false);
        assert_eq!(all_scripts(&r.tree), ["alias/r.py", "real/r.py"]);
        // Past MAX_DEPTH folders nothing more is read.
        let mut fs = FakeFs::default();
        let deep = (0..MAX_DEPTH + 2).map(|i| format!("d{i}")).collect::<Vec<_>>().join("\\");
        fs.file(root, &crate::platform::w(&format!(r"{deep}\deep.py")));
        fs.file(root, crate::platform::w(r"d0\shallow.py"));
        let r = scan(root, &fs, &mut never(), &mut || false);
        assert_eq!(all_scripts(&r.tree), ["d0/shallow.py"]);
    }

    #[test]
    fn roots_never_follow_network_links() {
        // The Scripts folder itself, or a folder above it, a link or junction to a share: the
        // scan lists nothing there.
        let root = Path::new(crate::platform::w(r"C:\Users\u\AppData\Roaming\Termurion\Scripts"));
        let mut fs = FakeFs::default();
        fs.file(root, "a.py");
        assert_eq!(all_scripts(&scan(root, &fs, &mut never(), &mut || false).tree), ["a.py"]);
        for link in [crate::platform::w(r"C:\Users\u\AppData\Roaming\Termurion\Scripts"), crate::platform::w(r"C:\Users\u\AppData")] {
            let mut fs = FakeFs::default();
            fs.file(root, "a.py");
            fs.links.insert(PathBuf::from(link), PathBuf::from(crate::platform::by_os(r"\\server\share", "//server/share")));
            assert_eq!(scan(root, &fs, &mut never(), &mut || panic!("not slow")), ScanResult::default(), "{link}");
        }

        // The same rule for the AutoLaunch folder: a link on it or above it that reaches a
        // network path, straight or on a later hop, or that loops.
        let links: std::collections::HashMap<PathBuf, PathBuf> = [
            (crate::platform::w(r"C:\S1\AutoLaunch"), crate::platform::by_os(r"\\server\x", "//server/x")),
            (crate::platform::w(r"C:\S2"), crate::platform::w(r"C:\hop")),
            (crate::platform::w(r"C:\hop"), crate::platform::by_os(r"\\?\UNC\srv\y", "//srv/y")),
            (crate::platform::w(r"C:\S3"), crate::platform::w(r"C:\loop")),
            (crate::platform::w(r"C:\loop"), crate::platform::w(r"C:\S3")),
            (crate::platform::w(r"C:\S4"), crate::platform::w(r"D:\scripts")),
        ]
        .into_iter()
        .map(|(a, b)| (PathBuf::from(a), PathBuf::from(b)))
        .collect();
        let read = |p: &Path| links.get(p).cloned();
        let local = |p: &str| ancestors_stay_local(&autolaunch_folder(Path::new(p)), &read);
        assert!(!local(crate::platform::w(r"C:\S1")));
        assert!(!local(crate::platform::w(r"C:\S2")));
        assert!(!local(crate::platform::w(r"C:\S3")));
        assert!(local(crate::platform::w(r"C:\S4")));
        assert!(local(crate::platform::w(r"C:\S5")));
        assert!(!ancestors_stay_local(Path::new(r"\\server\s\AutoLaunch"), &|_| panic!("a network path is never read")));
        assert_eq!(autolaunch_not_local(Path::new(crate::platform::w(r"C:\S1\AutoLaunch"))), format!("AutoLaunch skipped: {} is reached through a link to a network path.\n", crate::platform::w(r"C:\S1\AutoLaunch")));
    }

    /// Review fix: the ONE rule also refuses a mapped drive and a junction anywhere above the file
    /// that lands on a share or a mapped drive, reading root first so nothing is read through it.
    /// The drive types and links are injected; the rule itself runs for real.
    use crate::netpath::MappedLetters as Remote;

    #[test]
    fn the_one_rule_refuses_mapped_drives_and_ancestor_links() {
        // Mapped drive letters are Windows'; off Windows no letter is remote.
        let mapped = if crate::platform::IS_WINDOWS { Remote(&['Z']) } else { Remote(&[]) };
        let drives = mapped;
        let none = |_: &Path| None;
        assert!(stays_local_with(Path::new(crate::platform::w(r"C:\a\s.ps1")), &none, &drives));
        if crate::platform::IS_WINDOWS {
            for p in [r"Z:\a.ps1", r"z:\a\b.ps1", r"\\?\Z:\a.ps1", r"\??\Z:\a.ps1"] {
                assert!(!stays_local_with(Path::new(p), &none, &drives), "{p}");
                assert!(!ancestors_stay_local_with(Path::new(p), &none, &drives), "{p}");
            }
        }
        // A junction above the file to a share, to a mapped drive, or through a chain to one.
        let links: std::collections::HashMap<PathBuf, PathBuf> =
            [(crate::platform::w(r"C:\j"), crate::platform::by_os(r"\\attacker\share", "//attacker/share")), (crate::platform::w(r"C:\m"), crate::platform::w(r"Z:\x")), (crate::platform::w(r"C:\c"), crate::platform::w(r"C:\hop")), (crate::platform::w(r"C:\hop"), crate::platform::by_os(r"\\?\UNC\h\s", "//h/s")), (crate::platform::w(r"C:\ok"), crate::platform::w(r"D:\real"))].into_iter().map(|(a, b)| (PathBuf::from(a), PathBuf::from(b))).collect();
        let reads = std::cell::RefCell::new(Vec::new());
        let read = |p: &Path| {
            reads.borrow_mut().push(p.to_path_buf());
            links.get(p).cloned()
        };
        // The mapped-drive link (C:\m to Z:) is a refusal only where Z: is a mapped letter.
        let mut through_links = vec![crate::platform::w(r"C:\j\s.ps1"), crate::platform::w(r"C:\j\deep\er\s.ps1"), crate::platform::w(r"C:\c\s.ps1")];
        if crate::platform::IS_WINDOWS {
            through_links.push(r"C:\m\s.ps1");
        }
        for p in through_links {
            reads.borrow_mut().clear();
            assert!(!stays_local_with(Path::new(p), &read, &drives), "{p}");
            assert!(!reads.borrow().iter().any(|r| r.to_string_lossy().ends_with("s.ps1")), "{p}: the file was read through the link: {:?}", reads.borrow());
            assert!(!ancestors_stay_local_with(Path::new(p), &read, &drives), "{p}");
        }
        assert!(stays_local_with(Path::new(crate::platform::w(r"C:\ok\s.ps1")), &read, &drives), "a junction to a local folder is fine");
        // A relative link target is joined to its folder before the check.
        let rel = |p: &Path| (p == Path::new(crate::platform::w(r"C:\r"))).then(|| PathBuf::from(crate::platform::w(r"..\..\x")));
        assert!(stays_local_with(Path::new(crate::platform::w(r"C:\r\f")), &rel, &drives));
        // The wrappers used by every caller ask the real drive types, no network I/O.
        assert!(stays_local(Path::new(crate::platform::w(r"C:\Windows\notepad.exe"))));
    }

    /// Review fix 4: a Win32 DOS device name (CON, PRN, AUX, NUL, COM0-9, LPT0-9, with any
    /// extension, in any folder of the path) is never a local file: opening it would touch a
    /// device, possibly one redirected to a share.
    #[test]
    fn dos_device_names_are_never_local_files() {
        if !crate::platform::windows_only("DOS device names (NUL, CON) are Windows") {
            return;
        }
        let drives = Remote(&[]);
        let none = |_: &Path| None;
        for p in [r"C:\x\NUL", r"C:\x\nul.ps1", r"C:\x\Con.txt", r"C:\x\aux.tar.gz", r"C:\x\LPT1", r"C:\x\COM0", r"C:\x\lpt0.ps1", r"C:\x\com9.ps1", r"C:\x\prn .ps1", r"C:\x\NUL:", r"C:\x\lpt3\f.ps1", r"CON", r"C:\x\CONIN$", r"C:\x\conout$.ps1", "C:\\x\\COM\u{b9}", "C:\\x\\lpt\u{b2}.ps1", "C:\\x\\LPT\u{b3}\\f", "C:\\x\\com\u{b3}:"] {
            assert!(is_device_name(Path::new(p)), "{p}");
            assert!(!stays_local_with(Path::new(p), &none, &drives), "{p}");
        }
        for p in [r"C:\x\console.ps1", r"C:\x\COM10", r"C:\x\LPT", r"C:\x\nulx", r"C:\x\a.nul", r"C:\x\s.ps1", "C:\\x\\COM\u{b9}\u{b9}", "C:\\x\\LPT\u{2074}"] {
            assert!(!is_device_name(Path::new(p)), "{p}");
            assert!(stays_local_with(Path::new(p), &none, &drives), "{p}");
        }
    }

    #[test]
    fn slow_scan_follows_iterm2() {
        let root = Path::new(crate::platform::w(r"C:\S"));
        let mut fs = FakeFs::default();
        for i in 0..10 {
            fs.file(root, &crate::platform::w(&format!(r"a\a{i}.py")));
            fs.file(root, &crate::platform::w(&format!(r"b\b{i}.py")));
        }
        fs.file(root, "top.py");
        // Each read of the clock is 3 s later than the last.
        let clock = |t: &std::cell::Cell<u64>| {
            t.set(t.get() + 3);
            Duration::from_secs(t.get())
        };

        // Asked first when the clock reaches 8 s (at 9), then only 5 s after each Continue.
        let t = std::cell::Cell::new(0);
        let asked = std::cell::RefCell::new(Vec::new());
        let r = scan(root, &fs, &mut || clock(&t), &mut || {
            asked.borrow_mut().push(t.get());
            true
        });
        let asked = asked.into_inner();
        assert_eq!(&asked[..3], [9, 15, 21]);
        assert!(!r.stopped);
        assert_eq!(all_scripts(&r.tree).len(), 21);

        // Stop keeps the folders that were finished: the sixth question (at 39 s) comes at
        // `b`'s first entry, so `a` stays and `b`, which was being read, goes.
        let t = std::cell::Cell::new(0);
        let mut n = 0;
        let r = scan(root, &fs, &mut || clock(&t), &mut || {
            n += 1;
            n < 6
        });
        assert!(r.stopped);
        assert_eq!(r.tree.len(), 1);
        assert_eq!(r.tree[0].name(), "a");
        assert_eq!(all_scripts(&r.tree).len(), 10);

        assert_eq!(
            slow_text(Path::new(crate::platform::w(r"C:\S"))),
            format!("It is taking a long time to locate all scripts under {}. Avoid storing many files or using network mounts for the scripts folder.\n\nContinue?", crate::platform::w(r"C:\S"))
        );
        assert_eq!((SLOW_HEADING, STOP, CONTINUE), ("Performance Issue", "Stop", "Continue"));
        assert_eq!(DISABLED_HEADING, "Scripts Disabled");
        assert_eq!(DISABLED_TEXT, "Some scripts will not be available until the app has restarted or you change the scripts folder.");
        assert_eq!(archive_text("pack.its"), "A script archive named \u{201c}pack.its\u{201d} was found in the Scripts directory. Would you like to install it?");
        assert_eq!((ARCHIVE_HEADING, MOVE_TO_TRASH, ARCHIVE_ID), ("Install Script Archive?", "Move to Trash", "NoSyncInstallScriptArchive"));
        assert_eq!((SCAN_LIMIT, SCAN_EXTEND), (Duration::from_secs(8), Duration::from_secs(5)));
        assert_eq!((SCRIPTS_DIR, AUTOLAUNCH_DIR), ("Scripts", "AutoLaunch"));
    }

    #[test]
    fn folder_glyph_follows_iterm2() {
        assert_eq!(folder_glyph(true, "x", true), Some((CHECK_GLYPH, 1.0)));
        assert_eq!(folder_glyph(true, "x", false), Some((WARNING_GLYPH, 1.0)));
        assert_eq!(folder_glyph(false, "x", false), Some((WARNING_GLYPH, 0.5)));
        assert_eq!(folder_glyph(false, "x", true), Some((CHECK_GLYPH, 0.5)));
        assert_eq!(folder_glyph(false, "", false), None);
        assert_eq!(folder_glyph(true, "", false), Some((WARNING_GLYPH, 1.0)));
    }
}
