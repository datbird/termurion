//! Runs git for the status bar and the git menu: hidden, in a job or process group that ends its
//! process tree at the deadline.

#[cfg(unix)]
use super::unix::gitrun as imp;
#[cfg(windows)]
use super::windows::gitrun as imp;

pub use imp::SystemGitRun;

pub(crate) const GIT_BINARY: &str = imp::GIT_BINARY;
pub(crate) const TRUSTED_DIRS: &[&str] = imp::TRUSTED_DIRS;

pub(crate) fn local_path_ok(path: &str) -> bool {
    imp::local_path_ok(path)
}
