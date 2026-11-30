//! Putting the command line utilities in the utilities folder: one link (or copy) per utility name.

use std::path::{Path, PathBuf};

use crate::utilities::Ensured;

#[cfg(unix)]
use super::unix::utilities as imp;
#[cfg(windows)]
use super::windows::utilities as imp;

pub use imp::{EXE, PATH_SEP, default_folder, std_path};

/// Makes the utilities folder and brings one `<name>` (or `<name>.exe` on Windows) per
/// `util_cli::NAMES` entry up to date with `exe_dir`'s `termurion-utils` binary.
pub fn ensure(exe_dir: &Path) -> Result<Ensured, String> {
    imp::ensure(exe_dir)
}

/// The utilities folder path on this OS for `exe_dir`.
pub fn folder(exe_dir: &Path) -> PathBuf {
    default_folder(exe_dir)
}

/// Whether this OS keeps a utilities folder.
pub const HAS_FOLDER: bool = true;
