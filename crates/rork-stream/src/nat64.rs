//! Finds the network's NAT64 prefix (RFC 7050) and embeds IPv4 addresses in it (RFC 6052), so a
//! host on an IPv6-only network reaches a peer's IPv4 addresses through the network's NAT64.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

/// The addresses `ipv4only.arpa` has, which DNS64 embeds in the prefix (RFC 7050 section 2.2).
const WELL_KNOWN: [Ipv4Addr; 2] = [Ipv4Addr::new(192, 0, 0, 170), Ipv4Addr::new(192, 0, 0, 171)];

/// The prefix lengths RFC 6052 section 2.2 allows, each with the bytes that hold the IPv4
/// address. Byte 8 stays zero in every layout.
const LAYOUTS: [(usize, [usize; 4]); 6] = [
    (96, [12, 13, 14, 15]),
    (64, [9, 10, 11, 12]),
    (56, [7, 9, 10, 11]),
    (48, [6, 7, 9, 10]),
    (40, [5, 6, 7, 9]),
    (32, [4, 5, 6, 7]),
];

/// A NAT64 prefix and its length in bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Prefix {
    bytes: [u8; 16],
    len: usize,
}

impl Prefix {
    /// Asks the resolver for `ipv4only.arpa`. Only DNS64 gives it IPv6 addresses, and each
    /// holds a prefix of the network's NAT64s (RFC 7050 section 3). Blocks while the resolver
    /// works.
    pub fn discover() -> Vec<Prefix> {
        let mut prefixes = Vec::new();
        for address in ("ipv4only.arpa", 0).to_socket_addrs().into_iter().flatten() {
            if let IpAddr::V6(v6) = address.ip()
                && let Some(prefix) = Prefix::of(v6)
                && !prefixes.contains(&prefix)
            {
                prefixes.push(prefix);
            }
        }
        prefixes
    }

    /// The prefix under which `synthesized` holds one of the well-known addresses. An address
    /// that holds one at more than one length is skipped, because the answer for the other
    /// well-known address settles it (RFC 7050 section 3).
    fn of(synthesized: Ipv6Addr) -> Option<Prefix> {
        let bytes = synthesized.octets();
        let mut matches = LAYOUTS.iter().filter(|(_, at)| {
            let embedded = Ipv4Addr::from(at.map(|i| bytes[i]));
            WELL_KNOWN.contains(&embedded)
        });
        let (len, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let mut prefix = [0; 16];
        prefix[..len / 8].copy_from_slice(&bytes[..len / 8]);
        Some(Prefix {
            bytes: prefix,
            len: *len,
        })
    }

    /// The IPv6 address that reaches `v4` through this prefix's NAT64.
    pub fn synthesize(self, v4: Ipv4Addr) -> Ipv6Addr {
        let (_, at) = LAYOUTS
            .iter()
            .find(|(len, _)| *len == self.len)
            .expect("a known length");
        let mut bytes = self.bytes;
        for (i, octet) in at.iter().zip(v4.octets()) {
            bytes[*i] = octet;
        }
        Ipv6Addr::from(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v6(s: &str) -> Ipv6Addr {
        s.parse().unwrap()
    }

    #[test]
    fn every_prefix_length_embeds_as_rfc_6052_shows() {
        // The table in RFC 6052 section 2.4, for 192.0.2.33.
        let cases = [
            ("2001:db8::", 32, "2001:db8:c000:221::"),
            ("2001:db8:100::", 40, "2001:db8:1c0:2:21::"),
            ("2001:db8:122::", 48, "2001:db8:122:c000:2:2100::"),
            ("2001:db8:122:300::", 56, "2001:db8:122:3c0:0:221::"),
            ("2001:db8:122:344::", 64, "2001:db8:122:344:c0:2:2100:0"),
            ("2001:db8:122:344::", 96, "2001:db8:122:344::c000:221"),
        ];
        for (prefix, len, expected) in cases {
            let prefix = Prefix {
                bytes: v6(prefix).octets(),
                len,
            };
            assert_eq!(prefix.synthesize(Ipv4Addr::new(192, 0, 2, 33)), v6(expected), "/{len}");
        }
    }

    #[test]
    fn the_prefix_comes_from_a_synthesized_well_known_address() {
        let prefix = Prefix::of(v6("64:ff9b::c000:aa")).unwrap();
        assert_eq!(
            prefix.synthesize(Ipv4Addr::new(203, 0, 113, 5)),
            v6("64:ff9b::cb00:7105")
        );
        let prefix = Prefix::of(v6("2001:db8:122:344:c0:0:aa00:0")).unwrap();
        assert_eq!(prefix.len, 64);
        assert_eq!(Prefix::of(v6("2001:db8::1")), None);
        // 192.0.0.170 under 2001:db8::/32, which also reads as 192.0.0.170 under /96.
        assert_eq!(Prefix::of(v6("2001:db8:c000:aa::c000:aa")), None);
        assert_eq!(Prefix::of(v6("2001:db8:c000:ab::")).map(|p| p.len), Some(32));
    }
}
