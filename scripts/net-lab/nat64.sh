#!/bin/sh
# Streams from the test sender to a client on an IPv6-only network that reaches the IPv4 sender
# and coturn only through a NAT64 (tayga) and DNS64 (CoreDNS), and prints, for each case, which
# path media took, how soon the first frame came and the frame rate. It fails when a case takes
# another path or streams below 55 fps.
#
# Usage: scripts/net-lab/nat64.sh [--keep]
#
# The sender answers with IPv4 candidates only, and the network's prefix is fd00:6464::/96
# rather than the well-known one, so the client has to discover it.
#
# Needs Docker, openssl and the 60 fps sample clip from scripts/make-test-video.sh.
set -eu

lab_extra=nat64.yaml
. "$(dirname "$0")/lab.sh"
compose build -q nat64
start_lab coturn sender nat64 dns64

# Runs the receiver on the IPv6-only network, routing the NAT64 prefix to tayga and resolving
# through DNS64.
ipv6_only() {
    compose run --rm -T client6 sh -ec "
        ip -6 route add fd00:6464::/96 via fd00:64::64
        printf 'nameserver fd00:64::53\n' > /etc/resolv.conf
        /lab/bin/receive http://sender.test:8080/offer --seconds 5 $*
    " 2>&1
}

echo "== IPv6 only, no relay"
check 'Direct' ipv6_only
echo "== IPv6 only, UDP relay by name, relay only"
check 'Relay(Udp)' ipv6_only --relay-only --turn turn:turn.test:3478 lab lab-secret
echo "== IPv6 only, UDP relay by IPv4 address, relay only"
check 'Relay(Udp)' ipv6_only --relay-only --turn turn:172.30.2.2:3478 lab lab-secret
echo "== IPv6 only, TCP relay by name, relay only"
check 'Relay(Tcp)' ipv6_only --relay-only --turn 'turn:turn.test:3478?transport=tcp' lab lab-secret
echo "== IPv6 only, TLS relay on 443 by name, relay only"
check 'Relay(Tls)' ipv6_only --relay-only --turn 'turns:turn.test:443?transport=tcp' lab lab-secret
finish
