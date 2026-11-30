//! The origin secret pipe: `\\.\pipe\termurion-ssh-secrets-<SID>[-admin]` hands each client a
//! fresh secret (`ssh_secret`).

pub use crate::ssh_secret::{Server, fetch, fetch_from};
