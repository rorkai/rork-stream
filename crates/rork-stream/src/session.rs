//! A receive-only WebRTC session: one offer, one answer, then a thread that owns the network.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use mio::net::UdpSocket;
use mio::{Events, Interest, Poll, Token, Waker};
use str0m::change::{SdpAnswer, SdpApi, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::config::DtlsVersion;
use str0m::format::Codec;
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::{Ssrc, VideoOrientation};
use str0m::{Candidate, CandidateKind, Event, IceConnectionState, Input, Output, Rtc};

use crate::nat64::Prefix;
use crate::net::{self, Interfaces};
use crate::recovery::{Admit, Recovery};
use crate::relay::{Delivery, Relay, RelayTransport, ServerUrl};

const WAKER: Token = Token(usize::MAX);

/// The first poll token of a relay's socket. Host sockets take the tokens below it.
const RELAY_TOKENS: usize = 1 << 20;

/// The shortest gap between two key frame requests the session sends on its own. RFC 4585
/// section 3.5 leaves the rate to the receiver, and a sender's encoder can only answer so fast.
const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(300);

/// The H.264 payload types the session offers, as str0m 0.26 enables them: payload type, its
/// retransmission payload type, packetization mode 1, and profile_idc with its constraint flags.
const H264_FORMATS: [(u8, u8, bool, u32); 7] = [
    (127, 121, true, 0x4200),
    (125, 107, false, 0x4200),
    (108, 109, true, 0x42e0),
    (124, 120, false, 0x42e0),
    (123, 119, true, 0x4d00),
    (35, 36, false, 0x4d00),
    (114, 115, true, 0x6400),
];

/// The highest H.264 level the session says it decodes, 5.2. str0m 0.26 offers 3.1, which allows
/// at most 3,600 macroblocks a frame (ITU-T H.264 table A-1). A 720×1566 portrait phone screen is
/// 45×98, or 4,410, so it needs a higher level at any frame rate.
const H264_LEVEL: u32 = 0x34;

/// The H.265 payload type the session offers and its retransmission payload type, the numbers
/// str0m 0.26 gives H.265 by default.
const H265_FORMAT: (u8, u8) = (102, 103);

/// The H.265 Main profile, main tier and level 6.0 (`level-id` 180, ITU-T H.265 annex A), which
/// is what Chrome offers.
const H265_PROFILE_TIER_LEVEL: (u8, u8, u8) = (1, 0, 180);

/// How long `stop` lets the closing messages go out before it gives up on them.
const CLOSE_DRAIN: Duration = Duration::from_millis(200);

/// Settings that hold for the whole session.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The local addresses to gather host candidates on.
    pub interfaces: Interfaces,
    /// Whether to use only relayed candidates, as `iceTransportPolicy: "relay"` does (W3C WebRTC
    /// section 4.2.1). A caller turns it on to reconnect through a relay after the direct path
    /// failed, and it hides the local addresses from the peer.
    pub relay_only: bool,
    /// Whether the video section offers H.265 ahead of H.264. The order states a preference, and
    /// the sender's answer picks the format, so read it from each frame's `codec`. Without it the
    /// section offers H.264 alone. str0m 0.26 ends an H.265 access unit where a fragmented NAL unit
    /// ends, so a picture with any NAL unit after a fragmented one, such as a second slice or a
    /// suffix SEI, arrives in parts. Turn it on for senders that end each picture with its only
    /// slice, as libwebrtc does with VideoToolbox.
    pub offer_h265: bool,
}

/// A TURN or STUN server as given in an `RTCIceServer` (W3C WebRTC section 4.2.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServer {
    /// A `turn:`, `turns:` or `stun:` URL (RFC 7065, RFC 7064).
    pub url: String,
    /// The long-term credential's user name, if the server needs one.
    pub username: Option<String>,
    /// The long-term credential's password, if the server needs one.
    pub credential: Option<String>,
}

/// The way media reaches the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// Straight from the peer to a host candidate.
    Direct,
    /// Through a TURN server, reached over the given transport.
    Relay(RelayTransport),
}

/// Where the session is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum State {
    /// ICE is sending connectivity checks.
    Checking = 1,
    /// A candidate pair works. DTLS has not finished yet.
    IceConnected = 2,
    /// DTLS is done, so media and data channels can flow.
    Connected = 3,
    /// The selected pair stopped answering. ICE keeps checking and may come back.
    Disconnected = 4,
    /// The session ended, after `stop` or because the peer closed it.
    Closed = 5,
    /// The session has no path left to the peer, because it has no direct path and every relay
    /// failed. `Closed` follows.
    Failed = 6,
}

/// A video coding format the session offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum VideoCodec {
    /// H.264, ITU-T H.264.
    H264 = 0,
    /// H.265, also called HEVC, ITU-T H.265.
    H265 = 1,
}

/// One access unit, ready for a decoder.
#[derive(Debug)]
pub struct VideoFrame<'a> {
    /// The coding format the answer chose, which says how to read `data`.
    pub codec: VideoCodec,
    /// The NAL units in Annex B form, each after a four-byte start code (ITU-T H.264 and H.265
    /// Annex B).
    pub data: &'a [u8],
    /// The RTP timestamp on the 90 kHz clock, extended to 64 bits so it never wraps.
    pub rtp_time: u64,
    /// Whether the access unit holds a picture that decoding can start from, an IDR picture in
    /// H.264 and an IRAP picture in H.265. When the session resumes at an H.265 CRA picture it
    /// drops the RASL pictures that lead it, because they may refer to pictures before it.
    pub keyframe: bool,
    /// How far to turn the picture clockwise to show it upright, as 0, 90, 180 or 270 degrees.
    /// It comes from the sender's video orientation header extension (3GPP TS 26.114 section
    /// 7.4.5). A sender need not repeat it on every frame, so this is the last value the RTP
    /// stream gave, and 0 until it gives one.
    pub rotation: u16,
}

/// Receives what a running session produces. Every call comes from the session's thread.
pub trait Handler: Send + 'static {
    /// The session moved to `state`.
    fn state(&mut self, state: State);
    /// A complete access unit arrived. After a gap the session holds frames back until the next
    /// key frame, so every frame passed here decodes.
    fn video(&mut self, frame: VideoFrame<'_>);
    /// The data channel at `index`, in the order of `add_channel`, opened.
    fn channel_open(&mut self, index: usize);
    /// The data channel at `index` closed.
    fn channel_close(&mut self, index: usize);
    /// A message arrived on the data channel at `index`.
    fn channel_data(&mut self, index: usize, data: &[u8], binary: bool);
    /// Media started to arrive over `path`, at first and after each change of path.
    fn path(&mut self, path: Path) {
        let _ = path;
    }
    /// The session gathered a candidate that no offer carries, a relayed one or a host one bound
    /// at an ICE restart. `candidate` is the value of its `a=candidate` line (RFC 8839 section
    /// 5.1), for signaling that trickles candidates to the peer (RFC 8838), and names the ICE
    /// username fragment of the offer it belongs to. `mid` is the media section of the bundled
    /// transport, the first one the answer's `BUNDLE` group names (RFC 9143 section 7.2). A peer
    /// that answers checks from any address, as an ICE lite one does, does not need it.
    fn local_candidate(&mut self, candidate: &str, mid: &str) {
        let _ = (candidate, mid);
    }
}

/// What went wrong in a call on [`Session`].
#[derive(Debug)]
pub enum Error {
    /// The call does not fit the session's current step, such as an answer before an offer.
    State(&'static str),
    /// The SDP did not parse or did not match the offer.
    Sdp(String),
    /// A socket could not be opened or polled.
    Io(io::Error),
    /// No local address was usable for a host candidate.
    NoAddress,
    /// The data channel index is not one that `add_channel` returned.
    NoChannel,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::State(s) => write!(f, "{s}"),
            Error::Sdp(s) => write!(f, "SDP: {s}"),
            Error::Io(e) => write!(f, "I/O: {e}"),
            Error::NoAddress => write!(f, "no usable local address"),
            Error::NoChannel => write!(f, "no such data channel"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

enum Command {
    Send {
        index: usize,
        data: Vec<u8>,
        binary: bool,
    },
    RequestKeyframe,
    /// The peer trickled a candidate.
    Candidate(Trickled),
    Stop,
    /// A lookup of the TURN server at this index in the relay list finished. `generation`
    /// counts the ICE restarts before the lookup started, so a late one from an earlier network
    /// is dropped.
    Resolved {
        generation: usize,
        relay: usize,
        addresses: Vec<SocketAddr>,
    },
    /// The network has a NAT64 behind each of these prefixes.
    Nat64 {
        generation: usize,
        prefixes: Vec<Prefix>,
    },
    /// Make an offer that restarts ICE.
    Restart {
        relay_only: bool,
        reply: mpsc::Sender<Result<String, Error>>,
    },
    /// Take the answer to the restart offer.
    Answer {
        sdp: String,
        reply: mpsc::Sender<Result<(), Error>>,
    },
}

enum Section {
    Video,
    Audio,
    Channel(ChannelConfig),
}

impl Section {
    fn channel(&self) -> Option<&ChannelConfig> {
        match self {
            Section::Channel(config) => Some(config),
            _ => None,
        }
    }
}

struct Setup {
    rtc: Rtc,
    sections: Vec<Section>,
    sockets: Vec<UdpSocket>,
    offered: bool,
    pending: Option<SdpPendingOffer>,
    answered: bool,
    // The peer's IPv4 UDP candidates, from the answer or trickled, which an IPv6-only network
    // reaches only through NAT64.
    remote_v4: Vec<RemoteV4>,
    remote_ufrags: Vec<String>,
    bundle_mid: String,
    early: Vec<Trickled>,
    video: Option<Mid>,
    channels: Vec<ChannelId>,
}

struct Running {
    channel_count: usize,
    commands: mpsc::Sender<Command>,
    waker: Arc<Waker>,
}

enum Step {
    Setup(Box<Setup>),
    Running(Running),
    Stopped,
}

/// A receive-only peer that offers, takes the answer, and runs ICE as the controlling agent.
///
/// The caller adds media and data channels in the order the remote side expects, creates the
/// offer, carries it to the remote side, applies the answer and starts the session. Signaling
/// is the caller's.
pub struct Session {
    config: Config,
    ice_servers: Mutex<Vec<IceServer>>,
    step: Mutex<Step>,
    worker: OnceLock<ThreadId>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Session {
    /// Creates a session that has not offered anything yet.
    pub fn new(config: Config) -> Session {
        let mut builder = Rtc::builder().clear_codecs().set_dtls_version(DtlsVersion::Auto);
        if config.offer_h265 {
            let (pt, resend) = H265_FORMAT;
            let (profile, tier, level) = H265_PROFILE_TIER_LEVEL;
            builder
                .codec_config()
                .add_h265(pt.into(), Some(resend.into()), profile, tier, level);
        }
        for (pt, resend, mode, profile) in H264_FORMATS {
            builder
                .codec_config()
                .add_h264(pt.into(), Some(resend.into()), mode, profile << 8 | H264_LEVEL);
        }
        let rtc = builder.enable_opus(true, false).build(Instant::now());
        Session {
            config,
            ice_servers: Mutex::new(Vec::new()),
            step: Mutex::new(Step::Setup(Box::new(Setup {
                rtc,
                sections: Vec::new(),
                sockets: Vec::new(),
                offered: false,
                pending: None,
                answered: false,
                remote_v4: Vec::new(),
                remote_ufrags: Vec::new(),
                bundle_mid: String::new(),
                early: Vec::new(),
                video: None,
                channels: Vec::new(),
            }))),
            worker: OnceLock::new(),
            thread: Mutex::new(None),
        }
    }

    /// Adds a TURN server, which the session allocates a relayed candidate on once it starts. A
    /// `stun:` server is kept but not used, because a server-reflexive candidate adds nothing for
    /// a peer that answers checks from any address it sees. The list is fixed at
    /// [`start`](Session::start), and ICE restarts use it as it was then.
    pub fn add_ice_server(&self, server: IceServer) {
        self.ice_servers.lock().unwrap().push(server);
    }

    /// The servers added so far.
    pub fn ice_servers(&self) -> Vec<IceServer> {
        self.ice_servers.lock().unwrap().clone()
    }

    /// Adds a receive-only video section to the offer, with H.265 ahead of H.264 when
    /// [`Config::offer_h265`] is on. A session takes one.
    pub fn add_video(&self) -> Result<(), Error> {
        self.with_unoffered(|setup| {
            if setup.sections.iter().any(|s| matches!(s, Section::Video)) {
                return Err(Error::State("the session already has a video section"));
            }
            setup.sections.push(Section::Video);
            Ok(())
        })
    }

    /// Adds a receive-only Opus audio section to the offer. Its packets are not passed on.
    pub fn add_audio(&self) -> Result<(), Error> {
        self.with_unoffered(|setup| {
            setup.sections.push(Section::Audio);
            Ok(())
        })
    }

    /// Adds a data channel and returns its index. With `max_retransmits` the channel gives up on
    /// a message after that many retransmissions (RFC 8831 section 6.1). Every channel shares one
    /// application section, which the offer lists where the first channel was added.
    pub fn add_channel(&self, label: &str, ordered: bool, max_retransmits: Option<u16>) -> Result<usize, Error> {
        self.push_channel(label, ordered, max_retransmits, None)
    }

    /// Adds a data channel on the SCTP stream `id` and returns its index, for a peer that sets up
    /// the same channel on its own instead of waiting for it to be announced, as `negotiated:
    /// true` does in a browser (W3C WebRTC section 6.1). Both sides agree on the id, the order
    /// and the retransmissions beforehand, and the label is never sent. Stream 65535 is reserved.
    /// The id has to be below the number of streams the peer allows when SCTP starts (RFC 4960
    /// section 5.1.1), which the session cannot see. A channel above it still opens, and the
    /// peer drops what is sent on it.
    pub fn add_negotiated_channel(
        &self,
        label: &str,
        id: u16,
        ordered: bool,
        max_retransmits: Option<u16>,
    ) -> Result<usize, Error> {
        self.push_channel(label, ordered, max_retransmits, Some(id))
    }

    fn push_channel(
        &self,
        label: &str,
        ordered: bool,
        max_retransmits: Option<u16>,
        negotiated: Option<u16>,
    ) -> Result<usize, Error> {
        self.with_unoffered(|setup| {
            if let Some(id) = negotiated {
                if id == u16::MAX {
                    return Err(Error::State("SCTP stream 65535 is reserved"));
                }
                let taken = |s: &Section| matches!(s, Section::Channel(c) if c.negotiated == Some(id));
                if setup.sections.iter().any(taken) {
                    return Err(Error::State("the session already has a channel on that SCTP stream"));
                }
            }
            let reliability = match max_retransmits {
                Some(retransmits) => Reliability::MaxRetransmits { retransmits },
                None => Reliability::Reliable,
            };
            setup.sections.push(Section::Channel(ChannelConfig {
                label: label.to_owned(),
                ordered,
                reliability,
                negotiated,
                ..ChannelConfig::default()
            }));
            Ok(setup
                .sections
                .iter()
                .filter(|s| matches!(s, Section::Channel(_)))
                .count()
                - 1)
        })
    }

    /// Binds a socket on every local address and returns the offer with those host candidates.
    ///
    /// Relayed candidates come after `start`, through the handler's
    /// [`local_candidate`](Handler::local_candidate) for signaling that trickles them. A peer that
    /// answers checks rather than sends its own, such as an ICE lite one, learns them from the
    /// checks that arrive from them instead (RFC 8445 section 7.3.1.3), so for it the offer is
    /// complete when it returns.
    pub fn create_offer(&self) -> Result<String, Error> {
        let interfaces = self.config.interfaces;
        let relay_only = self.config.relay_only;
        let has_relay = self.ice_servers().iter().any(|s| ServerUrl::parse(&s.url).is_some());
        self.with_unoffered(|setup| {
            if setup.sections.is_empty() {
                return Err(Error::State("the offer has no media and no data channel"));
            }
            let addresses = if relay_only {
                Vec::new()
            } else {
                net::local_addresses(interfaces)?
            };
            for ip in addresses {
                let Ok(socket) = net::bind(ip) else { continue };
                let addr = socket.local_addr()?;
                let Ok(candidate) = Candidate::host(addr, "udp") else {
                    continue;
                };
                setup.rtc.add_local_candidate(candidate);
                setup.sockets.push(socket);
            }
            if setup.sockets.is_empty() && !has_relay {
                return Err(Error::NoAddress);
            }
            setup.offered = true;
            let mut api = setup.rtc.sdp_api();
            let sections = std::mem::take(&mut setup.sections);
            let mut channels = Some(sections.iter().filter_map(Section::channel).cloned().collect());
            for section in &sections {
                match section {
                    Section::Video => {
                        setup.video = Some(api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None));
                    }
                    Section::Audio => {
                        api.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
                    }
                    Section::Channel(_) => {
                        if let Some(channels) = channels.take() {
                            setup.channels = add_channels(&mut api, channels);
                        }
                    }
                }
            }
            let (offer, pending) = api
                .apply()
                .ok_or(Error::State("the offer has no media and no data channel"))?;
            setup.pending = Some(pending);
            Ok(offer.to_sdp_string())
        })
    }

    /// Applies the remote side's answer to the offer, or to the offer from
    /// [`restart_ice`](Session::restart_ice) once the session runs.
    pub fn apply_answer(&self, sdp: &str) -> Result<(), Error> {
        if matches!(*self.step.lock().unwrap(), Step::Running(_)) {
            return self.ask(|reply| Command::Answer {
                sdp: sdp.to_owned(),
                reply,
            });
        }
        self.with_setup(|setup| {
            if setup.pending.is_none() {
                return Err(Error::State("there is no offer to answer"));
            }
            let answer = SdpAnswer::from_sdp_string(sdp).map_err(|e| Error::Sdp(e.to_string()))?;
            let pending = setup.pending.take().expect("checked above");
            let early = std::mem::take(&mut setup.early);
            setup
                .rtc
                .sdp_api()
                .accept_answer(pending, answer)
                .map_err(|e| Error::Sdp(e.to_string()))?;
            setup.answered = true;
            setup.remote_v4.extend(ipv4_candidates(sdp));
            setup.remote_ufrags = ice_ufrag(sdp).into_iter().collect();
            setup.bundle_mid = bundle_mid(sdp).unwrap_or_default().to_owned();
            let ufrag = setup.remote_ufrags.last().cloned();
            for trickled in early {
                if trickled.fits(ufrag.as_deref()) {
                    setup.rtc.add_remote_candidate(trickled.candidate);
                    setup.remote_v4.extend(trickled.v4);
                }
            }
            Ok(())
        })
    }

    /// Adds a candidate the peer trickled (RFC 8838), given as its `a=candidate` line or the
    /// line's value, at any time after the offer, before or after `start`. An empty one, or
    /// `end-of-candidates`, ends the peer's candidates and changes nothing.
    ///
    /// The candidate belongs to the answer whose ICE username fragment is `ufrag`, as an
    /// `RTCIceCandidate`'s `usernameFragment` names it, or else the `ufrag` the line carries.
    /// One that names neither belongs to the answer the session waits for, or to the latest one
    /// when it waits for none. A candidate that comes before its answer is kept until the answer
    /// is applied, and one whose answer an ICE restart replaced is dropped. An IPv4 UDP
    /// candidate gets an IPv6 copy under the network's NAT64 prefix, as one in the answer does.
    /// A candidate whose address is a host name, such as the mDNS name (RFC 8828) a browser
    /// gives for a host address, is refused, because the session does not resolve names.
    pub fn add_remote_candidate(&self, candidate: &str, ufrag: Option<&str>) -> Result<(), Error> {
        let line = candidate.trim();
        let value = line.strip_prefix("a=").unwrap_or(line);
        if value.is_empty() || value == "end-of-candidates" {
            return Ok(());
        }
        if value
            .split_whitespace()
            .nth(4)
            .is_some_and(|address| address.parse::<IpAddr>().is_err())
        {
            return Err(Error::Sdp(
                "the candidate's address is a host name, which the session does not resolve".into(),
            ));
        }
        let mut parsed = Candidate::from_sdp_string(value).map_err(|e| Error::Sdp(e.to_string()))?;
        if let Some(ufrag) = ufrag {
            if parsed.ufrag().is_some_and(|own| own != ufrag) {
                return Err(Error::Sdp("the candidate names another ufrag".into()));
            }
            parsed.set_ufrag(ufrag);
        }
        let trickled = Trickled {
            candidate: parsed,
            v4: RemoteV4::parse(value.strip_prefix("candidate:").unwrap_or(value)),
        };
        if let Step::Setup(setup) = &mut *self.step.lock().unwrap() {
            if !setup.offered {
                return Err(Error::State("create the offer before adding the peer's candidates"));
            }
            if !setup.answered {
                setup.early.push(trickled);
            } else if trickled.fits(setup.remote_ufrags.last().map(String::as_str)) {
                setup.rtc.add_remote_candidate(trickled.candidate);
                setup.remote_v4.extend(trickled.v4);
            }
            return Ok(());
        }
        self.command(Command::Candidate(trickled))
    }

    /// Starts the thread that runs ICE, DTLS, SRTP and SCTP and calls `handler`.
    pub fn start(&self, mut handler: Box<dyn Handler>) -> Result<(), Error> {
        let mut step = self.step.lock().unwrap();
        let Step::Setup(setup) = &*step else {
            return Err(Error::State("the session already started"));
        };
        if !setup.answered {
            return Err(Error::State("apply an answer before starting"));
        }
        let Step::Setup(setup) = std::mem::replace(&mut *step, Step::Stopped) else {
            unreachable!()
        };
        let mut setup = *setup;
        let channel_count = setup.channels.len();
        let poll = Poll::new()?;
        for (i, socket) in setup.sockets.iter_mut().enumerate() {
            poll.registry().register(socket, Token(i), Interest::READABLE)?;
        }
        let waker = Arc::new(Waker::new(poll.registry(), WAKER)?);
        let (commands, inbox) = mpsc::channel();
        let servers = self.ice_servers();
        let interfaces = self.config.interfaces;
        let wake = (commands.clone(), waker.clone());
        let thread = std::thread::Builder::new()
            .name("stream-session".into())
            .spawn(move || {
                let mut io = Loop::new(setup, poll, inbox, wake, servers, interfaces);
                io.look_up_relays();
                io.look_up_nat64();
                io.run(handler.as_mut());
            })?;
        let _ = self.worker.set(thread.thread().id());
        *step = Step::Running(Running {
            channel_count,
            commands,
            waker,
        });
        *self.thread.lock().unwrap() = Some(thread);
        Ok(())
    }

    /// Returns an offer that restarts ICE (RFC 8445 section 9), for after the network changed or
    /// the path failed. Media keeps flowing on the old path until the answer goes to
    /// [`apply_answer`](Session::apply_answer). The session then binds sockets on the addresses
    /// the host has at that moment, unless `relay_only`, allocates on every TURN server again
    /// and checks the new pairs.
    ///
    /// The offer has no candidates. Once the answer is applied, the handler's
    /// [`local_candidate`](Handler::local_candidate) reports each one as the session gathers it,
    /// and a peer that answers checks, as an ICE lite one does, learns them from the checks that
    /// arrive. Calling it again before the answer returns the same offer, so an answer that
    /// arrives late still fits, and only `relay_only` changes.
    pub fn restart_ice(&self, relay_only: bool) -> Result<String, Error> {
        self.ask(|reply| Command::Restart { relay_only, reply })
    }

    /// Queues a message on the data channel at `index`. A message that finds the channel closed
    /// or its buffer full is dropped, as an unreliable channel would drop it.
    pub fn send(&self, index: usize, data: &[u8], binary: bool) -> Result<(), Error> {
        if let Step::Running(running) = &*self.step.lock().unwrap()
            && index >= running.channel_count
        {
            return Err(Error::NoChannel);
        }
        self.command(Command::Send {
            index,
            data: data.to_vec(),
            binary,
        })
    }

    /// Asks the sender for a key frame with a Picture Loss Indication (RFC 4585 section 6.3.1).
    pub fn request_keyframe(&self) -> Result<(), Error> {
        self.command(Command::RequestKeyframe)
    }

    /// Ends the session and waits for its thread, which makes its last call, `Closed`, before
    /// this returns. Called from a handler method, it returns at once instead, and the thread ends
    /// after that method returns.
    pub fn stop(&self) {
        let previous = std::mem::replace(&mut *self.step.lock().unwrap(), Step::Stopped);
        if let Step::Running(running) = previous {
            let _ = running.commands.send(Command::Stop);
            let _ = running.waker.wake();
        }
        if self.on_worker() {
            return;
        }
        // Holding the lock while joining makes a concurrent `stop` wait for the thread too.
        let mut thread = self.thread.lock().unwrap();
        if let Some(thread) = thread.take() {
            let _ = thread.join();
        }
    }

    /// Whether the caller is the session's thread, in a handler method. `start` records the
    /// thread before it lets go of the step's lock.
    fn on_worker(&self) -> bool {
        self.worker.get() == Some(&std::thread::current().id())
    }

    fn command(&self, command: Command) -> Result<(), Error> {
        let step = self.step.lock().unwrap();
        let Step::Running(running) = &*step else {
            return Err(Error::State("the session is not running"));
        };
        running
            .commands
            .send(command)
            .map_err(|_| Error::State("the session ended"))?;
        running.waker.wake()?;
        Ok(())
    }

    /// Sends a command that the session's thread answers, and waits for the answer.
    fn ask<T>(&self, command: impl FnOnce(mpsc::Sender<Result<T, Error>>) -> Command) -> Result<T, Error> {
        // `start` holds the step's lock until the worker is recorded, so a handler that calls in
        // from the first callback waits here and is then recognized.
        if matches!(*self.step.lock().unwrap(), Step::Running(_)) && self.on_worker() {
            return Err(Error::State("call this from outside the handler"));
        }
        let (reply, answer) = mpsc::channel();
        self.command(command(reply))?;
        answer.recv().map_err(|_| Error::State("the session ended"))?
    }

    fn with_unoffered<T>(&self, f: impl FnOnce(&mut Setup) -> Result<T, Error>) -> Result<T, Error> {
        self.with_setup(|setup| {
            if setup.offered {
                return Err(Error::State("the session already offered"));
            }
            f(setup)
        })
    }

    fn with_setup<T>(&self, f: impl FnOnce(&mut Setup) -> Result<T, Error>) -> Result<T, Error> {
        match &mut *self.step.lock().unwrap() {
            Step::Setup(setup) => f(setup),
            _ => Err(Error::State("the session already started")),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Loop {
    rtc: Rtc,
    sockets: Vec<UdpSocket>,
    addresses: Vec<SocketAddr>,
    relays: Vec<Relay>,
    remote_v4: Vec<RemoteV4>,
    // Every ICE username fragment the peer has used, which an answer to a restart must not reuse.
    remote_ufrags: Vec<String>,
    bundle_mid: String,
    // Candidates the peer trickled for a restart offer that has no answer yet.
    later: Vec<Trickled>,
    // The relayed candidate each relay added, withdrawn from ICE when the relay fails.
    relayed: Vec<Option<Candidate>>,
    deliveries: VecDeque<(usize, Delivery)>,
    // The path of the last packet handed to str0m, which is where the media it accepts came from.
    input_path: Option<Path>,
    path: Option<Path>,
    poll: Poll,
    inbox: mpsc::Receiver<Command>,
    // Where lookup threads send their results, and the waker that tells the poll they did.
    commands: mpsc::Sender<Command>,
    waker: Arc<Waker>,
    servers: Vec<IceServer>,
    interfaces: Interfaces,
    generation: usize,
    restart: Option<PendingRestart>,
    video: Option<Mid>,
    channels: Vec<ChannelId>,
    recovery: Recovery,
    last_keyframe_request: Option<Instant>,
    rotation: Rotation,
    state: Option<State>,
    dtls_connected: bool,
    // The NAT64 prefixes found on this network, and whether a lookup for them has started.
    nat64: Vec<Prefix>,
    nat64_asked: bool,
    // Candidates gathered since the handler last heard of them.
    gathered: Vec<String>,
}

impl Loop {
    fn new(
        setup: Setup,
        poll: Poll,
        inbox: mpsc::Receiver<Command>,
        (commands, waker): (mpsc::Sender<Command>, Arc<Waker>),
        servers: Vec<IceServer>,
        interfaces: Interfaces,
    ) -> Loop {
        let addresses = setup
            .sockets
            .iter()
            .map(|s| s.local_addr().expect("bound socket"))
            .collect();
        let relays = relays_for(&servers, Instant::now());
        Loop {
            commands,
            waker,
            servers,
            interfaces,
            generation: 0,
            restart: None,
            relayed: vec![None; relays.len()],
            rtc: setup.rtc,
            remote_v4: setup.remote_v4,
            remote_ufrags: setup.remote_ufrags,
            bundle_mid: setup.bundle_mid,
            later: Vec::new(),
            sockets: setup.sockets,
            addresses,
            relays,
            deliveries: VecDeque::new(),
            input_path: None,
            path: None,
            poll,
            inbox,
            video: setup.video,
            channels: setup.channels,
            recovery: Recovery::new(),
            last_keyframe_request: None,
            rotation: Rotation::default(),
            state: None,
            dtls_connected: false,
            nat64: Vec::new(),
            nat64_asked: false,
            gathered: Vec::new(),
        }
    }

    fn run(&mut self, handler: &mut dyn Handler) {
        self.serve(handler);
        for relay in &mut self.relays {
            relay.close(Instant::now());
        }
    }

    fn serve(&mut self, handler: &mut dyn Handler) {
        self.set_state(handler, State::Checking);
        let mut events = Events::with_capacity(16);
        let mut ready = Vec::new();
        let mut buf = vec![0u8; 2048];
        // str0m needs a full drain to `Output::Timeout` after every input, write or request
        // (str0m 0.26 crate documentation, "Sans-IO"), so each mutation below is followed by one.
        let Some(mut deadline) = self.drain(handler) else {
            return self.set_state(handler, State::Closed);
        };
        loop {
            while let Ok(command) = self.inbox.try_recv() {
                match command {
                    Command::Send { index, data, binary } => {
                        if let Some(mut channel) = self.channels.get(index).and_then(|id| self.rtc.channel(*id)) {
                            let _ = channel.write(binary, &data);
                        }
                    }
                    Command::RequestKeyframe => self.request_keyframe(Instant::now(), true),
                    Command::Candidate(trickled) => {
                        let current = self.remote_ufrags.last().map(String::as_str);
                        let other = trickled.candidate.ufrag().is_none_or(|ufrag| Some(ufrag) != current);
                        if self.restart.is_some() && other {
                            self.later.push(trickled);
                        } else if trickled.fits(current) && self.add_trickled(trickled, handler).is_none() {
                            return self.set_state(handler, State::Closed);
                        }
                    }
                    Command::Stop => return self.close(handler),
                    Command::Resolved { generation, .. } | Command::Nat64 { generation, .. }
                        if generation != self.generation => {}
                    Command::Resolved { relay, addresses, .. } => {
                        let mut out = Vec::new();
                        if let Some(r) = self.relays.get_mut(relay) {
                            r.connect(&addresses, self.poll.registry(), Instant::now(), &mut out);
                        }
                        self.deliveries.extend(out.into_iter().map(|d| (relay, d)));
                    }
                    Command::Restart { relay_only, reply } if relay_only && !self.has_relays() => {
                        let _ = reply.send(Err(Error::NoAddress));
                    }
                    Command::Restart { relay_only, reply } if self.restart.is_some() => {
                        let restart = self.restart.as_mut().expect("checked above");
                        restart.relay_only = relay_only;
                        let _ = reply.send(Ok(restart.offer.clone()));
                    }
                    Command::Restart { relay_only, reply } => {
                        let mut api = self.rtc.sdp_api();
                        api.ice_restart(false);
                        let offer = api.apply().map(|(offer, pending)| {
                            let offer = offer.to_sdp_string();
                            self.restart = Some(PendingRestart {
                                pending,
                                offer: offer.clone(),
                                relay_only,
                            });
                            offer
                        });
                        let _ = reply.send(offer.ok_or(Error::State("the session has nothing to offer")));
                    }
                    Command::Answer { sdp, reply } => {
                        let later = self.finish_restart(&sdp);
                        let (result, later) = match later {
                            Ok(later) => (Ok(()), later),
                            Err(e) => (Err(e), Vec::new()),
                        };
                        let _ = reply.send(result);
                        for trickled in later {
                            if self.add_trickled(trickled, handler).is_none() {
                                return self.set_state(handler, State::Closed);
                            }
                        }
                    }
                    Command::Nat64 { prefixes, .. } => {
                        let candidates = prefixes
                            .iter()
                            .flat_map(|p| self.remote_v4.iter().filter_map(|r| r.through(*p)))
                            .collect::<Vec<_>>();
                        self.nat64 = prefixes;
                        for candidate in candidates {
                            self.rtc.add_remote_candidate(candidate);
                            if self.drain(handler).is_none() {
                                return self.set_state(handler, State::Closed);
                            }
                        }
                    }
                }
                let Some(next) = self.drain(handler) else {
                    return self.set_state(handler, State::Closed);
                };
                deadline = next;
            }

            let timeout = deadline.saturating_duration_since(Instant::now());
            if let Err(e) = self.poll.poll(&mut events, Some(timeout))
                && e.kind() != io::ErrorKind::Interrupted
            {
                return self.set_state(handler, State::Closed);
            }
            ready.clear();
            ready.extend(events.iter().map(|e| e.token().0));
            for &token in &ready {
                let Some(relay) = token.checked_sub(RELAY_TOKENS).filter(|r| *r < self.relays.len()) else {
                    continue;
                };
                let mut out = Vec::new();
                self.relays[relay].ready(self.poll.registry(), Instant::now(), &mut out);
                self.deliveries.extend(out.into_iter().map(|d| (relay, d)));
                let Some(next) = self.drain(handler) else {
                    return self.set_state(handler, State::Closed);
                };
                deadline = next;
            }
            ready.retain(|i| *i < self.sockets.len());
            for &i in &ready {
                loop {
                    let (n, source) = match self.sockets[i].recv_from(&mut buf) {
                        Ok(received) => received,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    let Ok(receive) = Receive::new(Protocol::Udp, source, self.addresses[i], &buf[..n]) else {
                        continue;
                    };
                    self.input_path = Some(Path::Direct);
                    let _ = self.rtc.handle_input(Input::Receive(Instant::now(), receive));
                    let Some(next) = self.drain(handler) else {
                        return self.set_state(handler, State::Closed);
                    };
                    deadline = next;
                }
            }
            let now = Instant::now();
            let mut relays_ran = false;
            for (i, relay) in self.relays.iter_mut().enumerate() {
                if relay.deadline().is_some_and(|at| at <= now) {
                    let mut out = Vec::new();
                    relay.timeout(self.poll.registry(), now, &mut out);
                    self.deliveries.extend(out.into_iter().map(|d| (i, d)));
                    relays_ran = true;
                }
            }
            if now >= deadline || relays_ran {
                if now >= deadline {
                    let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
                }
                let Some(next) = self.drain(handler) else {
                    return self.set_state(handler, State::Closed);
                };
                deadline = next;
            }
            if self.stranded() {
                self.set_state(handler, State::Failed);
                return self.set_state(handler, State::Closed);
            }
        }
    }

    /// Sends DTLS close_notify and the SCTP shutdown, so the sender learns at once that the
    /// viewer left, then reports `Closed`.
    fn close(&mut self, handler: &mut dyn Handler) {
        let closed = self.rtc.close().is_ok();
        if closed {
            let limit = Instant::now() + CLOSE_DRAIN;
            while let Some(deadline) = self.drain(handler) {
                let now = Instant::now();
                if now >= limit {
                    break;
                }
                std::thread::sleep(deadline.min(limit).saturating_duration_since(now));
                let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
            }
        }
        self.set_state(handler, State::Closed);
    }

    /// Starts a lookup of every TURN server's name on a thread of its own, so a slow resolver
    /// never holds up the direct path. Each lookup comes back as `Command::Resolved`.
    fn look_up_relays(&self) {
        let generation = self.generation;
        for (relay, r) in self.relays.iter().enumerate() {
            let (host, port) = (r.url.host.clone(), r.url.port);
            let (commands, waker) = (self.commands.clone(), self.waker.clone());
            let _ = std::thread::Builder::new()
                .name("stream-turn-lookup".into())
                .spawn(move || {
                    let mut addresses: Vec<SocketAddr> = (host.as_str(), port)
                        .to_socket_addrs()
                        .map(Iterator::collect)
                        .unwrap_or_default();
                    // A server named by an IPv4 address, or by a name without DNS64, is reached
                    // through NAT64 from a network with no IPv4 route.
                    if !addresses.iter().any(|a| a.is_ipv6() || routable(*a)) {
                        let synthesized = Prefix::discover()
                            .into_iter()
                            .flat_map(|p| {
                                addresses.iter().filter_map(move |a| match a.ip() {
                                    IpAddr::V4(v4) => Some(SocketAddr::new(p.synthesize(v4).into(), a.port())),
                                    IpAddr::V6(_) => None,
                                })
                            })
                            .collect::<Vec<_>>();
                        addresses.extend(synthesized);
                    }
                    let resolved = Command::Resolved {
                        generation,
                        relay,
                        addresses,
                    };
                    if commands.send(resolved).is_ok() {
                        let _ = waker.wake();
                    }
                });
        }
    }

    /// Looks for a NAT64 prefix on a thread of its own, once per network, when the session has
    /// an IPv6 address and the peer offers IPv4 candidates, which only NAT64 lets it reach from
    /// an IPv6-only network. A prefix found comes back as `Command::Nat64`.
    fn look_up_nat64(&mut self) {
        if self.nat64_asked || self.remote_v4.is_empty() || !self.addresses.iter().any(SocketAddr::is_ipv6) {
            return;
        }
        self.nat64_asked = true;
        let (commands, waker, generation) = (self.commands.clone(), self.waker.clone(), self.generation);
        let _ = std::thread::Builder::new()
            .name("stream-nat64-lookup".into())
            .spawn(move || {
                let prefixes = Prefix::discover();
                if !prefixes.is_empty() && commands.send(Command::Nat64 { generation, prefixes }).is_ok() {
                    let _ = waker.wake();
                }
            });
    }

    /// Takes the answer to the restart offer. str0m drops the old candidates as it takes it, so
    /// the session binds new sockets on the host's addresses as they are now and allocates on
    /// every TURN server again. Without an address or a TURN server it keeps the old path and
    /// the offer, so the answer can be applied again once the network is back. Returns the
    /// candidates the peer trickled for this answer before it came.
    fn finish_restart(&mut self, sdp: &str) -> Result<Vec<Trickled>, Error> {
        let Some(restart) = &self.restart else {
            return Err(Error::State("there is no restart offer to answer"));
        };
        let relay_only = restart.relay_only;
        let answer = SdpAnswer::from_sdp_string(sdp).map_err(|e| Error::Sdp(e.to_string()))?;
        // str0m 0.26 installs the new credentials before it checks the media (2026-12-02), so an
        // answer for other media would leave the session with neither the old path nor a new one.
        if mids(sdp) != mids(&restart.offer) {
            return Err(Error::Sdp("the answer's media do not match the offer".into()));
        }
        if !sdp.lines().any(|line| line.trim().starts_with("a=group:BUNDLE ")) {
            return Err(Error::Sdp("the answer has no BUNDLE group".into()));
        }
        // RFC 8445 section 9 has a restart pick a ufrag the peer never used, so one seen before
        // marks the answer to an earlier offer.
        let Some(ufrag) = ice_ufrag(sdp).filter(|u| !self.remote_ufrags.contains(u)) else {
            return Err(Error::Sdp("the answer does not restart ICE".into()));
        };
        let addresses = if relay_only {
            Vec::new()
        } else {
            net::local_addresses(self.interfaces).unwrap_or_default()
        };
        let fresh = addresses
            .into_iter()
            .filter_map(|ip| {
                let socket = net::bind(ip).ok()?;
                let address = socket.local_addr().ok()?;
                Some((socket, address))
            })
            .collect::<Vec<_>>();
        if fresh.is_empty() && !self.has_relays() {
            return Err(Error::NoAddress);
        }
        let restart = self.restart.take().expect("checked above");
        let later = std::mem::take(&mut self.later);
        self.rtc
            .sdp_api()
            .accept_answer(restart.pending, answer)
            .map_err(|e| Error::Sdp(e.to_string()))?;
        let later = later.into_iter().filter(|t| t.fits(Some(&ufrag))).collect();
        self.remote_ufrags.push(ufrag);
        self.bundle_mid = bundle_mid(sdp).unwrap_or_default().to_owned();
        self.generation += 1;
        let now = Instant::now();
        for socket in &mut self.sockets {
            let _ = self.poll.registry().deregister(socket);
        }
        self.sockets.clear();
        self.addresses.clear();
        for (mut socket, address) in fresh {
            let token = Token(self.sockets.len());
            if self
                .poll
                .registry()
                .register(&mut socket, token, Interest::READABLE)
                .is_err()
            {
                continue;
            }
            if let Ok(candidate) = Candidate::host(address, "udp")
                && let Some(added) = self.rtc.add_local_candidate(candidate)
            {
                self.gathered.push(added.to_sdp_string());
            }
            self.sockets.push(socket);
            self.addresses.push(address);
        }
        for relay in &mut self.relays {
            relay.shut(self.poll.registry(), now);
        }
        self.relays = relays_for(&self.servers, now);
        self.relayed = vec![None; self.relays.len()];
        self.deliveries.clear();
        self.remote_v4 = ipv4_candidates(sdp);
        self.nat64.clear();
        self.nat64_asked = false;
        self.look_up_relays();
        self.look_up_nat64();
        Ok(later)
    }

    /// Adds a candidate the peer trickled, with a copy under each NAT64 prefix found so far.
    /// Returns `None` once the session is over.
    fn add_trickled(&mut self, trickled: Trickled, handler: &mut dyn Handler) -> Option<()> {
        let Trickled { candidate, v4 } = trickled;
        let copies = v4
            .iter()
            .flat_map(|r| self.nat64.iter().filter_map(|p| r.through(*p)))
            .collect::<Vec<_>>();
        for candidate in std::iter::once(candidate).chain(copies) {
            self.rtc.add_remote_candidate(candidate);
            self.drain(handler)?;
        }
        if let Some(v4) = v4 {
            self.remote_v4.push(v4);
            self.look_up_nat64();
        }
        Some(())
    }

    /// Whether any of the session's servers is a TURN server.
    fn has_relays(&self) -> bool {
        self.servers.iter().any(|s| ServerUrl::parse(&s.url).is_some())
    }

    /// Hands one thing a relay delivered to str0m, a new relayed candidate or a peer's packet.
    fn deliver(&mut self, relay: usize, delivery: Delivery) {
        match delivery {
            Delivery::Allocated { relayed } => {
                let candidate = relayed_candidate(relayed, self.relays[relay].url.transport, relay);
                self.relayed[relay] = self.rtc.add_local_candidate(candidate).cloned();
                self.gathered
                    .extend(self.relayed[relay].as_ref().map(Candidate::to_sdp_string));
            }
            Delivery::Data { peer, data } => {
                self.input_path = Some(Path::Relay(self.relays[relay].url.transport));
                if let Ok(receive) = Receive::new(Protocol::Udp, peer, relayed_address(&self.relays[relay]), &data) {
                    let _ = self.rtc.handle_input(Input::Receive(Instant::now(), receive));
                }
            }
        }
    }

    /// Whether the peer is out of reach, with no direct path and every relay failed.
    fn stranded(&self) -> bool {
        self.sockets.is_empty() && self.relays.iter().all(|r| r.failed)
    }

    /// Reports the path of the input str0m just accepted media or channel data from, once per
    /// change of path.
    fn arrived_over(&mut self, handler: &mut dyn Handler) {
        let Some(path) = self.input_path else { return };
        if self.path != Some(path) {
            self.path = Some(path);
            handler.path(path);
        }
    }

    /// Sends what str0m has queued and hands out its events, then feeds it what relays delivered,
    /// one input at a time with a full drain after each. Returns when str0m next needs a timeout,
    /// or `None` once the session is over.
    fn drain(&mut self, handler: &mut dyn Handler) -> Option<Instant> {
        loop {
            let deadline = self.poll_output(handler)?;
            for candidate in std::mem::take(&mut self.gathered) {
                handler.local_candidate(&candidate, &self.bundle_mid);
            }
            let dead = (0..self.relays.len()).find(|&i| self.relays[i].failed && self.relayed[i].is_some());
            if let Some(candidate) = dead.and_then(|i| self.relayed[i].take()) {
                self.rtc.direct_api().invalidate_candidate(&candidate);
                continue;
            }
            match self.deliveries.pop_front() {
                Some((relay, delivery)) => self.deliver(relay, delivery),
                None => {
                    let relays = self.relays.iter().filter_map(Relay::deadline);
                    return Some(relays.fold(deadline, Instant::min));
                }
            }
        }
    }

    /// Polls str0m until it asks for a timeout, sending its packets and handing out its events.
    fn poll_output(&mut self, handler: &mut dyn Handler) -> Option<Instant> {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(deadline)) => return self.rtc.is_alive().then_some(deadline),
                Ok(Output::Transmit(transmit)) => {
                    if let Some(i) = self.addresses.iter().position(|a| *a == transmit.source) {
                        let _ = self.sockets[i].send_to(&transmit.contents, transmit.destination);
                    } else if let Some(i) = self.relays.iter().position(|r| r.relayed == Some(transmit.source)) {
                        let mut out = Vec::new();
                        self.relays[i].send(transmit.destination, &transmit.contents, Instant::now(), &mut out);
                        self.deliveries.extend(out.into_iter().map(|d| (i, d)));
                    }
                }
                Ok(Output::Event(event)) => self.event(event, handler),
                Err(_) => return None,
            }
        }
    }

    fn event(&mut self, event: Event, handler: &mut dyn Handler) {
        match event {
            Event::IceConnectionStateChange(state) => match state {
                IceConnectionState::Checking => self.set_state(handler, State::Checking),
                IceConnectionState::Connected | IceConnectionState::Completed => {
                    let state = if self.dtls_connected {
                        State::Connected
                    } else {
                        State::IceConnected
                    };
                    self.set_state(handler, state)
                }
                IceConnectionState::Disconnected => self.set_state(handler, State::Disconnected),
                IceConnectionState::New => {}
            },
            Event::Connected => {
                self.dtls_connected = true;
                self.set_state(handler, State::Connected)
            }
            Event::MediaData(data) if Some(data.mid) == self.video => {
                self.arrived_over(handler);
                let source = self
                    .rtc
                    .direct_api()
                    .stream_rx_by_mid(data.mid, data.rid)
                    .map(|stream| stream.ssrc());
                let rotation = self.rotation.follow(source, data.ext_vals.video_orientation);
                let codec = match data.params.spec().codec {
                    Codec::H265 => VideoCodec::H265,
                    _ => VideoCodec::H264,
                };
                let keyframe = data.is_keyframe();
                let joined;
                let access_unit: &[u8] = match self
                    .recovery
                    .admit(codec, source, keyframe, data.contiguous, &data.data)
                {
                    Admit::Wait => {
                        self.request_keyframe(Instant::now(), false);
                        return;
                    }
                    Admit::Skip => return,
                    Admit::Pass => &data.data,
                    Admit::PassAfter(mut parameter_sets) => {
                        parameter_sets.extend_from_slice(&data.data);
                        joined = parameter_sets;
                        &joined
                    }
                };
                handler.video(VideoFrame {
                    codec,
                    data: access_unit,
                    rtp_time: data.time.numer(),
                    keyframe,
                    rotation,
                });
            }
            Event::ChannelOpen(id, _) => {
                if let Some(index) = self.channels.iter().position(|c| *c == id) {
                    handler.channel_open(index);
                }
            }
            Event::ChannelData(data) => {
                self.arrived_over(handler);
                if let Some(index) = self.channels.iter().position(|c| *c == data.id) {
                    handler.channel_data(index, &data.data, data.binary);
                }
            }
            Event::ChannelClose(id) => {
                if let Some(index) = self.channels.iter().position(|c| *c == id) {
                    handler.channel_close(index);
                }
            }
            _ => {}
        }
    }

    /// Tells the handler about a new state, once per change.
    fn set_state(&mut self, handler: &mut dyn Handler, state: State) {
        if self.state != Some(state) {
            self.state = Some(state);
            handler.state(state);
        }
    }

    fn request_keyframe(&mut self, now: Instant, forced: bool) {
        if !forced
            && self
                .last_keyframe_request
                .is_some_and(|last| now.duration_since(last) < KEYFRAME_REQUEST_INTERVAL)
        {
            return;
        }
        let Some(mid) = self.video else { return };
        if let Some(mut writer) = self.rtc.writer(mid)
            && writer.request_keyframe(None, KeyframeRequestKind::Pli).is_ok()
        {
            self.last_keyframe_request = Some(now);
        }
    }
}

/// A candidate the peer trickled, kept as an IPv4 one too when NAT64 may have to reach it.
struct Trickled {
    candidate: Candidate,
    v4: Option<RemoteV4>,
}

impl Trickled {
    /// Whether the candidate belongs to the answer with the ICE username fragment `ufrag`, by
    /// naming it or no other.
    fn fits(&self, ufrag: Option<&str>) -> bool {
        self.candidate.ufrag().is_none_or(|own| Some(own) == ufrag)
    }
}

/// A restart offer waiting for its answer, and whether the restart gives up the direct path.
struct PendingRestart {
    pending: SdpPendingOffer,
    offer: String,
    relay_only: bool,
}

/// The media section of an SDP's bundled transport, the one its `BUNDLE` group names first, or
/// the first one without a group (RFC 9143 section 7.2).
fn bundle_mid(sdp: &str) -> Option<&str> {
    sdp.lines()
        .find_map(|line| line.trim().strip_prefix("a=group:BUNDLE "))
        .and_then(|mids| mids.split_whitespace().next())
        .or_else(|| mids(sdp).first().copied())
}

/// The ICE username fragment of an SDP's bundled transport, from the media section the
/// `BUNDLE` group names first, or the first one without a group, or else the session's (RFC
/// 8839 section 5.4, RFC 9143 section 7.2).
fn ice_ufrag(sdp: &str) -> Option<String> {
    let lines = sdp.lines().map(str::trim).collect::<Vec<_>>();
    let tag = bundle_mid(sdp);
    let mut sections = lines.split(|line| line.starts_with("m="));
    let ufrag = |section: &[&str]| {
        section
            .iter()
            .find_map(|line| line.strip_prefix("a=ice-ufrag:"))
            .map(str::to_owned)
    };
    let session = sections.next().and_then(ufrag);
    let mut media = sections.collect::<Vec<_>>();
    if let Some(tag) = tag {
        media.retain(|section| section.iter().any(|line| line.strip_prefix("a=mid:") == Some(tag)));
    }
    media.first().and_then(|section| ufrag(section)).or(session)
}

/// The media identifiers of an SDP, in the order of its media sections.
fn mids(sdp: &str) -> Vec<&str> {
    sdp.lines()
        .filter_map(|line| line.trim().strip_prefix("a=mid:"))
        .collect()
}

/// The candidate for what the relay at `index` in the session's list allocated. Its priority
/// (RFC 8445 section 5.1.2.1) ranks it by the transport that reaches the TURN server, then by the
/// order the servers were added in. str0m would rank relayed candidates in the order their
/// allocations finished, and the controlling side keeps the best pair that works, so a TCP or TLS
/// relay that allocated first would keep a session off a UDP relay that works too.
fn relayed_candidate(relayed: SocketAddr, transport: RelayTransport, index: usize) -> Candidate {
    let local_preference = 65_535 - index.min(65_535) as u32;
    let priority = transport.type_preference() << 24 | local_preference << 8 | 255;
    let unspecified = match relayed {
        SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
    };
    Candidate::from_parts(
        format!("relay{index}"),
        1,
        Protocol::Udp,
        priority,
        relayed,
        CandidateKind::Relayed,
        Some(unspecified),
        None,
        None,
    )
}

/// A relay for every `turn:` and `turns:` server, each polled under its own token.
fn relays_for(servers: &[IceServer], base: Instant) -> Vec<Relay> {
    servers
        .iter()
        .filter_map(|server| Some((server, ServerUrl::parse(&server.url)?)))
        .enumerate()
        .map(|(i, (server, url))| Relay::new(server, url, Token(RELAY_TOKENS + i), base))
        .collect()
}

/// A peer's candidate with an IPv4 address, kept as its SDP fields so a synthesized copy keeps
/// its priority and type.
struct RemoteV4 {
    fields: Vec<String>,
    ip: Ipv4Addr,
}

impl RemoteV4 {
    /// A UDP candidate for the first component with an IPv4 address, from the value of an
    /// `a=candidate` line after `candidate:` (RFC 8839 section 5.1).
    fn parse(attribute: &str) -> Option<RemoteV4> {
        let fields: Vec<String> = attribute.split_whitespace().map(str::to_owned).collect();
        let [_, component, transport, _, address, ..] = &fields[..] else {
            return None;
        };
        if component.parse::<u16>() != Ok(1) || !transport.eq_ignore_ascii_case("udp") {
            return None;
        }
        let ip = address.parse::<Ipv4Addr>().ok().filter(|ip| !ip.is_unspecified())?;
        Some(RemoteV4 { fields, ip })
    }

    /// The candidate with its address moved under a NAT64 prefix.
    fn through(&self, prefix: Prefix) -> Option<Candidate> {
        let mut fields = self.fields.clone();
        fields[4] = prefix.synthesize(self.ip).to_string();
        Candidate::from_sdp_string(&format!("candidate:{}", fields.join(" "))).ok()
    }
}

/// The IPv4 UDP candidates for the first component in an SDP, from its `a=candidate` lines.
fn ipv4_candidates(sdp: &str) -> Vec<RemoteV4> {
    let mut out: Vec<RemoteV4> = Vec::new();
    for line in sdp.lines() {
        let Some(candidate) = line.trim().strip_prefix("a=candidate:").and_then(RemoteV4::parse) else {
            continue;
        };
        if !out.iter().any(|r| r.fields == candidate.fields) {
            out.push(candidate);
        }
    }
    out
}

/// Whether the host has a route to `address`. Connecting a UDP socket asks the routing table and
/// sends nothing.
fn routable(address: SocketAddr) -> bool {
    let any = if address.is_ipv4() {
        SocketAddr::from(([0, 0, 0, 0], 0))
    } else {
        SocketAddr::from(([0u16; 8], 0))
    };
    std::net::UdpSocket::bind(any).and_then(|s| s.connect(address)).is_ok()
}

/// The relayed address a relay's packets arrive at, which is where str0m's relayed candidate
/// expects them.
fn relayed_address(relay: &Relay) -> SocketAddr {
    relay.relayed.unwrap_or_else(|| SocketAddr::from(([0, 0, 0, 0], 0)))
}

/// The turn the sender last gave for the RTP stream it sends now. A sender gives it only on key
/// frames and where it changes, so it holds for the frames in between. A new stream starts
/// upright until it gives its own, while an ICE restart keeps the stream and so the turn.
#[derive(Default)]
struct Rotation {
    source: Option<Ssrc>,
    degrees: u16,
}

impl Rotation {
    /// The clockwise turn in degrees for a frame from `source` that gives `orientation` or none.
    fn follow(&mut self, source: Option<Ssrc>, orientation: Option<VideoOrientation>) -> u16 {
        if source != self.source {
            *self = Rotation { source, degrees: 0 };
        }
        if let Some(orientation) = orientation {
            self.degrees = clockwise_degrees(orientation);
        }
        self.degrees
    }
}

/// The clockwise turn that shows a picture upright. The two rotation bits of the video
/// orientation count quarter turns counterclockwise of the picture as sent, which the receiver
/// undoes clockwise (3GPP TS 26.114 section 7.4.5). str0m keeps those bits as the enum's value.
fn clockwise_degrees(orientation: VideoOrientation) -> u16 {
    u16::from(orientation as u8) * 90
}

/// Adds the data channels to the offer and returns their ids in the callers' order. Negotiated
/// channels go first, because str0m gives streams to announced channels in the order channels
/// were added and does not skip a stream that a later negotiated channel claims.
fn add_channels(api: &mut SdpApi, channels: Vec<ChannelConfig>) -> Vec<ChannelId> {
    let mut ids = vec![None; channels.len()];
    let (negotiated, announced): (Vec<_>, Vec<_>) = channels
        .into_iter()
        .enumerate()
        .partition(|(_, config)| config.negotiated.is_some());
    for (index, config) in negotiated.into_iter().chain(announced) {
        ids[index] = Some(api.add_channel_with_config(config));
    }
    ids.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::{Config, Session, bundle_mid, ice_ufrag};
    use crate::Interfaces;

    #[test]
    fn a_negotiated_stream_takes_one_channel() {
        let session = Session::new(Config {
            interfaces: Interfaces::Loopback,
            relay_only: false,
            offer_h265: false,
        });
        assert_eq!(session.add_channel("events", true, None).unwrap(), 0);
        assert_eq!(session.add_negotiated_channel("input", 1, true, None).unwrap(), 1);
        assert!(session.add_negotiated_channel("again", 1, false, Some(0)).is_err());
        assert!(
            session
                .add_negotiated_channel("reserved", u16::MAX, true, None)
                .is_err()
        );
        assert_eq!(session.add_negotiated_channel("trace", 2, true, None).unwrap(), 2);
        assert!(session.create_offer().unwrap().contains("m=application"));
    }

    #[test]
    fn the_bundled_transport_takes_its_own_ufrag_over_the_session_one() {
        let session_only = "v=0\r\na=ice-ufrag:old\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:0\r\n";
        assert_eq!(ice_ufrag(session_only).as_deref(), Some("old"));
        let overridden = "v=0\r\na=ice-ufrag:old\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=ice-ufrag:new\r\n\
                          m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=ice-ufrag:other\r\n";
        assert_eq!(ice_ufrag(overridden).as_deref(), Some("new"));
        // The first section is rejected, so the group's tag is the second.
        let tagged = "v=0\r\na=group:BUNDLE 1\r\nm=video 0 UDP/TLS/RTP/SAVPF 96\r\na=mid:0\r\n\
                      m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=ice-ufrag:tagged\r\n";
        assert_eq!(ice_ufrag(tagged).as_deref(), Some("tagged"));
        assert_eq!(bundle_mid(tagged), Some("1"));
        assert_eq!(bundle_mid(overridden), None);
        assert_eq!(bundle_mid(session_only), Some("0"));
        assert_eq!(ice_ufrag("v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n"), None);
    }

    #[test]
    fn an_offer_with_h265_puts_it_ahead_of_h264() {
        let offer = |offer_h265| {
            let session = Session::new(Config {
                interfaces: Interfaces::Loopback,
                relay_only: false,
                offer_h265,
            });
            session.add_video().unwrap();
            session.create_offer().unwrap()
        };
        let with = offer(true);
        let line = with.lines().find(|l| l.starts_with("m=video")).unwrap();
        let first = line.split(' ').nth(3).unwrap();
        assert!(with.contains(&format!("a=rtpmap:{first} H265/90000")), "{line}");
        assert!(with.contains("H264/90000"));
        let without = offer(false);
        assert!(!without.contains("H265"));
        assert!(without.contains("H264/90000"));
    }
}
