//! Platform filesystem backend for `imgls`.

#[cfg(unix)]
use super::unix::imgls as imp;
#[cfg(windows)]
use super::windows::imgls as imp;

pub use imp::RealFs;
