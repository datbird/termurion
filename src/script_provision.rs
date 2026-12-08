//! Provisioning Python environments for API scripts (iTerm2's `iTermUvProvisioner`): installing
//! Termurion's pinned uv (its SHA-256 checked before it is unpacked), building a shared or a
//! script's own environment aside and swapping it into place, the update check, and the gate
//! that keeps a download from happening without a person asking. Every step goes through a
//! Every step goes through a `Runner`, so the order is tested without running or downloading
//! anything; `RealRunner` and the `Provisioner` worker live under `platform::provision`.

use std::cmp::Ordering;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::script_runtime::{
    dotted, numeric_version, packages_for, pip_install_args, py_list, refused_dependencies, refused_dependency_line, resolve, setup_cfg_after_build, shared_venv, two_part, upgraded, up_to_date, uv_archive_sha256, uv_archive_url, uv_download_name, uv_env, uv_exe, uv_minors, uv_pip_install_args, uv_python_list_args,
    uv_venv_args, uv_version, venv_args, venv_python, venvs_dir, Arch, Backend, Marker, DEFAULT_PYTHON, MARKER, NOT_INSTALLED, PACKAGES, SETUP_CFG, UPDATE_DOWNLOAD_FAILED, UV_VERSION, VENV_DIR,
};

/// The text when the downloaded uv zip's SHA-256 is not the pinned one.
pub use crate::script_runtime::CHECKSUM_MISMATCH;
// The runner, the job and the worker live under platform.
pub use crate::platform::provision::{system_directory, Provisioner, RealRunner};
#[allow(unused_imports)]
pub(crate) use crate::platform::provision::KillJob;
/// How long one uv or pip run may take before it is stopped (`UV:554`, iTerm2's
/// `uvBuildTimeout`): a safety net for a hung process, not a slow-link cap.
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(3600);

/// Where shared-environment remaps are recorded: `<venvs>\.remaps\<requested minor>` holds the
/// minor it was built as, so a later launch finds it without asking uv (`UV:835-866`).
const REMAPS: &str = ".remaps";

/// One program run: the program, its arguments, and variables added to Termurion's environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// What provisioning does to the world. `run` answers the program's output (stdout and stderr
/// together) or an error holding it; `log` writes a line to the Script Console.
pub trait Runner {
    fn run(&mut self, step: &Step) -> Result<String, String>;
    fn download(&mut self, url: &str, to: &Path) -> Result<(), String>;
    fn sha256(&mut self, file: &Path) -> Result<String, String>;
    fn extract(&mut self, zip: &Path, to: &Path) -> Result<(), String>;
    fn exists(&self, p: &Path) -> bool;
    /// The file `dir\name`, when it is a file (not a folder).
    fn find_file(&self, dir: &Path, name: &str) -> Option<PathBuf>;
    /// The folders directly in `dir`, sorted.
    fn list_dirs(&self, dir: &Path) -> Vec<PathBuf>;
    fn rename(&mut self, from: &Path, to: &Path) -> Result<(), String>;
    /// Removes a file or a folder and everything in it; a missing one is fine.
    fn remove(&mut self, p: &Path);
    fn write(&mut self, p: &Path, text: &str) -> Result<(), String>;
    fn log(&mut self, line: &str);
}

/// The environment a job builds: a shared one for a Python version (basic scripts and the
/// REPL, under `<uv>\venvs`), or a script folder's own `.venv`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Shared(String),
    Container(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    /// Downloads the pinned uv and builds the default shared environment (iTerm2's
    /// `downloadAndProvisionSharedVenv` for the default version, `AD:3443-3471`).
    InstallUv { arch: Arch },
    /// Builds `target` for the `requested` version with the dependencies; with a `name` a
    /// script folder also gets its `setup.cfg`.
    Provision { backend: Backend, target: Target, requested: String, dependencies: Vec<String>, name: Option<String> },
    /// Check for Updated Runtime (`UV:1084-1131`).
    CheckForUpdate { arch: Arch },
    /// The Python minors a backend can build.
    Minors { backend: Backend },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Installed(PathBuf),
    Provisioned { python: PathBuf, marker: Marker },
    Updated(String),
    Minors(Vec<String>),
}

/// Whether provisioning may go on: at once, after asking, or not at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Go,
    Ask,
    Refuse,
}

/// Nothing is downloaded without a person asking: with nothing to download provisioning goes
/// on; a download is asked about when a person started it (`explicit`) and refused otherwise
/// (AutoLaunch and other paths no one chose).
pub fn gate(explicit: bool, needs_download: bool) -> Gate {
    match (explicit, needs_download) {
        (_, false) => Gate::Go,
        (true, true) => Gate::Ask,
        (false, true) => Gate::Refuse,
    }
}

/// `uv` (or `uv.exe`) in an unpacked archive: at its root, else one folder down (`UV:170-190`).
pub fn locate_uv(dir: &Path, r: &dyn Runner) -> Option<PathBuf> {
    let exe = crate::platform::exe_name("uv.exe", "uv");
    r.find_file(dir, exe).or_else(|| r.list_dirs(dir).iter().find_map(|d| r.find_file(d, exe)))
}

/// A target's interpreter when it is ready to run: the interpreter and the marker both exist
/// (a half-built environment has only the first). A shared version that was remapped is
/// found through its remap record (`UV:843-866`).
pub fn ready_python(target: &Target, uv_dir: &Path, exists: &dyn Fn(&Path) -> bool, read: &dyn Fn(&Path) -> Option<String>) -> Option<PathBuf> {
    let ready = |venv: &Path, marker: &Path| (exists(&venv_python(venv)) && exists(marker)).then(|| venv_python(venv));
    match target {
        Target::Container(c) => ready(&c.join(VENV_DIR), &c.join(MARKER)),
        Target::Shared(requested) => {
            if !numeric_version(requested) {
                return None;
            }
            let minor = two_part(requested);
            let venv = shared_venv(uv_dir, &minor);
            ready(&venv, &venv.join(MARKER)).or_else(|| {
                let to = read(&venvs_dir(uv_dir).join(REMAPS).join(&minor))?;
                let to = to.trim();
                if to.is_empty() || !numeric_version(to) {
                    return None;
                }
                let venv = shared_venv(uv_dir, to);
                ready(&venv, &venv.join(MARKER))
            })
        }
    }
}

/// The newest provisioned shared environment's interpreter
/// (`newestProvisionedSharedVenvInterpreter`, `UV:1278-1293`, `UV:896-902`): among the venvs
/// folder's entries (`names`), only `<minor>` folders holding an interpreter and a marker
/// count (a `.building` or `.old` folder or `.remaps` never does), the highest version wins.
pub fn newest_shared_python(uv_dir: &Path, names: &[String], exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    names
        .iter()
        .filter(|n| numeric_version(n))
        .filter(|n| {
            let venv = shared_venv(uv_dir, n);
            exists(&venv_python(&venv)) && exists(&venv.join(MARKER))
        })
        .max_by(|a, b| dotted(a, b))
        .map(|n| venv_python(&shared_venv(uv_dir, n)))
}

/// Runs one job to its end.
pub fn run_job(job: &Job, uv_dir: &Path, r: &mut dyn Runner) -> Result<Outcome, String> {
    match job {
        Job::InstallUv { arch } => {
            let uv = install_uv(*arch, uv_dir, false, r)?;
            let target = Target::Shared(DEFAULT_PYTHON.to_string());
            provision(&Backend::Uv(uv.clone()), &target, DEFAULT_PYTHON, &[], None, uv_dir, r)?;
            Ok(Outcome::Installed(uv))
        }
        Job::Provision { backend, target, requested, dependencies, name } => {
            provision(backend, target, requested, dependencies, name.as_deref(), uv_dir, r).map(|(python, marker)| Outcome::Provisioned { python, marker })
        }
        Job::CheckForUpdate { arch } => check_for_update(*arch, uv_dir, r).map(Outcome::Updated),
        Job::Minors { backend } => Ok(Outcome::Minors(minors(backend, uv_dir, r))),
    }
}

/// `path` with `suffix` added to its last part: `.venv` and ".building" make `.venv.building`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = OsString::from(path.as_os_str());
    s.push(suffix);
    PathBuf::from(s)
}

fn uv_step(uv: &Path, args: Vec<String>, uv_dir: &Path, downloads: bool) -> Step {
    Step { program: uv.to_path_buf(), args, env: uv_env(uv_dir, downloads) }
}

/// The installed uv's version for the marker, "unknown" when it cannot be read (`UV:316-333`).
fn installed_uv_version(uv: &Path, uv_dir: &Path, r: &mut dyn Runner) -> String {
    r.run(&uv_step(uv, vec!["--version".to_string()], uv_dir, false)).ok().and_then(|o| uv_version(&o)).unwrap_or_else(|| "unknown".to_string())
}

/// Downloads the pinned uv zip, checks its SHA-256 before anything reads it, unpacks it aside
/// and moves uv.exe into place; the zip and the unpacked folder are removed whatever happens.
/// For the update check a failed download reads as iTerm2's update download failure.
fn install_uv(arch: Arch, uv_dir: &Path, update: bool, r: &mut dyn Runner) -> Result<PathBuf, String> {
    let bin = uv_dir.join("bin");
    let zip = bin.join(uv_download_name());
    let staging = bin.join(".uv-staging");
    let dest = uv_exe(uv_dir);
    let url = uv_archive_url(arch);
    r.log(&format!("Downloading uv {UV_VERSION} from {url}"));
    if let Err(e) = r.download(&url, &zip) {
        r.remove(&zip);
        if update {
            r.log(&e);
            return Err(UPDATE_DOWNLOAD_FAILED.to_string());
        }
        return Err(e);
    }
    let digest = r.sha256(&zip);
    if !digest.as_deref().is_ok_and(|d| d.eq_ignore_ascii_case(uv_archive_sha256(arch))) {
        r.remove(&zip);
        return Err(digest.err().unwrap_or_else(|| CHECKSUM_MISMATCH.to_string()));
    }
    r.remove(&staging);
    let placed = r.extract(&zip, &staging).and_then(|()| {
        let found = locate_uv(&staging, r).ok_or_else(|| "The uv download did not contain a uv binary.".to_string())?;
        r.rename(&found, &dest)
    });
    r.remove(&zip);
    r.remove(&staging);
    placed.map(|()| dest)
}

/// Builds `target` aside (`.building`), installs its packages, swaps it into place (an old
/// environment moves to `.old` and is removed after), then writes the marker and, with a
/// name, the script's `setup.cfg` (`UV:349-455`). A failure removes only the new build, so a
/// working environment survives a failed rebuild.
fn provision(backend: &Backend, target: &Target, requested: &str, deps: &[String], name: Option<&str>, uv_dir: &Path, r: &mut dyn Runner) -> Result<(PathBuf, Marker), String> {
    for d in refused_dependencies(deps) {
        r.log(refused_dependency_line(&d).trim_end());
    }
    let packages = packages_for(deps);
    let (minor, remapped_from) = match backend {
        Backend::Uv(uv) => {
            let listed = r.run(&uv_step(uv, uv_python_list_args(), uv_dir, false));
            let available = listed.map(|o| uv_minors(&o)).unwrap_or_default();
            resolve(requested, &available).ok_or_else(|| format!("\u{201c}{requested}\u{201d} is not a Python version."))?
        }
        Backend::Python { argv, minor } => {
            let asked = numeric_version(requested).then(|| two_part(requested));
            match asked {
                // The py launcher builds the version asked for when it is installed, else the
                // nearest by `resolve` (the version popup lists the launcher's minors).
                Some(a) if a != *minor && argv.first().is_some_and(|p| is_py_launcher(p)) => {
                    let installed = py_minors(&argv[0], r);
                    match resolve(requested, &installed) {
                        Some(found) if !installed.is_empty() => found,
                        _ => (minor.clone(), Some(requested.to_string())),
                    }
                }
                _ => (minor.clone(), asked.filter(|a| a != minor).map(|_| requested.to_string())),
            }
        }
    };
    let (venv, marker_path) = match target {
        Target::Shared(_) => {
            let venv = shared_venv(uv_dir, &minor);
            let marker = venv.join(MARKER);
            (venv, marker)
        }
        Target::Container(c) => (c.join(VENV_DIR), c.join(MARKER)),
    };
    r.log(&format!("Setting up the Python {minor} environment in {}", venv.display()));
    recover_swap(&venv, r);
    let build = with_suffix(&venv, ".building");
    r.remove(&build);
    let (make, install) = match backend {
        Backend::Uv(uv) => {
            let args = uv_venv_args(&minor, &build).ok_or_else(|| format!("\u{201c}{minor}\u{201d} is not a Python version."))?;
            (uv_step(uv, args, uv_dir, true), uv_step(uv, uv_pip_install_args(&venv_python(&build), &packages, false), uv_dir, true))
        }
        Backend::Python { argv, .. } => {
            let program = PathBuf::from(argv.first().cloned().unwrap_or_default());
            // The launcher is told the minor chosen; a lone Python is itself.
            let mut args: Vec<String> = if is_py_launcher(&argv[0]) { vec![format!("-{minor}")] } else { argv.iter().skip(1).cloned().collect() };
            args.extend(venv_args(&build));
            (Step { program, args, env: Vec::new() }, Step { program: venv_python(&build), args: pip_install_args(&packages, false), env: Vec::new() })
        }
    };
    for step in [make, install] {
        if let Err(e) = r.run(&step) {
            r.remove(&build);
            return Err(e);
        }
    }
    if r.exists(&venv) {
        let aside = with_suffix(&venv, ".old");
        r.remove(&aside);
        if let Err(e) = r.rename(&venv, &aside) {
            r.remove(&build);
            return Err(e);
        }
        if let Err(e) = r.rename(&build, &venv) {
            // Best effort to put the old one back (`UV:414-420`).
            let _ = r.rename(&aside, &venv);
            r.remove(&build);
            return Err(e);
        }
        r.remove(&aside);
    } else if let Err(e) = r.rename(&build, &venv) {
        r.remove(&build);
        return Err(e);
    }
    let (backend_name, uv_version) = match backend {
        Backend::Uv(uv) => ("uv", installed_uv_version(uv, uv_dir, r)),
        Backend::Python { .. } => ("venv", String::new()),
    };
    let marker = Marker { schema: 1, backend: backend_name.to_string(), uv_version, python: minor.clone(), remapped_from };
    r.write(&marker_path, &marker.json())?;
    match (target, name) {
        (Target::Shared(_), _) => {
            if let Some(from) = &marker.remapped_from {
                // Recorded only once the environment really exists (`UV:944-956`).
                r.write(&venvs_dir(uv_dir).join(REMAPS).join(two_part(from)), &minor)?;
            }
        }
        // The version built, not the one asked for (`UV:683-689`).
        (Target::Container(c), Some(name)) => r.write(&c.join(SETUP_CFG), &setup_cfg_after_build(None, name, deps, &minor))?,
        (Target::Container(_), None) => {}
    }
    Ok((venv_python(&venv), marker))
}

/// Tidies what an interrupted build or swap left: a `.old` with no environment beside it is
/// the working one moved aside and is put back; a `.old` beside an environment is removed.
/// (`.building` is removed by every build before it starts.)
fn recover_swap(venv: &Path, r: &mut dyn Runner) {
    let aside = with_suffix(venv, ".old");
    if !r.exists(&aside) {
        return;
    }
    if r.exists(venv) {
        r.remove(&aside);
    } else if let Err(e) = r.rename(&aside, venv) {
        r.log(&e);
    }
}

/// Check for Updated Runtime (`UV:1084-1131`, `UV:1141-1180`): a uv older than the pinned one
/// (or unreadable) is replaced and the remap records dropped (a newer uv may provide a minor
/// that was remapped); then, whatever happened, the packages of every shared environment with
/// a marker are upgraded.
fn check_for_update(arch: Arch, uv_dir: &Path, r: &mut dyn Runner) -> Result<String, String> {
    let uv = uv_exe(uv_dir);
    if !r.exists(&uv) {
        return Err(NOT_INSTALLED.to_string());
    }
    let installed = installed_uv_version(&uv, uv_dir, r);
    let older = installed == "unknown" || dotted(&installed, UV_VERSION) == Ordering::Less;
    let replaced = older.then(|| install_uv(arch, uv_dir, true, r));
    if matches!(replaced, Some(Ok(_))) {
        r.remove(&venvs_dir(uv_dir).join(REMAPS));
    }
    let packages: Vec<String> = PACKAGES.iter().map(|p| p.to_string()).collect();
    for venv in r.list_dirs(&venvs_dir(uv_dir)) {
        // Only `<minor>` folders: a `.old` left by an interrupted swap holds a marker too.
        let minor = venv.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !numeric_version(&minor) || !r.exists(&venv.join(MARKER)) {
            continue;
        }
        if let Err(e) = r.run(&uv_step(&uv, uv_pip_install_args(&venv_python(&venv), &packages, true), uv_dir, true)) {
            r.log(&e);
        }
    }
    match replaced {
        None => Ok(up_to_date(&installed)),
        Some(Ok(_)) => Ok(upgraded(&installed, UV_VERSION)),
        Some(Err(e)) => Err(e),
    }
}

/// The minors a backend can build: uv's downloadable ones, the py launcher's installed ones,
/// or a lone Python's own.
fn minors(backend: &Backend, uv_dir: &Path, r: &mut dyn Runner) -> Vec<String> {
    match backend {
        Backend::Uv(uv) => r.run(&uv_step(uv, uv_python_list_args(), uv_dir, false)).map(|o| uv_minors(&o)).unwrap_or_default(),
        Backend::Python { argv, minor } if argv.len() > 1 && is_py_launcher(&argv[0]) => {
            let out = py_minors(&argv[0], r);
            if out.is_empty() { vec![minor.clone()] } else { out }
        }
        Backend::Python { minor, .. } => vec![minor.clone()],
    }
}

/// The minors the py launcher has installed (`py -0p`), sorted by number; none when it
/// cannot be asked.
fn py_minors(launcher: &str, r: &mut dyn Runner) -> Vec<String> {
    let step = Step { program: PathBuf::from(launcher), args: vec!["-0p".to_string()], env: Vec::new() };
    let mut out: Vec<String> = r.run(&step).map(|o| py_list(&o).into_iter().map(|(v, _)| v).collect()).unwrap_or_default();
    out.sort_by(|a, b| dotted(a, b));
    out.dedup();
    out
}

/// Whether a program is the py launcher (`py.exe`).
pub fn is_py_launcher(program: &str) -> bool {
    Path::new(program).file_name().is_some_and(|n| n.eq_ignore_ascii_case("py.exe"))
}

/// A Windows tool (curl.exe, tar.exe) in the System32 folder `system`: never a program of
/// the same name from PATH. An error naming it when System32 is unknown or lacks it.
pub fn system_tool_in(system: Option<&Path>, name: &str, is_file: &dyn Fn(&Path) -> bool) -> Result<PathBuf, String> {
    let system = system.ok_or_else(|| format!("{name} was not found: the System32 folder is unknown."))?;
    let tool = system.join(name);
    if is_file(&tool) { Ok(tool) } else { Err(format!("{name} was not found in {}.", system.display())) }
}

/// How long a probe of an installed Python (`py -0p`, `python --version`) may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a timed-out run is waited for once it is stopped.
pub(crate) const STOP_WAIT: Duration = Duration::from_secs(5);

/// `poll` until it gives a value or `limit` passes (None then), so a process that does not
/// end when stopped never holds the worker for ever.
pub(crate) fn wait_limited<T>(mut poll: impl FnMut() -> Option<T>, limit: Duration) -> Option<T> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Some(v) = poll() {
            return Some(v);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// What `run_watched` fails with when its watch stopped the program.
pub const STOPPED: &str = "stopped by the watch";
/// What a job fails with after `Provisioner::cancel`.
pub const CANCELED: &str = "Canceled";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_runtime::*;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    #[test]
    fn stopped_runs_are_waited_for_a_while_only() {
        // A run that ends soon after it is stopped is waited for.
        let mut polls = 0;
        assert_eq!(wait_limited(|| { polls += 1; (polls >= 3).then_some(7) }, Duration::from_secs(5)), Some(7));
        // One that never ends is given up on once the limit passes.
        let start = std::time::Instant::now();
        assert_eq!(wait_limited(|| None::<u32>, Duration::from_millis(200)), None);
        let took = start.elapsed();
        assert!(took >= Duration::from_millis(200) && took < Duration::from_secs(2), "{took:?}");
    }

    #[test]
    fn system_tools_never_come_from_path() {
        let sys_dir = crate::platform::by_os(r"C:\Windows\System32", "/usr/bin");
        let tar = crate::platform::exe_name("tar.exe", "tar");
        let curl = crate::platform::exe_name("curl.exe", "curl");
        let system = Path::new(sys_dir);
        let expected_tar = system.join(tar);
        let there = |p: &Path| p == expected_tar.as_path();
        assert_eq!(system_tool_in(Some(system), tar, &there), Ok(expected_tar.clone()));
        // Missing from System32 / system bin, or system dir unknown: an error naming the tool, never the bare
        // name (which would search PATH).
        let missing = system_tool_in(Some(system), curl, &there).unwrap_err();
        assert!(missing.contains(curl) && missing.contains(sys_dir), "{missing}");
        assert!(system_tool_in(None, tar, &there).unwrap_err().contains(tar));
    }

    /// One thing a `FakeRunner` was asked to do (queries such as `exists` are not recorded).
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Call {
        Run(Step),
        Download(String, PathBuf),
        Sha(PathBuf),
        Extract(PathBuf, PathBuf),
        Rename(PathBuf, PathBuf),
        Remove(PathBuf),
        Write(PathBuf, String),
    }

    /// Records every call, answers runs from a script (the first answer whose key the joined
    /// arguments contain; else empty output), and keeps a set of files: a path exists when it
    /// is in the set or a file is under it.
    struct FakeRunner {
        calls: Vec<Call>,
        logs: Vec<String>,
        answers: Vec<(&'static str, Result<String, String>)>,
        files: BTreeSet<PathBuf>,
        digest: String,
        /// What an extract puts under its folder.
        zip_holds: Vec<&'static str>,
    }

    impl FakeRunner {
        fn new(files: &[&str]) -> FakeRunner {
            FakeRunner {
                calls: Vec::new(),
                logs: Vec::new(),
                answers: Vec::new(),
                files: files.iter().map(PathBuf::from).collect(),
                digest: uv_archive_sha256(Arch::X64).to_string(),
                zip_holds: vec![crate::platform::exe_name("uv.exe", "uv"), crate::platform::exe_name("uvx.exe", "uvx")],
            }
        }

        fn answer(mut self, key: &'static str, result: Result<&str, &str>) -> FakeRunner {
            self.answers.push((key, result.map(str::to_string).map_err(str::to_string)));
            self
        }

        #[allow(dead_code)]
        fn has(&self, p: &str) -> bool {
            self.exists(Path::new(p))
        }
    }

    impl Runner for FakeRunner {
        fn run(&mut self, step: &Step) -> Result<String, String> {
            self.calls.push(Call::Run(step.clone()));
            let joined = step.args.join(" ");
            self.answers.iter().find(|(k, _)| joined.contains(k)).map_or(Ok(String::new()), |(_, r)| r.clone())
        }
        fn download(&mut self, url: &str, to: &Path) -> Result<(), String> {
            self.calls.push(Call::Download(url.to_string(), to.to_path_buf()));
            self.files.insert(to.to_path_buf());
            Ok(())
        }
        fn sha256(&mut self, file: &Path) -> Result<String, String> {
            self.calls.push(Call::Sha(file.to_path_buf()));
            Ok(self.digest.clone())
        }
        fn extract(&mut self, zip: &Path, to: &Path) -> Result<(), String> {
            self.calls.push(Call::Extract(zip.to_path_buf(), to.to_path_buf()));
            for f in &self.zip_holds {
                self.files.insert(to.join(f));
            }
            Ok(())
        }
        fn exists(&self, p: &Path) -> bool {
            self.files.iter().any(|f| f.starts_with(p))
        }
        fn find_file(&self, dir: &Path, name: &str) -> Option<PathBuf> {
            let p = dir.join(name);
            self.files.contains(&p).then_some(p)
        }
        fn list_dirs(&self, dir: &Path) -> Vec<PathBuf> {
            let mut out: Vec<PathBuf> = self
                .files
                .iter()
                .filter_map(|f| f.strip_prefix(dir).ok().filter(|rest| rest.components().count() > 1).and_then(|rest| rest.components().next()).map(|c| dir.join(c)))
                .collect();
            out.dedup();
            out
        }
        fn rename(&mut self, from: &Path, to: &Path) -> Result<(), String> {
            self.calls.push(Call::Rename(from.to_path_buf(), to.to_path_buf()));
            let moved: Vec<PathBuf> = self.files.iter().filter(|f| f.starts_with(from)).cloned().collect();
            for f in moved {
                self.files.remove(&f);
                self.files.insert(to.join(f.strip_prefix(from).unwrap()));
            }
            Ok(())
        }
        fn remove(&mut self, p: &Path) {
            self.calls.push(Call::Remove(p.to_path_buf()));
            self.files.retain(|f| !f.starts_with(p));
        }
        fn write(&mut self, p: &Path, text: &str) -> Result<(), String> {
            self.calls.push(Call::Write(p.to_path_buf(), text.to_string()));
            self.files.insert(p.to_path_buf());
            Ok(())
        }
        fn log(&mut self, line: &str) {
            self.logs.push(line.to_string());
        }
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn p(v: &str) -> PathBuf {
        PathBuf::from(v)
    }

    fn uv_root() -> PathBuf {
        p(crate::platform::by_os(r"C:\u", "/u"))
    }

    fn scripts_root() -> PathBuf {
        p(crate::platform::by_os(r"C:\S", "/S"))
    }

    fn uv_step(args: Vec<String>, downloads: bool) -> Step {
        let u = uv_root();
        Step { program: uv_exe(&u), args, env: uv_env(&u, downloads) }
    }

    /// The runs, renames, removes and writes a uv provision of shared 3.12 makes.
    fn shared_312_calls() -> Vec<Call> {
        let u = uv_root();
        let venv = shared_venv(&u, "3.12");
        let build = with_suffix(&venv, ".building");
        vec![
            Call::Run(uv_step(uv_python_list_args(), false)),
            Call::Remove(build.clone()),
            Call::Run(uv_step(uv_venv_args("3.12", &build).unwrap(), true)),
            Call::Run(uv_step(uv_pip_install_args(&venv_python(&build), &s(&["iterm2", "certifi"]), false), true)),
            Call::Rename(build, venv.clone()),
            Call::Run(uv_step(s(&["--version"]), false)),
            Call::Write(venv.join(MARKER), Marker { schema: 1, backend: "uv".into(), uv_version: UV_VERSION.into(), python: "3.12".into(), remapped_from: None }.json()),
        ]
    }

    const LIST: &str = r#"[{"version":"3.12.5","implementation":"cpython","variant":"default"},{"version":"3.9.20"}]"#;

    #[test]
    fn newest_shared_python_follows_iterm2() {
        let u = uv_root();
        let ready: BTreeSet<PathBuf> = ["3.9", "3.12", "3.10", "3.13.building", "3.14"]
            .iter()
            .flat_map(|m| {
                let venv = shared_venv(&u, m);
                [venv_python(&venv), venv.join(MARKER)]
            })
            .filter(|p| !p.starts_with(shared_venv(&u, "3.14")) || p.ends_with(MARKER))
            .collect();
        let names: Vec<String> = ["3.9", "3.12", "3.10", "3.13.building", "3.14", ".remaps", "3.12.old"].iter().map(|s| s.to_string()).collect();
        // 3.14 has a marker but no interpreter; 3.12 beats 3.10 by number, not by text.
        assert_eq!(newest_shared_python(&u, &names, &|p| ready.contains(p)), Some(venv_python(&shared_venv(&u, "3.12"))));
        assert_eq!(newest_shared_python(&u, &[], &|_| true), None);
    }

    #[test]
    fn install_uv_follows_iterm2() {
        let u = uv_root();
        let bin = u.join("bin");
        let uv = uv_exe(&u);
        let exe_name = crate::platform::exe_name("uv.exe", "uv");
        let version = format!("uv {UV_VERSION} (abc 2026-09-25)");
        let mut r = FakeRunner::new(&[]).answer("python list", Ok(LIST)).answer("--version", Ok(version.as_str()));
        // The uv folder does not exist yet; the venv build makes the interpreter.
        let out = run_job(&Job::InstallUv { arch: Arch::X64 }, &u, &mut r);
        assert_eq!(out, Ok(Outcome::Installed(uv.clone())));
        let zip = bin.join(uv_download_name());
        let staging = bin.join(".uv-staging");
        let mut want = vec![
            Call::Download(uv_archive_url(Arch::X64), zip.clone()),
            Call::Sha(zip.clone()),
            Call::Remove(staging.clone()),
            Call::Extract(zip.clone(), staging.clone()),
            Call::Rename(staging.join(exe_name), uv.clone()),
            Call::Remove(zip.clone()),
            Call::Remove(staging.clone()),
        ];
        want.extend(shared_312_calls());
        assert_eq!(r.calls, want);
        assert!(r.exists(&uv) && !r.exists(&zip) && !r.exists(&staging));
        assert!(r.logs.iter().any(|l| l.contains(&uv_archive_url(Arch::X64))), "{:?}", r.logs);

        // uv one folder down in the archive is found there (`locate_uv`); a folder named uv
        // does not count.
        let mut r = FakeRunner::new(&[]).answer("python list", Ok(LIST));
        let nested: &'static str = if crate::platform::IS_WINDOWS { r"uv-x86_64-pc-windows-msvc\uv.exe" } else { "uv-x86_64-unknown-linux-gnu/uv" };
        r.zip_holds = vec![nested];
        assert_eq!(run_job(&Job::InstallUv { arch: Arch::X64 }, &u, &mut r), Ok(Outcome::Installed(uv.clone())));
        assert!(r.calls.contains(&Call::Rename(staging.join(nested), uv.clone())));
        let x = p(crate::platform::by_os(r"C:\x", "/x"));
        let tree_bad_a = x.join(exe_name).join("inner.txt").to_string_lossy().into_owned();
        let tree_bad_b = x.join("a").join("b").join(exe_name).to_string_lossy().into_owned();
        let tree = FakeRunner::new(&[&tree_bad_a, &tree_bad_b]);
        assert_eq!(locate_uv(&x, &tree), None);
        let tree_ok = x.join("a").join(exe_name).to_string_lossy().into_owned();
        let tree = FakeRunner::new(&[&tree_ok]);
        assert_eq!(locate_uv(&x, &tree), Some(x.join("a").join(exe_name)));

        // An archive with no uv fails and leaves nothing behind.
        let mut r = FakeRunner::new(&[]);
        r.zip_holds = vec!["README.md"];
        assert!(run_job(&Job::InstallUv { arch: Arch::X64 }, &u, &mut r).is_err());
        assert!(!r.exists(&bin));

        // A digest mismatch: nothing is unpacked, no uv, the archive removed.
        let mut r = FakeRunner::new(&[]);
        r.digest = uv_archive_sha256(Arch::Arm64).to_string();
        assert_eq!(run_job(&Job::InstallUv { arch: Arch::X64 }, &u, &mut r), Err(CHECKSUM_MISMATCH.to_string()));
        assert_eq!(r.calls, vec![Call::Download(uv_archive_url(Arch::X64), zip.clone()), Call::Sha(zip.clone()), Call::Remove(zip.clone())]);
        assert!(!r.exists(&uv) && !r.exists(&zip));
        assert_eq!(CHECKSUM_MISMATCH, "The downloaded uv did not match its checksum.");
        // The digest check ignores case (sha256sum files are lowercase; a runner may not be).
        let mut r = FakeRunner::new(&[]).answer("python list", Ok(LIST));
        r.digest = uv_archive_sha256(Arch::X64).to_ascii_uppercase();
        assert!(run_job(&Job::InstallUv { arch: Arch::X64 }, &u, &mut r).is_ok());
    }

    #[test]
    fn provision_follows_iterm2() {
        let u = uv_root();
        let s_root = scripts_root();
        let tool = s_root.join("tool");
        let uv = Backend::Uv(uv_exe(&u));
        let version = format!("uv {UV_VERSION} (abc 2026-09-25)");
        let mut r = FakeRunner::new(&[]).answer("python list", Ok(LIST)).answer("--version", Ok(version.as_str()));
        let job = Job::Provision { backend: uv.clone(), target: Target::Shared("3.12".into()), requested: "3.12".into(), dependencies: vec![], name: None };
        let marker = Marker { schema: 1, backend: "uv".into(), uv_version: UV_VERSION.into(), python: "3.12".into(), remapped_from: None };
        assert_eq!(run_job(&job, &u, &mut r), Ok(Outcome::Provisioned { python: venv_python(&shared_venv(&u, "3.12")), marker }));
        assert_eq!(r.calls, shared_312_calls());

        // An installed Python builds a script's own environment with -m venv and -m pip.
        let py_prog = crate::platform::by_os(r"C:\Windows\py.exe", "/usr/bin/python3");
        let py = if crate::platform::IS_WINDOWS {
            Backend::Python { argv: s(&[py_prog, "-3.12"]), minor: "3.12".into() }
        } else {
            Backend::Python { argv: s(&[py_prog]), minor: "3.12".into() }
        };
        let mut r = FakeRunner::new(&[]);
        let deps = s(&["requests"]);
        let job = Job::Provision { backend: py.clone(), target: Target::Container(tool.clone()), requested: "3.12".into(), dependencies: deps.clone(), name: Some("tool".into()) };
        let marker = Marker { schema: 1, backend: "venv".into(), uv_version: String::new(), python: "3.12".into(), remapped_from: None };
        assert_eq!(run_job(&job, &u, &mut r), Ok(Outcome::Provisioned { python: venv_python(&tool.join(VENV_DIR)), marker: marker.clone() }));
        let build = tool.join(".venv.building");
        let mut expected_make_args = if crate::platform::IS_WINDOWS { vec!["-3.12".to_string()] } else { Vec::new() };
        expected_make_args.extend(venv_args(&build));
        assert_eq!(
            r.calls,
            vec![
                Call::Remove(build.clone()),
                Call::Run(Step { program: p(py_prog), args: expected_make_args, env: vec![] }),
                Call::Run(Step {
                    program: venv_python(&build),
                    args: s(&["-m", "pip", "install", "--only-binary", ":all:", "requests", "iterm2", "certifi"]),
                    env: vec![]
                }),
                Call::Rename(build, tool.join(VENV_DIR)),
                Call::Write(tool.join(MARKER), marker.json()),
                Call::Write(tool.join(SETUP_CFG), crate::script_runtime::setup_cfg_text("tool", &deps, true, "3.12", 72)),
            ]
        );
        // With the py launcher on Windows a different pick is built with `py -X.Y` when installed, and
        // setup.cfg records the version built; one not installed is resolved (3.11 to 3.12).
        if crate::platform::IS_WINDOWS {
            let listing = "-V:3.12 *  C:\\Py312\\python.exe\n -V:3.10  C:\\Py310\\python.exe\n";
            for (asked, built, remapped) in [("3.10", "3.10", None), ("3.11", "3.12", Some("3.11"))] {
                let mut r = FakeRunner::new(&[]).answer("-0p", Ok(listing));
                let job = Job::Provision { backend: py.clone(), target: Target::Container(tool.clone()), requested: asked.into(), dependencies: deps.clone(), name: Some("tool".into()) };
                let Ok(Outcome::Provisioned { marker, .. }) = run_job(&job, &u, &mut r) else { panic!("{:?}", r.calls) };
                assert_eq!((marker.python.as_str(), marker.remapped_from.as_deref()), (built, remapped), "{asked}");
                let venv = Step { program: p(r"C:\Windows\py.exe"), args: s(&[format!("-{built}").as_str(), "-m", "venv", &tool.join(".venv.building").to_string_lossy()]), env: vec![] };
                assert!(r.calls.contains(&Call::Run(venv)), "{asked}: {:?}", r.calls);
                assert!(r.calls.contains(&Call::Write(tool.join(SETUP_CFG), crate::script_runtime::setup_cfg_text("tool", &deps, true, built, 72))), "{asked}");
            }
        }
        // The same pick as the backend's asks the launcher nothing.
        let mut r = FakeRunner::new(&[]);
        let job = Job::Provision { backend: py.clone(), target: Target::Container(tool.clone()), requested: "3.12".into(), dependencies: vec![], name: None };
        assert!(run_job(&job, &u, &mut r).is_ok());
        assert!(!r.calls.iter().any(|c| matches!(c, Call::Run(st) if st.args == s(&["-0p"]))));
        // With no name no setup.cfg is written.
        let mut r = FakeRunner::new(&[]);
        let job = Job::Provision { backend: py.clone(), target: Target::Container(tool.clone()), requested: "3.12".into(), dependencies: deps.clone(), name: None };
        assert!(run_job(&job, &u, &mut r).is_ok());
        assert!(!r.calls.iter().any(|c| matches!(c, Call::Write(f, _) if f.ends_with("setup.cfg"))));

        // A pin uv cannot provide is remapped (3.7 to 3.9); the marker and a remap record say so.
        let mut r = FakeRunner::new(&[]).answer("python list", Ok(LIST)).answer("--version", Ok(version.as_str()));
        let job = Job::Provision { backend: uv.clone(), target: Target::Shared("3.7".into()), requested: "3.7".into(), dependencies: vec![], name: None };
        let Ok(Outcome::Provisioned { python, marker }) = run_job(&job, &u, &mut r) else { panic!("{:?}", r.calls) };
        assert_eq!(python, venv_python(&shared_venv(&u, "3.9")));
        assert_eq!((marker.python.as_str(), marker.remapped_from.as_deref()), ("3.9", Some("3.7")));
        assert!(r.calls.contains(&Call::Run(uv_step(uv_venv_args("3.9", &with_suffix(&shared_venv(&u, "3.9"), ".building")).unwrap(), true))));
        assert!(r.calls.contains(&Call::Write(venvs_dir(&u).join(REMAPS).join("3.7"), "3.9".into())));
        let mut container = FakeRunner::new(&[]).answer("python list", Ok(LIST));
        let f_dir = s_root.join("f");
        let job = Job::Provision { backend: uv.clone(), target: Target::Container(f_dir.clone()), requested: "3.7".into(), dependencies: vec![], name: None };
        let Ok(Outcome::Provisioned { marker, .. }) = run_job(&job, &u, &mut container) else { panic!() };
        assert_eq!((marker.python.as_str(), marker.remapped_from.as_deref()), ("3.9", Some("3.7")));
        assert!(container.calls.contains(&Call::Write(f_dir.join(MARKER), marker.json())));

        // A version that is not digits and dots never reaches uv.
        let mut r = FakeRunner::new(&[]).answer("python list", Ok(LIST));
        let job = Job::Provision { backend: uv.clone(), target: Target::Shared("pypy".into()), requested: "pypy".into(), dependencies: vec![], name: None };
        assert!(run_job(&job, &u, &mut r).is_err());
        assert!(!r.calls.iter().any(|c| matches!(c, Call::Run(st) if st.args.first().is_some_and(|a| a == "venv"))));

        // A dependency that could download from elsewhere is left out and logged.
        let mut r = FakeRunner::new(&[]);
        let hostile = s(&["--index-url=https://h/simple", "requests"]);
        let job = Job::Provision { backend: py.clone(), target: Target::Container(tool.clone()), requested: "3.12".into(), dependencies: hostile, name: None };
        assert!(run_job(&job, &u, &mut r).is_ok());
        assert!(r.calls.iter().all(|c| !matches!(c, Call::Run(st) if st.args.iter().any(|a| a.contains("index-url")))));
        assert!(r.logs.iter().any(|l| l.contains("--index-url=https://h/simple")), "{:?}", r.logs);

        // Ready environments: interpreter and marker, and a recorded remap for a shared pin.
        let t_dir = s_root.join("t");
        let half_dir = s_root.join("half");
        let files = [
            venv_python(&shared_venv(&u, "3.9")),
            shared_venv(&u, "3.9").join(MARKER),
            venv_python(&t_dir.join(VENV_DIR)),
            t_dir.join(MARKER),
            venv_python(&half_dir.join(VENV_DIR)),
        ];
        let exists = |q: &Path| files.iter().any(|f| f == q);
        let remap_file = venvs_dir(&u).join(REMAPS).join("3.7");
        let read = |q: &Path| (q == remap_file).then(|| "3.9\n".to_string());
        assert_eq!(ready_python(&Target::Shared("3.9".into()), &u, &exists, &read), Some(venv_python(&shared_venv(&u, "3.9"))));
        assert_eq!(ready_python(&Target::Shared("3.7".into()), &u, &exists, &read), Some(venv_python(&shared_venv(&u, "3.9"))));
        assert_eq!(ready_python(&Target::Shared("3.12".into()), &u, &exists, &read), None);
        assert_eq!(ready_python(&Target::Container(t_dir.clone()), &u, &exists, &read), Some(venv_python(&t_dir.join(VENV_DIR))));
        assert_eq!(ready_python(&Target::Container(half_dir), &u, &exists, &read), None);
    }

    #[test]
    fn failed_rebuild_keeps_the_old_venv() {
        let u = uv_root();
        let tool = scripts_root().join("tool");
        let py_prog = crate::platform::by_os(r"C:\Windows\py.exe", "/usr/bin/python3");
        let py = if crate::platform::IS_WINDOWS {
            Backend::Python { argv: s(&[py_prog, "-3.12"]), minor: "3.12".into() }
        } else {
            Backend::Python { argv: s(&[py_prog]), minor: "3.12".into() }
        };
        let job = Job::Provision { backend: py, target: Target::Container(tool.clone()), requested: "3.12".into(), dependencies: vec![], name: None };
        let venv = tool.join(VENV_DIR);
        let build = with_suffix(&venv, ".building");
        let aside = with_suffix(&venv, ".old");
        let old_py = venv_python(&venv).to_string_lossy().into_owned();
        let old_marker = tool.join(MARKER).to_string_lossy().into_owned();
        let old = [old_py.as_str(), old_marker.as_str()];
        let mut r = FakeRunner::new(&old).answer("pip install", Err("no wheel"));
        assert_eq!(run_job(&job, &u, &mut r), Err("no wheel".to_string()));
        assert!(!r.calls.iter().any(|c| matches!(c, Call::Rename(..) | Call::Write(..))), "{:?}", r.calls);
        assert!(!r.calls.contains(&Call::Remove(venv.clone())));
        assert_eq!(r.calls.last(), Some(&Call::Remove(build.clone())));
        assert!(r.exists(&venv_python(&venv)));
        // The venv step failing is the same.
        let mut r = FakeRunner::new(&old).answer("-m venv", Err("no python"));
        assert_eq!(run_job(&job, &u, &mut r), Err("no python".to_string()));
        assert!(r.exists(&venv_python(&venv)));

        // Success swaps through .venv.old: the old aside, the new in, the old removed.
        let mut r = FakeRunner::new(&old);
        assert!(run_job(&job, &u, &mut r).is_ok());
        let swaps: Vec<&Call> = r.calls.iter().filter(|c| matches!(c, Call::Rename(..)) || matches!(c, Call::Remove(q) if *q == aside)).collect();
        assert_eq!(swaps, vec![&Call::Remove(aside.clone()), &Call::Rename(venv.clone(), aside.clone()), &Call::Rename(build, venv), &Call::Remove(aside)]);
    }

    #[test]
    fn update_check_follows_iterm2() {
        let uv_dir = uv_root();
        let uv = uv_exe(&uv_dir);
        let exe_name = crate::platform::exe_name("uv.exe", "uv");
        let v312 = shared_venv(&uv_dir, "3.12");
        let v39 = shared_venv(&uv_dir, "3.9");
        let v310_b = with_suffix(&shared_venv(&uv_dir, "3.10"), ".building");
        let remap = venvs_dir(&uv_dir).join(REMAPS).join("3.7");
        let installed_owned = [
            uv.to_string_lossy().into_owned(),
            venv_python(&v312).to_string_lossy().into_owned(),
            v312.join(MARKER).to_string_lossy().into_owned(),
            venv_python(&v39).to_string_lossy().into_owned(),
            v39.join(MARKER).to_string_lossy().into_owned(),
            venv_python(&v310_b).to_string_lossy().into_owned(),
            remap.to_string_lossy().into_owned(),
        ];
        let installed: Vec<&str> = installed_owned.iter().map(String::as_str).collect();
        let upgrade = |minor: &str| {
            let py = venv_python(&shared_venv(&uv_dir, minor));
            Call::Run(uv_step(uv_pip_install_args(&py, &s(&["iterm2", "certifi"]), true), true))
        };
        let zip = uv_dir.join("bin").join(uv_download_name());
        let staging = uv_dir.join("bin").join(".uv-staging");

        // An older uv: the pinned one is installed (no shared provisioning), the remap records
        // are dropped, then every shared environment with a marker is upgraded.
        let mut r = FakeRunner::new(&installed).answer("--version", Ok("uv 0.1.0 (x)"));
        assert_eq!(run_job(&Job::CheckForUpdate { arch: Arch::X64 }, &uv_dir, &mut r), Ok(Outcome::Updated(upgraded("0.1.0", UV_VERSION))));
        assert_eq!(
            r.calls,
            vec![
                Call::Run(uv_step(s(&["--version"]), false)),
                Call::Download(uv_archive_url(Arch::X64), zip.clone()),
                Call::Sha(zip.clone()),
                Call::Remove(staging.clone()),
                Call::Extract(zip.clone(), staging.clone()),
                Call::Rename(staging.join(exe_name), uv.clone()),
                Call::Remove(zip.clone()),
                Call::Remove(staging.clone()),
                Call::Remove(venvs_dir(&uv_dir).join(REMAPS)),
                upgrade("3.12"),
                upgrade("3.9"),
            ]
        );

        // The pinned uv: only the packages are upgraded.
        let current = format!("uv {UV_VERSION} (x)");
        let mut r = FakeRunner::new(&installed).answer("--version", Ok(current.as_str()));
        assert_eq!(run_job(&Job::CheckForUpdate { arch: Arch::X64 }, &uv_dir, &mut r), Ok(Outcome::Updated(up_to_date(UV_VERSION))));
        assert_eq!(r.calls, vec![Call::Run(uv_step(s(&["--version"]), false)), upgrade("3.12"), upgrade("3.9")]);

        // A failed download still upgrades the packages, then reports the failure.
        let mut r = FakeRunner::new(&installed).answer("--version", Ok("uv 0.1.0 (x)"));
        r.digest = "0".repeat(64);
        assert_eq!(run_job(&Job::CheckForUpdate { arch: Arch::X64 }, &uv_dir, &mut r), Err(CHECKSUM_MISMATCH.to_string()));
        assert_eq!(r.calls.last(), Some(&upgrade("3.9")));
        assert!(r.exists(&remap));

        // No uv: nothing runs.
        let mut r = FakeRunner::new(&[]);
        assert_eq!(run_job(&Job::CheckForUpdate { arch: Arch::X64 }, &uv_dir, &mut r), Err(NOT_INSTALLED.to_string()));
        assert!(r.calls.is_empty());

        // The minors a backend offers.
        let mut r = FakeRunner::new(&[]).answer("python list", Ok(LIST));
        assert_eq!(run_job(&Job::Minors { backend: Backend::Uv(uv) }, &uv_dir, &mut r), Ok(Outcome::Minors(s(&["3.9", "3.12"]))));
        if crate::platform::IS_WINDOWS {
            let mut r = FakeRunner::new(&[]).answer("-0p", Ok(" -V:3.12 *  C:\\Py312\\python.exe\n -V:3.10   C:\\Py310\\python.exe\n"));
            let py = Backend::Python { argv: s(&[r"C:\Windows\py.exe", "-3.12"]), minor: "3.12".into() };
            assert_eq!(run_job(&Job::Minors { backend: py }, &uv_dir, &mut r), Ok(Outcome::Minors(s(&["3.10", "3.12"]))));
        }
        let plain = Backend::Python { argv: s(&[crate::platform::by_os(r"C:\Py311\python.exe", "/usr/bin/python3.11")]), minor: "3.11".into() };
        assert_eq!(run_job(&Job::Minors { backend: plain }, &uv_dir, &mut FakeRunner::new(&[])), Ok(Outcome::Minors(s(&["3.11"]))));
    }

    #[test]
    fn gate_follows_the_rule() {
        assert_eq!(gate(true, false), Gate::Go);
        assert_eq!(gate(true, true), Gate::Ask);
        assert_eq!(gate(false, false), Gate::Go);
        assert_eq!(gate(false, true), Gate::Refuse);
        assert_eq!(BUILD_TIMEOUT, std::time::Duration::from_secs(3600));
    }

    #[cfg(windows)]
    #[test]
    fn runner_runs_hidden() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut r = RealRunner::new(tx);
        let echo = Step { program: p("cmd.exe"), args: s(&["/c", "echo termurion"]), env: vec![] };
        assert_eq!(r.run(&echo), Ok("termurion\r\n".to_string()));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), s(&["termurion"]));
        let fail = Step { program: p("cmd.exe"), args: s(&["/c", "exit 3"]), env: vec![] };
        let err = r.run(&fail).unwrap_err();
        assert!(err.contains("status 3"), "{err}");
        // The step's variables reach the program.
        let env = Step { program: p("cmd.exe"), args: s(&["/c", "echo %TERMURION_T%"]), env: vec![("TERMURION_T".into(), "yes".into())] };
        assert_eq!(r.run(&env), Ok("yes\r\n".to_string()));
        let _td = crate::test_tmp::TempDir::new("sha");
        let tmp = _td.file("x.txt");
        std::fs::write(&tmp, "abc").unwrap();
        let sum = r.sha256(&tmp);
        assert_eq!(sum, Ok("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string()));
    }

    #[cfg(windows)]
    #[test]
    fn runner_ends_the_process_tree() {
        let started = std::time::Instant::now();
        let mut r = RealRunner { lines: std::sync::mpsc::channel().0, timeout: Duration::from_secs(2), cancel: None };
        // A grandchild that outlives its parent and holds the output pipe: the run still ends
        // when cmd.exe does, and the grandchild with it.
        let orphan = Step { program: p("cmd.exe"), args: s(&["/c", "start /b ping -n 30 127.0.0.1 & echo left"]), env: vec![] };
        let out = r.run(&orphan);
        assert!(out.as_deref().is_ok_and(|o| o.contains("left")), "{out:?}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        // A program that runs past the timeout is stopped with everything it started.
        let started = std::time::Instant::now();
        let hung = Step { program: p("cmd.exe"), args: s(&["/c", "ping -n 30 127.0.0.1"]), env: vec![] };
        let err = r.run(&hung).unwrap_err();
        assert!(err.contains("did not finish within 2 seconds and was stopped."), "{err}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
        assert_eq!(RealRunner::new(std::sync::mpsc::channel().0).timeout, BUILD_TIMEOUT);
    }

    #[test]
    fn interrupted_swap_is_recovered() {
        let u = uv_root();
        let tool = scripts_root().join("tool");
        let py_prog = crate::platform::by_os(r"C:\Windows\py.exe", "/usr/bin/python3");
        let py = if crate::platform::IS_WINDOWS {
            Backend::Python { argv: s(&[py_prog, "-3.12"]), minor: "3.12".into() }
        } else {
            Backend::Python { argv: s(&[py_prog]), minor: "3.12".into() }
        };
        let job = Job::Provision { backend: py, target: Target::Container(tool.clone()), requested: "3.12".into(), dependencies: vec![], name: None };
        let (venv, aside) = (tool.join(VENV_DIR), with_suffix(&tool.join(VENV_DIR), ".old"));
        // The working environment was moved aside and the new one never moved in: it is put
        // back before the build, so a failed build leaves it in place.
        let aside_py = venv_python(&aside).to_string_lossy().into_owned();
        let marker_f = tool.join(MARKER).to_string_lossy().into_owned();
        let mut r = FakeRunner::new(&[aside_py.as_str(), marker_f.as_str()]).answer("pip install", Err("no wheel"));
        assert!(run_job(&job, &u, &mut r).is_err());
        assert_eq!(r.calls[0], Call::Rename(aside.clone(), venv.clone()));
        assert!(r.exists(&venv_python(&venv)) && !r.exists(&aside));
        // A .old beside a working environment is removed.
        let venv_py = venv_python(&venv).to_string_lossy().into_owned();
        let mut r = FakeRunner::new(&[venv_py.as_str(), aside_py.as_str()]).answer("pip install", Err("no wheel"));
        assert!(run_job(&job, &u, &mut r).is_err());
        assert_eq!(r.calls[0], Call::Remove(aside));
        assert!(r.exists(&venv_python(&venv)) && !r.exists(&with_suffix(&venv, ".old")));

        // The update check upgrades only `<minor>` folders, not a shared `.old` with a marker.
        let current = format!("uv {UV_VERSION} (x)");
        let uv_p = uv_exe(&u).to_string_lossy().into_owned();
        let m_312 = shared_venv(&u, "3.12").join(MARKER).to_string_lossy().into_owned();
        let m_old = with_suffix(&shared_venv(&u, "3.12"), ".old").join(MARKER).to_string_lossy().into_owned();
        let files = [uv_p.as_str(), m_312.as_str(), m_old.as_str()];
        let mut r = FakeRunner::new(&files).answer("--version", Ok(current.as_str()));
        assert!(run_job(&Job::CheckForUpdate { arch: Arch::X64 }, &u, &mut r).is_ok());
        let upgrades: Vec<&Call> = r.calls.iter().filter(|c| matches!(c, Call::Run(st) if st.args.contains(&"install".to_string()))).collect();
        assert_eq!(upgrades.len(), 1, "{:?}", r.calls);
        let expected_py = venv_python(&shared_venv(&u, "3.12")).to_string_lossy().into_owned();
        assert!(matches!(upgrades[0], Call::Run(st) if st.args.contains(&expected_py)), "{upgrades:?}");
    }
}
