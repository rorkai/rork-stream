//! Runs the client against the test sender through a TURN server on the loopback interface.

use std::io;
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use rork_stream::{Config, Handler, IceServer, Interfaces, Path, RelayTransport, Session, State, VideoFrame};
use test_sender::{Sender, Video};
use turn_server_proto::api::{TurnServerApi, TurnServerPollRet};
use turn_server_proto::server::TurnServer;
use turn_server_proto::stun::agent::Transmit;
use turn_server_proto::types::prelude::DelayedTransmitBuild;
use turn_server_proto::types::{Instant as TurnInstant, TransportType};

enum Seen {
    State(State),
    Path(Path),
    Frame,
    Candidate(String, String),
}

struct Collect(mpsc::Sender<Seen>);

impl Handler for Collect {
    fn state(&mut self, state: State) {
        let _ = self.0.send(Seen::State(state));
    }
    fn video(&mut self, _: VideoFrame<'_>) {
        let _ = self.0.send(Seen::Frame);
    }
    fn channel_open(&mut self, _: usize) {}
    fn channel_close(&mut self, _: usize) {}
    fn channel_data(&mut self, _: usize, _: &[u8], _: bool) {}
    fn path(&mut self, path: Path) {
        let _ = self.0.send(Seen::Path(path));
    }
    fn local_candidate(&mut self, candidate: &str, mid: &str) {
        let _ = self.0.send(Seen::Candidate(candidate.to_owned(), mid.to_owned()));
    }
}

/// A TURN server on a loopback UDP port, run on its own thread until dropped.
struct Relay {
    address: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Relay {
    fn start() -> Relay {
        Relay::listen(UdpSocket::bind("127.0.0.1:0").unwrap())
    }

    fn listen(listen: UdpSocket) -> Relay {
        listen.set_nonblocking(true).unwrap();
        let address = listen.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::spawn(move || {
            let base = Instant::now();
            let now = || TurnInstant::from_nanos(base.elapsed().as_nanos() as i64);
            let mut server = TurnServer::new(TransportType::Udp, address, "test".into());
            server.add_user("user".into(), "password".into());
            let mut sockets = vec![listen];
            let mut buf = [0u8; 2048];
            while !stopping.load(Ordering::Relaxed) {
                let mut idle = true;
                for i in 0..sockets.len() {
                    let local = sockets[i].local_addr().unwrap();
                    while let Ok((n, from)) = sockets[i].recv_from(&mut buf) {
                        idle = false;
                        let transmit = Transmit::new(&buf[..n], TransportType::Udp, from, local);
                        if let Some(reply) = server.recv(transmit, now()) {
                            send(&sockets, reply.from, reply.to, &reply.data.build());
                        }
                    }
                }
                loop {
                    match server.poll(now()) {
                        TurnServerPollRet::AllocateSocket {
                            transport,
                            listen_addr,
                            client_addr,
                            allocation_transport,
                            family,
                        } => {
                            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
                            socket.set_nonblocking(true).unwrap();
                            let relayed = socket.local_addr().unwrap();
                            sockets.push(socket);
                            server.allocated_socket(
                                transport,
                                listen_addr,
                                client_addr,
                                allocation_transport,
                                family,
                                Ok(relayed),
                                now(),
                            );
                        }
                        TurnServerPollRet::WaitUntil(_) => break,
                        _ => {}
                    }
                }
                while let Some(transmit) = server.poll_transmit(now()) {
                    send(&sockets, transmit.from, transmit.to, &transmit.data);
                }
                if idle {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        Relay {
            address,
            stop,
            thread: Some(thread),
        }
    }
}

fn send(sockets: &[UdpSocket], from: SocketAddr, to: SocketAddr, data: &[u8]) {
    if let Some(socket) = sockets.iter().find(|s| s.local_addr().ok() == Some(from)) {
        let _ = socket.send_to(data, to).or_else(|e| {
            if e.kind() == io::ErrorKind::WouldBlock {
                Ok(0)
            } else {
                Err(e)
            }
        });
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The mid the answer's `BUNDLE` group names first, which trickled candidates are signaled under.
fn bundle_tag(answer: &str) -> String {
    let group = answer.lines().find_map(|l| l.strip_prefix("a=group:BUNDLE "));
    group.and_then(|g| g.split_whitespace().next()).unwrap().to_owned()
}

/// Streams for a few seconds and returns the paths reported and the number of frames.
fn stream(relay: &Relay, relay_only: bool) -> (Vec<Path>, usize) {
    stream_through(&format!("turn:{}", relay.address), relay_only)
}

fn stream_through(url: &str, relay_only: bool) -> (Vec<Path>, usize) {
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only,
        offer_h265: false,
    });
    session.add_ice_server(IceServer {
        url: url.into(),
        username: Some("user".into()),
        credential: Some("password".into()),
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut paths, mut frames) = (Vec::new(), 0);
    while Instant::now() < deadline && frames < 30 {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Seen::Path(path)) => paths.push(path),
            Ok(Seen::Frame) => frames += 1,
            Ok(Seen::State(_) | Seen::Candidate(..)) | Err(_) => {}
        }
    }
    session.stop();
    (paths, frames)
}

#[test]
fn relay_only_streams_through_the_turn_server() {
    let relay = Relay::start();
    let (paths, frames) = stream(&relay, true);
    assert!(frames >= 30, "got {frames} frames");
    assert_eq!(paths, [Path::Relay(RelayTransport::Udp)]);
}

#[test]
fn the_direct_path_wins_the_race_when_it_works() {
    let relay = Relay::start();
    let (paths, frames) = stream(&relay, false);
    assert!(frames >= 30, "got {frames} frames");
    assert_eq!(paths, [Path::Direct]);
}

#[test]
fn a_relay_only_session_fails_once_its_relay_is_unreachable() {
    let closed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: true,
        offer_h265: false,
    });
    session.add_ice_server(IceServer {
        url: format!("turn:{address}"),
        username: Some("user".into()),
        credential: Some("password".into()),
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();
    let mut states = Vec::new();
    while let Ok(seen) = rx.recv_timeout(Duration::from_secs(10)) {
        if let Seen::State(state) = seen {
            states.push(state);
            if state == State::Closed {
                break;
            }
        }
    }
    session.stop();
    assert_eq!(states, [State::Checking, State::Failed, State::Closed]);
}

#[test]
fn a_relay_moves_on_when_its_first_address_refuses() {
    // The relay tries localhost's 127.0.0.1 before its ::1, and only ::1 has the server.
    let Ok(listen) = UdpSocket::bind("[::1]:0") else {
        eprintln!("skipped: no IPv6 loopback");
        return;
    };
    let port = listen.local_addr().unwrap().port();
    let names = ("localhost", port).to_socket_addrs().unwrap().collect::<Vec<_>>();
    if !names.iter().any(SocketAddr::is_ipv4) || !names.iter().any(SocketAddr::is_ipv6) {
        eprintln!("skipped: localhost does not resolve to both families here ({names:?})");
        return;
    }
    assert!(
        UdpSocket::bind(("127.0.0.1", port)).is_ok(),
        "port {port} is taken on 127.0.0.1"
    );
    let relay = Relay::listen(listen);
    let (paths, frames) = stream_through(&format!("turn:localhost:{port}"), true);
    assert!(frames >= 30, "got {frames} frames");
    assert_eq!(paths, [Path::Relay(RelayTransport::Udp)]);
    drop(relay);
}

#[test]
fn an_ice_restart_moves_a_running_session_onto_the_relay() {
    let relay = Relay::start();
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_ice_server(IceServer {
        url: format!("turn:{}", relay.address),
        username: Some("user".into()),
        credential: Some("password".into()),
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    session.apply_answer(&sender.answer(&offer).unwrap()).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();

    // Records paths and counts the frames that come once media is on `path`, until `frames` of
    // them came or ten seconds passed.
    let mut paths = Vec::new();
    let mut take = |path: Path, frames: usize| {
        let (deadline, mut seen) = (Instant::now() + Duration::from_secs(10), 0);
        while Instant::now() < deadline && seen < frames {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Seen::Path(now)) => {
                    paths.push(now);
                    seen = 0;
                }
                Ok(Seen::Frame) if paths.last() == Some(&path) => seen += 1,
                Ok(Seen::Frame) => {}
                Ok(Seen::State(_) | Seen::Candidate(..)) | Err(_) => {}
            }
        }
        seen
    };
    assert_eq!(take(Path::Direct, 30), 30);
    let restart = session.restart_ice(true).unwrap();
    assert!(
        !restart.contains("a=candidate"),
        "a relay-only restart offer names no address"
    );
    session.apply_answer(&sender.restart(&restart).unwrap()).unwrap();
    assert_eq!(take(Path::Relay(RelayTransport::Udp), 30), 30);
    session.stop();
    assert_eq!(paths, [Path::Direct, Path::Relay(RelayTransport::Udp)]);
}

#[test]
fn candidates_missing_from_the_offers_are_reported() {
    let relay = Relay::start();
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: false,
        offer_h265: false,
    });
    session.add_ice_server(IceServer {
        url: format!("turn:{}", relay.address),
        username: Some("user".into()),
        credential: Some("password".into()),
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    let answer = sender.answer(&offer).unwrap();
    session.apply_answer(&answer).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();
    let tag = bundle_tag(&answer);

    // Collects the candidates reported until those wanted came or ten seconds passed.
    let gather = |wanted: &[&str]| {
        let (deadline, mut seen) = (Instant::now() + Duration::from_secs(10), Vec::<String>::new());
        while Instant::now() < deadline && !wanted.iter().all(|kind| seen.iter().any(|c| c.contains(kind))) {
            if let Ok(Seen::Candidate(candidate, mid)) = rx.recv_timeout(Duration::from_millis(100)) {
                assert_eq!(mid, tag, "{candidate}");
                seen.push(candidate);
            }
        }
        seen
    };
    let first = gather(&[" typ relay"]);
    assert_eq!(
        first.len(),
        1,
        "only the relayed candidate is missing from the offer: {first:?}"
    );
    assert!(first[0].starts_with("candidate:"), "{first:?}");
    assert!(!offer.contains(" typ relay"));

    let restart = session.restart_ice(false).unwrap();
    session.apply_answer(&sender.restart(&restart).unwrap()).unwrap();
    let after = gather(&[" typ host", " typ relay"]);
    session.stop();
    assert!(
        after
            .iter()
            .any(|c| c.contains(" 127.0.0.1 ") && c.contains(" typ host")),
        "{after:?}"
    );
    assert!(
        after.iter().any(|c| c.contains(" typ relay") && *c != first[0]),
        "{after:?}"
    );
}

#[test]
fn relay_only_reaches_a_peer_that_admits_only_signaled_candidates() {
    let relay = Relay::start();
    let sender = Sender::new(Video::synthetic(120, 30, 20_000, 60), [127, 0, 0, 1].into());
    sender.set_signaled_only(true);
    let session = Session::new(Config {
        interfaces: Interfaces::Loopback,
        relay_only: true,
        offer_h265: false,
    });
    session.add_ice_server(IceServer {
        url: format!("turn:{}", relay.address),
        username: Some("user".into()),
        credential: Some("password".into()),
    });
    session.add_video().unwrap();
    let offer = session.create_offer().unwrap();
    let answer = sender.answer(&offer).unwrap();
    session.apply_answer(&answer).unwrap();
    let (tx, rx) = mpsc::channel();
    session.start(Box::new(Collect(tx))).unwrap();

    // Each relayed candidate is held back until the sender has turned the relay away, then
    // passed on, and media has to follow. An ICE restart allocates a new relayed address, which
    // the sender lets in only once it is signaled too.
    let stream = |mid: &str, mut held: Vec<String>| {
        let refused = sender.refused();
        let deadline = Instant::now() + Duration::from_secs(10);
        let (mut forwarded, mut frames) = (false, 0);
        while Instant::now() < deadline && frames < 30 {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Seen::Candidate(candidate, at)) => {
                    assert_eq!(at, mid);
                    held.push(candidate);
                }
                Ok(Seen::Frame) => {
                    assert!(forwarded, "media came before the candidate was signaled");
                    frames += 1;
                }
                Ok(Seen::State(_) | Seen::Path(_)) | Err(_) => {}
            }
            if sender.refused() > refused {
                for candidate in held.drain(..) {
                    sender.add_remote_candidate(&candidate).unwrap();
                    forwarded = true;
                }
            }
        }
        (forwarded, frames)
    };
    let (forwarded, frames) = stream(&bundle_tag(&answer), Vec::new());
    assert!(forwarded, "the session reported its relayed candidate");
    assert!(frames >= 30, "got {frames} frames");

    let decoy = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = decoy.local_addr().unwrap().port();
    sender
        .add_remote_candidate(&format!("candidate:1 1 udp 2122260223 127.0.0.1 {port} typ host"))
        .unwrap();
    let restart = sender.restart(&session.restart_ice(true).unwrap()).unwrap();
    session.apply_answer(&restart).unwrap();
    let mid = bundle_tag(&restart);
    let gathered = rx
        .try_iter()
        .filter_map(|seen| match seen {
            Seen::Candidate(candidate, at) => {
                assert_eq!(at, mid);
                Some(candidate)
            }
            _ => None,
        })
        .collect();
    let (forwarded, frames) = stream(&mid, gathered);
    assert!(forwarded, "the session reported its new relayed candidate");
    assert!(frames >= 30, "got {frames} frames after the restart");

    // The decoy was signaled before the restart, so the sender has to turn it away now.
    let refused = sender.refused();
    let deadline = Instant::now() + Duration::from_secs(5);
    while sender.refused() == refused && Instant::now() < deadline {
        decoy.send_to(b"decoy", sender_address(&answer)).unwrap();
        let _ = rx.recv_timeout(Duration::from_millis(20));
    }
    session.stop();
    assert!(
        sender.refused() > refused,
        "the sender still lets in a candidate signaled before the restart"
    );
}

/// The address of the host candidate in the sender's answer.
fn sender_address(answer: &str) -> SocketAddr {
    answer
        .lines()
        .find_map(|line| line.trim().strip_prefix("a=candidate:"))
        .and_then(|value| {
            let fields = value.split_whitespace().collect::<Vec<_>>();
            format!("{}:{}", fields.get(4)?, fields.get(5)?).parse().ok()
        })
        .expect("the answer's host candidate")
}
