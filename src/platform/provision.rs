//! Running the programs that provision Python environments for scripts: the runner, the job that ends
//! everything a program started, the system directory, and the background worker on Windows and Unix.

#[cfg(unix)]
use super::unix::provision as imp;
#[cfg(windows)]
use super::windows::provision as imp;

pub use imp::{system_directory, Provisioner, RealRunner};
pub(crate) use imp::KillJob;
