//! Linux: Termurion as the default handler of ssh, telnet and ftp links. `xdg-mime` sets the
//! default and says what it is; the link entry (`Exec=<exe> --url %u`) goes in the user's own data
//! folder, so a package's or an AppImage's entry in a system folder is never touched.

use std::path::PathBuf;
use std::process::Command;

use crate::url_schemes::{Entries, RunError, Runner, SchemeRegistry, XdgRegistry};

pub struct ProcessRunner;

impl Runner for ProcessRunner {
    fn run(&self, argv: &[String]) -> Result<String, RunError> {
        let Some((program, args)) = argv.split_first() else { return Err(RunError::Failed("no command".into())) };
        let out = match Command::new(program).args(args).output() {
            Ok(o) => o,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(RunError::Missing),
            Err(e) => return Err(RunError::Failed(e.to_string())),
        };
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(RunError::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string()))
        }
    }
}

/// Desktop entries under the XDG data folders' `applications` folders.
pub struct DataFolders {
    user: PathBuf,
    system: Vec<PathBuf>,
}

/// A bare file name, never a path: the name comes from `xdg-mime` output.
fn plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0']) && name != "." && name != ".."
}

impl Entries for DataFolders {
    fn read(&self, name: &str) -> Option<String> {
        if !plain_name(name) {
            return None;
        }
        std::iter::once(&self.user).chain(&self.system).find_map(|d| std::fs::read_to_string(d.join("applications").join(name)).ok())
    }

    fn write(&self, name: &str, text: &str) -> Result<(), String> {
        if !plain_name(name) {
            return Err("not a desktop entry name".into());
        }
        super::app_entry::write_whole(&self.user.join("applications").join(name), text.as_bytes()).map_err(|e| format!("Could not write the desktop entry: {e}"))
    }
}

pub fn registry() -> Box<dyn SchemeRegistry> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let folders = super::app_entry::data_folders(var("HOME"), var("XDG_DATA_HOME"), var("XDG_DATA_DIRS")).map(|(user, system)| DataFolders { user, system });
    // Without a data folder nothing can be written, so register fails with its own text.
    let folders = folders.unwrap_or(DataFolders { user: PathBuf::new(), system: Vec::new() });
    Box::new(XdgRegistry::new(Box::new(ProcessRunner), Box::new(folders)))
}
