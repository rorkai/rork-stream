//! Receives a stream from a server that answers an SDP offer posted over HTTP, such as
//! `rork-stream-dev-server`, and prints what happened.
//!
//! Usage: `receive <http://host:port/offer> [--turn URL USER PASSWORD]... [--relay-only]
//! [--loopback] [--seconds N]`.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rork_stream::{Config, Handler, IceServer, Interfaces, Path, Session, State, VideoFrame};

enum Seen {
    State(State),
    Path(Path),
    Frame,
}

struct Report(mpsc::Sender<(Instant, Seen)>);

impl Handler for Report {
    fn state(&mut self, state: State) {
        let _ = self.0.send((Instant::now(), Seen::State(state)));
    }
    fn video(&mut self, _frame: VideoFrame<'_>) {
        let _ = self.0.send((Instant::now(), Seen::Frame));
    }
    fn channel_open(&mut self, _index: usize) {}
    fn channel_close(&mut self, _index: usize) {}
    fn channel_data(&mut self, _index: usize, _data: &[u8], _binary: bool) {}
    fn path(&mut self, path: Path) {
        let _ = self.0.send((Instant::now(), Seen::Path(path)));
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut url = None;
    let mut servers = Vec::new();
    let mut relay_only = false;
    let mut interfaces = Interfaces::All;
    let mut seconds = 5;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--turn" => {
                let mut next = || args.next().expect("--turn needs a URL, a user name and a password");
                servers.push(IceServer {
                    url: next(),
                    username: Some(next()),
                    credential: Some(next()),
                });
            }
            "--relay-only" => relay_only = true,
            "--loopback" => interfaces = Interfaces::Loopback,
            "--seconds" => {
                seconds = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .expect("--seconds needs a number")
            }
            _ => url = Some(arg),
        }
    }
    let Some(url) = url else {
        eprintln!(
            "usage: receive <http://host:port/offer> [--turn URL USER PASSWORD]... [--relay-only] [--loopback] [--seconds N]"
        );
        std::process::exit(2);
    };

    let session = Session::new(Config { interfaces, relay_only });
    for server in servers {
        session.add_ice_server(server);
    }
    session.add_video().expect("video section");
    let started = Instant::now();
    let offer = session.create_offer().expect("offer");
    let answer = post(&url, &offer);
    session.apply_answer(&answer).expect("answer");
    let (sender, seen) = mpsc::channel();
    session.start(Box::new(Report(sender))).expect("start");

    let ms = |at: Instant| at.duration_since(started).as_secs_f64() * 1000.0;
    let end = started + Duration::from_secs(seconds);
    let (mut frames, mut first_frame) = (0u32, None);
    while let Ok((at, event)) = seen.recv_timeout(end.saturating_duration_since(Instant::now())) {
        match event {
            Seen::State(state) => println!("{:8.1} ms  state {state:?}", ms(at)),
            Seen::Path(path) => println!("{:8.1} ms  path {path:?}", ms(at)),
            Seen::Frame => {
                frames += 1;
                first_frame.get_or_insert(at);
            }
        }
        if Instant::now() >= end {
            break;
        }
    }
    session.stop();
    // Over the time from the first frame to the end, so a stream that stalls partway scores low.
    let fps = match first_frame {
        Some(first) if frames > 1 => f64::from(frames - 1) / end.duration_since(first).as_secs_f64(),
        _ => 0.0,
    };
    match first_frame {
        Some(first) => println!("first frame {:.1} ms, {frames} frames, {fps:.1} fps", ms(first)),
        None => println!("no frames"),
    }
}

/// Posts the offer and returns the answer's body, for a plain `http://` URL.
fn post(url: &str, offer: &str) -> String {
    let rest = url.strip_prefix("http://").expect("an http:// URL");
    let (authority, path) = rest
        .split_once('/')
        .map_or((rest, "/".to_owned()), |(a, p)| (a, format!("/{p}")));
    let mut stream = TcpStream::connect(authority).expect("connect to the offer URL");
    write!(
        stream,
        "POST {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{offer}",
        offer.len()
    )
    .expect("send the offer");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read the answer");
    let (head, body) = response.split_once("\r\n\r\n").expect("an HTTP response");
    assert!(
        head.starts_with("HTTP/1.1 201"),
        "the server answered {}",
        head.lines().next().unwrap_or("")
    );
    body.to_owned()
}
