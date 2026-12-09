//! Platform console backend for `termurion-utils`.

#[cfg(unix)]
use super::unix::util_console as imp;
#[cfg(windows)]
use super::windows::util_console as imp;

pub use imp::{
    Console, install_restore, is_executable, pathext_default, restore_all, set_child_owns_ctrl_c,
    set_pending_st, vt_stdout_if_tty, write_to_caller,
};

#[cfg(test)]
pub fn test_symlink_dir(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    imp::test_symlink_dir(target, link)
}
