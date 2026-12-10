//! A receive-only WebRTC client built on [str0m](https://github.com/algesten/str0m).
//!
//! The client offers one H.264 video section, with H.265 ahead of it if asked, an optional audio
//! section and any number of SCTP data channels, runs full ICE as the controlling agent over UDP, and hands
//! complete access units to the caller. Signaling stays with the caller. The `rork-stream-ffi`
//! crate exposes the same API to C and Swift.

mod nat64;
mod net;
mod recovery;
mod relay;
mod session;

pub use net::Interfaces;
pub use relay::RelayTransport;
pub use session::{Config, Error, Handler, IceServer, Path, Session, State, VideoCodec, VideoFrame};
