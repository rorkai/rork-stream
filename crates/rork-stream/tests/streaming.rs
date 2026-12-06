//! Runs the client against the dev server over the loopback interface.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rork_stream::{Config, Handler, Interfaces, Session, State, VideoFrame};
use rork_stream_dev_server::{Sender, Video};

enum Seen {
    State(State),
    Frame { index: u8, keyframe: bool, len: usize },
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
            keyframe: frame.keyframe,
            len: frame.data.len(),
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
            Ok(Seen::Frame { index, keyframe, len }) => {
                first_frame.get_or_insert_with(|| started.elapsed());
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
    });
    session.add_video().unwrap();
    session.add_negotiated_channel("control", 1, true, None).unwrap();
    session.create_offer().unwrap();

    let other = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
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
