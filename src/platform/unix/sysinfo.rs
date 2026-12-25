//! The machine's facts. The processor model is not read yet; the OS is named by `OS_NAME`.

use super::super::sysinfo::Machine;

pub fn machine() -> Machine {
    Machine { cpu: String::new(), product: super::super::OS_NAME.to_string(), build: String::new() }
}

#[cfg(target_os = "macos")]
pub fn machine_identity() -> Option<String> {
    let out = std::process::Command::new("sysctl").args(["-n", "kern.bootsessionuuid"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!uid.is_empty()).then_some(uid)
}

#[cfg(not(target_os = "macos"))]
pub fn machine_identity() -> Option<String> {
    let read_local = |p: &str| {
        crate::localfs::judge_io(std::path::Path::new(p))
            .and_then(|lp| crate::localfs::read(&lp))
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let mid = read_local("/etc/machine-id").or_else(|| read_local("/var/lib/dbus/machine-id"))?;
    let boot = read_local("/proc/sys/kernel/random/boot_id");
    Some(match boot {
        Some(b) => format!("{mid}:{b}"),
        None => mid,
    })
}

#[cfg(target_os = "macos")]
pub fn hardware_identity() -> Option<String> {
    let mut id = [0u8; 16];
    let wait = libc::timespec { tv_sec: 1, tv_nsec: 0 };
    // SAFETY: a UUID is 16 bytes, and the wait bounds the call.
    if unsafe { libc::gethostuuid(id.as_mut_ptr(), &wait) } != 0 {
        return None;
    }
    Some(uuid::Uuid::from_bytes(id).hyphenated().to_string().to_uppercase())
}

#[cfg(not(target_os = "macos"))]
pub fn hardware_identity() -> Option<String> {
    // `machine_identity` is the machine id and the boot id; only the first is the hardware's.
    machine_identity().map(|id| id.split(':').next().unwrap_or(&id).to_string())
}
