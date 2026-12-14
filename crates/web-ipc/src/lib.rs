#![cfg(unix)]

pub const PROTO: u32 = 1;
pub const MAX_PACKET: usize = 64 * 1024 + 1024;
pub const MAX_FDS: usize = 1;
pub const MAX_VIEWS: usize = 64;
pub const MAX_BLOB: usize = 64 * 1024 * 1024;

pub mod msg;
#[cfg(target_os = "linux")]
pub mod sock;

pub use msg::{
    AnswerWire, BytesWire, DecodeError, EncodeError, EventWire, FrameResourcesWire, FromHelper, InputWire,
    KeyEventWire, KeyKindWire, MenuEntryWire, MenuTargetWire, MouseButtonWire, MouseEventWire, MouseKindWire,
    NavInfoWire, NoteReportWire, Op, PayloadWire, PolicyActWire, ProtoError, StoreWire, ToHelper,
    ViewSetupWire, WorldWire, check_hello, decode_from_helper, decode_to_helper, encode_from_helper,
    encode_to_helper,
};

#[cfg(target_os = "linux")]
pub use sock::{
    FrameMapping, MapError, Mapping, RecvError, SendError, map_frame, map_ro, memfd, memfd_unsealed, pair,
    peer_is, peer_pid, recv, seal_ro, seal_size, send,
};

#[cfg(test)]
mod tests;
