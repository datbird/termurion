use super::*;

#[test]
fn hello_round_trips() {
    let req = msg::ToHelper::Hello { proto: PROTO };
    let bytes = msg::encode_to_helper(&req).expect("encode ToHelper::Hello");
    assert_eq!(msg::decode_to_helper(&bytes).expect("decode ToHelper::Hello"), req);
    assert!(msg::check_hello(PROTO).is_ok());

    let rsp = msg::FromHelper::Hello { proto: PROTO, webkit: (2, 44, 1) };
    let rbytes = msg::encode_from_helper(&rsp).expect("encode FromHelper::Hello");
    assert_eq!(msg::decode_from_helper(&rbytes).expect("decode FromHelper::Hello"), rsp);

    #[cfg(target_os = "linux")]
    {
        let (a, b) = sock::pair().expect("pair");
        sock::send(std::os::fd::AsFd::as_fd(&a), &bytes, &[]).expect("send hello");
        let mut buf = [0u8; MAX_PACKET];
        let (len, fds) = sock::recv(std::os::fd::AsFd::as_fd(&b), &mut buf)
            .expect("recv")
            .expect("packet");
        assert!(fds.is_empty());
        assert_eq!(msg::decode_to_helper(&buf[..len]).expect("decode"), req);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn oversize_packet_is_malformed() {
    use std::os::fd::AsRawFd;

    let (a, b) = sock::pair().expect("pair");
    let big = vec![0x41u8; MAX_PACKET + 1];
    assert_eq!(sock::send(std::os::fd::AsFd::as_fd(&a), &big, &[]), Err(sock::SendError::TooBig));
    assert_eq!(msg::decode_from_helper(&big), Err(msg::DecodeError::TooBig));
    assert_eq!(msg::decode_to_helper(&big), Err(msg::DecodeError::TooBig));

    // Bypass sock::send to deliver MAX_PACKET + 1 directly on the SEQPACKET socket.
    let mut iov = libc::iovec {
        iov_base: big.as_ptr() as *mut libc::c_void,
        iov_len: big.len(),
    };
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_iov = &mut iov;
    hdr.msg_iovlen = 1;
    let sent = unsafe { libc::sendmsg(a.as_raw_fd(), &hdr, libc::MSG_NOSIGNAL) };
    assert_eq!(sent as usize, big.len(), "raw sendmsg should send oversize packet");

    let mut buf = [0u8; MAX_PACKET];
    let err = sock::recv(std::os::fd::AsFd::as_fd(&b), &mut buf).unwrap_err();
    assert_eq!(err, sock::RecvError::Malformed);
}

#[test]
fn unknown_type_is_refused() {
    assert_eq!(msg::decode_to_helper(br#"{"t":"Exec","cmd":"sh"}"#), Err(msg::DecodeError::Json));
    assert_eq!(msg::decode_from_helper(br#"{"t":"Exec","cmd":"sh"}"#), Err(msg::DecodeError::Json));
    assert_eq!(
        msg::decode_from_helper(br#"{"t":"Event","view":1,"ev":{"t":"ReadFile","path":"/etc/passwd"}}"#),
        Err(msg::DecodeError::Json)
    );
}

#[test]
fn unknown_field_is_refused() {
    assert_eq!(
        msg::decode_to_helper(br#"{"t":"Hello","proto":1,"extra":1}"#),
        Err(msg::DecodeError::Json)
    );
    assert_eq!(
        msg::decode_from_helper(br#"{"t":"Hello","proto":1,"webkit":[2,40,0],"extra":1}"#),
        Err(msg::DecodeError::Json)
    );
    assert_eq!(
        msg::decode_from_helper(br#"{"t":"Frame","view":1,"buf":0,"w":10,"h":10,"stride":40,"damage":[0,0,10,10],"extra":true}"#),
        Err(msg::DecodeError::Json)
    );
}

#[test]
fn wrong_proto_is_refused() {
    let to = msg::decode_to_helper(br#"{"t":"Hello","proto":2}"#).expect("wire decode succeeds");
    assert_eq!(to, msg::ToHelper::Hello { proto: 2 });
    assert_eq!(
        msg::check_hello(2),
        Err(msg::ProtoError::WrongVersion { got: 2, expected: PROTO })
    );

    let from = msg::decode_from_helper(br#"{"t":"Hello","proto":2,"webkit":[2,40,0]}"#).expect("wire decode succeeds");
    assert_eq!(from, msg::FromHelper::Hello { proto: 2, webkit: (2, 40, 0) });
    assert_eq!(
        msg::check_hello(2),
        Err(msg::ProtoError::WrongVersion { got: 2, expected: PROTO })
    );
}

#[cfg(target_os = "linux")]
#[test]
fn two_fds_are_refused_and_closed() {
    use std::os::fd::{AsFd, AsRawFd, RawFd};

    // The fds open on these two memfds only: other tests in the process open and close fds of
    // their own meanwhile, so the whole table's count proves nothing.
    let names = [format!("two-fds-a-{}", std::process::id()), format!("two-fds-b-{}", std::process::id())];
    let open_fd_count = || {
        std::fs::read_dir("/proc/self/fd")
            .expect("read /proc/self/fd")
            .flatten()
            .filter_map(|e| std::fs::read_link(e.path()).ok())
            .filter(|l| names.iter().any(|n| l.to_string_lossy().contains(n.as_str())))
            .count()
    };

    let (a, b) = sock::pair().expect("pair");
    let m1 = sock::memfd(&names[0], 64).expect("memfd1");
    let m2 = sock::memfd(&names[1], 64).expect("memfd2");

    assert_eq!(
        sock::send(a.as_fd(), b"{}", &[m1.as_fd(), m2.as_fd()]),
        Err(sock::SendError::TooBig)
    );

    let before = open_fd_count();

    // Send two fds via raw sendmsg.
    let fds_raw: [RawFd; 2] = [m1.as_raw_fd(), m2.as_raw_fd()];
    let mut cmsg_buf = vec![0u8; unsafe { libc::CMSG_SPACE(std::mem::size_of_val(&fds_raw) as u32) } as usize];
    let payload = br#"{"t":"Quit"}"#;
    let mut iov = libc::iovec {
        iov_base: payload.as_ptr() as *mut libc::c_void,
        iov_len: payload.len(),
    };
    let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
    hdr.msg_iov = &mut iov;
    hdr.msg_iovlen = 1;
    hdr.msg_control = cmsg_buf.as_mut_ptr() as *mut libc::c_void;
    hdr.msg_controllen = cmsg_buf.len() as _;
    unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&hdr);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of_val(&fds_raw) as u32) as _;
        std::ptr::copy_nonoverlapping(
            fds_raw.as_ptr() as *const u8,
            libc::CMSG_DATA(cmsg),
            std::mem::size_of_val(&fds_raw),
        );
    }
    let sent = unsafe { libc::sendmsg(a.as_raw_fd(), &hdr, libc::MSG_NOSIGNAL) };
    assert_eq!(sent as usize, payload.len());

    let mut buf = [0u8; MAX_PACKET];
    let err = sock::recv(b.as_fd(), &mut buf).unwrap_err();
    assert_eq!(err, sock::RecvError::Malformed);

    let after = open_fd_count();
    assert_eq!(after, before, "received fds must be closed on Malformed");
}

#[cfg(target_os = "linux")]
#[test]
fn send_never_blocks_when_full() {
    use std::os::fd::AsFd;
    use std::time::{Duration, Instant};

    let (a, _b) = sock::pair().expect("pair");
    let chunk = [0x55u8; 4096];
    let mut hit_full = false;
    for _ in 0..20_000 {
        let t0 = Instant::now();
        match sock::send(a.as_fd(), &chunk, &[]) {
            Ok(()) => {}
            Err(sock::SendError::Full) => {
                assert!(t0.elapsed() < Duration::from_millis(10), "SendError::Full must return immediately");
                hit_full = true;
                break;
            }
            Err(e) => panic!("unexpected send error: {e:?}"),
        }
    }
    assert!(hit_full, "filling unread socketpair must hit SendError::Full");
}

#[cfg(target_os = "linux")]
#[test]
fn peer_check_rejects_a_stranger() {
    use std::os::fd::AsFd;

    let (a, _b) = sock::pair().expect("pair");
    let me = unsafe { libc::getpid() } as u32;
    assert_eq!(sock::peer_pid(a.as_fd()).expect("peer_pid"), me);
    assert!(sock::peer_is(a.as_fd(), me));
    assert!(!sock::peer_is(a.as_fd(), me + 1));
    assert!(!sock::peer_is(a.as_fd(), 0));
}

#[cfg(target_os = "linux")]
#[test]
fn short_memfd_is_refused() {
    use std::io::Write;
    use std::os::fd::AsFd;

    // Frame memfd (`memfd` / `seal_size`) maps via `map_frame`.
    let frame_fd = sock::memfd("short-frame", 100).expect("memfd");
    assert_eq!(sock::map_frame(frame_fd.as_fd(), 101).unwrap_err(), sock::MapError::Short);
    let fm = sock::map_frame(frame_fd.as_fd(), 100).expect("exact frame size maps");
    assert_eq!(fm.len(), 100);

    // Immutable blob memfd (`memfd_unsealed` + `seal_ro`) maps via `map_ro`.
    let blob_fd = sock::memfd_unsealed("short-blob", 100).expect("memfd_unsealed");
    {
        let mut f = std::fs::File::from(blob_fd.try_clone().expect("clone"));
        f.write_all(&[0x5Au8; 100]).expect("write");
    }
    sock::seal_ro(blob_fd.as_fd()).expect("seal_ro");
    assert_eq!(sock::map_ro(blob_fd.as_fd(), 101).unwrap_err(), sock::MapError::Short);
    let m = sock::map_ro(blob_fd.as_fd(), 100).expect("exact blob size maps");
    assert_eq!(m.len(), 100);
    assert_eq!(&m[..4], &[0x5Au8; 4]);
}

#[cfg(target_os = "linux")]
#[test]
fn unsealed_memfd_is_refused() {
    use std::ffi::CString;
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};

    let name = CString::new("unsealed").unwrap();
    let raw = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    assert!(raw >= 0);
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    assert_eq!(unsafe { libc::ftruncate(fd.as_raw_fd(), 100) }, 0);
    assert_eq!(sock::map_ro(fd.as_fd(), 100).unwrap_err(), sock::MapError::Unsealed);
    assert_eq!(sock::map_frame(fd.as_fd(), 100).unwrap_err(), sock::MapError::Unsealed);

    // Sealing only GROW without SHRINK is still refused for both.
    assert_eq!(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_GROW) }, 0);
    assert_eq!(sock::map_ro(fd.as_fd(), 100).unwrap_err(), sock::MapError::Unsealed);
    assert_eq!(sock::map_frame(fd.as_fd(), 100).unwrap_err(), sock::MapError::Unsealed);

    // A frame memfd sealed only with F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL (no F_SEAL_WRITE)
    // is accepted by map_frame, and refused by map_ro.
    let size_only = sock::memfd("size-only", 64).expect("memfd");
    assert_eq!(sock::map_ro(size_only.as_fd(), 64).unwrap_err(), sock::MapError::Unsealed);
    let frame = sock::map_frame(size_only.as_fd(), 64).expect("map_frame accepts size-sealed memfd");
    assert_eq!(frame.len(), 64);
}

#[cfg(target_os = "linux")]
#[test]
fn frame_mapping_copies_safely_and_seals_precede_fstat() {
    use std::os::fd::{AsFd, AsRawFd};

    let fd = sock::memfd("frame-copy", 16).expect("memfd");
    let data = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    assert_eq!(unsafe { libc::pwrite(fd.as_raw_fd(), data.as_ptr() as *const _, data.len(), 0) }, 16);

    let fm = sock::map_frame(fd.as_fd(), 16).expect("map_frame");
    assert!(!fm.is_empty());
    let mut sub = [0u8; 4];
    assert!(fm.copy_range(4, &mut sub));
    assert_eq!(sub, [5, 6, 7, 8]);
    assert!(!fm.copy_range(14, &mut sub));
    assert!(!fm.copy_range(usize::MAX, &mut sub));

    let mut all = [0u8; 16];
    assert!(fm.copy_all(&mut all));
    assert_eq!(all, data);
    assert_eq!(fm.to_vec(), data);

    // Ensure F_GET_SEALS is checked before fstat in map_checked (sock.rs).
    let src = include_str!("sock.rs");
    let fn_body = src.split("fn map_checked(").nth(1).expect("map_checked helper");
    let seals_pos = fn_body.find("libc::F_GET_SEALS").expect("F_GET_SEALS");
    let fstat_pos = fn_body.find("libc::fstat").expect("fstat");
    assert!(seals_pos < fstat_pos, "F_GET_SEALS must precede fstat");
}

#[test]
fn frame_bounds_are_checked() {
    let bad_stride = br#"{"t":"Frame","view":1,"buf":0,"w":100,"h":100,"stride":399,"damage":[0,0,100,100]}"#;
    assert!(matches!(msg::decode_from_helper(bad_stride), Err(msg::DecodeError::Bound(_))));

    let bad_w = br#"{"t":"Frame","view":1,"buf":0,"w":16385,"h":1,"stride":65540,"damage":[0,0,16385,1]}"#;
    assert!(matches!(msg::decode_from_helper(bad_w), Err(msg::DecodeError::Bound(_))));

    let bad_h = br#"{"t":"Frame","view":1,"buf":0,"w":1,"h":16385,"stride":4,"damage":[0,0,1,16385]}"#;
    assert!(matches!(msg::decode_from_helper(bad_h), Err(msg::DecodeError::Bound(_))));

    let bad_damage = br#"{"t":"Frame","view":1,"buf":0,"w":100,"h":100,"stride":400,"damage":[50,0,51,10]}"#;
    assert!(matches!(msg::decode_from_helper(bad_damage), Err(msg::DecodeError::Bound(_))));

    let bad_view = br#"{"t":"Frame","view":4294967296,"buf":0,"w":100,"h":100,"stride":400,"damage":[0,0,100,100]}"#;
    assert!(matches!(msg::decode_from_helper(bad_view), Err(msg::DecodeError::Bound(_))));

    // 16384 * 16384 * 4 = 1 GiB exceeds MAX_BLOB (64 MiB).
    let too_many_bytes = br#"{"t":"Frame","view":1,"buf":0,"w":16384,"h":16384,"stride":65536,"damage":[0,0,1,1]}"#;
    assert_eq!(msg::decode_from_helper(too_many_bytes), Err(msg::DecodeError::Bound("frame_bytes")));

    // 4096 * 4096 * 4 = 64 MiB == MAX_BLOB fits cleanly.
    let max_frame = br#"{"t":"Frame","view":1,"buf":0,"w":4096,"h":4096,"stride":16384,"damage":[0,0,4096,4096]}"#;
    assert!(msg::decode_from_helper(max_frame).is_ok());

    let ok = br#"{"t":"Frame","view":1,"buf":0,"w":100,"h":100,"stride":400,"damage":[0,0,100,100]}"#;
    assert!(msg::decode_from_helper(ok).is_ok());
}

#[test]
fn event_wire_has_no_path_or_command() {
    const ALLOWED: &[&str] = &[
        "Created",
        "Failed",
        "ProcessFailed",
        "Navigated",
        "Source",
        "Title",
        "Favicon",
        "Message",
        "ScriptDone",
        "NewWindow",
        "Key",
        "Focus",
        "History",
        "Loading",
        "Request",
        "ExternalUri",
        "Refused",
        "DataCleared",
        "FrameCreated",
        "FrameGone",
        "FrameMessage",
        "Starting",
        "Policy",
        "DocumentMethod",
        "ContextMenu",
        "ContextMenuPicked",
        "Permission",
        "NotificationShown",
        "NotificationClosed",
        "AudioPlaying",
        "Committed",
        "Response",
        "BasicAuth",
        "DownloadStarting",
        "DownloadProgress",
        "DownloadDone",
        "DownloadRefused",
        "Extensions",
        "ExtensionAdded",
        "WorldMessage",
        "WorldFrame",
        "WorldReset",
        "ResourceTree",
        "ResourceReadFailed",
    ];

    fn name(ev: &msg::EventWire) -> &'static str {
        use msg::EventWire::*;
        match ev {
            Created => "Created",
            Failed { .. } => "Failed",
            ProcessFailed { .. } => "ProcessFailed",
            Navigated { .. } => "Navigated",
            Source { .. } => "Source",
            Title { .. } => "Title",
            Favicon { .. } => "Favicon",
            Message { .. } => "Message",
            ScriptDone { .. } => "ScriptDone",
            NewWindow { .. } => "NewWindow",
            Key { .. } => "Key",
            Focus { .. } => "Focus",
            History { .. } => "History",
            Loading { .. } => "Loading",
            Request { .. } => "Request",
            ExternalUri { .. } => "ExternalUri",
            Refused { .. } => "Refused",
            DataCleared { .. } => "DataCleared",
            FrameCreated { .. } => "FrameCreated",
            FrameGone { .. } => "FrameGone",
            FrameMessage { .. } => "FrameMessage",
            Starting { .. } => "Starting",
            Policy { .. } => "Policy",
            DocumentMethod { .. } => "DocumentMethod",
            ContextMenu { .. } => "ContextMenu",
            ContextMenuPicked { .. } => "ContextMenuPicked",
            Permission { .. } => "Permission",
            NotificationShown { .. } => "NotificationShown",
            NotificationClosed { .. } => "NotificationClosed",
            AudioPlaying { .. } => "AudioPlaying",
            Committed { .. } => "Committed",
            Response { .. } => "Response",
            BasicAuth { .. } => "BasicAuth",
            DownloadStarting { .. } => "DownloadStarting",
            DownloadProgress { .. } => "DownloadProgress",
            DownloadDone { .. } => "DownloadDone",
            DownloadRefused => "DownloadRefused",
            Extensions { .. } => "Extensions",
            ExtensionAdded { .. } => "ExtensionAdded",
            WorldMessage { .. } => "WorldMessage",
            WorldFrame { .. } => "WorldFrame",
            WorldReset => "WorldReset",
            ResourceTree { .. } => "ResourceTree",
            ResourceReadFailed { .. } => "ResourceReadFailed",
        }
    }

    let samples = [
        msg::EventWire::Created,
        msg::EventWire::Failed { why: String::new() },
        msg::EventWire::ProcessFailed { kind: 0 },
        msg::EventWire::Navigated { ok: true, status: 200, http: 200, url: String::new(), nav: 0 },
        msg::EventWire::Source { url: String::new() },
        msg::EventWire::Title { title: String::new() },
        msg::EventWire::Favicon { bytes: Vec::new() },
        msg::EventWire::Message { json: String::new(), source: String::new() },
        msg::EventWire::ScriptDone { token: 0, ok: true, text: String::new() },
        msg::EventWire::NewWindow { url: String::new() },
        msg::EventWire::Key { vk: 0, mods: 0, taken: false },
        msg::EventWire::Focus { gained: false },
        msg::EventWire::History { back: false, forward: false },
        msg::EventWire::Loading { loading: false },
        msg::EventWire::Request { token: 0, url: String::new(), context: 0, top_url: String::new() },
        msg::EventWire::ExternalUri { url: String::new(), user: false },
        msg::EventWire::Refused { url: String::new(), user: false },
        msg::EventWire::DataCleared { ok: false },
        msg::EventWire::FrameCreated { frame: 0, name: String::new() },
        msg::EventWire::FrameGone { frame: 0 },
        msg::EventWire::FrameMessage { frame: 0, json: String::new(), source: String::new() },
        msg::EventWire::Starting { url: String::new(), kind: 0, user: false, redirect: false, nav: 0 },
        msg::EventWire::Policy {
            token: 0,
            info: msg::NavInfoWire {
                target: String::new(),
                source: None,
                user: false,
                redirect: false,
                nav: 0,
                new_window: false,
                is_history: false,
                is_main_frame: true,
            },
        },
        msg::EventWire::DocumentMethod { nav: 0, method: String::new() },
        msg::EventWire::ContextMenu { token: 0, target: msg::MenuTargetWire::default() },
        msg::EventWire::ContextMenuPicked { token: 0, id: 0 },
        msg::EventWire::Permission { token: 0, kind: 0, uri: String::new() },
        msg::EventWire::NotificationShown { token: 0, origin: String::new(), title: String::new(), body: String::new() },
        msg::EventWire::NotificationClosed { token: 0 },
        msg::EventWire::AudioPlaying { playing: false },
        msg::EventWire::Committed { nav: 0 },
        msg::EventWire::Response { nav: 0, status: 0 },
        msg::EventWire::BasicAuth { token: 0, uri: String::new(), challenge: String::new() },
        msg::EventWire::DownloadStarting { token: 0, url: String::new(), total: None },
        msg::EventWire::DownloadProgress { id: 0, received: 0, total: None },
        msg::EventWire::DownloadDone { id: 0, ok: true, why: None },
        msg::EventWire::DownloadRefused,
        msg::EventWire::Extensions { list: Vec::new() },
        msg::EventWire::ExtensionAdded { token: 0, ok: false, id: String::new(), name: String::new(), why: String::new() },
        msg::EventWire::WorldMessage { frame: None, origin: String::new(), payload: String::new() },
        msg::EventWire::WorldFrame { frame: None, alive: false },
        msg::EventWire::WorldReset,
        msg::EventWire::ResourceTree { token: 0, ok: true, frames: Vec::new(), err: None },
        msg::EventWire::ResourceReadFailed { token: 0, why: String::new() },
    ];
    assert_eq!(samples.len(), ALLOWED.len());
    for ev in &samples {
        let n = name(ev);
        assert!(ALLOWED.contains(&n), "unreviewed EventWire variant: {n}");
    }
    for &variant in ALLOWED {
        let lower = variant.to_ascii_lowercase();
        assert!(!lower.contains("path"));
        assert!(!lower.contains("command"));
        assert!(!lower.contains("exec"));
        assert!(!lower.contains("shell"));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn peer_close_and_sealed_fd_passing_work_safely() {
    use std::os::fd::{AsFd, AsRawFd};

    let (a, b) = sock::pair().expect("pair");
    // Verify FD_CLOEXEC and O_NONBLOCK on pair ends.
    for fd in [a.as_raw_fd(), b.as_raw_fd()] {
        let fd_flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_ne!(fd_flags & libc::FD_CLOEXEC, 0);
        let fl_flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_ne!(fl_flags & libc::O_NONBLOCK, 0);
    }

    // Pass one sealed memfd alongside a Frame message and verify CLOEXEC + read-only mapping.
    let frame_fd = sock::memfd("frame", 400).expect("memfd");
    assert_eq!(unsafe { libc::pwrite(frame_fd.as_raw_fd(), [0xABu8; 4].as_ptr() as *const _, 4, 0) }, 4);
    assert_eq!(unsafe { libc::ftruncate(frame_fd.as_raw_fd(), 10) }, -1, "shrinking sealed memfd must fail");

    let frame_msg = msg::FromHelper::Frame { view: 1, buf: 0, w: 10, h: 10, stride: 40, damage: [0, 0, 10, 10] };
    let wire = msg::encode_from_helper(&frame_msg).expect("encode");
    sock::send(a.as_fd(), &wire, &[frame_fd.as_fd()]).expect("send frame");
    drop(frame_fd);

    let mut buf = [0u8; MAX_PACKET];
    let (n, fds) = sock::recv(b.as_fd(), &mut buf).expect("recv").expect("frame");
    assert_eq!(fds.len(), 1);
    assert_ne!(unsafe { libc::fcntl(fds[0].as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
    assert_eq!(msg::decode_from_helper(&buf[..n]).expect("decode"), frame_msg);

    let mapped = sock::map_frame(fds[0].as_fd(), 400).expect("map_frame");
    let mut head = [0u8; 4];
    assert!(mapped.copy_range(0, &mut head));
    assert_eq!(head, [0xAB; 4]);

    // Peer close yields RecvError::Closed and SendError::Closed without SIGPIPE.
    drop(a);
    assert_eq!(sock::recv(b.as_fd(), &mut buf).unwrap_err(), sock::RecvError::Closed);
    assert_eq!(sock::send(b.as_fd(), &wire, &[]), Err(sock::SendError::Closed));
}

#[test]
fn deep_nesting_and_bounds_are_refused() {
    let deep = format!("{}{}", "[".repeat(300), "]".repeat(300));
    assert_eq!(msg::decode_to_helper(deep.as_bytes()), Err(msg::DecodeError::Json));
    assert_eq!(msg::decode_from_helper(deep.as_bytes()), Err(msg::DecodeError::Json));

    let bad_zoom = br#"{"t":"Call","view":1,"token":1,"op":{"t":"SetZoom","factor":-1.0}}"#;
    assert!(matches!(msg::decode_to_helper(bad_zoom), Err(msg::DecodeError::Bound(_))));

    let bad_buf = br#"{"t":"FrameAck","view":1,"buf":2}"#;
    assert!(matches!(msg::decode_to_helper(bad_buf), Err(msg::DecodeError::Bound(_))));

    let bad_blob = br#"{"t":"Blob","view":1,"token":1,"len":67108865}"#;
    assert!(matches!(msg::decode_from_helper(bad_blob), Err(msg::DecodeError::Bound(_))));

    let long_method = br#"{"t":"Event","view":1,"ev":{"t":"DocumentMethod","nav":1,"method":"ABCDEFGHIJKLMNOPQ"}}"#;
    assert!(matches!(msg::decode_from_helper(long_method), Err(msg::DecodeError::Bound(_))));
}

#[test]
fn decode_never_panics_on_noise() {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next_u64 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };

    let mut buf = vec![0u8; MAX_PACKET + 32];
    for i in 0..100_000usize {
        let len = if i % 500 == 0 {
            (next_u64() as usize) % (MAX_PACKET + 32)
        } else {
            (next_u64() as usize) % 256
        };
        let slice = &mut buf[..len];
        for chunk in slice.chunks_mut(8) {
            let v = next_u64().to_le_bytes();
            chunk.copy_from_slice(&v[..chunk.len()]);
        }
        if i % 10 == 0 && len >= 6 {
            slice[..6].copy_from_slice(br#"{"t":""#);
        }
        let _ = msg::decode_to_helper(slice);
        let _ = msg::decode_from_helper(slice);
    }
}

#[test]
fn nav_info_wire_defaults_and_rejects_unknown_fields() {
    let legacy = br#"{"t":"Event","view":1,"ev":{"t":"Policy","token":7,"info":{"target":"https://example.com","source":null,"user":true,"redirect":false,"nav":1,"new_window":false}}}"#;
    match msg::decode_from_helper(legacy).expect("legacy NavInfoWire decodes") {
        msg::FromHelper::Event {
            view: 1,
            ev: msg::EventWire::Policy { token: 7, info },
        } => {
            assert!(!info.is_history);
            assert!(info.is_main_frame);
        }
        other => panic!("unexpected: {other:?}"),
    }

    let explicit = br#"{"t":"Event","view":1,"ev":{"t":"Policy","token":8,"info":{"target":"iterm2-about:history","source":"https://example.com","user":false,"redirect":false,"nav":2,"new_window":false,"is_history":true,"is_main_frame":false}}}"#;
    match msg::decode_from_helper(explicit).expect("explicit NavInfoWire decodes") {
        msg::FromHelper::Event {
            view: 1,
            ev: msg::EventWire::Policy { token: 8, info },
        } => {
            assert!(info.is_history);
            assert!(!info.is_main_frame);
        }
        other => panic!("unexpected: {other:?}"),
    }

    let unknown = br#"{"t":"Event","view":1,"ev":{"t":"Policy","token":9,"info":{"target":"https://example.com","source":null,"user":true,"redirect":false,"nav":1,"new_window":false,"extra":1}}}"#;
    assert_eq!(msg::decode_from_helper(unknown), Err(msg::DecodeError::Json));
}

#[test]
fn canonical_nav_uri_preserves_reserved_escapes_userinfo_and_refuses_schemeless() {
    use crate::{canonical_nav_uri, same_canonical_nav_uri};

    assert_eq!(
        canonical_nav_uri("file:///tmp/my file.txt", true).as_deref(),
        Some("file:///tmp/my%20file.txt")
    );
    assert!(same_canonical_nav_uri(
        "file:///tmp/my file.txt",
        "FILE:///tmp/my%20file.txt#top",
        true
    ));
    assert!(same_canonical_nav_uri(
        "iterm2-ssh://MyHost/path",
        "ITERM2-SSH://myhost/path",
        false
    ));
    assert_eq!(
        canonical_nav_uri("https://Example.COM", false).as_deref(),
        Some("https://example.com/")
    );
    // Reserved delimiters (%2F, %3F, %23, %40) must remain encoded (uppercase hex).
    assert_eq!(
        canonical_nav_uri("https://Example.COM/a%2fb%3fc%23d%40e", false).as_deref(),
        Some("https://example.com/a%2Fb%3Fc%23d%40e")
    );
    // Userinfo case is preserved while host is ASCII-lowercased.
    assert_eq!(
        canonical_nav_uri("iterm2-ssh://User@MyHost:2222/path", false).as_deref(),
        Some("iterm2-ssh://User@myhost:2222/path")
    );
    // Schemeless / percent-encoded-scheme / leading-whitespace inputs must return None.
    assert_eq!(canonical_nav_uri("%69term2-file:///tmp/secret.html", false), None);
    assert_eq!(canonical_nav_uri(" iterm2-file:///tmp/secret.html", false), None);
    assert_eq!(canonical_nav_uri("/just/a/path", false), None);
    assert!(!same_canonical_nav_uri(
        "%69term2-file:///tmp/secret.html",
        "%69term2-file:///tmp/secret.html",
        false
    ));
}

/// A blob of `count` empty entries for one frame, over and over, never closed. A parser that stops at
/// its cap says which cap; one that reads to the end can only say the JSON is bad.
fn hostile_tree(frame_open: &str, per_frame: usize, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 64);
    out.push(b'[');
    while out.len() < len {
        out.extend_from_slice(frame_open.as_bytes());
        for _ in 0..per_frame {
            out.extend_from_slice(br#"["",""],"#);
            if out.len() >= len {
                return out;
            }
        }
        out.pop();
        out.extend_from_slice(b"]},");
    }
    out
}

#[test]
fn a_hostile_resource_tree_is_refused_as_soon_as_a_cap_is_passed() {
    const OPEN: &str = r#"{"frame":null,"url":"u","resources":["#;
    let refused = |bytes: &[u8]| msg::decode_resource_tree(bytes).unwrap_err().to_string();
    let bound = |what: &'static str| msg::DecodeError::Bound(what).to_string();
    // 64 MiB of empty entries: in one frame, then spread over many.
    assert_eq!(refused(&hostile_tree(OPEN, usize::MAX, MAX_BLOB)), bound("frame_resources"));
    assert_eq!(refused(&hostile_tree(OPEN, 60_000, MAX_BLOB)), bound("tree_resources"));
    assert_eq!(refused(&hostile_tree(OPEN, 1, MAX_BLOB)), bound("resource_frames"));
    // Strings that are each within their own cap, over the tree's.
    let url = "x".repeat(msg::MAX_URL);
    let entry = format!(r#"["{url}",""],"#);
    let mut long = format!("[{OPEN}");
    for _ in 0..msg::MAX_TREE_STRING_BYTES / msg::MAX_URL + 2 {
        long.push_str(&entry);
    }
    assert_eq!(refused(long.as_bytes()), bound("tree_strings"));
    let over = format!(r#"[{OPEN}["{url}x",""]]}}]"#);
    assert_eq!(refused(over.as_bytes()), bound("resource_url"));
}

#[test]
fn a_resource_tree_reads_from_a_blob_and_from_an_extension_reply() {
    let tree = vec![FrameResourcesWire { frame: Some(2), url: "https://a.invalid/".into(), resources: vec![("https://a.invalid/x".into(), "a/b".into())] }];
    let json = serde_json::to_string(&tree).expect("json");
    assert_eq!(msg::decode_resource_tree(json.as_bytes()).expect("blob"), tree);
    let reply = format!(r#"{{"op":"resources_ok","frames":{json}}}"#);
    assert_eq!(msg::decode_ext_resource_tree(reply.as_bytes()).expect("reply"), tree);
    for bad in [r#"{"op":"ok","frames":[]}"#, r#"{"frames":[]}"#, r#"{"op":"resources_ok","frames":[],"x":1}"#] {
        assert!(msg::decode_ext_resource_tree(bad.as_bytes()).is_err(), "{bad}");
    }
    for bad in [r#"[{"url":"u","resources":[["a"]]}]"#, r#"[{"url":"u","resources":[["a","b","c"]]}]"#, r#"[{"url":"u","resources":[],"x":1}]"#, "[] []"] {
        assert!(msg::decode_resource_tree(bad.as_bytes()).is_err(), "{bad}");
    }
}
