//! Who owns a TCP connection or a listening port on Unix.

use std::net::SocketAddr;

use crate::api_peer::Row;
use crate::platform::Unsupported;

/// Checks that the peer of a loopback TCP connection (`peer` -> `local`) belongs to the current
/// effective user and returns the owning PID.
pub fn check(peer: SocketAddr, local: SocketAddr) -> Result<u32, String> {
    imp::check(peer, local)
}

/// No connection table on Unix yet.
pub fn tcp_rows() -> Result<Vec<Row>, String> {
    Err(Unsupported { feature: "Finding the process on a connection", plural: false }.to_string())
}

/// The listening-port table is a Windows call; Unix reports that it is not available.
pub fn listen_rows() -> Result<Vec<Row>, String> {
    Err(Unsupported { feature: "Finding the process on a port", plural: false }.to_string())
}

/// The name of a process by id: the one Unix answer, `platform::proc::process_name`.
pub fn process_name(pid: u32) -> Option<String> {
    crate::platform::proc::process_name(pid)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::{CStr, CString};
    use std::io::Read;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use crate::api_peer::{other_user, NO_OWNER};

    const MAX_PROC_NET_BYTES: u64 = 16 * 1024 * 1024;
    const MAX_PROC_ENTRIES: usize = 1_000_000;

    fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    pub fn check(peer: SocketAddr, local: SocketAddr) -> Result<u32, String> {
        let path = match (peer, local) {
            (SocketAddr::V4(_), SocketAddr::V4(_)) => "/proc/net/tcp",
            (SocketAddr::V6(_), SocketAddr::V6(_)) => "/proc/net/tcp6",
            _ => return Err(NO_OWNER.to_string()),
        };
        let judged = crate::localfs::judge(path).ok_or_else(|| format!("cannot read {path}"))?;
        let file = crate::localfs::open(&judged).map_err(|e| format!("cannot read {path}: {e}"))?;
        let mut bytes = Vec::new();
        file.take(MAX_PROC_NET_BYTES).read_to_end(&mut bytes).map_err(|e| format!("cannot read {path}: {e}"))?;
        let text = String::from_utf8_lossy(&bytes);
        let Some((uid, inode)) = find_socket_owner(&text, peer, local) else {
            return Err(NO_OWNER.to_string());
        };
        let me = euid();
        if uid != me {
            return Err(other_user(&uid.to_string(), &me.to_string()));
        }
        find_pid_for_inode(inode, me).ok_or_else(|| NO_OWNER.to_string())
    }

    fn parse_addr(token: &str, v6: bool) -> Option<SocketAddr> {
        let (ip_hex, port_hex) = token.split_once(':')?;
        let port = u16::from_str_radix(port_hex, 16).ok()?;
        if !v6 {
            if ip_hex.len() != 8 {
                return None;
            }
            let word = u32::from_str_radix(ip_hex, 16).ok()?;
            Some(SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::from(word.to_ne_bytes()), port)))
        } else {
            if ip_hex.len() != 32 {
                return None;
            }
            let mut octets = [0u8; 16];
            for i in 0..4 {
                let word = u32::from_str_radix(&ip_hex[i * 8..(i + 1) * 8], 16).ok()?;
                octets[i * 4..(i + 1) * 4].copy_from_slice(&word.to_ne_bytes());
            }
            Some(SocketAddr::V6(SocketAddrV6::new(Ipv6Addr::from(octets), port, 0, 0)))
        }
    }

    /// Finds `(uid, inode)` for the peer end of `(peer -> local)` in `/proc/net/tcp{,6}`.
    pub(super) fn find_socket_owner(text: &str, peer: SocketAddr, local: SocketAddr) -> Option<(u32, u64)> {
        let v6 = peer.is_ipv6();
        let mut found: Option<(u32, u64)> = None;
        for line in text.lines().skip(1) {
            let mut cols = line.split_whitespace();
            let Some(_sl) = cols.next() else { continue };
            let Some(local_tok) = cols.next() else { continue };
            let Some(remote_tok) = cols.next() else { continue };
            let Some(state) = cols.next() else { continue };
            let Some(_queues) = cols.next() else { continue };
            let Some(_tr) = cols.next() else { continue };
            let Some(_retr) = cols.next() else { continue };
            let Some(Ok(uid)) = cols.next().map(str::parse::<u32>) else { continue };
            let Some(_timeout) = cols.next() else { continue };
            let Some(Ok(inode)) = cols.next().map(str::parse::<u64>) else { continue };
            if state == "0A" || inode == 0 {
                continue;
            }
            let (Some(rl), Some(rr)) = (parse_addr(local_tok, v6), parse_addr(remote_tok, v6)) else { continue };
            if rl.ip() == peer.ip() && rl.port() == peer.port() && rr.ip() == local.ip() && rr.port() == local.port() {
                match found {
                    None => found = Some((uid, inode)),
                    Some(prev) if prev == (uid, inode) => {}
                    Some(_) => return None,
                }
            }
        }
        found
    }

    struct DirGuard(*mut libc::DIR);

    impl Drop for DirGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `fdopendir` and has not been closed yet.
                unsafe { libc::closedir(self.0) };
            }
        }
    }

    fn open_dir_fd(parent_fd: libc::c_int, name: &CStr) -> Option<OwnedFd> {
        let fd = unsafe {
            libc::openat(
                parent_fd,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            None
        } else {
            // SAFETY: `fd` is a newly opened descriptor owned by us.
            Some(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn find_pid_for_inode(inode: u64, euid: u32) -> Option<u32> {
        let target = format!("socket:[{inode}]");
        let target_bytes = target.as_bytes();
        let proc_raw = unsafe { libc::open(c"/proc".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        if proc_raw < 0 {
            return None;
        }
        // SAFETY: `proc_raw` is a fresh fd; `fdopendir` takes ownership on success.
        let proc_dir_ptr = unsafe { libc::fdopendir(proc_raw) };
        if proc_dir_ptr.is_null() {
            unsafe { libc::close(proc_raw) };
            return None;
        }
        let proc_dir = DirGuard(proc_dir_ptr);
        let proc_fd = unsafe { libc::dirfd(proc_dir.0) };

        for _ in 0..MAX_PROC_ENTRIES {
            let entry = unsafe { libc::readdir(proc_dir.0) };
            if entry.is_null() {
                break;
            }
            // SAFETY: `readdir` returns a valid pointer until the next call on `proc_dir.0`.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let Ok(name_str) = name.to_str() else { continue };
            let Ok(pid) = name_str.parse::<u32>() else { continue };
            if pid == 0 {
                continue;
            }
            let Ok(fd_sub) = CString::new(format!("{pid}/fd")) else { continue };
            let Some(fd_dir_owned) = open_dir_fd(proc_fd, &fd_sub) else { continue };
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd_dir_owned.as_raw_fd(), &mut st) } < 0 || st.st_uid != euid {
                continue;
            }
            let raw_fd_dir = std::mem::ManuallyDrop::new(fd_dir_owned);
            let fd_dir_ptr = unsafe { libc::fdopendir(raw_fd_dir.as_raw_fd()) };
            if fd_dir_ptr.is_null() {
                drop(std::mem::ManuallyDrop::into_inner(raw_fd_dir));
                continue;
            }
            let fd_dir = DirGuard(fd_dir_ptr);
            let fd_dir_raw = unsafe { libc::dirfd(fd_dir.0) };
            let mut buf = [0u8; 128];
            for _ in 0..MAX_PROC_ENTRIES {
                let fentry = unsafe { libc::readdir(fd_dir.0) };
                if fentry.is_null() {
                    break;
                }
                let fname = unsafe { CStr::from_ptr((*fentry).d_name.as_ptr()) };
                let bytes = fname.to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                let n = unsafe { libc::readlinkat(fd_dir_raw, fname.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 && &buf[..n as usize] == target_bytes {
                    return Some(pid);
                }
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn proc_net_tcp_parses_v4_and_v6() {
            let v4 = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 0100007F:0778 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111\n\
   1: 0100007F:C350 0100007F:0778 06 00000000:00000000 00:00000000 00000000     0        0 0\n\
   2: 0100007F:C350 0100007F:0778 01 00000000:00000000 00:00000000 00000000  1000        0 222\n\
   3: 0100007F:0778 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 333\n";
            let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
            let local: SocketAddr = "127.0.0.1:1912".parse().unwrap();
            assert_eq!(find_socket_owner(v4, peer, local), Some((1000, 222)));
            assert_eq!(find_socket_owner(v4, local, peer), Some((1000, 333)));
            assert_eq!(find_socket_owner(v4, "127.0.0.1:1912".parse().unwrap(), "0.0.0.0:0".parse().unwrap()), None);

            let v6 = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
   0: 00000000000000000000000001000000:C351 00000000000000000000000001000000:0778 01 00000000:00000000 00:00000000 00000000  1001        0 444\n";
            let p6: SocketAddr = "[::1]:50001".parse().unwrap();
            let l6: SocketAddr = "[::1]:1912".parse().unwrap();
            assert_eq!(find_socket_owner(v6, p6, l6), Some((1001, 444)));

            let with_blank_and_truncated = format!("\n{v4}\n\n   4: 0100007F:C352 0100007F:0778");
            assert_eq!(find_socket_owner(&with_blank_and_truncated, peer, local), Some((1000, 222)));
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

    use crate::api_peer::NO_OWNER;

    const PROC_UID_ONLY: u32 = 4;
    const PROC_PIDFDSOCKETINFO: libc::c_int = 3;
    const SOCKINFO_TCP: libc::c_int = 2;
    const TSI_S_LISTEN: libc::c_int = 1;
    const INI_IPV4: u8 = 0x1;
    const INI_IPV6: u8 = 0x2;
    const MAX_PIDS: usize = 65536;
    const MAX_FDS: usize = 65536;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcFileInfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: libc::off_t,
        fi_type: i32,
        fi_guardflags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VinfoStat {
        vst_dev: u32,
        vst_mode: u16,
        vst_nlink: u16,
        vst_ino: u64,
        vst_uid: libc::uid_t,
        vst_gid: libc::gid_t,
        vst_atime: i64,
        vst_atimensec: i64,
        vst_mtime: i64,
        vst_mtimensec: i64,
        vst_ctime: i64,
        vst_ctimensec: i64,
        vst_birthtime: i64,
        vst_birthtimensec: i64,
        vst_size: libc::off_t,
        vst_blocks: i64,
        vst_blksize: i32,
        vst_flags: u32,
        vst_gen: u32,
        vst_rdev: u32,
        vst_qspare: [i64; 2],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockBufInfo {
        sbi_cc: u32,
        sbi_hiwat: u32,
        sbi_mbcnt: u32,
        sbi_mbmax: u32,
        sbi_lowat: u32,
        sbi_flags: i16,
        sbi_timeo: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct In4In6Addr {
        i46a_pad32: [u32; 3],
        i46a_addr4: libc::in_addr,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union InAddrUnion {
        ina_46: In4In6Addr,
        ina_6: libc::in6_addr,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InSockV4 {
        in4_tos: u8,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InSockV6 {
        in6_hlim: u8,
        in6_cksum: libc::c_int,
        in6_ifindex: u16,
        in6_hops: i16,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InSockInfo {
        insi_fport: libc::c_int,
        insi_lport: libc::c_int,
        insi_gencnt: u64,
        insi_flags: u32,
        insi_flow: u32,
        insi_vflag: u8,
        insi_ip_ttl: u8,
        rfu_1: u32,
        insi_faddr: InAddrUnion,
        insi_laddr: InAddrUnion,
        insi_v4: InSockV4,
        insi_v6: InSockV6,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct TcpSockInfo {
        tcpsi_ini: InSockInfo,
        tcpsi_state: libc::c_int,
        tcpsi_timer: [libc::c_int; 4],
        tcpsi_mss: libc::c_int,
        tcpsi_flags: u32,
        rfu_1: u32,
        tcpsi_tp: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union SocketProto {
        pri_tcp: TcpSockInfo,
        // Union must cover the largest member (`un_sockinfo` = 528 bytes) so `SocketInfo` is 768 bytes.
        _pad: [u8; 528],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SocketInfo {
        soi_stat: VinfoStat,
        soi_so: u64,
        soi_pcb: u64,
        soi_type: libc::c_int,
        soi_protocol: libc::c_int,
        soi_family: libc::c_int,
        soi_options: i16,
        soi_linger: i16,
        soi_state: i16,
        soi_qlen: i16,
        soi_incqlen: i16,
        soi_qlimit: i16,
        soi_timeo: i16,
        soi_error: u16,
        soi_oobmark: u32,
        soi_rcv: SockBufInfo,
        soi_snd: SockBufInfo,
        soi_kind: libc::c_int,
        rfu_1: u32,
        soi_proto: SocketProto,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SocketFdInfo {
        pfi: ProcFileInfo,
        psi: SocketInfo,
    }

    const _: () = assert!(std::mem::size_of::<ProcFileInfo>() == 24);
    const _: () = assert!(std::mem::size_of::<VinfoStat>() == 136);
    const _: () = assert!(std::mem::size_of::<InSockInfo>() == 80);
    const _: () = assert!(std::mem::offset_of!(InSockInfo, insi_faddr) == 32);
    const _: () = assert!(std::mem::offset_of!(InSockInfo, insi_laddr) == 48);
    const _: () = assert!(std::mem::offset_of!(InSockInfo, insi_v4) == 64);
    const _: () = assert!(std::mem::offset_of!(InSockInfo, insi_v6) == 68);
    const _: () = assert!(std::mem::size_of::<TcpSockInfo>() == 120);
    const _: () = assert!(std::mem::size_of::<SocketInfo>() == 768);
    const _: () = assert!(std::mem::size_of::<SocketFdInfo>() == 792);

    fn matches_tuple(sinfo: &SocketFdInfo, peer: SocketAddr, local: SocketAddr) -> bool {
        if sinfo.psi.soi_kind != SOCKINFO_TCP {
            return false;
        }
        // SAFETY: `soi_kind == SOCKINFO_TCP` guarantees `pri_tcp` is the active variant.
        let tcp = unsafe { &sinfo.psi.soi_proto.pri_tcp };
        if tcp.tcpsi_state == TSI_S_LISTEN {
            return false;
        }
        let ini = &tcp.tcpsi_ini;
        let lport = u16::from_be(ini.insi_lport as u16);
        let fport = u16::from_be(ini.insi_fport as u16);
        if lport != peer.port() || fport != local.port() {
            return false;
        }
        // SAFETY: `insi_vflag` selects IPv4 (`ina_46`) vs IPv6 (`ina_6`).
        unsafe {
            match (peer, local) {
                (SocketAddr::V4(p4), SocketAddr::V4(l4)) if ini.insi_vflag & INI_IPV4 != 0 => {
                    let lip = Ipv4Addr::from(ini.insi_laddr.ina_46.i46a_addr4.s_addr.to_ne_bytes());
                    let fip = Ipv4Addr::from(ini.insi_faddr.ina_46.i46a_addr4.s_addr.to_ne_bytes());
                    lip == *p4.ip() && fip == *l4.ip()
                }
                (SocketAddr::V6(p6), SocketAddr::V6(l6)) if ini.insi_vflag & INI_IPV6 != 0 => {
                    let lip = Ipv6Addr::from(ini.insi_laddr.ina_6.s6_addr);
                    let fip = Ipv6Addr::from(ini.insi_faddr.ina_6.s6_addr);
                    lip == *p6.ip() && fip == *l6.ip()
                }
                _ => false,
            }
        }
    }

    fn process_euid(pid: libc::pid_t) -> Option<libc::uid_t> {
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let got = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&mut info as *mut libc::proc_bsdinfo).cast::<c_void>(), size) };
        (got == size && info.pbi_pid == pid as u32).then_some(info.pbi_uid)
    }

    pub fn check(peer: SocketAddr, local: SocketAddr) -> Result<u32, String> {
        if peer.is_ipv4() != local.is_ipv4() {
            return Err(NO_OWNER.to_string());
        }
        let me = unsafe { libc::geteuid() };
        let byte_cap = unsafe { libc::proc_listpids(PROC_UID_ONLY, me, std::ptr::null_mut(), 0) };
        if byte_cap <= 0 {
            return Err(format!("proc_listpids failed: {}", std::io::Error::last_os_error()));
        }
        let count = ((byte_cap as usize) / std::mem::size_of::<libc::pid_t>() + 64).min(MAX_PIDS);
        let mut pids = vec![0 as libc::pid_t; count];
        let got_bytes = unsafe {
            libc::proc_listpids(
                PROC_UID_ONLY,
                me,
                pids.as_mut_ptr().cast::<c_void>(),
                (pids.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int,
            )
        };
        if got_bytes <= 0 {
            return Err(format!("proc_listpids failed: {}", std::io::Error::last_os_error()));
        }
        let n_pids = ((got_bytes as usize) / std::mem::size_of::<libc::pid_t>()).min(pids.len());
        let fdinfo_size = std::mem::size_of::<libc::proc_fdinfo>();
        let sockinfo_size = std::mem::size_of::<SocketFdInfo>() as libc::c_int;

        for &pid in &pids[..n_pids] {
            if pid <= 0 || process_euid(pid) != Some(me) {
                continue;
            }
            let fd_bytes = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
            if fd_bytes <= 0 {
                continue;
            }
            let fd_cap = ((fd_bytes as usize) / fdinfo_size + 16).min(MAX_FDS);
            let mut fds = vec![libc::proc_fdinfo { proc_fd: 0, proc_fdtype: 0 }; fd_cap];
            let got_fd_bytes = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDLISTFDS,
                    0,
                    fds.as_mut_ptr().cast::<c_void>(),
                    (fds.len() * fdinfo_size) as libc::c_int,
                )
            };
            if got_fd_bytes <= 0 {
                continue;
            }
            let n_fds = ((got_fd_bytes as usize) / fdinfo_size).min(fds.len());
            for fd in &fds[..n_fds] {
                if fd.proc_fdtype != libc::PROX_FDTYPE_SOCKET as u32 {
                    continue;
                }
                let mut sinfo: SocketFdInfo = unsafe { std::mem::zeroed() };
                let got = unsafe {
                    libc::proc_pidfdinfo(
                        pid,
                        fd.proc_fd,
                        PROC_PIDFDSOCKETINFO,
                        (&mut sinfo as *mut SocketFdInfo).cast::<c_void>(),
                        sockinfo_size,
                    )
                };
                if got == sockinfo_size && matches_tuple(&sinfo, peer, local) {
                    return Ok(pid as u32);
                }
            }
        }
        Err(NO_OWNER.to_string())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    use std::net::SocketAddr;
    use crate::platform::Unsupported;

    pub fn check(_peer: SocketAddr, _local: SocketAddr) -> Result<u32, String> {
        Err(Unsupported { feature: "The automation API", plural: false }.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};

    #[test]
    fn loopback_peer_check_returns_own_pid() {
        for ip in [std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), std::net::IpAddr::V6(Ipv6Addr::LOCALHOST)] {
            let listener = match TcpListener::bind(SocketAddr::new(ip, 0)) {
                Ok(l) => l,
                Err(e) if ip.is_ipv6() && crate::platform::net::v6_unavailable(&e) => continue,
                Err(e) => panic!("bind {ip}: {e}"),
            };
            let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (accepted, _) = listener.accept().unwrap();
            let (peer, local) = (accepted.peer_addr().unwrap(), accepted.local_addr().unwrap());
            assert_eq!(peer, client.local_addr().unwrap());
            assert_eq!(check(peer, local), Ok(std::process::id()), "{ip}");
        }
        assert_eq!(
            check("127.0.0.1:1".parse().unwrap(), "127.0.0.1:2".parse().unwrap()),
            Err(crate::api_peer::NO_OWNER.to_string())
        );
    }
}
