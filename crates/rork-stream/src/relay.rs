//! Relayed candidates through TURN servers (RFC 8656) over UDP, TCP or TLS.
//!
//! Each server gets one [`Relay`] with its own socket. The session's loop feeds it what the
//! socket reads, and the relay hands back what the peer sent through the server. What the ICE
//! agent sends from the relayed address goes out through [`Relay::send`].

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use mio::net::{TcpStream, UdpSocket};
use mio::{Interest, Registry, Token};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection};
use rustls_platform_verifier::BuilderVerifierExt;
use turn_client_proto::api::{SendError, TurnClientApi, TurnConfig, TurnEvent, TurnPollRet, TurnRecvRet};
use turn_client_proto::prelude::DelayedTransmitBuild;
use turn_client_proto::stun::agent::Transmit;
use turn_client_proto::tcp::TurnClientTcp;
use turn_client_proto::types::{Instant as TurnInstant, TransportType, TurnCredentials};
use turn_client_proto::udp::TurnClientUdp;

use crate::session::IceServer;

const MAX_OUTGOING: usize = 256 * 1024;

// How long a relay may take from the start of the session to its allocation, lookup and
// connect included, before it counts as failed.
const SETUP_TIMEOUT: Duration = Duration::from_secs(10);

// How long one of a server's addresses may take to allocate while others are left to try.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(3);

turn_client_proto::impl_client!(Client, (Udp, TurnClientUdp), (Tcp, TurnClientTcp));

/// How the session reaches a TURN server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum RelayTransport {
    /// `turn:` over UDP.
    Udp = 1,
    /// `turn:` with `?transport=tcp`.
    Tcp = 2,
    /// `turns:`, TLS over TCP.
    Tls = 3,
}

impl RelayTransport {
    /// The type preference (RFC 8445 section 5.1.2.1) of a candidate relayed over this transport.
    /// UDP ranks above TCP and TCP above TLS, as libwebrtc ranks them (`p2p/base/port.h`), because
    /// a stream over TCP waits for every lost packet to come again before it passes on the next.
    pub(crate) fn type_preference(self) -> u32 {
        match self {
            RelayTransport::Udp => 2,
            RelayTransport::Tcp => 1,
            RelayTransport::Tls => 0,
        }
    }
}

/// A TURN server as its URL names it (RFC 7065 section 3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerUrl {
    pub transport: RelayTransport,
    pub host: String,
    pub port: u16,
}

impl ServerUrl {
    /// Reads a `turn:` or `turns:` URL. A `stun:` URL, or one that does not parse, gives `None`.
    pub fn parse(url: &str) -> Option<ServerUrl> {
        let (secure, rest) = if let Some(rest) = url.strip_prefix("turns:") {
            (true, rest)
        } else {
            (false, url.strip_prefix("turn:")?)
        };
        let (authority, query) = rest.split_once('?').unwrap_or((rest, ""));
        let tcp = match query.strip_prefix("transport=") {
            None if query.is_empty() => secure,
            Some("udp") if !secure => false,
            Some("tcp") => true,
            _ => return None,
        };
        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let (host, after) = bracketed.split_once(']')?;
            (host, after.strip_prefix(':'))
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            }
        };
        if host.is_empty() {
            return None;
        }
        let port = match port {
            Some(port) => port.parse().ok()?,
            None if secure => 5349,
            None => 3478,
        };
        let transport = match (secure, tcp) {
            (true, _) => RelayTransport::Tls,
            (false, true) => RelayTransport::Tcp,
            (false, false) => RelayTransport::Udp,
        };
        Some(ServerUrl {
            transport,
            host: host.to_owned(),
            port,
        })
    }
}

enum Socket {
    Udp(UdpSocket),
    Tcp { stream: TcpStream, connected: bool },
}

/// What a relay passes back to the session's loop.
pub(crate) enum Delivery {
    /// The server allocated `relayed`.
    Allocated { relayed: SocketAddr },
    /// The peer at `peer` sent `data` to the relayed address.
    Data { peer: SocketAddr, data: Vec<u8> },
}

/// One TURN server and its allocation.
pub(crate) struct Relay {
    pub url: ServerUrl,
    credentials: TurnCredentials,
    token: Token,
    base: Instant,
    server: Option<SocketAddr>,
    socket: Option<Socket>,
    client: Option<Client>,
    // A `turns:` server's TLS session, under the same TURN client as a `turn:` one over TCP.
    // turn-client-rustls 0.2.0 decrypts at most 2048 bytes a call and drops what rustls does
    // not take in one read, which stalled a 60 fps stream within a second (2026-12-02).
    tls: Option<ClientConnection>,
    outgoing: Vec<u8>,
    // Packets for peers whose channel the server is still creating, sent once it exists.
    waiting: Vec<(SocketAddr, Vec<u8>)>,
    pub relayed: Option<SocketAddr>,
    pub failed: bool,
    wait: Option<Instant>,
    give_up: Option<Instant>,
    // The server's addresses not tried yet, and when the current attempt moves on to them.
    remaining: Vec<SocketAddr>,
    attempt: Option<Instant>,
    retry: bool,
}

impl Relay {
    pub fn new(server: &IceServer, url: ServerUrl, token: Token, base: Instant) -> Relay {
        Relay {
            url,
            credentials: TurnCredentials::new(
                server.username.as_deref().unwrap_or(""),
                server.credential.as_deref().unwrap_or(""),
            ),
            token,
            base,
            server: None,
            socket: None,
            client: None,
            tls: None,
            outgoing: Vec::new(),
            waiting: Vec::new(),
            relayed: None,
            failed: false,
            wait: None,
            give_up: Some(base + SETUP_TIMEOUT),
            remaining: Vec::new(),
            attempt: None,
            retry: false,
        }
    }

    /// When the relay next needs [`Relay::timeout`].
    pub fn deadline(&self) -> Option<Instant> {
        if self.failed {
            return None;
        }
        [self.wait, self.give_up, self.attempt].into_iter().flatten().min()
    }

    /// Tries the server's addresses, once a lookup found them, until one allocates. IPv4 comes
    /// first, because the allocation is IPv4 whatever family reaches the server (RFC 6156
    /// section 4.2) and a host with IPv4 reaches it most directly. An IPv6-only network refuses
    /// an IPv4 address at once, so an IPv6 or synthesized NAT64 address after it gets its turn.
    pub fn connect(&mut self, addresses: &[SocketAddr], registry: &Registry, now: Instant, out: &mut Vec<Delivery>) {
        self.remaining = addresses.to_vec();
        self.remaining.sort_by_key(SocketAddr::is_ipv6);
        self.remaining.reverse();
        self.attempt_next(registry, now, out);
    }

    /// Opens a socket to the next address the host has a route to.
    fn attempt_next(&mut self, registry: &Registry, now: Instant, out: &mut Vec<Delivery>) {
        // `remaining` is in reverse order, so the next address is at its end.
        while let Some(server) = self.remaining.pop() {
            let opened = match self.url.transport {
                RelayTransport::Udp => open_udp(server).map(Socket::Udp),
                RelayTransport::Tcp | RelayTransport::Tls => open_tcp(server).map(|stream| Socket::Tcp {
                    stream,
                    connected: false,
                }),
            };
            let Ok(mut socket) = opened else { continue };
            let registered = match &mut socket {
                Socket::Udp(udp) => registry.register(udp, self.token, Interest::READABLE),
                Socket::Tcp { stream, .. } => {
                    registry.register(stream, self.token, Interest::READABLE | Interest::WRITABLE)
                }
            };
            if registered.is_err() {
                continue;
            }
            let udp = matches!(socket, Socket::Udp(_));
            self.server = Some(server);
            self.socket = Some(socket);
            self.attempt = (!self.remaining.is_empty()).then(|| now + ATTEMPT_TIMEOUT);
            if udp {
                self.start_client(now, out);
            }
            self.advance(registry, now, out);
            return;
        }
        self.remaining.clear();
        self.fail();
    }

    /// Drops the current attempt for the next address after it failed.
    fn advance(&mut self, registry: &Registry, now: Instant, out: &mut Vec<Delivery>) {
        if !std::mem::take(&mut self.retry) {
            return;
        }
        match self.socket.take() {
            Some(Socket::Udp(mut udp)) => drop(registry.deregister(&mut udp)),
            Some(Socket::Tcp { mut stream, .. }) => drop(registry.deregister(&mut stream)),
            None => {}
        }
        self.server = None;
        self.client = None;
        self.tls = None;
        self.outgoing.clear();
        self.waiting.clear();
        self.wait = None;
        self.attempt = None;
        self.attempt_next(registry, now, out);
    }

    /// Reads what the socket has and writes what waits, after the poll reported it ready.
    pub fn ready(&mut self, registry: &Registry, now: Instant, out: &mut Vec<Delivery>) {
        self.read_and_write(registry, now, out);
        self.advance(registry, now, out);
    }

    fn read_and_write(&mut self, registry: &Registry, now: Instant, out: &mut Vec<Delivery>) {
        if self.failed {
            return;
        }
        if let Some(Socket::Tcp { stream, connected }) = &mut self.socket
            && !*connected
        {
            // A non-blocking connect has finished once the stream has a peer address (mio 1.0
            // documentation of `TcpStream::connect`).
            match stream.peer_addr() {
                Ok(_) => {
                    *connected = true;
                    let _ = registry.reregister(stream, self.token, Interest::READABLE | Interest::WRITABLE);
                    self.start_client(now, out);
                }
                Err(e) if e.kind() == io::ErrorKind::NotConnected => {
                    if stream.take_error().ok().flatten().is_some() {
                        return self.fail();
                    }
                    return;
                }
                Err(_) => return self.fail(),
            }
        }
        let mut buf = [0u8; 4096];
        loop {
            let read = match &mut self.socket {
                Some(Socket::Udp(udp)) => udp.recv(&mut buf),
                Some(Socket::Tcp { stream, .. }) => match stream.read(&mut buf) {
                    Ok(0) => return self.fail(),
                    other => other,
                },
                None => return,
            };
            match read {
                Ok(n) if self.tls.is_some() => {
                    let Some(plain) = self.decrypt(&buf[..n]) else {
                        return self.fail();
                    };
                    if !plain.is_empty() {
                        self.receive(&plain, now, out);
                    }
                }
                Ok(n) => self.receive(&buf[..n], now, out),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return self.fail(),
            }
        }
        self.flush();
    }

    /// Lets the client retransmit, refresh and expire, at the time [`Relay::deadline`] named.
    pub fn timeout(&mut self, registry: &Registry, now: Instant, out: &mut Vec<Delivery>) {
        if self.give_up.is_some_and(|at| at <= now) {
            self.remaining.clear();
            self.fail();
        } else if self.attempt.is_some_and(|at| at <= now) {
            self.fail();
        } else if self.client.is_some() {
            self.pump(now, out);
        }
        self.advance(registry, now, out);
    }

    /// Sends `data` from the relayed address to `peer`. The first packet to a peer waits while
    /// the server creates a channel to it, so the first check is not lost to a retransmission
    /// timer.
    pub fn send(&mut self, peer: SocketAddr, data: &[u8], now: Instant, out: &mut Vec<Delivery>) {
        let turn_now = self.turn_now(now);
        let Some(client) = &mut self.client else { return };
        match client.send_to(TransportType::Udp, peer, data, turn_now) {
            Ok(Some(transmit)) => {
                let bytes = transmit.data.build();
                self.write(&bytes);
            }
            Ok(None) => {}
            Err(SendError::NoPermission) => {
                if self.waiting.iter().all(|(p, _)| p.ip() != peer.ip()) {
                    // A channel also installs the permission (RFC 8656 section 12) and costs 4
                    // bytes a packet instead of a Send indication's 36.
                    if client.bind_channel(TransportType::Udp, peer, turn_now).is_err() {
                        let _ = client.create_permission(TransportType::Udp, peer.ip(), turn_now);
                    }
                }
                if self.waiting.len() < 16 {
                    self.waiting.push((peer, data.to_vec()));
                }
            }
            Err(_) => {}
        }
        self.pump(now, out);
    }

    /// Releases the allocation and stops polling the socket, for a relay that an ICE restart
    /// replaces.
    pub fn shut(&mut self, registry: &Registry, now: Instant) {
        self.close(now);
        match &mut self.socket {
            Some(Socket::Udp(udp)) => drop(registry.deregister(udp)),
            Some(Socket::Tcp { stream, .. }) => drop(registry.deregister(stream)),
            None => {}
        }
        self.socket = None;
        self.fail();
    }

    /// Releases the allocation (RFC 8656 section 7) and sends what is left.
    pub fn close(&mut self, now: Instant) {
        let turn_now = self.turn_now(now);
        if let Some(client) = &mut self.client
            && client.delete(turn_now).is_ok()
        {
            let mut out = Vec::new();
            self.pump(now, &mut out);
        }
    }

    fn start_client(&mut self, now: Instant, out: &mut Vec<Delivery>) {
        let (Some(server), Some(socket)) = (self.server, &self.socket) else {
            return;
        };
        let local = match socket {
            Socket::Udp(udp) => udp.local_addr(),
            Socket::Tcp { stream, .. } => stream.local_addr(),
        };
        let Ok(local) = local else { return self.fail() };
        let config = TurnConfig::new(self.credentials.clone());
        self.client = Some(match self.url.transport {
            RelayTransport::Udp => TurnClientUdp::allocate(local, server, config).into(),
            RelayTransport::Tcp => TurnClientTcp::allocate(local, server, config).into(),
            RelayTransport::Tls => {
                let (Some(tls), Ok(name)) = (tls_config(), ServerName::try_from(self.url.host.clone())) else {
                    return self.fail();
                };
                let Ok(connection) = ClientConnection::new(tls, name) else {
                    return self.fail();
                };
                self.tls = Some(connection);
                TurnClientTcp::allocate(local, server, config).into()
            }
        });
        self.pump(now, out);
        self.seal(&[]);
    }

    fn receive(&mut self, data: &[u8], now: Instant, out: &mut Vec<Delivery>) {
        let turn_now = self.turn_now(now);
        let (Some(client), Some(server)) = (&mut self.client, self.server) else {
            return;
        };
        let transport = match self.url.transport {
            RelayTransport::Udp => TransportType::Udp,
            _ => TransportType::Tcp,
        };
        let local = client.local_addr();
        match client.recv(Transmit::new(data, transport, server, local), turn_now) {
            TurnRecvRet::PeerData(peer) => out.push(Delivery::Data {
                peer: peer.peer,
                data: peer.data().to_vec(),
            }),
            TurnRecvRet::Handled | TurnRecvRet::Ignored(_) | TurnRecvRet::PeerIcmp { .. } => {}
        }
        while let Some(peer) = client.poll_recv(turn_now) {
            out.push(Delivery::Data {
                peer: peer.peer,
                data: peer.data().to_vec(),
            });
        }
        self.pump(now, out);
    }

    /// Sends what the client queued, takes its events and asks when it next needs a timeout.
    fn pump(&mut self, now: Instant, out: &mut Vec<Delivery>) {
        let turn_now = self.turn_now(now);
        let Some(client) = &mut self.client else { return };
        let mut pending = Vec::new();
        let mut ready = Vec::new();
        let mut failed = false;
        let mut wait = None;
        loop {
            match client.poll(turn_now) {
                TurnPollRet::WaitUntil(at) => {
                    wait = Some(at.to_std(self.base));
                }
                TurnPollRet::Closed => failed = true,
                TurnPollRet::AllocateTcpSocket { .. } | TurnPollRet::TcpClose { .. } => continue,
            }
            break;
        }
        while let Some(transmit) = client.poll_transmit(turn_now) {
            pending.push(transmit.data.to_vec());
        }
        while let Some(event) = client.poll_event() {
            match event {
                TurnEvent::AllocationCreated(_, relayed) => {
                    self.relayed = Some(relayed);
                    self.give_up = None;
                    self.attempt = None;
                    self.remaining.clear();
                    out.push(Delivery::Allocated { relayed });
                }
                TurnEvent::AllocationCreateFailed(_) => failed = true,
                TurnEvent::ChannelCreated(_, peer) => ready.push(peer.ip()),
                TurnEvent::PermissionCreated(_, ip) => ready.push(ip),
                TurnEvent::ChannelCreateFailed(_, peer) => self.waiting.retain(|(p, _)| p.ip() != peer.ip()),
                TurnEvent::PermissionCreateFailed(_, ip) => self.waiting.retain(|(p, _)| p.ip() != ip),
                _ => {}
            }
        }
        self.wait = wait;
        for bytes in pending {
            self.write(&bytes);
        }
        if !ready.is_empty() {
            let (send, keep) = std::mem::take(&mut self.waiting)
                .into_iter()
                .partition(|(peer, _)| ready.contains(&peer.ip()));
            self.waiting = keep;
            for (peer, data) in send {
                self.send(peer, &data, now, out);
            }
        }
        if failed {
            self.fail();
        }
    }

    fn write(&mut self, bytes: &[u8]) {
        match &mut self.socket {
            Some(Socket::Udp(udp)) => {
                let _ = udp.send(bytes);
            }
            Some(Socket::Tcp { .. }) if self.tls.is_some() => self.seal(bytes),
            Some(Socket::Tcp { .. }) => {
                self.outgoing.extend_from_slice(bytes);
                self.flush();
            }
            None => {}
        }
    }

    /// Encrypts `plain` and queues the TLS records with what the handshake has to send.
    fn seal(&mut self, plain: &[u8]) {
        let Some(tls) = &mut self.tls else { return };
        if !plain.is_empty() && tls.writer().write_all(plain).is_err() {
            return self.fail();
        }
        while tls.wants_write() {
            if tls.write_tls(&mut self.outgoing).is_err() {
                return self.fail();
            }
        }
        self.flush();
    }

    /// Takes every byte the server sent into the TLS session and returns all plaintext it holds.
    fn decrypt(&mut self, mut cipher: &[u8]) -> Option<Vec<u8>> {
        let tls = self.tls.as_mut()?;
        let mut plain = Vec::new();
        while !cipher.is_empty() {
            tls.read_tls(&mut cipher).ok()?;
            tls.process_new_packets().ok()?;
            match tls.reader().read_to_end(&mut plain) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => return None,
            }
        }
        self.seal(&[]);
        Some(plain)
    }

    fn flush(&mut self) {
        let Some(Socket::Tcp {
            stream,
            connected: true,
        }) = &mut self.socket
        else {
            return;
        };
        while !self.outgoing.is_empty() {
            match stream.write(&self.outgoing) {
                Ok(n) => {
                    self.outgoing.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return self.fail(),
            }
        }
        // A receiver sends little, so a backlog this large means the server stopped reading.
        if self.outgoing.len() > MAX_OUTGOING {
            self.fail();
        }
    }

    /// Gives up the current address, for the next one if any is left and nothing was
    /// allocated, or for good.
    fn fail(&mut self) {
        if self.relayed.is_none() && !self.remaining.is_empty() {
            self.retry = true;
            return;
        }
        self.failed = true;
        self.relayed = None;
        self.wait = None;
    }

    fn turn_now(&self, now: Instant) -> TurnInstant {
        TurnInstant::from_nanos(now.saturating_duration_since(self.base).as_nanos() as i64)
    }
}

// Nagle's algorithm would hold a small write, such as a touch on a data channel, until the server
// acknowledged the last one, which adds up to a round trip to every input.
fn open_tcp(server: SocketAddr) -> io::Result<TcpStream> {
    let stream = TcpStream::connect(server)?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

fn open_udp(server: SocketAddr) -> io::Result<UdpSocket> {
    let any = match server {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
    };
    let socket = UdpSocket::bind(SocketAddr::new(any, 0))?;
    socket.connect(server)?;
    Ok(socket)
}

/// One TLS configuration for every `turns:` server, which checks the server's certificate the
/// way the system checks any other, with the system's trusted roots.
fn tls_config() -> Option<Arc<ClientConfig>> {
    static CONFIG: OnceLock<Option<Arc<ClientConfig>>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .ok()?
                .with_platform_verifier()
                .ok()
                .map(|builder| Arc::new(builder.with_no_client_auth()))
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::{RelayTransport, ServerUrl};

    #[test]
    fn turn_urls_name_their_transport_and_port() {
        let parse = |url| ServerUrl::parse(url).map(|u| (u.transport, u.host, u.port));
        let host = |h: &str| h.to_owned();
        assert_eq!(
            parse("turn:turn.example"),
            Some((RelayTransport::Udp, host("turn.example"), 3478))
        );
        assert_eq!(
            parse("turn:turn.example:80?transport=tcp"),
            Some((RelayTransport::Tcp, host("turn.example"), 80))
        );
        assert_eq!(
            parse("turns:turn.example:443?transport=tcp"),
            Some((RelayTransport::Tls, host("turn.example"), 443))
        );
        assert_eq!(
            parse("turns:[2001:db8::1]"),
            Some((RelayTransport::Tls, host("2001:db8::1"), 5349))
        );
        assert_eq!(parse("turns:turn.example?transport=udp"), None);
        assert_eq!(parse("stun:stun.example:3478"), None);
    }
}
