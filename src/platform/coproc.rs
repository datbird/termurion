//! A coprocess: a command run beside a session, fed its output. Windows runs it hidden in a
//! Job Object (`coproc_win`, a Windows-only module); Unix runs `sh -c` in its own process group (`unix::coproc`).

#[cfg(unix)]
pub use super::unix::coproc::Coprocess;
#[cfg(windows)]
pub use crate::coproc_win::Coprocess;
