//! Its own test binary: other tests count the open descriptors of their process.
#![cfg(target_os = "linux")]

#[test]
fn truncated_control_data_closes_every_fd_and_empty_packets_are_refused() {
    use std::io::Read as _;
    use std::os::fd::{AsFd, AsRawFd};

    let (a, b) = termurion_web_ipc::pair().expect("pair");
    assert!(
        termurion_web_ipc::send(a.as_fd(), b"", &[]).is_err(),
        "empty packet"
    );

    // More descriptors than the receiver has room for: the kernel truncates the control data.
    let (mut reader, writer) = std::io::pipe().expect("pipe");
    let raw = [writer.as_raw_fd(); 64];
    let bytes = std::mem::size_of_val(&raw);
    let mut control = [0u64; 64];
    let mut byte = [b'x'];
    let mut iov = libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_iov = &mut iov;
    hdr.msg_iovlen = 1;
    hdr.msg_control = control.as_mut_ptr().cast();
    hdr.msg_controllen = unsafe { libc::CMSG_SPACE(bytes as u32) } as _;
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&hdr);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
        std::ptr::copy_nonoverlapping(raw.as_ptr().cast(), libc::CMSG_DATA(cmsg), bytes);
        assert_eq!(libc::sendmsg(a.as_raw_fd(), &hdr, 0), 1);
    }
    drop(writer);
    let mut buf = [0u8; termurion_web_ipc::MAX_PACKET];
    assert!(termurion_web_ipc::recv(b.as_fd(), &mut buf).is_err());
    // End of file means no received copy of the write end is left open.
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).expect("read");
    assert!(rest.is_empty());
}
