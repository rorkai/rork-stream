//! Runs the client against the dev server over the loopback interface.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rork_stream::{Config, Handler, Interfaces, Session, State, VideoFrame};
use rork_stream_dev_server::{Sender, Video};

enum Seen {
    State(State),
    Frame {
        index: u8,
        keyframe: bool,
        len: usize,
        rotation: u16,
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
            keyframe: frame.keyframe,
            len: frame.data.len(),
            rotation: frame.rotation,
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
            Ok(Seen::Frame {
                index, keyframe, len, ..
            }) => {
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

/// Streams from a sender whose answer names no candidate, so the session reaches it only through
/// the candidates added afterwards, before `start` or once it runs.
fn stream_with_trickled_candidates(before_start: bool) -> usize {
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    let answer = sender.answer(&offer).unwrap();
    let (candidates, rest): (Vec<&str>, Vec<&str>) = answer.lines().partition(|l| l.starts_with("a=candidate:"));
    assert!(!candidates.is_empty(), "the sender names a candidate");
    session.apply_answer(&(rest.join("\r\n") + "\r\n")).unwrap();
    let (tx, rx) = mpsc::channel();
    if before_start {
        for candidate in &candidates {
            session.add_remote_candidate(candidate).unwrap();
        }
    }
    session.start(Box::new(Collect(tx))).unwrap();
    if !before_start {
        for candidate in &candidates {
            session
                .add_remote_candidate(candidate.trim_start_matches("a="))
                .unwrap();
        }
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut frames = 0;
    while Instant::now() < deadline && frames < 30 {
        if let Ok(Seen::Frame { .. }) = rx.recv_timeout(Duration::from_millis(100)) {
            frames += 1;
        }
    }
    session.stop();
    frames
}

#[test]
fn a_sender_known_only_by_trickled_candidates_streams() {
    assert!(
        stream_with_trickled_candidates(true) >= 30,
        "candidates added before the start"
    );
    assert!(
        stream_with_trickled_candidates(false) >= 30,
        "candidates added while running"
    );
}

/// Turns the picture while streaming. The sender gives the rotation only on key frames and on the
/// frame where it changes, so the 40 frames in a row that must follow each change are mostly
/// frames without it.
#[test]
fn frames_carry_the_rotation_the_sender_last_gave() {
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut previous = 0;
    for degrees in [0, 90, 270, 0] {
        sender.set_rotation(degrees);
        let mut rotations = Vec::new();
        while Instant::now() < deadline && rotations.iter().rev().take_while(|r| **r == degrees).count() < 40 {
            if let Ok(Seen::Frame { rotation, .. }) = rx.recv_timeout(Duration::from_millis(100)) {
                rotations.push(rotation);
            }
        }
        let turned = rotations.iter().position(|r| *r == degrees).unwrap_or(rotations.len());
        assert!(
            rotations[..turned].iter().all(|r| *r == previous),
            "frames before the turn to {degrees} keep {previous}: {rotations:?}"
        );
        assert!(
            rotations.len() - turned >= 40 && rotations[turned..].iter().all(|r| *r == degrees),
            "every frame after the turn to {degrees} keeps it: {rotations:?}"
        );
        previous = degrees;
    }
    session.stop();
}
