# Using rork-stream from Rust

The crate isn't on crates.io yet. Depend on it through Git, pinned to a release tag:

```toml
[dependencies]
rork-stream = { git = "https://github.com/rorkai/rork-stream", tag = "0.5.0" }
```

`cargo doc --open -p rork-stream` documents every type. `crates/rork-stream/examples/receive.rs`
is a complete receiver that posts its offer over HTTP and prints what arrives.

On Apple targets the crypto backend compiles a small Swift bridge with the first `swiftc` on
`PATH`. A toolchain other than Xcode's lacks the iOS SDK's modules, so put Xcode's first, as
`scripts/build-xcframework.sh` does. [Crypto backend](crypto.md) says why.

## The C ABI from Rust

Since 0.4.0 the C ABI is its own crate, `rork-stream-ffi`, and `rork-stream` no longer has an
`ffi` module. A Rust caller that used `rork_stream::ffi` depends on the new crate and imports
from it instead:

```toml
rork-stream-ffi = { git = "https://github.com/rorkai/rork-stream", tag = "0.5.0" }
```

```rust
use rork_stream_ffi::{RorkStreamCallbacks, rork_stream_session_new};
```

The functions, constants and types keep their names, and `include/rork_stream.h` is unchanged.

## A session

With `Config::offer_h265` the offer puts H.265 ahead of H.264, and each `VideoFrame` says in
`codec` which one the answer chose. `rork_stream_session_new` takes the setting as its third
argument, and the C callback `on_video` gets the codec as its second, one of the
`RORK_STREAM_CODEC_*` constants, so C code built against an earlier header has to be rebuilt.

```rust
let session = Session::new(Config::default());
session.add_video()?;
let input = session.add_channel("input", false, Some(0))?;
let offer = session.create_offer()?;
let answer = your_signaling(offer)?;
session.apply_answer(&answer)?;
session.start(Box::new(handler))?;
```

## Data channels

A channel from `add_channel` announces itself to the sender once SCTP is up (RFC 8832). For a
sender that expects a channel on a fixed SCTP stream instead, as a browser's `negotiated: true`
channel, `add_negotiated_channel` takes the stream id the two sides agreed on, and nothing is
announced. The id has to be below the number of streams the sender allows, which the session
cannot check. All channels share one application section, which the offer lists where the first
channel was added. The test sender sets up a negotiated stream with `Sender::add_negotiated_channel`
and echoes on it.

## TURN relays

To reach a sender through a relay, add TURN servers before the offer. The session allocates a
relayed candidate on each once it starts and races them against the direct path, and the handler's
`path` reports which one media took. When several paths work, the direct path wins, then a relay
reached over UDP, then TCP, then TLS, and among relays reached the same way the server added first.
A relay over TCP or TLS sends each write at once rather than holding small ones back for Nagle's
algorithm. `Config::relay_only` skips the direct path, as for a retry after it failed. A session
with no direct path whose relays all failed reports `State::Failed`, then `Closed`.

```rust
session.add_ice_server(IceServer {
    url: "turns:turn.example.com:443?transport=tcp".into(),
    username: Some(username),
    credential: Some(password),
});
```

## Trickled candidates

Relayed candidates are not in the offer. The handler's `local_candidate` reports each one once
it is allocated, as the value of its `a=candidate` line with the mid that the answer's `BUNDLE`
group names first, for signaling that trickles candidates (RFC 8838). A sender that answers
checks rather than sends its own, such as an ICE lite one, learns them from the checks that
arrive and can do without. Candidates the sender trickles go to `add_remote_candidate` at any
time after the offer, with the ICE username fragment of the answer they belong to when the
signaling carries it. A candidate that comes before its answer waits for it, one left over from
an answer that an ICE restart replaced is dropped, and an empty one ends the sender's candidates.
A candidate whose address is a host name, such as the mDNS name (RFC 8828) a browser gives for
a host address, is refused with an error, because the session does not resolve names. Such a
sender is reached through its server reflexive or relayed candidates instead.

## IPv6-only networks

On an IPv6-only network with NAT64, the session finds the network's prefix by looking up
`ipv4only.arpa` (RFC 7050) and adds an IPv6 address under it for each IPv4 UDP candidate of the
sender, in the answer or trickled (RFC 6052), so the direct path works through the NAT64. A TURN
server named by an IPv4 address, or by a name without an IPv6 one, gets the same treatment.

## ICE restart

When the network changes or the path fails, `restart_ice` returns an offer that restarts ICE
(RFC 8445 section 9), which the caller sends to the sender, and `apply_answer` takes its answer.
Media keeps flowing on the old path until then. The session then binds sockets on the addresses
the host has at that moment and starts allocating again on the TURN servers it was started
with, and the new pairs are checked as the allocations come in. The restart offer carries no
candidates, so `local_candidate` reports the new host and relayed ones. `apply_answer` returns
before any of that succeeds, so a relay-only session whose TURN servers stay unreachable ends with
`Failed`, and the caller opens a new one. Noticing the change is the caller's, such as through
`NWPathMonitor` on Apple platforms, because so is signaling. `restart_ice(true)` reconnects
through the relays alone. Calling `restart_ice`
again before the answer returns the same offer, so a late answer still fits.

## Timing and lost packets

`start` returns before ICE, DTLS and SCTP are up. Send on a channel once the handler's
`channel_open` has reported it, because a message sent earlier is dropped.

After a gap in the RTP sequence, the session holds frames back until the next key frame and
sends a picture loss indication (RFC 4585) at most every 300 ms. So every access unit it hands
over decodes.

## Rotation

A sender whose picture turns, as a phone's camera or a simulated device does when it rotates,
can keep sending frames of the same shape and say how to turn them in the video orientation
header extension (3GPP TS 26.114 section 7.4.5). Each `VideoFrame` carries that as `rotation`,
the clockwise turn in degrees that shows the picture upright. Senders give it on key frames and
when it changes, so the session keeps the last value for the frames in between. The value
belongs to the RTP stream that gave it. A new stream on the same media section, with a new SSRC,
starts at 0 until it gives its own, while an ICE restart keeps the stream and its value.
