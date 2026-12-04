#!/bin/sh
# Changes a streaming client's network partway through and prints which path media took before
# and after, the longest gap between frames and the frame rate. The client restarts ICE when
# its addresses change. It fails when a case starts or ends on another path, never restarts,
# goes a second without a frame or streams below 55 fps.
#
# Usage: scripts/net-lab/roam.sh
#
# The sender's media address is on the media network. A client on both networks streams over
# it directly and moves to coturn when it loses that network, and a client on the edge network
# alone streams through coturn and moves to the direct path when it joins the media network.
#
# Needs Docker, openssl and the 60 fps sample clip from scripts/make-test-video.sh.
set -eu

. "$(dirname "$0")/lab.sh"
start_lab coturn sender

# Streams for twelve seconds from the client service in $1 and, four seconds in, runs
# `docker network $2` on the media network for it.
roam() {
    service=$1 change=$2
    name=rork-stream-net-lab-roaming
    compose --profile client run --rm -T --name "$name" "$service" /lab/bin/receive \
        http://172.30.2.3:8080/offer --seconds 12 --reconnect \
        --turn turn:turn.test:3478 lab lab-secret > "$state/roam.log" 2>&1 &
    receiver=$!
    sleep 4
    if [ "$change" = connect ]; then
        docker network connect --ip 172.30.1.6 rork-stream-net-lab_media "$name"
    else
        docker network disconnect rork-stream-net-lab_media "$name"
    fi
    wait "$receiver" || echo "the receiver exited with an error"
    cat "$state/roam.log"
}

# Fails the case before it when media did not start on path $1, no restart happened or a gap
# between frames reached a second.
roamed_from() {
    first=$(printf '%s\n' "$out" | sed -n 's/.*path //p' | head -1)
    if [ "$first" != "$1" ]; then
        echo "FAILED: expected to start on $1, started on ${first:-none}"
        failures=$((failures + 1))
    fi
    if ! printf '%s\n' "$out" | grep -q ' restart, '; then
        echo "FAILED: no restart"
        failures=$((failures + 1))
    fi
    gap=$(printf '%s\n' "$out" | sed -n 's/.*longest gap \([0-9]*\) ms$/\1/p')
    if [ "${gap:-1000}" -ge 1000 ]; then
        echo "FAILED: a gap of ${gap:-unknown} ms"
        failures=$((failures + 1))
    fi
}

echo "== direct path lost, reconnects through the relay"
check 'Relay(Udp)' roam client2 disconnect
roamed_from Direct
echo "== direct path gained, moves off the relay"
check 'Direct' roam client connect
roamed_from 'Relay(Udp)'
finish
