use std::collections::VecDeque;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};

use termurion_web_ipc::{
    AnswerWire, BytesWire, FromHelper, MAX_PACKET, Op, PayloadWire, RecvError, SendError, ToHelper,
    decode_to_helper, encode_from_helper, peer_is, recv, send,
};

const MAX_OUTBOX: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartError {
    Refused,
}

/// Verifies `fd` is an open `SOCK_SEQPACKET` socket whose peer PID equals `expected_parent_pid`.
pub fn verify_parent_socket(fd: RawFd, expected_parent_pid: u32) -> Result<(), StartError> {
    if fd < 0 || expected_parent_pid == 0 {
        return Err(StartError::Refused);
    }
    let mut sock_type: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            &mut sock_type as *mut libc::c_int as *mut libc::c_void,
            &mut len,
        )
    };
    if rc < 0
        || len as usize != std::mem::size_of::<libc::c_int>()
        || sock_type != libc::SOCK_SEQPACKET
    {
        return Err(StartError::Refused);
    }
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    if !peer_is(borrowed, expected_parent_pid) {
        return Err(StartError::Refused);
    }
    Ok(())
}

/// Sets `FD_CLOEXEC` (so WebKit child processes cannot inherit fd 3) and `O_NONBLOCK` on `fd`.
pub fn harden_fd3(fd: RawFd) -> bool {
    unsafe {
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        if fd_flags < 0 || libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC) < 0 {
            return false;
        }
        let fl_flags = libc::fcntl(fd, libc::F_GETFL);
        if fl_flags < 0 || libc::fcntl(fd, libc::F_SETFL, fl_flags | libc::O_NONBLOCK) < 0 {
            return false;
        }
    }
    true
}

/// Closes every file descriptor above 3 using `close_range`, falling back to `/proc/self/fd`.
pub fn close_fds_above_3() {
    let rc = unsafe { libc::syscall(libc::SYS_close_range, 4u32, u32::MAX, 0u32) };
    if rc == 0 {
        return;
    }
    let dir = unsafe { libc::opendir(c"/proc/self/fd".as_ptr()) };
    if dir.is_null() {
        return;
    }
    let dir_fd = unsafe { libc::dirfd(dir) };
    let mut to_close = Vec::new();
    loop {
        let ent = unsafe { libc::readdir(dir) };
        if ent.is_null() {
            break;
        }
        let name_ptr = unsafe { std::ptr::addr_of!((*ent).d_name).cast::<libc::c_char>() };
        let name = unsafe { std::ffi::CStr::from_ptr(name_ptr) };
        if let Ok(s) = name.to_str()
            && let Ok(fd) = s.parse::<RawFd>()
            && fd > 3
            && fd != dir_fd
        {
            to_close.push(fd);
        }
    }
    unsafe {
        libc::closedir(dir);
    }
    for fd in to_close {
        unsafe {
            let _ = libc::close(fd);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Ok,
    Dropped,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecvOutcome {
    Continue,
    QuitClean,
}

pub struct Conn {
    fd: OwnedFd,
    outbox: VecDeque<(Vec<u8>, Option<OwnedFd>)>,
    pub out_watch_active: bool,
}

impl Conn {
    /// Takes ownership of already-verified fd 3.
    pub unsafe fn from_raw_fd3(fd: RawFd) -> Self {
        Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            outbox: VecDeque::new(),
            out_watch_active: false,
        }
    }

    pub fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    pub fn has_pending_out(&self) -> bool {
        !self.outbox.is_empty()
    }

    pub fn send(&mut self, msg: &FromHelper, attach: Option<BorrowedFd<'_>>) -> SendOutcome {
        let Ok(bytes) = encode_from_helper(msg) else {
            return SendOutcome::Dropped;
        };
        if self.outbox.is_empty() {
            let res = match attach {
                Some(f) => send(self.fd.as_fd(), &bytes, std::slice::from_ref(&f)),
                None => send(self.fd.as_fd(), &bytes, &[]),
            };
            match res {
                Ok(()) => return SendOutcome::Ok,
                Err(SendError::Full) => {}
                Err(SendError::Closed | SendError::TooBig | SendError::Io(_)) => {
                    return SendOutcome::Closed;
                }
            }
        }
        if self.outbox.len() >= MAX_OUTBOX {
            return SendOutcome::Dropped;
        }
        let duped = match attach {
            Some(f) => {
                let raw = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
                if raw < 0 {
                    return SendOutcome::Closed;
                }
                Some(unsafe { OwnedFd::from_raw_fd(raw) })
            }
            None => None,
        };
        self.outbox.push_back((bytes, duped));
        SendOutcome::Ok
    }

    pub fn flush(&mut self) -> SendOutcome {
        while let Some((bytes, fd_opt)) = self.outbox.front() {
            let borrowed = fd_opt.as_ref().map(|f| f.as_fd());
            let fds: &[BorrowedFd<'_>] = match borrowed {
                Some(ref f) => std::slice::from_ref(f),
                None => &[],
            };
            match send(self.fd.as_fd(), bytes, fds) {
                Ok(()) => {
                    self.outbox.pop_front();
                }
                Err(SendError::Full) => break,
                Err(SendError::Closed | SendError::TooBig | SendError::Io(_)) => {
                    return SendOutcome::Closed;
                }
            }
        }
        SendOutcome::Ok
    }

    pub fn recv_batch(&self, out: &mut Vec<(ToHelper, Option<OwnedFd>)>) -> RecvOutcome {
        let mut buf = [0u8; MAX_PACKET];
        loop {
            match recv(self.fd.as_fd(), &mut buf) {
                Ok(Some((len, mut fds))) => match decode_to_helper(&buf[..len]) {
                    Ok(msg) => {
                        let wants_fd = msg_expects_fd(&msg);
                        if wants_fd && fds.len() == 1 {
                            out.push((msg, fds.pop()));
                        } else if !wants_fd && fds.is_empty() {
                            out.push((msg, None));
                        } else {
                            return RecvOutcome::QuitClean;
                        }
                    }
                    Err(_) => return RecvOutcome::QuitClean,
                },
                Ok(None) => return RecvOutcome::Continue,
                Err(RecvError::Closed) | Err(RecvError::Malformed) | Err(RecvError::Io(_)) => {
                    return RecvOutcome::QuitClean;
                }
            }
        }
    }
}

fn msg_expects_fd(msg: &ToHelper) -> bool {
    match msg {
        ToHelper::Answer {
            answer: AnswerWire::RequestRespond { body: BytesWire::Blob { .. }, .. },
            ..
        } => true,
        ToHelper::Call { op, .. } => matches!(
            op,
            Op::InstallWorldScript { source: PayloadWire::Blob { .. }, .. }
                | Op::EvalInWorld { script: PayloadWire::Blob { .. }, .. }
                | Op::EvalInPage { script: PayloadWire::Blob { .. }, .. }
                | Op::SetAdblockRules { json: Some(PayloadWire::Blob { .. }) }
        ),
        _ => false,
    }
}
