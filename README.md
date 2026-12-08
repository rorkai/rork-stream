# rork-stream

A receive-only WebRTC client for iOS, written in Rust on [str0m](https://github.com/algesten/str0m).

It offers a receive-only H.264 video section, an optional audio section and any number of SCTP
data channels. Then it runs full ICE as the controlling agent, finishes DTLS-SRTP, and hands each
complete H.264 access unit to the caller. Media comes straight over UDP, or through a TURN server
reached over UDP, TCP or TLS when the direct path is blocked. The caller owns signaling: it carries the
offer to the sender and brings back the answer by whatever means the sender speaks.

## Layout

| Path | What it is |
|---|---|
| `crates/rork-stream` | The client library's Rust API |
| `crates/rork-stream-ffi` | The C ABI (`include/rork_stream.h`), a Rust library that `scripts/build-xcframework.sh` builds as the xcframework's static library |
| `crates/test-sender` | The sender the tests and the demo stream from: an ICE-lite peer that loops an H.264 file and echoes data channel messages |
| `Package.swift`, `Sources/` | `RorkStream`, the Swift package: the session, a VideoToolbox decoder and a display view |
| `scripts/build-xcframework.sh` | Builds the library from source into `build/CRorkStream.xcframework` |
| `scripts/release.sh` | Publishes a release whose prebuilt xcframework SwiftPM downloads |
| `scripts/net-lab/` | A Docker lab that streams through coturn and NAT64, and across a change of network |
| `demo/` | `RorkStreamDemo`, an iOS app that connects to the test sender, shows the video and measures touch round trips |

## Crypto backend

On Apple platforms the library uses str0m's `apple-crypto` backend. It runs DTLS 1.2 and 1.3
through [dimpl](https://crates.io/crates/dimpl), and SRTP, on CryptoKit, CommonCrypto and the
Security framework. Elsewhere, such as on a Linux test runner, it uses `rust-crypto`.

The Apple backend ships no cryptographic code of its own, so the app's binary holds no
copy of BoringSSL, OpenSSL or AWS-LC to sign, declare and keep patched. It builds from source
with Xcode alone, without the C and assembly toolchain that `aws-lc-rs` and `openssl` need.
`rust-crypto` would build for iOS too. With dimpl 0.9 it also enables certificate generation
through `rcgen`, which pulls in `aws-lc-rs` (seen with `cargo tree` on 2026-12-01).

TLS to a `turns:` server is the exception. It runs on [rustls](https://github.com/rustls/rustls)
with the `ring` provider, so the binary does hold ring's cryptographic code, which builds with the
C compiler Xcode ships. The server's certificate is checked by
[rustls-platform-verifier](https://github.com/rustls/rustls-platform-verifier), which on Apple
platforms asks the Security framework, so it trusts what the device trusts.

## Use from Rust

```rust
let session = Session::new(Config::default());
session.add_video()?;
let input = session.add_channel("input", false, Some(0))?;
let offer = session.create_offer()?;
let answer = your_signaling(offer)?;
session.apply_answer(&answer)?;
session.start(Box::new(handler))?;
```

A channel from `add_channel` announces itself to the sender once SCTP is up (RFC 8832). For a
sender that expects a channel on a fixed SCTP stream instead, as a browser's `negotiated: true`
channel, `add_negotiated_channel` takes the stream id the two sides agreed on, and nothing is
announced. The id has to be below the number of streams the sender allows, which the session
cannot check. All channels share one application section, which the offer lists where the first
channel was added. The test sender sets up a negotiated stream with `Sender::add_negotiated_channel`
and echoes on it.

To reach a sender through a relay, add TURN servers before the offer. The session allocates a
relayed candidate on each once it starts and races them against the direct path, and the handler's
`path` reports which one media took. `Config::relay_only` skips the direct path, as for a retry
after it failed. A session with no direct path whose relays all failed reports `State::Failed`,
then `Closed`.

```rust
session.add_ice_server(IceServer {
    url: "turns:turn.example.com:443?transport=tcp".into(),
    username: Some(username),
    credential: Some(password),
});
```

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

On an IPv6-only network with NAT64, the session finds the network's prefix by looking up
`ipv4only.arpa` (RFC 7050) and adds an IPv6 address under it for each IPv4 UDP candidate of the
sender, in the answer or trickled (RFC 6052), so the direct path works through the NAT64. A TURN
server named by an IPv4 address, or by a name without an IPv6 one, gets the same treatment.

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

`start` returns before ICE, DTLS and SCTP are up. Send on a channel once the handler's
`channel_open` has reported it, because a message sent earlier is dropped.

After a gap in the RTP sequence, the session holds frames back until the next key frame and
sends a picture loss indication (RFC 4585) at most every 300 ms. So every access unit it hands
over decodes.

A sender whose picture turns, as a phone's camera or a simulated device does when it rotates,
can keep sending frames of the same shape and say how to turn them in the video orientation
header extension (3GPP TS 26.114 section 7.4.5). Each `VideoFrame` carries that as `rotation`,
the clockwise turn in degrees that shows the picture upright. Senders give it on key frames and
when it changes, so the session keeps the last value for the frames in between. The value
belongs to the RTP stream that gave it. A new stream on the same media section, with a new SSRC,
starts at 0 until it gives its own, while an ICE restart keeps the stream and its value.

## Use from Swift

Add the package to `Package.swift`, or by its URL in Xcode, and depend on the `RorkStream`
product:

```swift
.package(url: "https://github.com/rorkai/rork-stream", from: "0.1.0"),
```

Each release ships the Rust library prebuilt, as `CRorkStream.xcframework.zip` on its GitHub
release, and SwiftPM downloads it and checks its checksum. Use it like this:

```swift
let session = StreamSession()
try session.addVideo()
let input = try session.addChannel(label: "input", ordered: false, maxRetransmits: 0)
let answer = try await yourSignaling(try session.createOffer())
try session.applyAnswer(answer)
try session.start(delegate: receiver)
```

The delegate is called on the session's thread. Hand each `AccessUnit` to `H264Decoder`, which
decodes it with a `VTDecompressionSession` and returns a sample buffer marked for immediate
display. Enqueue that buffer on a `StreamVideoView`, which is backed by an
`AVSampleBufferDisplayLayer`. When decoding falls more than eight frames behind, the decoder
drops frames up to the next key frame and calls its `keyframeNeeded` closure, which can call
`requestKeyframe()` on the session.

`AccessUnit` and the decoder's `Frame` carry the sender's `rotation` as a `VideoRotation`, one of
four quarter turns. `StreamVideoView` shows a frame as it is, so an app that receives turned
pictures applies the rotation itself.

The package needs iOS 17 and runs on devices and Apple silicon simulators. It carries a privacy
manifest, `PrivacyInfo.xcprivacy`, that declares no tracking and no collected data.

### Build from source

On a branch, or in a checkout where `scripts/build-xcframework.sh` has run, the package links
`build/CRorkStream.xcframework` instead of downloading it. No binary is checked in.

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-xcframework.sh
```

Then add the checkout by path. If Xcode resolved the package before the build, reset its package
caches so it reads the manifest again.

### Release

The Release workflow, run by hand with a version, calls `scripts/release.sh`. The script builds
and zips the xcframework, writes the version and the zip's checksum into `Package.swift` in a
commit of its own, tags that commit, and uploads the zip to the GitHub release. The tag has to
hold the checksum of its own asset, so the script makes the tag rather than reacting to one.

The workflow does not sign the xcframework, because the repository holds no signing identity.
To sign a release, run the script on a Mac whose keychain has an Apple Distribution identity:

```sh
SIGNING_IDENTITY="Apple Distribution: Example (TEAMID)" scripts/release.sh 1.2.3
```

## Test

```sh
cargo test
```

`crates/rork-stream/tests/streaming.rs` connects the client to the test sender over
127.0.0.1. It checks that 30 KB frames arrive whole and in order and that a data channel
message comes back. It also turns the picture while streaming and checks that every frame after
each turn reports it, including the frames that do not carry the extension.
`crates/rork-stream/tests/relay.rs` runs a TURN server in the test process and checks that a
relay-only session streams through it, that the direct path wins the race when it works, and
that a relay-only session fails when its relay is unreachable. With `Sender::set_signaled_only`
the test sender lets in packets only from candidates that signaling named, so a relay-only session
reaches it only once the relayed candidate that `local_candidate` reported is passed to
`Sender::add_remote_candidate`.

`scripts/net-lab/turn.sh` runs the receiver through [coturn](https://github.com/coturn/coturn)
in Docker, with the sender's address unreachable and with all UDP blocked, and prints the path,
the first frame and the frame rate of each case. It fails when a case takes another path than
expected or streams below 55 fps. `scripts/net-lab/nat64.sh` runs it on an IPv6-only network
behind [TAYGA](http://www.litech.org/tayga/) and CoreDNS's dns64, directly and through each
kind of relay. `scripts/net-lab/roam.sh` takes the media network away from a streaming client
and gives it to another, which restart ICE when their addresses change, and fails when either
ends on the wrong path or goes a second without a frame.

## Demo

Build the library and the test clips, then start the test sender and leave it running:

```sh
scripts/build-xcframework.sh
scripts/make-test-video.sh            # needs ffmpeg with libx264
cargo run --release -p test-sender -- --fps 30 build/sample-30fps.h264
```

`make-test-video.sh` renders a sample scene from `scripts/test-video`, a list that scrolls while
two shapes cross it, as a 720×1566 portrait clip at 30 and 60 fps. An H.264 file carries no frame
rate, so the test sender's `--fps` sets the pace and should match the clip. `--rotation 90`
marks every frame as turned, so a receiver shows it upright by turning it 90 degrees clockwise.

In a second terminal, generate the demo project with [Tuist](https://tuist.dev), which
[mise](https://mise.jdx.dev) installs at the version `demo/mise.toml` and `demo/mise.lock` pin, and open it:

```sh
cd demo && mise install && mise exec -- tuist generate
```

Run `RorkStreamDemo` on a simulator and tap Connect. The simulator reaches the test sender on the
Mac at 127.0.0.1. The app posts its offer to `/offer` and shows the video. Each touch goes out on
an unreliable data channel and comes back as an echo, which gives a round trip time. The launch
arguments `-connect <URL> -touches YES -report-after <seconds>` run the session unattended and
print its numbers as one `METRICS` line. `-turn <URL> -turn-username <name> -turn-credential
<password>` adds a TURN server and `-relay-only YES` uses only it, such as the lab's coturn after
`scripts/net-lab/turn.sh --keep`. When the device's network changes or the session reports
`disconnected`, the app restarts ICE with a `PATCH` of a new offer to the session URL the test
sender gave in `Location`, trying three times, and the `METRICS` line counts the restarts and
the longest gap between frames.

## Measured

On 2026-12-02, with Xcode 27.2 on an M5 Max, the sample clips at 2 Mbit/s, and the iOS 26.5
simulator over loopback:

| What | 30 fps | 60 fps |
|---|---|---|
| DTLS connected to the first decoded frame handed to the display layer | 17–28 ms | 17–31 ms |
| Connect tap to that frame, including the HTTP offer and answer | 103–262 ms | 141–289 ms |
| Frames decoded and handed to the display layer | 30.0 fps | 60.1 fps |
| Average decode time per run | 2.0–2.3 ms | 1.7–2.0 ms |
| Demo app CPU over 30 s, as one core's share | 22–23% | 33% |
| Library CPU alone, in a macOS process receiving the same clip for 8 s | 3.1–3.2% | 4.2–4.4% |
| Touch echo round trip, 92 of 92 messages in each run | 2–4 ms p50, 7–35 ms p95 | 1–3 ms p50, 3–38 ms p95 |

The Mac ran other heavy work during these runs, at a load average of 8 to 14, which slows the
HTTP exchange with the local server most. Twelve cold launches alternated between the two rates,
so both saw the same load.

| What | Size |
|---|---|
| Added to the executable of a Release arm64 app, stripped | 4.47 MB |
| Added to that app zipped | 2.29 MB |

Nothing in the library holds the rate down. The session hands over every access unit as it
completes, and the decoder and the view take each frame as it comes. The rate is the clip's and
the test sender's. The offer allows H.264 up to level 5.2. A 720×1566 picture is 45×98, or 4,410
macroblocks, and level 3.1, str0m's default, allows at most 3,600 a frame, so this resolution
needs a higher level at any frame rate.

The sizes compare `demo/RorkStreamSizeLinked`, which calls every part of the package so the
linker keeps all of it, with `demo/RorkStreamSizeEmpty`, which shows only text. Both are built
with `xcodebuild -configuration Release -destination 'generic/platform=iOS'
CODE_SIGNING_ALLOWED=NO`, their executables stripped with `strip -x` and their apps zipped with
`zip -9`.

The demo's CPU figure is the app's CPU time over 30 s of streaming, from `ps`. It includes
decoding, which the simulator does in software inside the app (`H264SW.videocodec` is mapped
into its process), and redrawing the numbers on screen. The library's own figure is `time` of a
Rust process on macOS that ran a session against the test sender, with the Mac under other load
at the time.

## Not yet supported

- **Server-reflexive candidates.** A `stun:` server is accepted and not used, because a sender
  that answers checks learns the client's public address from them anyway.
- **IPv6 relayed addresses.** A relay allocates an IPv4 address, which reaches senders with IPv4
  candidates only.
- **Audio playback.** Audio packets are received and dropped.
