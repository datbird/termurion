use std::ffi::CString;
use std::fmt;
use std::io;
use std::ops::Deref;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicU8, Ordering};

use crate::{MAX_BLOB, MAX_FDS, MAX_PACKET};

const SOCKET_BUF_BYTES: libc::c_int = 1024 * 1024;
const MAX_CMSG_FDS: usize = 8;
const MAX_MEMFD_NAME: usize = 240;

/// Errors returned by `send`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendError {
    Full,
    TooBig,
    Closed,
    Io(io::ErrorKind),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::Full => write!(f, "ipc socket send buffer is full"),
            SendError::TooBig => write!(f, "ipc packet or fd count exceeds limit"),
            SendError::Closed => write!(f, "ipc socket peer closed"),
            SendError::Io(kind) => write!(f, "ipc send io error: {kind:?}"),
        }
    }
}

impl std::error::Error for SendError {}

/// Errors returned by `recv`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecvError {
    Closed,
    Malformed,
    Io(io::ErrorKind),
}

impl fmt::Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecvError::Closed => write!(f, "ipc socket peer closed"),
            RecvError::Malformed => write!(f, "malformed ipc packet or control message"),
            RecvError::Io(kind) => write!(f, "ipc recv io error: {kind:?}"),
        }
    }
}

impl std::error::Error for RecvError {}

/// Errors returned by `map_ro`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapError {
    Short,
    Unsealed,
    TooBig,
    Io(io::ErrorKind),
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            MapError::Short => write!(f, "memfd is shorter than expected"),
            MapError::Unsealed => write!(f, "memfd is missing required seals"),
            MapError::TooBig => write!(f, "memfd mapping exceeds MAX_BLOB"),
            MapError::Io(kind) => write!(f, "memfd map io error: {kind:?}"),
        }
    }
}

impl std::error::Error for MapError {}

#[derive(Debug)]
struct MmapInner {
    ptr: *mut libc::c_void,
    len: usize,
}

unsafe impl Send for MmapInner {}
unsafe impl Sync for MmapInner {}

impl Drop for MmapInner {
    fn drop(&mut self) {
        if self.len > 0 && !self.ptr.is_null() {
            unsafe {
                let _ = libc::munmap(self.ptr, self.len);
            }
        }
    }
}

/// Read-only shared memory mapping of an immutable `Blob` memfd (`F_SEAL_SHRINK | F_SEAL_WRITE`);
/// unmaps on drop.
#[derive(Debug)]
pub struct Mapping {
    inner: MmapInner,
}

impl Mapping {
    pub fn as_slice(&self) -> &[u8] {
        if self.inner.len == 0 || self.inner.ptr.is_null() {
            return &[];
        }
        unsafe { std::slice::from_raw_parts(self.inner.ptr as *const u8, self.inner.len) }
    }

    pub fn len(&self) -> usize {
        self.inner.len
    }

    pub fn is_empty(&self) -> bool {
        self.inner.len == 0
    }
}

impl Deref for Mapping {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

/// Read-only shared memory mapping of a reusable `Frame` memfd (`F_SEAL_SHRINK`, writable by the
/// helper across `FrameAck` cycles); exposes atomic byte-copy access only, never `&[u8]`.
#[derive(Debug)]
pub struct FrameMapping {
    inner: MmapInner,
}

impl FrameMapping {
    pub fn len(&self) -> usize {
        self.inner.len
    }

    pub fn is_empty(&self) -> bool {
        self.inner.len == 0
    }

    /// Copies `dst.len()` bytes starting at `offset` using `AtomicU8::load(Relaxed)` into `dst`.
    /// Returns `false` if the range exceeds the mapping.
    pub fn copy_range(&self, offset: usize, dst: &mut [u8]) -> bool {
        let Some(end) = offset.checked_add(dst.len()) else {
            return false;
        };
        if end > self.inner.len {
            return false;
        }
        if dst.is_empty() || self.inner.ptr.is_null() {
            return true;
        }
        // Safe because `F_SEAL_SHRINK` guarantees `self.inner.len` bytes stay backed and `AtomicU8`
        // has size 1, alignment 1, avoiding `&[u8]` aliasing UB while the helper writes pixels.
        let base = self.inner.ptr as *const AtomicU8;
        for (i, slot) in dst.iter_mut().enumerate() {
            let cell = unsafe { &*base.add(offset + i) };
            *slot = cell.load(Ordering::Relaxed);
        }
        true
    }

    /// Copies the entire mapped frame into `dst`, returning `false` if `dst.len() != self.len()`.
    pub fn copy_all(&self, dst: &mut [u8]) -> bool {
        dst.len() == self.inner.len && self.copy_range(0, dst)
    }

    /// Copies one row starting at `row_offset` into `dst`.
    pub fn read_row(&self, row_offset: usize, dst: &mut [u8]) -> bool {
        self.copy_range(row_offset, dst)
    }

    /// Copies the mapped bytes into a fresh `Vec<u8>`.
    pub fn to_vec(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.inner.len];
        let _ = self.copy_all(&mut out);
        out
    }
}

#[repr(C)]
struct CmsgBuf {
    _align: [libc::cmsghdr; 0],
    bytes: [u8; 256],
}

impl CmsgBuf {
    fn new() -> Self {
        Self { _align: [], bytes: [0u8; 256] }
    }
}

/// Creates a connected non-blocking `SOCK_SEQPACKET` socketpair with `FD_CLOEXEC` and 1 MiB buffers.
pub fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds: [RawFd; 2] = [-1, -1];
    let rc = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
            fds.as_mut_ptr(),
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    let a = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    let b = unsafe { OwnedFd::from_raw_fd(fds[1]) };

    for fd in [a.as_raw_fd(), b.as_raw_fd()] {
        for opt in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
            let val = SOCKET_BUF_BYTES;
            let rc = unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    opt,
                    &val as *const libc::c_int as *const libc::c_void,
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                )
            };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok((a, b))
}

/// Returns the peer process PID reported by `SO_PEERCRED`.
pub fn peer_pid(fd: BorrowedFd<'_>) -> io::Result<u32> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut libc::ucred as *mut libc::c_void,
            &mut len,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() || cred.pid <= 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid SO_PEERCRED pid"));
    }
    u32::try_from(cred.pid).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid peer pid"))
}

/// Checks whether the socket peer PID equals `pid`.
pub fn peer_is(fd: BorrowedFd<'_>, pid: u32) -> bool {
    pid != 0 && peer_pid(fd).is_ok_and(|p| p == pid)
}

/// Sends one non-blocking `SOCK_SEQPACKET` message with at most `MAX_FDS` file descriptors.
pub fn send(fd: BorrowedFd<'_>, msg: &[u8], fds: &[BorrowedFd<'_>]) -> Result<(), SendError> {
    if msg.len() > MAX_PACKET || fds.len() > MAX_FDS {
        return Err(SendError::TooBig);
    }
    // An empty packet reads as end of file on the other side.
    if msg.is_empty() {
        return Err(SendError::Io(io::ErrorKind::InvalidInput));
    }

    let mut cmsg_buf = CmsgBuf::new();
    let mut raw_fds = [0 as RawFd; MAX_FDS];
    for (i, f) in fds.iter().enumerate() {
        raw_fds[i] = f.as_raw_fd();
    }

    let iov = libc::iovec {
        iov_base: msg.as_ptr() as *mut libc::c_void,
        iov_len: msg.len(),
    };
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_iov = &iov as *const libc::iovec as *mut libc::iovec;
    hdr.msg_iovlen = 1;

    if !fds.is_empty() {
        let data_bytes = std::mem::size_of::<RawFd>() * fds.len();
        let space = unsafe { libc::CMSG_SPACE(data_bytes as u32) } as usize;
        if space > cmsg_buf.bytes.len() {
            return Err(SendError::TooBig);
        }
        hdr.msg_control = cmsg_buf.bytes.as_mut_ptr() as *mut libc::c_void;
        hdr.msg_controllen = space as _;
        unsafe {
            let cmsg = libc::CMSG_FIRSTHDR(&hdr);
            if cmsg.is_null() {
                return Err(SendError::Io(io::ErrorKind::InvalidInput));
            }
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(data_bytes as u32) as _;
            std::ptr::copy_nonoverlapping(raw_fds.as_ptr() as *const u8, libc::CMSG_DATA(cmsg), data_bytes);
        }
    }

    loop {
        let rc = unsafe { libc::sendmsg(fd.as_raw_fd(), &hdr, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) };
        if rc >= 0 {
            if rc as usize != msg.len() {
                return Err(SendError::Io(io::ErrorKind::WriteZero));
            }
            return Ok(());
        }
        let err = io::Error::last_os_error();
        let raw = err.raw_os_error();
        if raw == Some(libc::EINTR) {
            continue;
        }
        if raw == Some(libc::EAGAIN) || raw == Some(libc::EWOULDBLOCK) {
            return Err(SendError::Full);
        }
        if raw == Some(libc::EPIPE) || raw == Some(libc::ECONNRESET) {
            return Err(SendError::Closed);
        }
        return Err(SendError::Io(err.kind()));
    }
}

/// Receives one non-blocking `SOCK_SEQPACKET` message.
///
/// Closes every received fd and returns `RecvError::Malformed` on `MSG_TRUNC`, `MSG_CTRUNC`,
/// unexpected control messages, or more than `MAX_FDS` fds.
pub fn recv(fd: BorrowedFd<'_>, buf: &mut [u8; MAX_PACKET]) -> Result<Option<(usize, Vec<OwnedFd>)>, RecvError> {
    let mut cmsg_buf = CmsgBuf::new();
    let max_space = unsafe { libc::CMSG_SPACE((MAX_CMSG_FDS * std::mem::size_of::<RawFd>()) as u32) } as usize;
    debug_assert!(cmsg_buf.bytes.len() >= max_space);

    loop {
        cmsg_buf.bytes.fill(0);
        let mut iov = libc::iovec {
            iov_base: buf.as_mut_ptr() as *mut libc::c_void,
            iov_len: buf.len(),
        };
        let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
        hdr.msg_iov = &mut iov;
        hdr.msg_iovlen = 1;
        hdr.msg_control = cmsg_buf.bytes.as_mut_ptr() as *mut libc::c_void;
        hdr.msg_controllen = cmsg_buf.bytes.len() as _;

        let rc = unsafe { libc::recvmsg(fd.as_raw_fd(), &mut hdr, libc::MSG_CMSG_CLOEXEC | libc::MSG_DONTWAIT) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            let raw = err.raw_os_error();
            if raw == Some(libc::EINTR) {
                continue;
            }
            if raw == Some(libc::EAGAIN) || raw == Some(libc::EWOULDBLOCK) {
                return Ok(None);
            }
            if raw == Some(libc::ECONNRESET) {
                return Err(RecvError::Closed);
            }
            return Err(RecvError::Io(err.kind()));
        }

        // Wrap every SCM_RIGHTS descriptor immediately so any error path drops and closes all of them.
        let mut fds = Vec::new();
        let mut bad_cmsg = false;
        unsafe {
            let header_len = libc::CMSG_LEN(0) as usize;
            let mut cmsg = libc::CMSG_FIRSTHDR(&hdr);
            while !cmsg.is_null() {
                let c = &*cmsg;
                if c.cmsg_level == libc::SOL_SOCKET && c.cmsg_type == libc::SCM_RIGHTS {
                    let cmsg_len = c.cmsg_len as usize;
                    let room = (hdr.msg_control as usize + hdr.msg_controllen as usize).saturating_sub(cmsg as usize);
                    if cmsg_len < header_len || cmsg_len > room {
                        bad_cmsg = true;
                    } else {
                        let payload = cmsg_len - header_len;
                        let fd_size = std::mem::size_of::<RawFd>();
                        if payload % fd_size != 0 {
                            bad_cmsg = true;
                        }
                        let data_ptr = libc::CMSG_DATA(cmsg);
                        for i in 0..(payload / fd_size) {
                            let mut raw: RawFd = -1;
                            std::ptr::copy_nonoverlapping(
                                data_ptr.add(i * fd_size),
                                &mut raw as *mut RawFd as *mut u8,
                                fd_size,
                            );
                            if raw >= 0 {
                                fds.push(OwnedFd::from_raw_fd(raw));
                            } else {
                                bad_cmsg = true;
                            }
                        }
                    }
                } else {
                    bad_cmsg = true;
                }
                cmsg = libc::CMSG_NXTHDR(&hdr, cmsg);
            }
        }

        if (hdr.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC)) != 0 || bad_cmsg || fds.len() > MAX_FDS {
            return Err(RecvError::Malformed);
        }

        let len = rc as usize;
        if len == 0 {
            if !fds.is_empty() {
                return Err(RecvError::Malformed);
            }
            return Err(RecvError::Closed);
        }

        return Ok(Some((len, fds)));
    }
}

/// Creates a sized, unsealed memfd with `MFD_CLOEXEC | MFD_ALLOW_SEALING`.
pub fn memfd_unsealed(name: &str, len: usize) -> io::Result<OwnedFd> {
    if name.is_empty() || name.len() > MAX_MEMFD_NAME {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid memfd name length"));
    }
    if len > MAX_BLOB {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "memfd exceeds MAX_BLOB"));
    }
    let c_name = CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "nul in memfd name"))?;
    let raw = unsafe { libc::memfd_create(c_name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let off = libc::off_t::try_from(len).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "memfd len overflow"))?;
    loop {
        let rc = unsafe { libc::ftruncate(fd.as_raw_fd(), off) };
        if rc == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(err);
        }
    }
    Ok(fd)
}

fn add_seals(fd: BorrowedFd<'_>, seals: libc::c_int) -> io::Result<()> {
    loop {
        let rc = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EINTR) {
            return Err(err);
        }
    }
}

/// Seals a reusable `Frame` memfd's size permanently (`F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`)
/// while allowing in-place pixel updates across `FrameAck` cycles (mapped with `map_frame`).
pub fn seal_size(fd: BorrowedFd<'_>) -> io::Result<()> {
    add_seals(fd, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL)
}

/// Seals an immutable `Blob` memfd completely (`F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE | F_SEAL_SEAL`)
/// after the writer fills it (mapped with `map_ro`).
pub fn seal_ro(fd: BorrowedFd<'_>) -> io::Result<()> {
    add_seals(fd, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL)
}

/// Creates a sized `Frame` memfd sealed with `F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL`
/// (mapped by the receiver with `map_frame`; use `memfd_unsealed` + `seal_ro` for immutable `Blob`s).
pub fn memfd(name: &str, len: usize) -> io::Result<OwnedFd> {
    let fd = memfd_unsealed(name, len)?;
    seal_size(std::os::fd::AsFd::as_fd(&fd))?;
    Ok(fd)
}

fn map_checked(fd: BorrowedFd<'_>, expect: usize, require_seals: libc::c_int) -> Result<MmapInner, MapError> {
    if expect > MAX_BLOB {
        return Err(MapError::TooBig);
    }

    // Verify F_GET_SEALS before fstat so F_SEAL_SHRINK prevents a race that could shrink the memfd
    // between size validation and access (avoiding SIGBUS).
    let seals = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GET_SEALS) };
    if seals < 0 || (seals & require_seals) != require_seals {
        return Err(MapError::Unsealed);
    }

    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), &mut st) };
    if rc < 0 {
        return Err(MapError::Io(io::Error::last_os_error().kind()));
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(MapError::Unsealed);
    }

    let size = usize::try_from(st.st_size).map_err(|_| MapError::Short)?;
    if expect > size {
        return Err(MapError::Short);
    }

    if expect == 0 {
        return Ok(MmapInner { ptr: std::ptr::null_mut(), len: 0 });
    }

    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            expect,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(MapError::Io(io::Error::last_os_error().kind()));
    }
    Ok(MmapInner { ptr, len: expect })
}

/// Maps `expect` bytes of an immutable `Blob` memfd read-only after checking `F_SEAL_SHRINK | F_SEAL_WRITE`
/// and `fstat` size.
pub fn map_ro(fd: BorrowedFd<'_>, expect: usize) -> Result<Mapping, MapError> {
    let inner = map_checked(fd, expect, libc::F_SEAL_SHRINK | libc::F_SEAL_WRITE)?;
    Ok(Mapping { inner })
}

/// Maps `expect` bytes of a reusable `Frame` memfd after checking `F_SEAL_SHRINK` and `fstat` size.
pub fn map_frame(fd: BorrowedFd<'_>, expect: usize) -> Result<FrameMapping, MapError> {
    let inner = map_checked(fd, expect, libc::F_SEAL_SHRINK)?;
    Ok(FrameMapping { inner })
}
