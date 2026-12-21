//! The status bar's machine meters on macOS: processor ticks from `host_processor_info`, memory
//! from `host_statistics64` (iTerm2's formula: anonymous + wired + compressed pages), network from
//! the routing table's 64-bit interface counters (`getifaddrs`' `if_data` counters are 32 bits and
//! wrap at 4 GB), battery from IOKit's power sources. Each call takes microseconds and runs on the
//! meters' own schedule, never per frame.

use crate::statusbar_metrics::{CpuTicks, NetCounters, PowerState, Samplers};
use core_foundation_sys::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation_sys::base::{kCFAllocatorDefault, CFRelease, CFTypeRef};
use core_foundation_sys::dictionary::{CFDictionaryGetValue, CFDictionaryRef};
use core_foundation_sys::number::{kCFNumberIntType, CFBooleanGetValue, CFBooleanRef, CFNumberGetValue, CFNumberRef};
use core_foundation_sys::string::{kCFStringEncodingUTF8, CFStringCreateWithCString, CFStringGetCString, CFStringRef};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::{c_char, c_void, CStr};
use std::sync::OnceLock;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
    fn IOPSCopyPowerSourcesList(blob: CFTypeRef) -> CFArrayRef;
    fn IOPSGetPowerSourceDescription(blob: CFTypeRef, ps: CFTypeRef) -> CFDictionaryRef;
}

/// `RTA_IFP` from `<net/route.h>`: the message carries the interface's link-level address.
const RTA_IFP: i32 = 0x10;
/// `HOST_VM_INFO64_REV1_COUNT`: the `vm_statistics64` fields up to the compressor's total, in
/// 32-bit words (what iTerm2 asks for; newer fields are not needed).
const VM_INFO64_REV1_WORDS: u32 = 38;
// Word offsets in `vm_statistics64`: the struct is 8-aligned, but its 32-bit fields come in
// pairs, so each one sits at the same word either way.
const WIRE_COUNT: usize = 3;
const COMPRESSOR_PAGE_COUNT: usize = 32;
const INTERNAL_PAGE_COUNT: usize = 35;
// Byte offsets in the routing table's `if_msghdr2` message.
const MSG_ADDRS: usize = 4;
const MSG_DATA_IBYTES: usize = std::mem::offset_of!(libc::if_msghdr2, ifm_data) + std::mem::offset_of!(libc::if_data64, ifi_ibytes);
const MSG_DATA_OBYTES: usize = std::mem::offset_of!(libc::if_msghdr2, ifm_data) + std::mem::offset_of!(libc::if_data64, ifi_obytes);
/// `sizeof(struct if_msghdr2)`: the link-level `sockaddr_dl` follows it.
const MSG_HDR2_LEN: usize = std::mem::size_of::<libc::if_msghdr2>();

fn host() -> u32 {
    static HOST: OnceLock<u32> = OnceLock::new();
    // The send right is kept for the life of the process.
    #[allow(deprecated)]
    *HOST.get_or_init(|| unsafe { libc::mach_host_self() })
}

#[allow(deprecated)]
fn task() -> u32 {
    unsafe { libc::mach_task_self() }
}

#[derive(Debug, Default)]
pub struct SystemSamplers;

impl Samplers for SystemSamplers {
    /// Ticks summed over every core: idle against user, system, idle and nice.
    fn cpu(&mut self) -> Option<CpuTicks> {
        let mut count: libc::natural_t = 0;
        let mut info: libc::processor_info_array_t = std::ptr::null_mut();
        let mut words: libc::mach_msg_type_number_t = 0;
        let kr = unsafe { libc::host_processor_info(host(), libc::PROCESSOR_CPU_LOAD_INFO, &mut count, &mut info, &mut words) };
        if kr != 0 || info.is_null() {
            return None;
        }
        // CPU_STATE_USER, SYSTEM, IDLE, NICE.
        let mut idle = 0.0;
        let mut total = 0.0;
        // SAFETY: the kernel returned `words` 32-bit counters at `info`.
        let ticks = unsafe { std::slice::from_raw_parts(info as *const u32, words as usize) };
        for cpu in ticks.chunks_exact(4) {
            idle += f64::from(cpu[2]);
            total += cpu.iter().map(|t| f64::from(*t)).sum::<f64>();
        }
        // The array was allocated in our address space by the call.
        unsafe { libc::vm_deallocate(task(), info as libc::vm_address_t, words as usize * 4) };
        Some(CpuTicks { idle, total })
    }

    /// `(used, total)`: anonymous plus wired plus compressor pages, over physical memory.
    fn memory(&mut self) -> Option<(u64, u64)> {
        let mut words = [0u32; 40];
        let mut count: libc::mach_msg_type_number_t = VM_INFO64_REV1_WORDS;
        let kr = unsafe { libc::host_statistics64(host(), libc::HOST_VM_INFO64, words.as_mut_ptr() as *mut i32, &mut count) };
        if kr != 0 {
            return None;
        }
        let page = u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok().filter(|p| *p > 0)?;
        let pages = u64::from(words[INTERNAL_PAGE_COUNT]) + u64::from(words[WIRE_COUNT]) + u64::from(words[COMPRESSOR_PAGE_COUNT]);
        let mut total: u64 = 0;
        let mut len = std::mem::size_of::<u64>();
        let rc = unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), &mut total as *mut u64 as *mut c_void, &mut len, std::ptr::null_mut(), 0) };
        (rc == 0 && total > 0).then_some((pages * page, total))
    }

    fn network(&mut self, exclude_tunnels: bool) -> Option<NetCounters> {
        thread_local! {
            static BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        BUF.with(|b| {
            let mut b = b.borrow_mut();
            let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
            let mut len: libc::size_t = 0;
            if unsafe { libc::sysctl(mib.as_mut_ptr(), 6, std::ptr::null_mut(), &mut len, std::ptr::null_mut(), 0) } < 0 {
                return None;
            }
            // The table can grow between the two calls: leave room.
            b.resize(len + len / 8 + 256, 0);
            let mut len = b.len();
            if unsafe { libc::sysctl(mib.as_mut_ptr(), 6, b.as_mut_ptr() as *mut c_void, &mut len, std::ptr::null_mut(), 0) } < 0 {
                return None;
            }
            Some(sum_iflist2(&b[..len], exclude_tunnels))
        })
    }

    fn power(&mut self) -> Option<PowerState> {
        with_battery(|d| {
            let percentage = number(d, "Current Capacity").unwrap_or(100);
            let charging = flag(d, "Is Charging");
            let minutes = number(d, if charging { "Time to Full Charge" } else { "Time to Empty" }).unwrap_or(-1);
            PowerState { percentage: Some(percentage), charging, time: if minutes >= 0 { f64::from(minutes) * 60.0 } else { -1.0 } }
        })
    }

    /// True on a machine with no battery.
    fn on_ac(&mut self) -> bool {
        with_battery(|d| text_is(d, "Power Source State", "AC Power")).unwrap_or(true)
    }
}

/// This computer has a battery (read once per process).
pub fn has_battery() -> bool {
    static HAS: OnceLock<bool> = OnceLock::new();
    *HAS.get_or_init(|| with_battery(|_| ()).is_some())
}

fn u16_at(b: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_ne_bytes(b.get(at..at + 2)?.try_into().ok()?)))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// Sums the byte counters of the `RTM_IFINFO2` messages in a `NET_RT_IFLIST2` dump, leaving out
/// loopback (`lo*`) and with `exclude_tunnels` the `utun*` devices (`NETS:98-172`). The interface
/// set is each kept interface's name and hardware address, so one coming or going is seen.
fn sum_iflist2(buf: &[u8], exclude_tunnels: bool) -> NetCounters {
    let mut out = NetCounters { down: 0.0, up: 0.0, interfaces: BTreeSet::new() };
    let mut at = 0;
    while let Some(msglen) = u16_at(buf, at).filter(|n| *n >= 4) {
        let Some(msg) = buf.get(at..at + msglen) else { break };
        at += msglen;
        // ifm_type is the fourth byte.
        if i32::from(msg[3]) != libc::RTM_IFINFO2 || msg.len() < MSG_HDR2_LEN {
            continue;
        }
        let addrs = i32::from_ne_bytes(msg[MSG_ADDRS..MSG_ADDRS + 4].try_into().unwrap());
        if addrs & RTA_IFP != 0 {
            // sockaddr_dl: len, family, index (2), type, nlen, alen, slen, then name and address.
            let sa = &msg[MSG_HDR2_LEN..];
            if sa.len() >= 8 && i32::from(sa[1]) == libc::AF_LINK {
                let (nlen, alen) = (usize::from(sa[5]), usize::from(sa[6]));
                let Some(key) = sa.get(8..8 + nlen + alen) else { continue };
                let name = &key[..nlen];
                if name.starts_with(b"lo") || (exclude_tunnels && name.starts_with(b"utun")) {
                    continue;
                }
                out.interfaces.insert(key.to_vec());
            }
        }
        out.down += u64_at(msg, MSG_DATA_IBYTES).unwrap_or(0) as f64;
        out.up += u64_at(msg, MSG_DATA_OBYTES).unwrap_or(0) as f64;
    }
    out
}

/// The dictionary keys, made once; CFStrings are immutable, so sharing them is safe.
struct Key(CFStringRef);
unsafe impl Send for Key {}
unsafe impl Sync for Key {}

fn key(name: &'static str) -> CFStringRef {
    use std::collections::HashMap;
    use std::sync::Mutex;
    static KEYS: OnceLock<Mutex<HashMap<&'static str, Key>>> = OnceLock::new();
    let mut keys = KEYS.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(|e| e.into_inner());
    keys.entry(name)
        .or_insert_with(|| {
            let c = std::ffi::CString::new(name).expect("key has no NUL");
            Key(unsafe { CFStringCreateWithCString(kCFAllocatorDefault, c.as_ptr(), kCFStringEncodingUTF8) })
        })
        .0
}

fn number(d: CFDictionaryRef, name: &'static str) -> Option<i32> {
    let n = unsafe { CFDictionaryGetValue(d, key(name) as *const c_void) } as CFNumberRef;
    if n.is_null() {
        return None;
    }
    let mut v: i32 = 0;
    (unsafe { CFNumberGetValue(n, kCFNumberIntType, &mut v as *mut i32 as *mut c_void) }).then_some(v)
}

fn flag(d: CFDictionaryRef, name: &'static str) -> bool {
    let b = unsafe { CFDictionaryGetValue(d, key(name) as *const c_void) } as CFBooleanRef;
    !b.is_null() && unsafe { CFBooleanGetValue(b) }
}

fn text_is(d: CFDictionaryRef, name: &'static str, want: &str) -> bool {
    let s = unsafe { CFDictionaryGetValue(d, key(name) as *const c_void) } as CFStringRef;
    if s.is_null() {
        return false;
    }
    let mut buf = [0 as c_char; 64];
    if unsafe { CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as _, kCFStringEncodingUTF8) } == 0 {
        return false;
    }
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_bytes() == want.as_bytes()
}

/// Runs `f` on the first internal battery's or UPS's description, if there is one.
fn with_battery<T>(f: impl FnOnce(CFDictionaryRef) -> T) -> Option<T> {
    let info = unsafe { IOPSCopyPowerSourcesInfo() };
    if info.is_null() {
        return None;
    }
    let list = unsafe { IOPSCopyPowerSourcesList(info) };
    let mut result = None;
    if !list.is_null() {
        for i in 0..unsafe { CFArrayGetCount(list) } {
            let ps = unsafe { CFArrayGetValueAtIndex(list, i) };
            // Not owned: valid while `info` lives.
            let d = unsafe { IOPSGetPowerSourceDescription(info, ps) };
            if !d.is_null() && (text_is(d, "Type", "InternalBattery") || text_is(d, "Type", "UPS")) {
                result = Some(f(d));
                break;
            }
        }
        unsafe { CFRelease(list as CFTypeRef) };
    }
    unsafe { CFRelease(info) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(name: &[u8], ibytes: u64, obytes: u64) -> Vec<u8> {
        let mut m = vec![0u8; MSG_HDR2_LEN + 8 + name.len() + 6];
        let len = m.len() as u16;
        m[0..2].copy_from_slice(&len.to_ne_bytes());
        m[3] = libc::RTM_IFINFO2 as u8;
        m[MSG_ADDRS..MSG_ADDRS + 4].copy_from_slice(&RTA_IFP.to_ne_bytes());
        m[MSG_DATA_IBYTES..MSG_DATA_IBYTES + 8].copy_from_slice(&ibytes.to_ne_bytes());
        m[MSG_DATA_OBYTES..MSG_DATA_OBYTES + 8].copy_from_slice(&obytes.to_ne_bytes());
        let sa = MSG_HDR2_LEN;
        m[sa + 1] = libc::AF_LINK as u8;
        m[sa + 5] = name.len() as u8;
        m[sa + 6] = 6;
        m[sa + 8..sa + 8 + name.len()].copy_from_slice(name);
        m
    }

    /// The fixture is built from the same constants, so the sizes are pinned to the C layout here.
    #[test]
    fn iflist2_offsets_match_the_c_layout() {
        assert_eq!((MSG_DATA_IBYTES, MSG_DATA_OBYTES, MSG_HDR2_LEN), (96, 104, 160));
    }

    #[test]
    fn iflist2_sums_counters_and_skips_lo_and_utun() {
        let mut buf = message(b"lo0", 900, 900);
        buf.extend(message(b"en0", 1 << 33, 500));
        buf.extend(message(b"utun3", 70, 30));
        let all = sum_iflist2(&buf, false);
        assert_eq!(all.down, (1u64 << 33) as f64 + 70.0);
        assert_eq!(all.interfaces.len(), 2);
        let kept = sum_iflist2(&buf, true);
        assert_eq!((kept.down, kept.up), ((1u64 << 33) as f64, 500.0));
        assert_eq!(kept.interfaces.len(), 1);
    }

    #[test]
    fn macos_samplers_return_values() {
        let mut s = SystemSamplers;
        let cpu = s.cpu().expect("host_processor_info");
        assert!(cpu.total > cpu.idle);
        let (used, total) = s.memory().expect("host_statistics64");
        assert!(total > 0 && used > 0 && used <= total);
        assert!(s.network(true).is_some_and(|n| !n.interfaces.is_empty()));
        let _ = s.power();
        let _ = s.on_ac();
        let _ = has_battery();
    }
}
