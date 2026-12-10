//! Runs the client against the test sender over the loopback interface.

use std::net::UdpSocket;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use rork_stream::{Config, Handler, Interfaces, Session, State, VideoCodec, VideoFrame};
use test_sender::{Sender, Video};

enum Seen {
    State(State),
    Frame {
        index: u8,
        codec: VideoCodec,
        keyframe: bool,
        len: usize,
        rotation: u16,
        rtp_time: u64,
    },
    Open(usize),
    Data(usize, Vec<u8>),
}

struct Collect(mpsc::Sender<Seen>);

impl Handler for Collect {
    fn state(&mut self, state: State) {
        let _ = self.0.send(Seen::State(state));
    }
    fn video(&mut self, frame: VideoFrame<'_>) {
        let _ = self.0.send(Seen::Frame {
            index: frame.data[6],
            codec: frame.codec,
            keyframe: frame.keyframe,
            len: frame.data.len(),
            rotation: frame.rotation,
            rtp_time: frame.rtp_time,
        });
    }
    fn channel_open(&mut self, index: usize) {
        let _ = self.0.send(Seen::Open(index));
    }
    fn channel_close(&mut self, _: usize) {}
    fn channel_data(&mut self, index: usize, data: &[u8], _: bool) {
        let _ = self.0.send(Seen::Data(index, data.to_vec()));
    }
}

#[test]
fn receives_video_and_echoes_input() {
    let frame_size = 30_000;
    let sender = Sender::new(Video::synthetic(120, 30, frame_size, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: true,
    });
    session.add_video().unwrap();
    session.add_audio().unwrap();
    let events = session.add_channel("events", true, None).unwrap();
    let input = session.add_channel("input", false, Some(0)).unwrap();

    let started = Instant::now();
    let offer = session.create_offer().unwrap();
    let answer = sender.answer(&offer).unwrap();
    session.apply_answer(&answer).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();

    let deadline = started + Duration::from_secs(10);
    let mut connected = false;
    let mut first_frame = None;
    let mut frames = Vec::new();
    let mut echoed = false;
    let message = b"\x00\x00\x00\x01\x00\x00\x00\x02touch".to_vec();
    while Instant::now() < deadline && !(frames.len() >= 30 && echoed) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Seen::State(State::Connected)) => connected = true,
            Ok(Seen::State(_)) => {}
            Ok(Seen::Frame {
                index,
                codec,
                keyframe,
                len,
                ..
            }) => {
                first_frame.get_or_insert_with(|| started.elapsed());
                assert_eq!(
                    codec,
                    VideoCodec::H264,
                    "an H.264 sender streams H.264 to an offer led by H.265"
                );
                assert_eq!(len, frame_size + 7, "frame {index} arrived whole");
                frames.push((index, keyframe));
            }
            Ok(Seen::Open(index)) if index == input => session.send(input, &message, true).unwrap(),
            Ok(Seen::Open(_)) => {}
            Ok(Seen::Data(index, data)) => {
                assert_eq!(index, input);
                assert_eq!(data, message);
                echoed = true;
            }
            Err(_) => {}
        }
    }
    session.stop();

    assert!(connected, "DTLS connected");
    assert!(frames.len() >= 30, "got {} frames", frames.len());
    assert!(frames[0].1, "the first frame is a key frame");
    for pair in frames.windows(2) {
        assert_eq!(pair[1].0, pair[0].0.wrapping_add(1), "frames arrive in order");
    }
    assert!(echoed, "the input message came back");
    let _ = events;
    eprintln!("first frame after {:?}", first_frame.unwrap());
}

/// When the test hands the session the sender's candidates.
#[derive(Debug, Clone, Copy)]
enum Trickle {
    BeforeAnswer,
    BeforeStart,
    Running,
}

/// Splits an SDP into its candidate lines and the rest.
fn without_candidates(sdp: &str) -> (Vec<String>, String) {
    let (candidates, rest): (Vec<&str>, Vec<&str>) = sdp.lines().partition(|l| l.starts_with("a=candidate:"));
    assert!(!candidates.is_empty(), "the sender names a candidate");
    (
        candidates.into_iter().map(str::to_owned).collect(),
        rest.join("\r\n") + "\r\n",
    )
}

/// Counts frames until `wanted` of them came or ten seconds passed.
fn count_frames(rx: &mpsc::Receiver<Seen>, wanted: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut frames = 0;
    while Instant::now() < deadline && frames < wanted {
        if let Ok(Seen::Frame { .. }) = rx.recv_timeout(Duration::from_millis(100)) {
            frames += 1;
        }
    }
    frames
}

/// Streams from a sender whose answer names no candidate, so the session reaches it only through
/// the candidates added at `when`.
fn stream_with_trickled_candidates(when: Trickle) -> usize {
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    let (candidates, answer) = without_candidates(&sender.answer(&offer).unwrap());
    let add = || {
        for candidate in &candidates {
            session
                .add_remote_candidate(candidate.trim_start_matches("a="), None)
                .unwrap();
        }
        session.add_remote_candidate("", None).unwrap();
    };
    if let Trickle::BeforeAnswer = when {
        add();
    }
    session.apply_answer(&answer).unwrap();
    if let Trickle::BeforeStart = when {
        add();
    }
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();
    if let Trickle::Running = when {
        add();
    }
    let frames = count_frames(&rx, 30);
    session.stop();
    frames
}

#[test]
fn a_sender_known_only_by_trickled_candidates_streams() {
    for when in [Trickle::BeforeAnswer, Trickle::BeforeStart, Trickle::Running] {
        assert!(stream_with_trickled_candidates(when) >= 30, "candidates added {when:?}");
    }
}

#[test]
fn a_candidate_for_another_answer_is_never_checked() {
    let decoy = UdpSocket::bind("127.0.0.1:0").unwrap();
    decoy.set_nonblocking(true).unwrap();
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    let answer = sender.answer(&offer).unwrap();
    let stale = format!(
        "candidate:1 1 udp 2130706431 127.0.0.1 {} typ host ufrag stale",
        decoy.local_addr().unwrap().port()
    );
    session.add_remote_candidate(&stale, None).unwrap();
    session.apply_answer(&answer).unwrap();
    session.add_remote_candidate(&stale, None).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();
    session.add_remote_candidate(&stale, None).unwrap();
    let frames = count_frames(&rx, 30);
    session.stop();
    assert!(frames >= 30, "got {frames} frames");
    assert!(
        decoy.recv_from(&mut [0; 2048]).is_err(),
        "the session checked a candidate for another answer"
    );
}

#[test]
fn candidates_that_come_before_the_restart_answer_reach_the_restarted_transport() {
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();
    assert_eq!(count_frames(&rx, 30), 30, "frames before the restart");

    let restart = session.restart_ice(false).unwrap();
    let (candidates, answer) = without_candidates(&sender.restart(&restart).unwrap());
    for candidate in &candidates {
        session.add_remote_candidate(candidate, None).unwrap();
    }
    session.apply_answer(&answer).unwrap();
    while rx.try_recv().is_ok() {}
    let frames = count_frames(&rx, 30);
    session.stop();
    assert_eq!(frames, 30, "frames after the restart");
}

/// Stops the session from the handler when it closes, and passes the frames on.
struct StopsOnClose {
    session: Arc<Session>,
    seen: mpsc::Sender<Seen>,
}

impl Handler for StopsOnClose {
    fn state(&mut self, state: State) {
        if state == State::Closed {
            self.session.stop();
        }
        let _ = self.seen.send(Seen::State(state));
    }
    fn video(&mut self, frame: VideoFrame<'_>) {
        let _ = self.seen.send(Seen::Frame {
            index: frame.data[6],
            codec: frame.codec,
            keyframe: frame.keyframe,
            len: frame.data.len(),
            rotation: frame.rotation,
            rtp_time: frame.rtp_time,
        });
    }
    fn channel_open(&mut self, _: usize) {}
    fn channel_close(&mut self, _: usize) {}
    fn channel_data(&mut self, _: usize, _: &[u8], _: bool) {}
}

#[test]
fn a_handler_stops_the_session_while_another_thread_waits_in_stop() {
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Arc::new(Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    }));
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session
        .start(Box::new(StopsOnClose {
            session: session.clone(),
            seen: tx,
        }))
        .unwrap();
    assert_eq!(count_frames(&rx, 1), 1);

    let (stopped, done) = mpsc::channel();
    let stopping = session.clone();
    std::thread::spawn(move || {
        stopping.stop();
        let _ = stopped.send(());
    });
    assert!(done.recv_timeout(Duration::from_secs(10)).is_ok(), "stop returned");
    let states = rx
        .try_iter()
        .filter_map(|seen| match seen {
            Seen::State(state) => Some(state),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(states.last(), Some(&State::Closed));
}

/// The clockwise turn of each of 60 frames, with a key frame every 30. The turns fall on frames
/// that are not key frames, and the sender gives the rotation only on key frames and turns, so
/// the frames in between read what the session remembers.
fn turn_at(index: usize) -> u16 {
    match index {
        5..15 => 90,
        15..35 => 180,
        35..45 => 270,
        _ => 0,
    }
}

const TURNED_FPS: u32 = 30;

/// Frames of about 2.5 KB, so each spans three RTP packets and only the last one carries the
/// rotation.
fn turned_video(rotation: impl Fn(usize) -> Option<u16>) -> Video {
    let mut video = Video::synthetic(60, 30, 2_500, TURNED_FPS);
    for (index, frame) in video.frames.iter_mut().enumerate() {
        frame.rotation = rotation(index);
    }
    video
}

fn start_session(sender: &Sender) -> (Session, mpsc::Receiver<Seen>) {
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();
    (session, rx)
}

/// The index and RTP time of the next frame within `deadline`, after checking its rotation
/// against `expected`.
fn next_checked(
    rx: &mpsc::Receiver<Seen>,
    expected: &impl Fn(usize) -> u16,
    deadline: Instant,
) -> Option<(usize, u64)> {
    while Instant::now() < deadline {
        if let Ok(Seen::Frame {
            index,
            rotation,
            rtp_time,
            ..
        }) = rx.recv_timeout(Duration::from_millis(100))
        {
            let index = usize::from(index);
            assert_eq!(rotation, expected(index), "frame {index}");
            return Some((index, rtp_time));
        }
    }
    None
}

/// Receives frames until each of `wanted` came, checking every frame's rotation against
/// `expected`, and returns the ones that never came.
fn check_rotations(rx: &mpsc::Receiver<Seen>, mut wanted: Vec<usize>, expected: impl Fn(usize) -> u16) -> Vec<usize> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !wanted.is_empty()
        && let Some((index, _)) = next_checked(rx, &expected, deadline)
    {
        wanted.retain(|i| *i != index);
    }
    wanted
}

#[test]
fn frames_carry_the_rotation_the_sender_last_gave() {
    let sender = Sender::new(turned_video(|index| Some(turn_at(index))), [127, 0, 0, 1].into());
    let (session, rx) = start_session(&sender);
    let turns = vec![5, 6, 15, 16, 30, 31, 35, 36, 45, 46];
    assert_eq!(check_rotations(&rx, turns.clone(), turn_at), Vec::<usize>::new());

    // Restarts ICE after frame 16. Frames 17 to 29 carry no rotation, so one of them from the
    // same pass of the clip, which its RTP time tells apart from a later pass, has to read the
    // 180 that frame 15 gave before the restart.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut turned = None;
    while turned.is_none()
        && let Some((index, rtp_time)) = next_checked(&rx, &turn_at, deadline)
    {
        turned = (index == 16).then_some(rtp_time);
    }
    let key_frame = turned.expect("frame 16 came") + 14 * u64::from(90_000 / TURNED_FPS);
    let answer = sender.restart(&session.restart_ice(false).unwrap()).unwrap();
    session.apply_answer(&answer).unwrap();
    while rx.try_recv().is_ok() {}
    let mut kept = false;
    while !kept
        && let Some((index, rtp_time)) = next_checked(&rx, &turn_at, deadline)
        && rtp_time < key_frame
    {
        kept = (17..30).contains(&index);
    }
    assert!(
        kept,
        "no frame without a rotation came between the restart and the next key frame"
    );
    assert_eq!(check_rotations(&rx, turns, turn_at), Vec::<usize>::new());
    session.stop();
}

#[test]
fn a_new_stream_starts_upright() {
    let mut video = turned_video(|index| (index < 30).then_some(90));
    video.frames[30].new_stream = true;
    let sender = Sender::new(video, [127, 0, 0, 1].into());
    let (session, rx) = start_session(&sender);
    let expected = |index| if index < 30 { 90 } else { 0 };
    assert_eq!(
        check_rotations(&rx, vec![1, 29, 30, 31, 59], expected),
        Vec::<usize>::new()
    );
    assert_eq!(check_rotations(&rx, vec![0, 1], expected), Vec::<usize>::new());
    session.stop();
}

/// Announces a channel before two negotiated ones, on the stream ids either DTLS role picks first.
/// The announced channel takes an id of its role's parity, which must not be one a negotiated
/// channel already claims, so all three open.
#[test]
fn an_announced_channel_leaves_negotiated_streams_alone() {
    let sender = Sender::new(Video::synthetic(120, 30, 1_000, 60), [127, 0, 0, 1].into());
    sender.add_negotiated_channel(1);
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_video().unwrap();
    let announced = session.add_channel("announced", true, None).unwrap();
    let even = session.add_negotiated_channel("even", 0, true, None).unwrap();
    let odd = session.add_negotiated_channel("odd", 1, true, None).unwrap();
    assert_eq!(
        (announced, even, odd),
        (0, 1, 2),
        "indices follow the order of the calls"
    );
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();

    // Each channel sends its index. The sender has the announced channel and stream 1 only, so
    // just those two echo, and an index that named the other negotiated stream gets the echo
    // meant for `odd`.
    let deadline = Instant::now() + Duration::from_secs(5);
    let (mut opened, mut echoed) = (Vec::new(), Vec::new());
    while Instant::now() < deadline && (opened.len() < 3 || echoed.len() < 2) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Seen::Open(index)) => {
                opened.push(index);
                session.send(index, &[index as u8], true).unwrap();
            }
            Ok(Seen::Data(index, data)) => {
                assert_eq!(data, [index as u8], "the echo came back on the channel it was sent on");
                echoed.push(index);
            }
            _ => {}
        }
    }
    session.stop();
    opened.sort();
    echoed.sort();
    assert_eq!(opened, [announced, even, odd], "every channel opened");
    assert_eq!(
        echoed,
        [announced, odd],
        "the echoes came on the channels the sender has"
    );
}

/// The offer lists its sections in the order they were added. Every data channel shares the one
/// application section, which sits where the first channel was added.
#[test]
fn the_offer_keeps_the_order_sections_were_added_in() {
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    assert!(session.create_offer().is_err(), "an empty session has nothing to offer");
    session.add_channel("announced", true, None).unwrap();
    session.add_video().unwrap();
    session.add_negotiated_channel("control", 1, true, None).unwrap();
    session.add_audio().unwrap();
    let offer = session.create_offer().unwrap();
    let kinds = offer
        .lines()
        .filter_map(|line| line.strip_prefix("m="))
        .filter_map(|media| media.split(' ').next())
        .collect::<Vec<_>>();
    assert_eq!(kinds, ["application", "video", "audio"]);
}

/// An answer that parses but does not fit the offer is refused, and the session stays offered, so
/// a second offer cannot register the same negotiated stream again.
#[test]
fn a_refused_answer_leaves_the_session_offered() {
    let sender = Sender::new(Video::synthetic(120, 30, 1_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_video().unwrap();
    session.add_negotiated_channel("control", 1, true, None).unwrap();
    session.create_offer().unwrap();

    let other = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    other.add_audio().unwrap();
    let misfit = sender.answer(&other.create_offer().unwrap()).unwrap();
    assert!(
        session.apply_answer(&misfit).is_err(),
        "the answer to another offer is refused"
    );

    assert!(session.add_negotiated_channel("control", 1, true, None).is_err());
    assert!(session.create_offer().is_err());
}
