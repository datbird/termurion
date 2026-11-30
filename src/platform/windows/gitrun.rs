//! The Windows runner, from `git_run_win` (a Windows-only module).

pub use crate::git_run_win::WinGitRun as SystemGitRun;

/// Git executable name on Windows.
pub const GIT_BINARY: &str = "git.exe";

/// No fallback directories outside PATH on Windows.
pub const TRUSTED_DIRS: &[&str] = &[];

/// Whether `path` is a local absolute Windows path suitable for git operations.
pub fn local_path_ok(path: &str) -> bool {
    crate::prompted::local_path_ok(path)
}
