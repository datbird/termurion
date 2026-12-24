//! Windows: the registered clients under `Software\Clients\StartMenuInternet`, this user's and the
//! machine's.

use windows_sys::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ};

use crate::browser_list::{Browser, Launch};
use crate::platform::Unsupported;

/// The native list and the one 32-bit programs register in.
const CLIENTS: [&str; 2] = [r"Software\Clients\StartMenuInternet", r"Software\WOW6432Node\Clients\StartMenuInternet"];
const MAX_CLIENTS: u32 = 200;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The default value of `key` under `root`; an expandable string comes expanded.
fn default_value(root: HKEY, key: &str) -> Option<String> {
    let key = wide(key);
    let mut buf = [0u16; 2048];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    // SAFETY: the buffer and its size in bytes; the string it returns is null terminated.
    let r = unsafe { RegGetValueW(root, key.as_ptr(), std::ptr::null(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut bytes) };
    if r != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// The names of the registered clients under `root`'s `path`.
fn clients(root: HKEY, path: &str) -> Vec<String> {
    let path = wide(path);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a key opened here, enumerated into a buffer of the stated length, and closed here.
    unsafe {
        if RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut key) != 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for i in 0..MAX_CLIENTS {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut len, std::ptr::null(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) != 0 {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..len as usize]));
        }
        RegCloseKey(key);
        out
    }
}

pub fn installed() -> Result<Vec<Browser>, Unsupported> {
    let mut out = Vec::new();
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        for list in CLIENTS {
            for client in clients(root, list) {
                let key = format!(r"{list}\{client}");
                let Some(argv) = default_value(root, &format!(r"{key}\shell\open\command")).and_then(|c| crate::browser_list::windows_command(&c)) else { continue };
                let name = default_value(root, &key).filter(|n| !n.trim().is_empty()).unwrap_or(client);
                out.push(Browser { name, launch: Launch::Command(argv) });
            }
        }
    }
    Ok(out)
}

/// Starts the registered program itself, each argument quoted by the standard library: no shell,
/// and the link can add no argument.
pub fn open_with(b: &Browser, url: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    let Launch::Command(argv) = &b.launch else { return Err("not a command".to_string()) };
    let argv = crate::browser_list::fill(argv, url);
    let Some((program, args)) = argv.split_first() else { return Err("no command".to_string()) };
    let spawn = |flags: u32| Command::new(program).args(args).creation_flags(flags).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP;
    // A job that forbids breakaway refuses the flag.
    spawn(base | CREATE_BREAKAWAY_FROM_JOB).or_else(|_| spawn(base)).map(drop).map_err(|e| format!("{program}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_with_reads_the_32_bit_clients_too() {
        assert!(CLIENTS.contains(&r"Software\WOW6432Node\Clients\StartMenuInternet"));
        assert!(CLIENTS.contains(&r"Software\Clients\StartMenuInternet"));
    }

    /// Every Windows has Edge registered.
    #[test]
    fn open_with_finds_the_registered_browsers() {
        let got = installed().unwrap();
        assert!(got.iter().any(|b| matches!(&b.launch, Launch::Command(a) if a[0].to_ascii_lowercase().ends_with(r"\msedge.exe"))), "{got:?}");
    }
}
