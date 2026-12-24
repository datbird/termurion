//! Who owns a TCP connection or a listening port: Windows reads the machine's TCP table; Unix asks
//! the kernel for this user's sockets.

#[cfg(unix)]
use super::unix::tcp_owner as imp;
#[cfg(windows)]
use super::windows::tcp_owner as imp;

pub use imp::{check, listen_rows, process_name, tcp_rows};
