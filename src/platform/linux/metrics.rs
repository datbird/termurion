//! The status bar's machine meters on Linux: processor from `/proc/stat`, memory from
//! `/proc/meminfo`, network from `/proc/net/dev`, battery from `/sys/class/power_supply`. Every
//! read goes through `localfs`. Each is a few hundred bytes read into one reused buffer, made on
//! the meters' own schedule (`statusbar_metrics::Meters`), never per frame.

use crate::localfs::{self, LocalPath};
use crate::statusbar_metrics::{CpuTicks, NetCounters, PowerState, Samplers};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// First `cpu` line of `/proc/stat`: idle is idle plus iowait, the total the first eight columns
/// (guest time is already inside user time).
pub fn parse_proc_stat(text: &str) -> Option<CpuTicks> {
    let line = text.lines().find(|l| l.starts_with("cpu "))?;
    let mut cols = [0u64; 8];
    let mut n = 0;
    for (slot, word) in cols.iter_mut().zip(line.split_ascii_whitespace().skip(1)) {
        *slot = word.parse().ok()?;
        n += 1;
    }
    if n < 4 {
        return None;
    }
    let total: u64 = cols.iter().sum();
    Some(CpuTicks { idle: (cols[3] + cols[4]) as f64, total: total as f64 })
}

/// `(used, total)` in bytes: used is total minus available.
pub fn parse_meminfo(text: &str) -> Option<(u64, u64)> {
    let (mut total, mut avail) = (None, None);
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else { continue };
        let slot = match key {
            "MemTotal" => &mut total,
            "MemAvailable" => &mut avail,
            _ => continue,
        };
        *slot = rest.split_ascii_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024);
        if total.is_some() && avail.is_some() {
            break;
        }
    }
    let total = total?;
    Some((total.saturating_sub(avail?), total))
}

/// An interface Network Throughput leaves out: loopback, and with `exclude_tunnels` the tunnel
/// devices (iTerm2's `utun` rule).
fn skipped(name: &str, exclude_tunnels: bool) -> bool {
    name == "lo" || (exclude_tunnels && (name.starts_with("tun") || name.starts_with("wg")))
}

/// Bytes received and sent over the kept interfaces, and their names (an interface coming or
/// going shows in the set).
pub fn parse_net_dev(text: &str, exclude_tunnels: bool) -> Option<NetCounters> {
    let mut out = NetCounters { down: 0.0, up: 0.0, interfaces: BTreeSet::new() };
    let mut any = false;
    for line in text.lines().skip(2) {
        let Some((name, rest)) = line.split_once(':') else { continue };
        let name = name.trim();
        let mut cols = rest.split_ascii_whitespace();
        let rx = cols.next().and_then(|w| w.parse::<u64>().ok());
        let tx = cols.nth(7).and_then(|w| w.parse::<u64>().ok());
        let (Some(rx), Some(tx)) = (rx, tx) else { continue };
        any = true;
        if skipped(name, exclude_tunnels) {
            continue;
        }
        out.down += rx as f64;
        out.up += tx as f64;
        out.interfaces.insert(name.as_bytes().to_vec());
    }
    any.then_some(out)
}

/// One `/sys/class/power_supply/*` folder's readings. `now`, `full` and `rate` are in one unit
/// (energy or charge, whichever the supply gives), so the ratios need no voltage.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Supply {
    pub kind: String,
    pub status: String,
    pub capacity: Option<i32>,
    pub online: Option<bool>,
    pub now: Option<u64>,
    pub full: Option<u64>,
    pub rate: Option<u64>,
}

impl Supply {
    fn is_battery(&self) -> bool {
        self.kind == "Battery" || self.kind == "UPS"
    }
}

/// The first battery's state: the percentage (100 when the supply gives none), charging, and the
/// seconds to full (charging) or to empty, -1 when unknown.
pub fn parse_power_supply(entries: &[Supply]) -> Option<PowerState> {
    let b = entries.iter().find(|s| s.is_battery())?;
    let charging = b.status == "Charging";
    let rate = b.rate.filter(|r| *r > 0);
    let time = match (rate, b.now, b.full) {
        (Some(r), Some(now), Some(full)) if charging => full.saturating_sub(now) as f64 * 3600.0 / r as f64,
        (Some(r), Some(now), _) if b.status == "Discharging" => now as f64 * 3600.0 / r as f64,
        _ => -1.0,
    };
    Some(PowerState { percentage: Some(b.capacity.unwrap_or(100).clamp(0, 100)), charging, time })
}

/// Whether the machine is on outside power: a mains supply that is online; with no mains
/// supply listed, a battery that is not discharging; with neither, a desktop, so yes.
pub fn parse_on_ac(entries: &[Supply]) -> bool {
    let mut mains = false;
    for s in entries.iter().filter(|s| s.kind == "Mains") {
        mains = true;
        if s.online == Some(true) {
            return true;
        }
    }
    if mains {
        return false;
    }
    entries.iter().find(|s| s.is_battery()).is_none_or(|b| b.status != "Discharging")
}

thread_local! {
    static BUF: RefCell<String> = const { RefCell::new(String::new()) };
}

/// Reads `path` into `buf`; a failure says so once through `logged` and answers false.
fn read_into(path: Option<&LocalPath>, buf: &mut String, logged: &AtomicBool, what: &'static str) -> bool {
    buf.clear();
    let ok = path.is_some_and(|p| localfs::open(p).and_then(|mut f| f.read_to_string(buf)).is_ok());
    if !ok && !logged.swap(true, Ordering::Relaxed) {
        crate::dlog!("Machine meter source {} could not be read", what);
    }
    ok
}

/// The three `/proc` files, judged once.
fn proc_paths() -> &'static [Option<LocalPath>; 3] {
    static P: OnceLock<[Option<LocalPath>; 3]> = OnceLock::new();
    P.get_or_init(|| [localfs::judge("/proc/stat"), localfs::judge("/proc/meminfo"), localfs::judge("/proc/net/dev")])
}

fn with_proc<T>(i: usize, what: &'static str, parse: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    static LOGGED: [AtomicBool; 3] = [AtomicBool::new(false), AtomicBool::new(false), AtomicBool::new(false)];
    BUF.with(|b| {
        let mut b = b.borrow_mut();
        if !read_into(proc_paths()[i].as_ref(), &mut b, &LOGGED[i], what) {
            return None;
        }
        parse(&b)
    })
}

thread_local! {
    static ATTR: RefCell<String> = const { RefCell::new(String::new()) };
}

/// One sysfs attribute, trimmed, handed to `f` from a reused buffer (no allocation per read).
fn attr<T>(dir: &LocalPath, name: &str, f: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    let p = dir.child(name)?;
    ATTR.with(|b| {
        let mut b = b.borrow_mut();
        b.clear();
        localfs::open(&p).and_then(|mut file| file.read_to_string(&mut b)).ok()?;
        f(b.trim())
    })
}

fn number(dir: &LocalPath, names: &[&str]) -> Option<u64> {
    names.iter().find_map(|n| attr(dir, n, |t| t.parse::<u64>().ok()))
}

/// A system power supply's folder and type. The list is made once (supplies come and go only
/// with hardware), so the one-second AC check reads two small files, not the whole folder.
struct Found {
    dir: LocalPath,
    kind: String,
}

/// Every system power supply (a peripheral's battery has scope `Device` and is left out).
fn found() -> &'static [Found] {
    static F: OnceLock<Vec<Found>> = OnceLock::new();
    F.get_or_init(|| {
        let Some(root) = localfs::judge("/sys/class/power_supply") else { return Vec::new() };
        let Ok(names) = localfs::list_dir(&root, 32) else { return Vec::new() };
        names
            .into_iter()
            .filter_map(|(name, _)| {
                let dir = root.child(&name)?;
                if attr(&dir, "scope", |t| Some(t == "Device")) == Some(true) {
                    return None;
                }
                let kind = attr(&dir, "type", |t| Some(t.to_string()))?;
                Some(Found { dir, kind })
            })
            .collect()
    })
}

impl Found {
    fn is_battery(&self) -> bool {
        self.kind == "Battery" || self.kind == "UPS"
    }

    fn status(&self) -> String {
        attr(&self.dir, "status", |t| Some(t.to_string())).unwrap_or_default()
    }

    /// Every reading of a battery.
    fn full(&self) -> Supply {
        let d = &self.dir;
        Supply {
            kind: self.kind.clone(),
            status: self.status(),
            capacity: attr(d, "capacity", |t| t.parse().ok()),
            online: None,
            now: number(d, &["energy_now", "charge_now"]),
            full: number(d, &["energy_full", "charge_full"]),
            rate: number(d, &["power_now", "current_now"]),
        }
    }
}

/// This computer has a battery.
pub fn has_battery() -> bool {
    found().iter().any(Found::is_battery)
}

#[derive(Debug, Default)]
pub struct SystemSamplers;

impl Samplers for SystemSamplers {
    fn cpu(&mut self) -> Option<CpuTicks> {
        with_proc(0, "/proc/stat", parse_proc_stat)
    }

    fn memory(&mut self) -> Option<(u64, u64)> {
        with_proc(1, "/proc/meminfo", parse_meminfo)
    }

    fn network(&mut self, exclude_tunnels: bool) -> Option<NetCounters> {
        with_proc(2, "/proc/net/dev", |t| parse_net_dev(t, exclude_tunnels))
    }

    fn power(&mut self) -> Option<PowerState> {
        let b = found().iter().find(|f| f.is_battery())?;
        parse_power_supply(&[b.full()])
    }

    fn on_ac(&mut self) -> bool {
        // Only what the answer needs: each mains supply's online flag and the first battery's status.
        let mut entries = Vec::with_capacity(found().len());
        let mut battery = false;
        for f in found() {
            if f.kind == "Mains" {
                entries.push(Supply { kind: f.kind.clone(), online: attr(&f.dir, "online", |t| Some(t == "1")), ..Supply::default() });
            } else if f.is_battery() && !battery {
                battery = true;
                entries.push(Supply { kind: f.kind.clone(), status: f.status(), ..Supply::default() });
            }
        }
        parse_on_ac(&entries)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proc_stat_parses_total_ticks() {
        let t = "cpu  100 20 30 400 50 6 7 8 9 10\ncpu0 1 2 3 4 5 6 7 8 9 10\nintr 1\n";
        let c = parse_proc_stat(t).unwrap();
        assert_eq!(c.idle, 450.0);
        assert_eq!(c.total, 621.0);
        assert!(parse_proc_stat("cpu0 1 2 3 4\n").is_none());
        assert!(parse_proc_stat("cpu  1 2\n").is_none());
        assert!(parse_proc_stat("cpu  a b c d\n").is_none());
    }

    #[test]
    fn meminfo_parses_total_and_available() {
        let t = "MemTotal:       16000 kB\nMemFree:         100 kB\nMemAvailable:    6000 kB\n";
        assert_eq!(parse_meminfo(t), Some((10000 * 1024, 16000 * 1024)));
        assert_eq!(parse_meminfo("MemTotal: 5 kB\n"), None);
        let odd = "garbage line\nMemTotal: 8 kB\nMemAvailable: 2 kB\n";
        assert_eq!(parse_meminfo(odd), Some((6 * 1024, 8 * 1024)));
    }

    const NET: &str = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo: 9000 1 0 0 0 0 0 0 9000 1 0 0 0 0 0 0\n  eth0: 1000 1 0 0 0 0 0 0 500 1 0 0 0 0 0 0\n  tun0: 70 1 0 0 0 0 0 0 30 1 0 0 0 0 0 0\n   wg0: 5 1 0 0 0 0 0 0 3 1 0 0 0 0 0 0\n";

    #[test]
    fn net_dev_excludes_tun_and_wg_when_asked() {
        let all = parse_net_dev(NET, false).unwrap();
        assert_eq!((all.down, all.up), (1075.0, 533.0));
        assert_eq!(all.interfaces.len(), 3);
        let kept = parse_net_dev(NET, true).unwrap();
        assert_eq!((kept.down, kept.up), (1000.0, 500.0));
        assert_eq!(kept.interfaces.iter().collect::<Vec<_>>(), vec![&b"eth0".to_vec()]);
        assert!(parse_net_dev("", false).is_none());
    }

    fn battery(status: &str) -> Supply {
        Supply { kind: "Battery".into(), status: status.into(), capacity: Some(87), now: Some(40000), full: Some(50000), rate: Some(10000), ..Supply::default() }
    }

    #[test]
    fn power_supply_reads_battery_percent_and_ac() {
        let mains = |on| Supply { kind: "Mains".into(), online: Some(on), ..Supply::default() };
        let s = parse_power_supply(&[mains(false), battery("Discharging")]).unwrap();
        assert_eq!((s.percentage, s.charging, s.time), (Some(87), false, 14400.0));
        let s = parse_power_supply(&[mains(true), battery("Charging")]).unwrap();
        assert_eq!((s.charging, s.time), (true, 3600.0));
        assert_eq!(parse_power_supply(&[battery("Full")]).unwrap().time, -1.0);
        assert!(parse_power_supply(&[mains(true)]).is_none());
        assert!(parse_on_ac(&[mains(true), battery("Discharging")]));
        assert!(!parse_on_ac(&[mains(false), battery("Discharging")]));
        assert!(!parse_on_ac(&[battery("Discharging")]));
        assert!(parse_on_ac(&[battery("Full")]));
        assert!(parse_on_ac(&[]));
    }

    #[test]
    fn meters_report_missing_proc_files() {
        let logged = AtomicBool::new(false);
        let mut buf = String::from("stale");
        let gone = localfs::judge("/proc/termurion-no-such-file");
        assert!(!read_into(gone.as_ref(), &mut buf, &logged, "/proc/none"));
        assert!(buf.is_empty());
        assert!(logged.load(Ordering::Relaxed));
        assert!(!read_into(None, &mut buf, &logged, "/proc/none"));
    }

    #[test]
    fn samplers_read_this_machine() {
        let mut s = SystemSamplers;
        let cpu = s.cpu().expect("/proc/stat");
        assert!(cpu.total > cpu.idle);
        let (used, total) = s.memory().expect("/proc/meminfo");
        assert!(total > 0 && used <= total);
        assert!(s.network(true).is_some());
        let _ = s.power();
        let _ = s.on_ac();
        let _ = has_battery();
    }
}
