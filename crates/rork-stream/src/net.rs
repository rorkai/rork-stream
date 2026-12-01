//! Local addresses and the UDP sockets bound to them.

use std::io;
use std::net::{IpAddr, SocketAddr};

use mio::net::UdpSocket;

/// Which local addresses the session gathers host candidates on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Interfaces {
    /// Every address of every interface that is up, except loopback and link-local.
    #[default]
    All,
    /// Only the IPv4 loopback address, for a peer on the same machine.
    Loopback,
}

/// The addresses to bind one socket each, in the order of the interface list.
///
/// One socket per address lets the ICE agent choose the interface a check leaves from, which a
/// socket bound to the wildcard address cannot do (RFC 8445 section 5.1.1.1).
pub fn local_addresses(interfaces: Interfaces) -> io::Result<Vec<IpAddr>> {
    if interfaces == Interfaces::Loopback {
        return Ok(vec![IpAddr::from([127, 0, 0, 1])]);
    }
    let mut out = Vec::new();
    for interface in if_addrs::get_if_addrs()? {
        let ip = interface.ip();
        if ip.is_loopback() || is_link_local(ip) || out.contains(&ip) {
            continue;
        }
        out.push(ip);
    }
    Ok(out)
}

fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// Binds a non-blocking UDP socket on an ephemeral port of `ip`.
pub fn bind(ip: IpAddr) -> io::Result<UdpSocket> {
    UdpSocket::bind(SocketAddr::new(ip, 0))
}
