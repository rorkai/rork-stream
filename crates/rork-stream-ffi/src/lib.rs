//! The C ABI, declared in `include/rork_stream.h`.
//!
//! Every function takes the session pointer that `rork_stream_session_new` returned. Functions
//! that can fail return `RORK_STREAM_OK` (0) or a negative code, and the calling thread keeps the
//! last error's text for `rork_stream_session_last_error`, as it keeps `errno`. A lock around a
//! call and its error would be held across calls that wait on the session's thread, while that
//! thread's callbacks make calls of their own.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr;
use std::slice;

use rork_stream::{
    Config, Error, Handler, IceServer, Interfaces, Path, RelayTransport, Session, State, VideoCodec, VideoFrame,
};

/// The call succeeded.
pub const RORK_STREAM_OK: i32 = 0;
/// The call does not fit the session's current step.
pub const RORK_STREAM_ERR_STATE: i32 = -1;
/// The SDP did not parse or did not match.
pub const RORK_STREAM_ERR_SDP: i32 = -2;
/// A socket failed.
pub const RORK_STREAM_ERR_IO: i32 = -3;
/// No local address was usable.
pub const RORK_STREAM_ERR_NO_ADDRESS: i32 = -4;
/// The data channel index is unknown.
pub const RORK_STREAM_ERR_NO_CHANNEL: i32 = -5;
/// An argument was null or not UTF-8.
pub const RORK_STREAM_ERR_ARGUMENT: i32 = -6;

/// Gather host candidates on every non-loopback interface.
pub const RORK_STREAM_INTERFACES_ALL: i32 = 0;
/// Gather a host candidate on 127.0.0.1 only.
pub const RORK_STREAM_INTERFACES_LOOPBACK: i32 = 1;

/// Media arrives straight from the peer.
pub const RORK_STREAM_PATH_DIRECT: i32 = 1;
/// Media arrives through a TURN server reached over UDP.
pub const RORK_STREAM_PATH_RELAY_UDP: i32 = 2;
/// Media arrives through a TURN server reached over TCP.
pub const RORK_STREAM_PATH_RELAY_TCP: i32 = 3;
/// Media arrives through a TURN server reached over TLS.
pub const RORK_STREAM_PATH_RELAY_TLS: i32 = 4;

/// The access unit is H.264.
pub const RORK_STREAM_CODEC_H264: i32 = 0;
/// The access unit is H.265.
pub const RORK_STREAM_CODEC_H265: i32 = 1;

/// The callbacks a running session makes, all on the session's own thread.
///
/// Pointers passed to a callback are valid only during that call.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RorkStreamCallbacks {
    /// Passed back as the first argument of every callback.
    pub context: *mut c_void,
    /// The session moved to a `RORK_STREAM_STATE_*` state.
    pub on_state: Option<extern "C" fn(context: *mut c_void, state: i32)>,
    /// A complete access unit in Annex B form arrived, in the `RORK_STREAM_CODEC_*` format the
    /// answer chose, with the clockwise turn in degrees that shows it upright.
    pub on_video: Option<
        extern "C" fn(
            context: *mut c_void,
            codec: i32,
            data: *const u8,
            len: usize,
            rtp_time: u64,
            keyframe: bool,
            rotation: i32,
        ),
    >,
    /// The data channel at `channel` opened.
    pub on_channel_open: Option<extern "C" fn(context: *mut c_void, channel: i32)>,
    /// The data channel at `channel` closed.
    pub on_channel_close: Option<extern "C" fn(context: *mut c_void, channel: i32)>,
    /// A message arrived on the data channel at `channel`.
    pub on_channel_data:
        Option<extern "C" fn(context: *mut c_void, channel: i32, data: *const u8, len: usize, binary: bool)>,
    /// Media started to arrive over a `RORK_STREAM_PATH_*` path, at first and after each change.
    pub on_path: Option<extern "C" fn(context: *mut c_void, path: i32)>,
    /// The session will not use `context` again. Called exactly once, last, after the start
    /// call, also when starting fails.
    pub on_release: Option<extern "C" fn(context: *mut c_void)>,
    /// The session gathered a candidate that no offer carries, given as the NUL-terminated value
    /// of its `a=candidate` line and the mid of the bundled transport's media section, for
    /// signaling that trickles it to the peer.
    pub on_local_candidate: Option<extern "C" fn(context: *mut c_void, candidate: *const c_char, mid: *const c_char)>,
}

struct CallbackHandler(RorkStreamCallbacks);

// The header makes the caller promise that `context` may be used from the session's thread.
unsafe impl Send for CallbackHandler {}

impl Drop for CallbackHandler {
    fn drop(&mut self) {
        if let Some(f) = self.0.on_release {
            f(self.0.context);
        }
    }
}

impl Handler for CallbackHandler {
    fn state(&mut self, state: State) {
        if let Some(f) = self.0.on_state {
            f(self.0.context, state as i32);
        }
    }

    fn video(&mut self, frame: VideoFrame<'_>) {
        if let Some(f) = self.0.on_video {
            let codec = match frame.codec {
                VideoCodec::H264 => RORK_STREAM_CODEC_H264,
                VideoCodec::H265 => RORK_STREAM_CODEC_H265,
            };
            f(
                self.0.context,
                codec,
                frame.data.as_ptr(),
                frame.data.len(),
                frame.rtp_time,
                frame.keyframe,
                i32::from(frame.rotation),
            );
        }
    }

    fn channel_open(&mut self, index: usize) {
        if let Some(f) = self.0.on_channel_open {
            f(self.0.context, index as i32);
        }
    }

    fn channel_close(&mut self, index: usize) {
        if let Some(f) = self.0.on_channel_close {
            f(self.0.context, index as i32);
        }
    }

    fn channel_data(&mut self, index: usize, data: &[u8], binary: bool) {
        if let Some(f) = self.0.on_channel_data {
            f(self.0.context, index as i32, data.as_ptr(), data.len(), binary);
        }
    }

    fn path(&mut self, path: Path) {
        if let Some(f) = self.0.on_path {
            let path = match path {
                Path::Direct => RORK_STREAM_PATH_DIRECT,
                Path::Relay(RelayTransport::Udp) => RORK_STREAM_PATH_RELAY_UDP,
                Path::Relay(RelayTransport::Tcp) => RORK_STREAM_PATH_RELAY_TCP,
                Path::Relay(RelayTransport::Tls) => RORK_STREAM_PATH_RELAY_TLS,
            };
            f(self.0.context, path);
        }
    }

    fn local_candidate(&mut self, candidate: &str, mid: &str) {
        if let (Some(f), Ok(candidate), Ok(mid)) =
            (self.0.on_local_candidate, CString::new(candidate), CString::new(mid))
        {
            f(self.0.context, candidate.as_ptr(), mid.as_ptr());
        }
    }
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
}

/// A session behind the C ABI.
pub struct RorkStreamSession {
    session: Session,
}

impl RorkStreamSession {
    fn result(&self, result: Result<(), Error>) -> i32 {
        match result {
            Ok(()) => RORK_STREAM_OK,
            Err(e) => self.fail(e),
        }
    }

    fn fail(&self, error: Error) -> i32 {
        let code = match error {
            Error::State(_) => RORK_STREAM_ERR_STATE,
            Error::Sdp(_) => RORK_STREAM_ERR_SDP,
            Error::Io(_) => RORK_STREAM_ERR_IO,
            Error::NoAddress => RORK_STREAM_ERR_NO_ADDRESS,
            Error::NoChannel => RORK_STREAM_ERR_NO_CHANNEL,
        };
        let text = CString::new(error.to_string().replace('\0', " ")).unwrap_or_default();
        LAST_ERROR.with(|last| *last.borrow_mut() = text);
        code
    }

    /// Keeps `reason` as the last error and returns `RORK_STREAM_ERR_ARGUMENT`.
    fn refuse(&self, reason: &str) -> i32 {
        LAST_ERROR.with(|last| *last.borrow_mut() = CString::new(reason).unwrap_or_default());
        RORK_STREAM_ERR_ARGUMENT
    }
}

unsafe fn session<'a>(ptr: *const RorkStreamSession) -> Option<&'a RorkStreamSession> {
    unsafe { ptr.as_ref() }
}

unsafe fn text<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

/// Creates a session. `interfaces` is a `RORK_STREAM_INTERFACES_*` value. With `relay_only` the
/// session uses only candidates relayed by the TURN servers it is given. With `offer_h265` the
/// video section offers H.265 ahead of H.264, as [`Config::offer_h265`] describes.
#[unsafe(no_mangle)]
pub extern "C" fn rork_stream_session_new(
    interfaces: i32,
    relay_only: bool,
    offer_h265: bool,
) -> *mut RorkStreamSession {
    let interfaces = if interfaces == RORK_STREAM_INTERFACES_LOOPBACK {
        Interfaces::Loopback
    } else {
        Interfaces::All
    };
    Box::into_raw(Box::new(RorkStreamSession {
        session: Session::new(Config {
            interfaces,
            relay_only,
            offer_h265,
        }),
    }))
}

/// Stops the session if it runs and frees it. From a callback it does not wait for the session's
/// thread, as `rork_stream_session_stop` describes.
///
/// # Safety
/// `session` comes from `rork_stream_session_new` and is not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_free(session: *mut RorkStreamSession) {
    if !session.is_null() {
        drop(unsafe { Box::from_raw(session) });
    }
}

/// The text of the last error that a call on this thread returned, valid until the next failing
/// call on the thread.
///
/// # Safety
/// `session` is a live session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_last_error(session: *const RorkStreamSession) -> *const c_char {
    match unsafe { self::session(session) } {
        Some(_) => LAST_ERROR.with(|last| last.borrow().as_ptr()),
        None => ptr::null(),
    }
}

/// Adds a TURN or STUN server. `username` and `credential` may be null.
///
/// # Safety
/// `session` is a live session and the strings are null or NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_add_ice_server(
    session: *const RorkStreamSession,
    url: *const c_char,
    username: *const c_char,
    credential: *const c_char,
) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Some(url) = (unsafe { text(url) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    s.session.add_ice_server(IceServer {
        url: url.to_owned(),
        username: unsafe { text(username) }.map(str::to_owned),
        credential: unsafe { text(credential) }.map(str::to_owned),
    });
    RORK_STREAM_OK
}

/// Adds the receive-only video section, which offers H.265 ahead of H.264 when the session was
/// created with `offer_h265`.
///
/// # Safety
/// `session` is a live session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_add_video(session: *const RorkStreamSession) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    s.result(s.session.add_video())
}

/// Adds a receive-only Opus audio section.
///
/// # Safety
/// `session` is a live session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_add_audio(session: *const RorkStreamSession) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    s.result(s.session.add_audio())
}

/// Adds a data channel and returns its index, or a negative error. A negative
/// `max_retransmits` makes the channel reliable, and one above 65535 is refused.
///
/// # Safety
/// `session` is a live session and `label` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_add_channel(
    session: *const RorkStreamSession,
    label: *const c_char,
    ordered: bool,
    max_retransmits: i32,
) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Some(label) = (unsafe { text(label) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Some(retransmits) = retransmits(max_retransmits) else {
        return s.refuse("max_retransmits is above 65535");
    };
    match s.session.add_channel(label, ordered, retransmits) {
        Ok(index) => index as i32,
        Err(e) => s.fail(e),
    }
}

/// Adds a data channel on the SCTP stream `id`, which the peer sets up on its own as well, and
/// returns its index or a negative error. `max_retransmits` works as in
/// `rork_stream_session_add_channel`, and an `id` outside 0 to 65534 is refused.
///
/// # Safety
/// `session` is a live session and `label` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_add_negotiated_channel(
    session: *const RorkStreamSession,
    label: *const c_char,
    id: i32,
    ordered: bool,
    max_retransmits: i32,
) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Some(label) = (unsafe { text(label) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Some(id) = u16::try_from(id).ok().filter(|id| *id != u16::MAX) else {
        return s.refuse("a negotiated channel's SCTP stream is outside 0 to 65534");
    };
    let Some(retransmits) = retransmits(max_retransmits) else {
        return s.refuse("max_retransmits is above 65535");
    };
    match s.session.add_negotiated_channel(label, id, ordered, retransmits) {
        Ok(index) => index as i32,
        Err(e) => s.fail(e),
    }
}

/// The retransmission limit a C caller asked for, with a negative number for none. `None` for a
/// number above 65535.
fn retransmits(max_retransmits: i32) -> Option<Option<u16>> {
    match max_retransmits {
        ..0 => Some(None),
        n => u16::try_from(n).ok().map(Some),
    }
}

/// Creates the offer and stores it in `*offer`. The caller owns the string and frees it with
/// `rork_stream_string_free`. On failure `*offer` is null.
///
/// # Safety
/// `session` is a live session and `offer` points to writable storage for one pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_create_offer(
    session: *const RorkStreamSession,
    offer: *mut *mut c_char,
) -> i32 {
    if offer.is_null() {
        return RORK_STREAM_ERR_ARGUMENT;
    }
    unsafe { *offer = ptr::null_mut() };
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    match s.session.create_offer() {
        Ok(sdp) => match CString::new(sdp) {
            Ok(sdp) => {
                unsafe { *offer = sdp.into_raw() };
                RORK_STREAM_OK
            }
            Err(_) => RORK_STREAM_ERR_SDP,
        },
        Err(e) => s.fail(e),
    }
}

/// Creates an offer that restarts ICE on a running session and stores it in `*offer`, which the
/// caller frees with `rork_stream_string_free`. Its answer goes to
/// `rork_stream_session_apply_answer`. On failure `*offer` is null. Not for use from a callback.
///
/// # Safety
/// `session` is a live session and `offer` points to writable storage for one pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_restart_ice(
    session: *const RorkStreamSession,
    relay_only: bool,
    offer: *mut *mut c_char,
) -> i32 {
    if offer.is_null() {
        return RORK_STREAM_ERR_ARGUMENT;
    }
    unsafe { *offer = ptr::null_mut() };
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    match s.session.restart_ice(relay_only) {
        Ok(sdp) => match CString::new(sdp) {
            Ok(sdp) => {
                unsafe { *offer = sdp.into_raw() };
                RORK_STREAM_OK
            }
            Err(_) => RORK_STREAM_ERR_SDP,
        },
        Err(e) => s.fail(e),
    }
}

/// Applies the remote answer.
///
/// # Safety
/// `session` is a live session and `sdp` is NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_apply_answer(
    session: *const RorkStreamSession,
    sdp: *const c_char,
) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Some(sdp) = (unsafe { text(sdp) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    s.result(s.session.apply_answer(sdp))
}

/// Adds a candidate the peer trickled, given as its `a=candidate` line or the line's value, at
/// any time after the offer. `ufrag` is the ICE username fragment of the answer it belongs to,
/// or null when the line names it or it belongs to the answer the session waits for, or the
/// latest one. An empty candidate ends the peer's candidates.
///
/// # Safety
/// `session` is a live session, `candidate` is NUL-terminated, and `ufrag` is null or
/// NUL-terminated.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_add_remote_candidate(
    session: *const RorkStreamSession,
    candidate: *const c_char,
    ufrag: *const c_char,
) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Some(candidate) = (unsafe { text(candidate) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let ufrag = if ufrag.is_null() {
        None
    } else {
        let Some(ufrag) = (unsafe { text(ufrag) }) else {
            return RORK_STREAM_ERR_ARGUMENT;
        };
        Some(ufrag)
    };
    s.result(s.session.add_remote_candidate(candidate, ufrag))
}

/// Starts the session's thread, which makes the callbacks until the session stops.
///
/// # Safety
/// `session` is a live session, and the callbacks and their context stay valid and callable
/// from another thread until `rork_stream_session_stop` or `rork_stream_session_free` returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_start(
    session: *const RorkStreamSession,
    callbacks: RorkStreamCallbacks,
) -> i32 {
    let handler = Box::new(CallbackHandler(callbacks));
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    s.result(s.session.start(handler))
}

/// Queues a message on the data channel at `channel`.
///
/// # Safety
/// `session` is a live session and `data` points to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_send(
    session: *const RorkStreamSession,
    channel: i32,
    data: *const u8,
    len: usize,
    binary: bool,
) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    let Ok(index) = usize::try_from(channel) else {
        return RORK_STREAM_ERR_NO_CHANNEL;
    };
    let bytes = match (len, data.is_null()) {
        (0, _) => &[][..],
        (_, true) => return RORK_STREAM_ERR_ARGUMENT,
        (_, false) => unsafe { slice::from_raw_parts(data, len) },
    };
    s.result(s.session.send(index, bytes, binary))
}

/// Asks the sender for a key frame.
///
/// # Safety
/// `session` is a live session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_request_keyframe(session: *const RorkStreamSession) -> i32 {
    let Some(s) = (unsafe { self::session(session) }) else {
        return RORK_STREAM_ERR_ARGUMENT;
    };
    s.result(s.session.request_keyframe())
}

/// Stops the session and waits for its thread, which makes its last callback before this
/// returns. Called from a callback, it returns at once, and the thread makes its last callbacks
/// after that callback returns. `on_release` says when the context can be freed.
///
/// # Safety
/// `session` is a live session.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_session_stop(session: *const RorkStreamSession) {
    if let Some(s) = unsafe { self::session(session) } {
        s.session.stop();
    }
}

/// Frees a string that the library returned.
///
/// # Safety
/// `string` comes from this library and is not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn rork_stream_string_free(string: *mut c_char) {
    if !string.is_null() {
        drop(unsafe { CString::from_raw(string) });
    }
}
