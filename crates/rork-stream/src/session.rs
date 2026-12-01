//! A receive-only WebRTC session: one offer, one answer, then a thread that owns the network.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::sync::Mutex;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mio::net::UdpSocket;
use mio::{Events, Interest, Poll, Token, Waker};
use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::config::DtlsVersion;
use str0m::media::{Direction, KeyframeRequestKind, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::net::{self, Interfaces};

const WAKER: Token = Token(usize::MAX);

/// The shortest gap between two key frame requests the session sends on its own. RFC 4585
/// section 3.5 leaves the rate to the receiver, and a sender's encoder can only answer so fast.
const KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(300);

/// Settings that hold for the whole session.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// The local addresses to gather host candidates on.
    pub interfaces: Interfaces,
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
}

/// One H.264 access unit, ready for a decoder.
#[derive(Debug)]
pub struct VideoFrame<'a> {
    /// The NAL units in Annex B form, each after a four-byte start code (ITU-T H.264 Annex B).
    pub data: &'a [u8],
    /// The RTP timestamp on the 90 kHz clock, extended to 64 bits so it never wraps.
    pub rtp_time: u64,
    /// Whether the access unit holds an IDR picture.
    pub keyframe: bool,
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
    Send { index: usize, data: Vec<u8>, binary: bool },
    RequestKeyframe,
    Stop,
}

enum Section {
    Video,
    Audio,
    Channel(ChannelConfig),
}

struct Setup {
    rtc: Rtc,
    sections: Vec<Section>,
    sockets: Vec<UdpSocket>,
    pending: Option<SdpPendingOffer>,
    answered: bool,
    video: Option<Mid>,
    channels: Vec<ChannelId>,
}

struct Running {
    channel_count: usize,
    commands: mpsc::Sender<Command>,
    waker: Waker,
    thread: Option<JoinHandle<()>>,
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
}

impl Session {
    /// Creates a session that has not offered anything yet.
    pub fn new(config: Config) -> Session {
        let rtc = Rtc::builder()
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_dtls_version(DtlsVersion::Auto)
            .build(Instant::now());
        Session {
            config,
            ice_servers: Mutex::new(Vec::new()),
            step: Mutex::new(Step::Setup(Box::new(Setup {
                rtc,
                sections: Vec::new(),
                sockets: Vec::new(),
                pending: None,
                answered: false,
                video: None,
                channels: Vec::new(),
            }))),
        }
    }

    /// Adds a TURN or STUN server. The session keeps them for relayed candidates, which this
    /// version does not gather yet.
    pub fn add_ice_server(&self, server: IceServer) {
        self.ice_servers.lock().unwrap().push(server);
    }

    /// The servers added so far.
    pub fn ice_servers(&self) -> Vec<IceServer> {
        self.ice_servers.lock().unwrap().clone()
    }

    /// Adds a receive-only H.264 video section to the offer. A session takes one.
    pub fn add_video(&self) -> Result<(), Error> {
        self.with_setup(|setup| {
            if setup.sections.iter().any(|s| matches!(s, Section::Video)) {
                return Err(Error::State("the session already has a video section"));
            }
            setup.sections.push(Section::Video);
            Ok(())
        })
    }

    /// Adds a receive-only Opus audio section to the offer. Its packets are not passed on.
    pub fn add_audio(&self) -> Result<(), Error> {
        self.with_setup(|setup| {
            setup.sections.push(Section::Audio);
            Ok(())
        })
    }

    /// Adds a data channel and returns its index. With `max_retransmits` the channel gives up on
    /// a message after that many retransmissions (RFC 8831 section 6.1).
    pub fn add_channel(&self, label: &str, ordered: bool, max_retransmits: Option<u16>) -> Result<usize, Error> {
        self.with_setup(|setup| {
            let reliability = match max_retransmits {
                Some(retransmits) => Reliability::MaxRetransmits { retransmits },
                None => Reliability::Reliable,
            };
            setup.sections.push(Section::Channel(ChannelConfig {
                label: label.to_owned(),
                ordered,
                reliability,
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
    /// The offer is complete when it returns, so it suits signaling without trickle ICE.
    pub fn create_offer(&self) -> Result<String, Error> {
        let interfaces = self.config.interfaces;
        self.with_setup(|setup| {
            if setup.pending.is_some() || setup.answered {
                return Err(Error::State("the session already offered"));
            }
            for ip in net::local_addresses(interfaces)? {
                let Ok(socket) = net::bind(ip) else { continue };
                let addr = socket.local_addr()?;
                let Ok(candidate) = Candidate::host(addr, "udp") else {
                    continue;
                };
                setup.rtc.add_local_candidate(candidate);
                setup.sockets.push(socket);
            }
            if setup.sockets.is_empty() {
                return Err(Error::NoAddress);
            }
            let mut api = setup.rtc.sdp_api();
            for section in std::mem::take(&mut setup.sections) {
                match section {
                    Section::Video => {
                        setup.video = Some(api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None));
                    }
                    Section::Audio => {
                        api.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
                    }
                    Section::Channel(config) => setup.channels.push(api.add_channel_with_config(config)),
                }
            }
            let (offer, pending) = api
                .apply()
                .ok_or(Error::State("the offer has no media and no data channel"))?;
            setup.pending = Some(pending);
            Ok(offer.to_sdp_string())
        })
    }

    /// Applies the remote side's answer to the offer.
    pub fn apply_answer(&self, sdp: &str) -> Result<(), Error> {
        self.with_setup(|setup| {
            let pending = setup
                .pending
                .take()
                .ok_or(Error::State("there is no offer to answer"))?;
            let answer = SdpAnswer::from_sdp_string(sdp).map_err(|e| Error::Sdp(e.to_string()))?;
            setup
                .rtc
                .sdp_api()
                .accept_answer(pending, answer)
                .map_err(|e| Error::Sdp(e.to_string()))?;
            setup.answered = true;
            Ok(())
        })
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
        let waker = Waker::new(poll.registry(), WAKER)?;
        let (commands, inbox) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("stream-session".into())
            .spawn(move || {
                let mut io = Loop::new(setup, poll, inbox);
                io.run(handler.as_mut());
            })?;
        *step = Step::Running(Running {
            channel_count,
            commands,
            waker,
            thread: Some(thread),
        });
        Ok(())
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

    /// Ends the session and waits for its thread. The handler gets `Closed` before this returns.
    pub fn stop(&self) {
        let previous = std::mem::replace(&mut *self.step.lock().unwrap(), Step::Stopped);
        if let Step::Running(mut running) = previous {
            let _ = running.commands.send(Command::Stop);
            let _ = running.waker.wake();
            if let Some(thread) = running.thread.take() {
                let _ = thread.join();
            }
        }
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
    poll: Poll,
    inbox: mpsc::Receiver<Command>,
    video: Option<Mid>,
    channels: Vec<ChannelId>,
    awaiting_keyframe: bool,
    last_keyframe_request: Option<Instant>,
    state: Option<State>,
    dtls_connected: bool,
}

impl Loop {
    fn new(setup: Setup, poll: Poll, inbox: mpsc::Receiver<Command>) -> Loop {
        let addresses = setup
            .sockets
            .iter()
            .map(|s| s.local_addr().expect("bound socket"))
            .collect();
        Loop {
            rtc: setup.rtc,
            sockets: setup.sockets,
            addresses,
            poll,
            inbox,
            video: setup.video,
            channels: setup.channels,
            awaiting_keyframe: true,
            last_keyframe_request: None,
            state: None,
            dtls_connected: false,
        }
    }

    fn run(&mut self, handler: &mut dyn Handler) {
        self.set_state(handler, State::Checking);
        let mut events = Events::with_capacity(16);
        let mut buf = vec![0u8; 2048];
        loop {
            while let Ok(command) = self.inbox.try_recv() {
                match command {
                    Command::Send { index, data, binary } => {
                        if let Some(mut channel) = self.channels.get(index).and_then(|id| self.rtc.channel(*id)) {
                            let _ = channel.write(binary, &data);
                        }
                    }
                    Command::RequestKeyframe => self.request_keyframe(Instant::now(), true),
                    Command::Stop => {
                        self.rtc.disconnect();
                        self.set_state(handler, State::Closed);
                        return;
                    }
                }
            }

            let deadline = match self.drain(handler) {
                Some(deadline) => deadline,
                None => {
                    self.set_state(handler, State::Closed);
                    return;
                }
            };

            let timeout = deadline.saturating_duration_since(Instant::now());
            if let Err(e) = self.poll.poll(&mut events, Some(timeout))
                && e.kind() != io::ErrorKind::Interrupted
            {
                self.set_state(handler, State::Closed);
                return;
            }
            for event in events.iter() {
                let Some(socket) = self.sockets.get(event.token().0) else {
                    continue;
                };
                let destination = self.addresses[event.token().0];
                loop {
                    match socket.recv_from(&mut buf) {
                        Ok((n, source)) => {
                            let Ok(receive) = Receive::new(Protocol::Udp, source, destination, &buf[..n]) else {
                                continue;
                            };
                            let _ = self.rtc.handle_input(Input::Receive(Instant::now(), receive));
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => break,
                    }
                }
            }
            let _ = self.rtc.handle_input(Input::Timeout(Instant::now()));
        }
    }

    /// Sends what str0m has queued and hands out its events. Returns when str0m next needs a
    /// timeout, or `None` once the session is over.
    fn drain(&mut self, handler: &mut dyn Handler) -> Option<Instant> {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(deadline)) => return self.rtc.is_alive().then_some(deadline),
                Ok(Output::Transmit(transmit)) => {
                    if let Some(i) = self.addresses.iter().position(|a| *a == transmit.source) {
                        let _ = self.sockets[i].send_to(&transmit.contents, transmit.destination);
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
                let keyframe = data.is_keyframe();
                if !data.contiguous {
                    self.awaiting_keyframe = true;
                }
                if keyframe {
                    self.awaiting_keyframe = false;
                }
                if self.awaiting_keyframe {
                    self.request_keyframe(Instant::now(), false);
                    return;
                }
                handler.video(VideoFrame {
                    data: &data.data,
                    rtp_time: data.time.numer(),
                    keyframe,
                });
            }
            Event::ChannelOpen(id, _) => {
                if let Some(index) = self.channels.iter().position(|c| *c == id) {
                    handler.channel_open(index);
                }
            }
            Event::ChannelData(data) => {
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
