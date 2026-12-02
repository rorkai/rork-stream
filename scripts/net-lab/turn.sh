#!/bin/sh
# Streams from the dev server through coturn in Docker and prints, for each network, which path
# media took, how soon the first frame came and the frame rate. It fails when a case takes another
# path or streams below 55 fps.
#
# Usage: scripts/net-lab/turn.sh [--keep]
#
# The sender advertises an address on a network the client cannot reach, so every case but the
# first two needs the relay. The client then blocks UDP to the sender, or all UDP, with
# iptables. With --keep the lab keeps running afterwards, with coturn on 127.0.0.1:3478 (UDP and
# TCP) and 127.0.0.1:443 (TLS), and the sender's offer URL on http://127.0.0.1:8080/offer, for
# a run from the demo app. Its TLS certificate is for 127.0.0.1 and turn.test, issued by the CA
# in scripts/net-lab/.state/certs/ca.pem, which a simulator trusts after
# `xcrun simctl keychain <device> add-root-cert`. The script issues a new CA when the
# certificate is a day from expiry, and a simulator then needs the new one.
#
# Needs Docker, openssl and the 60 fps sample clip from scripts/make-test-video.sh.
set -eu

lab=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$lab/../.." && pwd)
keep=""
[ "${1:-}" = "--keep" ] && keep=1

clip="$root/build/sample-60fps.h264"
if [ ! -f "$clip" ]; then
    echo "$clip is missing; run scripts/make-test-video.sh first" >&2
    exit 1
fi
state="$lab/.state"
mkdir -p "$state/certs" "$state/bin"
cp "$clip" "$state/sample.h264"

certs="$state/certs"
if ! openssl x509 -checkend 86400 -noout -in "$certs/server.pem" >/dev/null 2>&1; then
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30 \
        -keyout "$certs/ca.key" -out "$certs/ca.pem" -subj "/CN=rork-stream net-lab CA" 2>/dev/null
    openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
        -keyout "$certs/server.key" -out "$certs/server.csr" -subj "/CN=turn.test" 2>/dev/null
    printf 'subjectAltName=DNS:turn.test,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n' > "$certs/server.ext"
    openssl x509 -req -in "$certs/server.csr" -CA "$certs/ca.pem" -CAkey "$certs/ca.key" \
        -CAcreateserial -days 30 -extfile "$certs/server.ext" -out "$certs/server.pem" 2>/dev/null
    chmod 644 "$certs/server.key"
fi

echo "building the receiver and the dev server for Linux"
docker run --rm -v "$root:/src:ro" -v rork-stream-net-lab-cargo:/usr/local/cargo/registry \
    -v rork-stream-net-lab-target:/target -v "$state/bin:/out" -e CARGO_TARGET_DIR=/target -w /src \
    rust:1-bookworm sh -c 'cargo build -q --release -p rork-stream --example receive \
        && cargo build -q --release -p rork-stream-dev-server \
        && cp /target/release/examples/receive /target/release/rork-stream-dev-server /out/'

compose() { docker compose -p rork-stream-net-lab -f "$lab/compose.yaml" "$@"; }
compose --profile client build -q client
compose up -d --force-recreate coturn sender 2>/dev/null
[ -n "$keep" ] || trap 'compose down 2>/dev/null' EXIT
sleep 2

udp="--turn turn:turn.test:3478 lab lab-secret"
tcp="--turn turn:turn.test:3478?transport=tcp lab lab-secret"
tls="--turn turns:turn.test:443?transport=tcp lab lab-secret"

# Runs the receiver from inside the sender's container, where the direct path works.
beside() {
    compose exec -T sender /lab/bin/receive http://127.0.0.1:8080/offer --seconds 5 "$@" 2>&1
}

# Runs the receiver on the client network after dropping some of its UDP.
across() {
    block=$1
    shift
    compose --profile client run --rm -T client sh -ec "
        case $block in
            udp-to-sender) iptables -A OUTPUT -p udp -d 172.30.1.0/24 -j DROP ;;
            all-udp) iptables -A OUTPUT -p udp -j DROP ;;
        esac
        /lab/bin/receive http://172.30.2.3:8080/offer --seconds 5 $*
    " 2>&1
}

failures=0

# Prints a case's result and counts it as failed unless the last path matches the pattern in $1
# and the stream ran at 55 fps or more.
check() {
    want=$1
    shift
    out=$("$@") || out="$out
the receiver exited with an error"
    printf '%s\n' "$out" | grep -E 'path|first frame|no frames|error'
    path=$(printf '%s\n' "$out" | sed -n 's/.*path //p' | tail -1)
    fps=$(printf '%s\n' "$out" | sed -n 's/.* \([0-9.]*\) fps$/\1/p')
    case "$path" in
        $want) ;;
        *)
            echo "FAILED: expected path $want, got ${path:-none}"
            failures=$((failures + 1))
            return
            ;;
    esac
    if ! awk -v fps="${fps:-0}" 'BEGIN { exit !(fps >= 55) }'; then
        echo "FAILED: ${fps:-0} fps"
        failures=$((failures + 1))
    fi
}

echo "== direct path open, UDP relay offered"
check 'Direct' beside $udp
echo "== direct path open, relay only"
check 'Relay(Udp)' beside --relay-only $udp
echo "== UDP to the sender blocked, UDP, TCP and TLS relays offered"
check 'Relay(*)' across udp-to-sender $udp $tcp $tls
echo "== all UDP blocked, UDP, TCP and TLS relays offered"
check 'Relay(T*)' across all-udp $udp $tcp $tls
echo "== all UDP blocked, TCP relay only"
check 'Relay(Tcp)' across all-udp $tcp
echo "== all UDP blocked, TLS relay on 443 only"
check 'Relay(Tls)' across all-udp $tls
[ "$failures" -eq 0 ] || { echo "$failures cases failed" >&2; exit 1; }
