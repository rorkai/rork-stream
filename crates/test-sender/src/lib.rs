//! A local WebRTC server that plays the sending side, for developing and testing the client on one machine.
//!
//! It answers an offer as an ICE-lite peer (RFC 8445 section 2.5) with one host candidate,
//! sends a looped H.264 file or synthetic access units at a fixed frame rate, jumps to the next
//! key frame when the receiver asks for one, and echoes every data channel message back on the
//! channel it came from. Frames can be marked as turned with the video orientation header
//! extension, as a phone's camera or a simulated device does when it rotates, and can start a
//! new RTP stream, as a sender that restarts its encoder does. One viewer at a time: a new offer
//! ends the previous session, and an offer that restarts ICE goes to the running one.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use str0m::change::SdpOffer;
use str0m::channel::ChannelConfig;
use str0m::config::DtlsVersion;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::rtp::VideoOrientation;
use str0m::{Candidate, Event, Input, Output, Rtc};

/// One access unit in Annex B form.
#[derive(Clone)]
pub struct Frame {
    /// The NAL units, each after a four-byte start code.
    pub data: Arc<[u8]>,
    /// Whether the access unit holds an IDR picture.
    pub keyframe: bool,
    /// How far a receiver turns the picture clockwise to show it upright, as 0, 90, 180 or 270
    /// degrees. The sender gives it on key frames and on the frame where it changes, as 3GPP TS
    /// 26.114 section 7.4.5 asks, so a receiver has to remember it in between. `None` gives
    /// nothing.
    pub rotation: Option<u16>,
    /// Whether the sender starts a new RTP stream, with a new SSRC, at this frame.
    pub new_stream: bool,
}

/// The frames the sender loops over and the rate it sends them at.
pub struct Video {
    /// The frames in decoding order. The first one is a key frame.
    pub frames: Vec<Frame>,
    /// Frames per second.
    pub fps: u32,
}

impl Video {
    /// Splits an Annex B elementary stream into access units at its access unit delimiters
    /// (NAL type 9), which the encoder must write (x264's `aud=1`). The delimiters are dropped.
    pub fn from_annex_b(stream: &[u8], fps: u32) -> io::Result<Video> {
        let mut frames = Vec::new();
        let mut current: Vec<u8> = Vec::new();
        let mut keyframe = false;
        for nal in nal_units(stream) {
            let kind = nal[0] & 0x1f;
            if kind == 9 {
                if !current.is_empty() {
                    frames.push(Frame {
                        data: std::mem::take(&mut current).into(),
                        keyframe,
                        rotation: None,
                        new_stream: false,
                    });
                }
                keyframe = false;
                continue;
            }
            keyframe |= kind == 5;
            current.extend_from_slice(&[0, 0, 0, 1]);
            current.extend_from_slice(nal);
        }
        if !current.is_empty() {
            frames.push(Frame {
                data: current.into(),
                keyframe,
                rotation: None,
                new_stream: false,
            });
        }
        let first_key = frames
            .iter()
            .position(|f| f.keyframe)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "the stream has no IDR picture"))?;
        frames.drain(..first_key);
        Ok(Video { frames, fps })
    }

    /// Frames that depacketize like H.264 but do not decode: a key frame every `gop` frames,
    /// each about `size` bytes, so large ones span many RTP packets. After the NAL header, a byte
    /// that reads as a slice starting at macroblock 0, then the frame's index, so a receiver can
    /// check the order.
    pub fn synthetic(count: usize, gop: usize, size: usize, fps: u32) -> Video {
        let frames = (0..count)
            .map(|i| {
                let keyframe = i % gop == 0;
                let mut data = vec![0, 0, 0, 1, if keyframe { 0x65 } else { 0x41 }, 0x80, i as u8];
                data.extend((0..size).map(|j| (j % 251) as u8 | 1));
                Frame {
                    data: data.into(),
                    keyframe,
                    rotation: None,
                    new_stream: false,
                }
            })
            .collect();
        Video { frames, fps }
    }
}

fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(n, &start)| {
            let mut end = starts.get(n + 1).map_or(stream.len(), |next| next - 3);
            while end > start && stream[end - 1] == 0 {
                end -= 1;
            }
            &stream[start..end]
        })
        .filter(|nal| !nal.is_empty())
        .collect()
}

/// The largest offer the sender reads. A browser's offer with a few media sections is under 10 KB.
const MAX_OFFER_BYTES: usize = 64 * 1024;

/// Answers offers and runs one session at a time.
pub struct Sender {
    video: Arc<Video>,
    ip: IpAddr,
    signaled_only: AtomicBool,
    refused: Arc<AtomicU64>,
    negotiated: Mutex<Vec<u16>>,
    current: Mutex<Option<Current>>,
    sessions: AtomicU64,
}

/// The running session, with its number, its stop flag and the way to signal it.
struct Current {
    id: u64,
    stop: Arc<AtomicBool>,
    signals: mpsc::Sender<Signal>,
}

/// What the receiver signals to a running session after its first offer.
enum Signal {
    /// An offer that restarts ICE, and where its answer goes.
    Restart(String, mpsc::Sender<io::Result<String>>),
    /// The address of a candidate the receiver trickled, and the ICE username fragment of the
    /// offer it belongs to when it names one.
    Candidate(SocketAddr, Option<String>),
}

/// What a session keeps about its receiver.
struct Viewer {
    /// The first offer's ICE username fragments.
    ufrags: Vec<String>,
    /// The addresses the offer's candidates name, the only ones a session that takes signaled
    /// candidates only lets packets in from, with those trickled later. An accepted restart offer
    /// starts the list again. `None` lets in any.
    admitted: Option<Vec<SocketAddr>>,
    /// The sender's count of packets turned away.
    refused: Arc<AtomicU64>,
}

impl Sender {
    /// A sender whose sessions bind and advertise `ip`.
    ///
    /// # Panics
    ///
    /// If a frame's rotation is not 0, 90, 180 or 270 degrees.
    pub fn new(video: Video, ip: IpAddr) -> Arc<Sender> {
        assert!(
            video.frames.iter().all(|frame| frame
                .rotation
                .is_none_or(|degrees| degrees.is_multiple_of(90) && degrees < 360)),
            "a rotation is 0, 90, 180 or 270 degrees"
        );
        Arc::new(Sender {
            video: Arc::new(video),
            ip,
            signaled_only: AtomicBool::new(false),
            refused: Arc::new(AtomicU64::new(0)),
            negotiated: Mutex::new(Vec::new()),
            current: Mutex::new(None),
            // Numbering from the clock keeps a session URL from an earlier run of the server
            // from naming a session of this one.
            sessions: AtomicU64::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() << 20),
            ),
        })
    }

    /// Answers `offer`, ends the previous session and starts a new one on its own thread.
    pub fn answer(&self, offer: &str) -> io::Result<String> {
        self.open(offer).map(|(_, answer)| answer)
    }

    /// Makes the sessions answered from now on take packets only from the receiver's candidates
    /// that signaling named, in its offers or through [`Sender::add_remote_candidate`], as a
    /// peer behind a TURN server lets in only the addresses it was given permissions for (RFC
    /// 8656 section 9). By default a session answers checks from any address, as an ICE lite
    /// peer may.
    pub fn set_signaled_only(&self, signaled_only: bool) {
        self.signaled_only.store(signaled_only, Ordering::Relaxed);
    }

    /// How many packets the sessions turned away because signaling had not named their source.
    pub fn refused(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// Gives the running session a candidate the receiver trickled, as its `a=candidate` line or
    /// the line's value.
    pub fn add_remote_candidate(&self, candidate: &str) -> io::Result<()> {
        let line = candidate.trim();
        let candidate = Candidate::from_sdp_string(line.strip_prefix("a=").unwrap_or(line)).map_err(invalid)?;
        let ufrag = candidate.ufrag().map(str::to_owned);
        self.signal(None, Signal::Candidate(candidate.addr(), ufrag))
    }

    /// Sets up a channel on SCTP stream `id` in the sessions answered from now on, for a receiver
    /// that adds the same negotiated channel. Its messages are echoed like those on announced
    /// channels.
    pub fn add_negotiated_channel(&self, id: u16) {
        self.negotiated.lock().unwrap().push(id);
    }

    /// Answers `offer` like [`Sender::answer`] and returns the new session's number too.
    fn open(&self, offer: &str) -> io::Result<(u64, String)> {
        let viewer = Viewer {
            ufrags: ufrags(offer),
            admitted: self.signaled_only.load(Ordering::Relaxed).then(|| addresses(offer)),
            refused: self.refused.clone(),
        };
        let offer = SdpOffer::from_sdp_string(offer).map_err(invalid)?;
        let mut rtc = Rtc::builder()
            .set_ice_lite(true)
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .set_dtls_version(DtlsVersion::Auto)
            .build(Instant::now());
        let socket = UdpSocket::bind(SocketAddr::new(self.ip, 0))?;
        let local = socket.local_addr()?;
        rtc.add_local_candidate(Candidate::host(local, "udp").map_err(invalid)?);
        let answer = rtc.sdp_api().accept_offer(offer).map_err(invalid)?;
        for &id in self.negotiated.lock().unwrap().iter() {
            rtc.direct_api().create_data_channel(ChannelConfig {
                negotiated: Some(id),
                ..ChannelConfig::default()
            });
        }

        let stop = Arc::new(AtomicBool::new(false));
        let (signals, inbox) = mpsc::channel();
        let id = self.sessions.fetch_add(1, Ordering::Relaxed) + 1;
        let current = Current {
            id,
            stop: stop.clone(),
            signals,
        };
        if let Some(previous) = self.current.lock().unwrap().replace(current) {
            previous.stop.store(true, Ordering::Relaxed);
        }
        let video = self.video.clone();
        std::thread::Builder::new()
            .name("sender-session".into())
            .spawn(move || run(rtc, socket, local, &video, &stop, &inbox, viewer))?;
        Ok((id, answer.to_sdp_string()))
    }

    /// Answers an offer for the running session, which restarts ICE with the receiver's new
    /// credentials and keeps the media going.
    pub fn restart(&self, offer: &str) -> io::Result<String> {
        self.restart_session(None, offer)
    }

    /// Restarts the running session if it is session `id`, or whichever runs without one, so a
    /// late restart from a viewer that has since reconnected cannot reach its new session.
    fn restart_session(&self, id: Option<u64>, offer: &str) -> io::Result<String> {
        let (reply, answer) = mpsc::channel();
        self.signal(id, Signal::Restart(offer.to_owned(), reply))?;
        answer
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the session did not answer"))?
    }

    /// Hands `signal` to the running session if it is session `id`, or whichever runs without one.
    fn signal(&self, id: Option<u64>, signal: Signal) -> io::Result<()> {
        let sent = self
            .current
            .lock()
            .unwrap()
            .as_ref()
            .filter(|c| id.is_none_or(|id| c.id == id))
            .map(|c| c.signals.send(signal));
        match sent {
            Some(Ok(())) => Ok(()),
            _ => Err(io::Error::new(io::ErrorKind::NotFound, "no session is running")),
        }
    }

    /// Serves `POST /offer` with an SDP offer as the body and answers `201 Created` with the SDP
    /// answer and the session's URL in `Location`, in the manner of WHEP (RFC 9725). A `PATCH` of
    /// an offer that restarts ICE to that URL answers `200 OK` while the session still runs.
    pub fn serve(self: Arc<Self>, listener: TcpListener) {
        for stream in listener.incoming().flatten() {
            let sender = self.clone();
            std::thread::spawn(move || {
                let _ = sender.handle(stream);
            });
        }
    }

    fn handle(&self, stream: TcpStream) -> io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut request_line = String::new();
        reader.read_line(&mut request_line)?;
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut stream = stream;
        let session = request_line
            .strip_prefix("PATCH /session/")
            .and_then(|rest| rest.split_once(' '))
            .and_then(|(id, _)| id.parse::<u64>().ok());
        if session.is_none() && !request_line.starts_with("POST /offer ") {
            return respond(&mut stream, "404 Not Found", "text/plain", "", "not found\n");
        }
        if length > MAX_OFFER_BYTES {
            return respond(
                &mut stream,
                "413 Content Too Large",
                "text/plain",
                "",
                "offer too large\n",
            );
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let offer = String::from_utf8_lossy(&body);
        let result = match session {
            Some(id) => self.restart_session(Some(id), &offer).map(|answer| (None, answer)),
            None => self.open(&offer).map(|(id, answer)| (Some(id), answer)),
        };
        match result {
            Ok((Some(id), answer)) => respond(
                &mut stream,
                "201 Created",
                "application/sdp",
                &format!("Location: /session/{id}\r\n"),
                &answer,
            ),
            Ok((None, answer)) => respond(&mut stream, "200 OK", "application/sdp", "", &answer),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                respond(&mut stream, "404 Not Found", "text/plain", "", &format!("{e}\n"))
            }
            Err(e) => respond(&mut stream, "400 Bad Request", "text/plain", "", &format!("{e}\n")),
        }
    }
}

/// Writes a response. `headers` holds any further header lines, each ending in CRLF.
fn respond(stream: &mut TcpStream, status: &str, kind: &str, headers: &str, body: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// The ICE username fragments an SDP names, sorted.
fn ufrags(sdp: &str) -> Vec<String> {
    let mut ufrags = sdp
        .lines()
        .filter_map(|line| line.trim().strip_prefix("a=ice-ufrag:"))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    ufrags.sort();
    ufrags.dedup();
    ufrags
}

/// The addresses of an SDP's candidates.
fn addresses(sdp: &str) -> Vec<SocketAddr> {
    sdp.lines()
        .filter_map(|line| line.trim().strip_prefix("a="))
        .filter(|value| value.starts_with("candidate:"))
        .filter_map(|value| Candidate::from_sdp_string(value).ok())
        .map(|candidate| candidate.addr())
        .collect()
}

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, e.to_string())
}

fn run(
    mut rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    video: &Video,
    stop: &AtomicBool,
    signals: &mpsc::Receiver<Signal>,
    viewer: Viewer,
) {
    // Every offer's ICE credentials so far, and the answer to the latest. A retry of the latest
    // offer gets the same answer, and an earlier one is refused, since taking it would change
    // the credentials under a viewer that has moved on.
    let Viewer {
        ufrags: first,
        mut admitted,
        refused,
    } = viewer;
    let mut seen = vec![first];
    let mut last_answer = None::<String>;
    let interval = Duration::from_secs(1) / video.fps;
    let mut buf = vec![0u8; 2048];
    let mut mid: Option<Mid> = None;
    let mut next_frame: Option<Instant> = None;
    let mut index = 0usize;
    let mut sent = 0u64;
    let mut announced = None::<u16>;
    loop {
        if stop.load(Ordering::Relaxed) {
            rtc.disconnect();
        }
        while let Ok(signal) = signals.try_recv() {
            let (offer, reply) = match signal {
                Signal::Restart(offer, reply) => (offer, reply),
                Signal::Candidate(address, ufrag) => {
                    let current = seen.last().expect("the first offer's credentials");
                    if let Some(admitted) = &mut admitted
                        && ufrag.is_none_or(|ufrag| current.contains(&ufrag))
                    {
                        admitted.push(address);
                    }
                    continue;
                }
            };
            let credentials = ufrags(&offer);
            let answer = match (&last_answer, seen.iter().position(|c| *c == credentials)) {
                (Some(answer), Some(i)) if i == seen.len() - 1 => Ok(answer.clone()),
                (_, Some(_)) => Err(invalid("the offer does not restart ICE or was superseded")),
                (_, None) => SdpOffer::from_sdp_string(&offer)
                    .map_err(invalid)
                    .and_then(|offer| rtc.sdp_api().accept_offer(offer).map_err(invalid))
                    .map(|answer| {
                        seen.push(credentials);
                        if let Some(admitted) = &mut admitted {
                            *admitted = addresses(&offer);
                        }
                        let answer = answer.to_sdp_string();
                        last_answer = Some(answer.clone());
                        answer
                    }),
            };
            let _ = reply.send(answer);
        }
        let deadline = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(t)) => break t,
                Ok(Output::Transmit(t)) => {
                    let _ = socket.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(event)) => match event {
                    Event::MediaAdded(m) if m.kind == MediaKind::Video && m.direction == Direction::SendOnly => {
                        mid = Some(m.mid)
                    }
                    Event::Connected => next_frame = Some(Instant::now()),
                    Event::KeyframeRequest(_) => index = next_key(video, index),
                    Event::ChannelData(data) => {
                        if let Some(mut channel) = rtc.channel(data.id) {
                            let _ = channel.write(data.binary, &data.data);
                        }
                    }
                    _ => {}
                },
                Err(_) => return,
            }
        };
        if !rtc.is_alive() {
            return;
        }

        let now = Instant::now();
        if let (Some(due), Some(mid)) = (next_frame, mid)
            && now >= due
        {
            let frame = &video.frames[index % video.frames.len()];
            if frame.new_stream {
                let mut api = rtc.direct_api();
                let (ssrc, rtx) = (api.new_ssrc(), api.new_ssrc());
                api.reset_stream_tx(mid, None, ssrc, Some(rtx));
                announced = None;
            }
            if let Some(mut writer) = rtc.writer(mid) {
                let pt = writer
                    .payload_params()
                    .find(|p| p.spec().codec == Codec::H264)
                    .map(|p| p.pt());
                if let Some(pt) = pt {
                    if let Some(degrees) = frame.rotation
                        && (frame.keyframe || announced != Some(degrees))
                    {
                        writer = writer.video_orientation(VideoOrientation::from((degrees / 90) as u8));
                    }
                    announced = frame.rotation;
                    let time = MediaTime::from_90khz(sent * 90_000 / video.fps as u64);
                    let _ = writer.write(pt, now, time, frame.data.clone());
                }
            }
            index = (index + 1) % video.frames.len();
            sent += 1;
            next_frame = Some(due + interval);
            continue;
        }

        let mut wake = deadline.min(now + Duration::from_millis(50));
        if let Some(due) = next_frame {
            wake = wake.min(due);
        }
        let timeout = wake.saturating_duration_since(now).max(Duration::from_millis(1));
        let _ = socket.set_read_timeout(Some(timeout));
        match socket.recv_from(&mut buf) {
            Ok((_, source)) if admitted.as_ref().is_some_and(|a| !a.contains(&source)) => {
                refused.fetch_add(1, Ordering::Relaxed);
            }
            Ok((n, source)) => {
                if let Ok(receive) = Receive::new(Protocol::Udp, source, local, &buf[..n]) {
                    let _ = rtc.handle_input(Input::Receive(Instant::now(), receive));
                }
            }
            Err(_) => {
                let _ = rtc.handle_input(Input::Timeout(Instant::now()));
            }
        }
    }
}

fn next_key(video: &Video, from: usize) -> usize {
    let n = video.frames.len();
    (0..n)
        .map(|k| (from + k) % n)
        .find(|&i| video.frames[i].keyframe)
        .unwrap_or(0)
}
