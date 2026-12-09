//! Receives a stream from a server that answers an SDP offer posted over HTTP, such as
//! `test-sender`, and prints what happened.
//!
//! Usage: `receive <http://host:port/offer> [--turn URL USER PASSWORD]... [--relay-only]
//! [--loopback] [--seconds N] [--reconnect] [--h265]`.
//!
//! With `--h265` the offer puts H.265 ahead of H.264, and the sender picks which one it sends.
//!
//! With `--reconnect` it restarts ICE through a `PATCH` to the session URL from the answer's
//! `Location` when the host's addresses change or the session reports `Disconnected`, as an app
//! does on a change of network.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rork_stream::{Config, Handler, IceServer, Interfaces, Path, Session, State, VideoFrame};

enum Seen {
    State(State),
    Path(Path),
    Frame { rotation: u16 },
}

struct Report(mpsc::Sender<(Instant, Seen)>);

impl Handler for Report {
    fn state(&mut self, state: State) {
        let _ = self.0.send((Instant::now(), Seen::State(state)));
    }
    fn video(&mut self, frame: VideoFrame<'_>) {
        let rotation = frame.rotation;
        let _ = self.0.send((Instant::now(), Seen::Frame { rotation }));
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
    let mut reconnect = false;
    let mut offer_h265 = false;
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
            "--reconnect" => reconnect = true,
            "--h265" => offer_h265 = true,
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
            "usage: receive <http://host:port/offer> [--turn URL USER PASSWORD]... [--relay-only] [--loopback] [--seconds N] [--reconnect] [--h265]"
        );
        std::process::exit(2);
    };

    let session = Session::new(Config {
        interfaces,
        relay_only,
        offer_h265,
    });
    for server in servers {
        session.add_ice_server(server);
    }
    session.add_video().expect("video section");
    let started = Instant::now();
    let offer = session.create_offer().expect("offer");
    let (answer, location) = exchange("POST", "201", &url, &offer);
    session.apply_answer(&answer).expect("answer");
    let session_url = location.map(|path| resolve(&url, &path));
    let (sender, seen) = mpsc::channel();
    session.start(Box::new(Report(sender))).expect("start");

    let ms = |at: Instant| at.duration_since(started).as_secs_f64() * 1000.0;
    let end = started + Duration::from_secs(seconds);
    let (mut frames, mut first_frame, mut last_frame) = (0u32, None, None::<Instant>);
    let mut longest_gap = Duration::ZERO;
    let mut rotation = None;
    let mut addresses = host_addresses();
    let mut restart_due = None;
    while Instant::now() < end {
        let wait = Duration::from_millis(100).min(end.saturating_duration_since(Instant::now()));
        match seen.recv_timeout(wait) {
            Ok((at, Seen::State(state))) => {
                println!("{:8.1} ms  state {state:?}", ms(at));
                if reconnect && state == State::Disconnected {
                    restart_due.get_or_insert("disconnected");
                }
            }
            Ok((at, Seen::Path(path))) => println!("{:8.1} ms  path {path:?}", ms(at)),
            Ok((at, Seen::Frame { rotation: degrees })) => {
                if rotation.replace(degrees) != Some(degrees) {
                    println!("{:8.1} ms  rotation {degrees}", ms(at));
                }
                frames += 1;
                first_frame.get_or_insert(at);
                if let Some(last) = last_frame {
                    longest_gap = longest_gap.max(at - last);
                }
                last_frame = Some(at);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        if reconnect && host_addresses() != addresses {
            addresses = host_addresses();
            restart_due.get_or_insert("addresses changed");
        }
        if let Some(reason) = restart_due.take() {
            println!("{:8.1} ms  restart, {reason}", ms(Instant::now()));
            let url = session_url.as_deref().expect("a Location in the answer");
            let offer = session.restart_ice(relay_only).expect("restart offer");
            let (answer, _) = exchange("PATCH", "200", url, &offer);
            session.apply_answer(&answer).expect("restart answer");
        }
    }
    session.stop();
    if let Some(last) = last_frame {
        longest_gap = longest_gap.max(Instant::now().min(end).saturating_duration_since(last));
    }
    // Over the time from the first frame to the end, so a stream that stalls partway scores low.
    let fps = match first_frame {
        Some(first) if frames > 1 => f64::from(frames - 1) / end.duration_since(first).as_secs_f64(),
        _ => 0.0,
    };
    match first_frame {
        Some(first) => println!(
            "first frame {:.1} ms, {frames} frames, {fps:.1} fps, longest gap {:.0} ms",
            ms(first),
            longest_gap.as_secs_f64() * 1000.0
        ),
        None => println!("no frames"),
    }
}

/// The host's addresses other than loopback, which change with the network.
fn host_addresses() -> Vec<std::net::IpAddr> {
    let mut addresses = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .map(|i| i.ip())
        .collect::<Vec<_>>();
    addresses.sort();
    addresses
}

/// How long one signaling request may take, so a request lost with the old network cannot hold
/// the run past its end.
const SIGNALING_TIMEOUT: Duration = Duration::from_secs(3);

/// Splits a plain `http://` URL into its authority and path.
fn split(url: &str) -> (&str, String) {
    let rest = url.strip_prefix("http://").expect("an http:// URL");
    rest.split_once('/')
        .map_or((rest, "/".to_owned()), |(a, p)| (a, format!("/{p}")))
}

/// The URL a `Location` header names, which may be a path on the same server.
fn resolve(url: &str, location: &str) -> String {
    if location.starts_with('/') {
        format!("http://{}{location}", split(url).0)
    } else {
        location.to_owned()
    }
}

/// Sends the offer with `method` and returns the answer's body and `Location` header, for a plain
/// `http://` URL.
fn exchange(method: &str, status: &str, url: &str, offer: &str) -> (String, Option<String>) {
    let (authority, path) = split(url);
    let mut stream = authority
        .to_socket_addrs()
        .expect("an address for the offer URL")
        .find_map(|address| TcpStream::connect_timeout(&address, SIGNALING_TIMEOUT).ok())
        .expect("connect to the offer URL");
    stream
        .set_read_timeout(Some(SIGNALING_TIMEOUT))
        .expect("a read timeout");
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{offer}",
        offer.len()
    )
    .expect("send the offer");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read the answer");
    let (head, body) = response.split_once("\r\n\r\n").expect("an HTTP response");
    assert!(
        head.starts_with(&format!("HTTP/1.1 {status}")),
        "the server answered {}",
        head.lines().next().unwrap_or("")
    );
    let location = head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("location").then(|| value.trim().to_owned())
    });
    (body.to_owned(), location)
}
