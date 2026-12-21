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

/// The folders, or none when neither HOME nor XDG_DATA_HOME is usable: then a write fails with text
/// instead of landing in a relative path.
pub struct Folders(pub Option<DataFolders>);

const NO_FOLDER: &str = "Termurion could not find your data folder (HOME or XDG_DATA_HOME is not set).";

impl Entries for Folders {
    fn read(&self, name: &str) -> Option<String> {
        self.0.as_ref()?.read(name)
    }
    fn write(&self, name: &str, text: &str) -> Result<(), String> {
        self.0.as_ref().ok_or_else(|| NO_FOLDER.to_string())?.write(name, text)
    }
}

pub fn registry() -> Box<dyn SchemeRegistry> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let folders = super::app_entry::data_folders(var("HOME"), var("XDG_DATA_HOME"), var("XDG_DATA_DIRS")).map(|(user, system)| DataFolders { user, system });
    Box::new(XdgRegistry::new(Box::new(ProcessRunner), Box::new(Folders(folders))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_data_folder_writes_nothing_and_says_why() {
        let none = Folders(None);
        assert_eq!(none.write(crate::url_schemes::URL_DESKTOP, "x").unwrap_err(), NO_FOLDER);
        assert!(none.read(crate::url_schemes::URL_DESKTOP).is_none());
        assert!(!std::path::Path::new("applications").join(crate::url_schemes::URL_DESKTOP).exists());
    }
}
