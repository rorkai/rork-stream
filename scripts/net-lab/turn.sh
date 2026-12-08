#!/bin/sh
# Streams from the test sender through coturn in Docker and prints, for each network, which path
# media took, how soon the first frame came and the frame rate. It fails when a case takes another
# path or streams below 55 fps.
#
# Usage: scripts/net-lab/turn.sh [--keep]
#
# The sender advertises an address on a network the client cannot reach, so every case but the
# first two needs the relay. The client then blocks all its UDP with iptables in the cases that
# name it. With --keep the lab keeps running afterwards, with coturn on 127.0.0.1:3478 (UDP and
# TCP) and 127.0.0.1:443 (TLS), and the sender's offer URL on http://127.0.0.1:8080/offer, for
# a run from the demo app. Its TLS certificate is for 127.0.0.1 and turn.test, issued by the CA
# in scripts/net-lab/.state/certs/ca.pem, which a simulator trusts after
# `xcrun simctl keychain <device> add-root-cert`. The script issues a new CA when the
# certificate is a day from expiry, and a simulator then needs the new one.
#
# Needs Docker, openssl and the 60 fps sample clip from scripts/make-test-video.sh.
set -eu

. "$(dirname "$0")/lab.sh"
start_lab coturn sender

udp="--turn turn:turn.test:3478 lab lab-secret"
tcp="--turn turn:turn.test:3478?transport=tcp lab lab-secret"
tls="--turn turns:turn.test:443?transport=tcp lab lab-secret"

# Runs the receiver from inside the sender's container, where the direct path works.
beside() {
    compose exec -T sender /lab/bin/receive http://127.0.0.1:8080/offer --seconds 5 "$@" 2>&1
}

# Runs the receiver on the client network, after dropping all its UDP when $1 is all-udp.
across() {
    block=$1
    shift
    compose --profile client run --rm -T client sh -ec "
        [ $block != all-udp ] || iptables -A OUTPUT -p udp -j DROP
        /lab/bin/receive http://172.30.2.3:8080/offer --seconds 5 $*
    " 2>&1
}

echo "== direct path open, UDP relay offered"
check 'Direct' beside $udp
echo "== direct path open, relay only"
check 'Relay(Udp)' beside --relay-only $udp
echo "== the sender's address unreachable, UDP, TCP and TLS relays offered"
check 'Relay(*)' across none $udp $tcp $tls
echo "== all UDP blocked, UDP, TCP and TLS relays offered"
check 'Relay(T*)' across all-udp $udp $tcp $tls
echo "== all UDP blocked, TCP relay only"
check 'Relay(Tcp)' across all-udp $tcp
echo "== all UDP blocked, TLS relay on 443 only"
check 'Relay(Tls)' across all-udp $tls
finish
