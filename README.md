# rork-stream

A receive-only WebRTC client for iOS, written in Rust on [str0m](https://github.com/algesten/str0m).

It offers a receive-only H.264 video section, an optional audio section and any number of SCTP
data channels. Then it runs full ICE over UDP as the controlling agent, finishes DTLS-SRTP, and
hands each complete H.264 access unit to the caller. The caller owns signaling: it carries the
offer to the sender and brings back the answer by whatever means the sender speaks.

## Layout

| Path | What it is |
|---|---|
| `crates/rork-stream` | The client library, as a Rust API and a C ABI (`include/rork_stream.h`) |
| `crates/rork-stream-dev-server` | A local server for development and tests: an ICE-lite peer that loops an H.264 file and echoes data channel messages |
| `Package.swift`, `swift/` | `RorkStream`, the Swift package: the session, a VideoToolbox decoder and a display view |
| `scripts/build-xcframework.sh` | Builds the library from source into `build/RorkStreamFFI.xcframework` |
| `demo/` | `RorkStreamDemo`, an iOS app that connects to the dev server, shows the video and measures touch round trips |

## Crypto backend

On Apple platforms the library uses str0m's `apple-crypto` backend. It runs DTLS 1.2 and 1.3
through [dimpl](https://crates.io/crates/dimpl), and SRTP, on CryptoKit, CommonCrypto and the
Security framework. Elsewhere, such as on a Linux test runner, it uses `rust-crypto`.

The Apple backend ships no cryptographic code of its own, so the app's binary holds no
copy of BoringSSL, OpenSSL or AWS-LC to sign, declare and keep patched. It builds from source
with Xcode alone, without the C and assembly toolchain that `aws-lc-rs` and `openssl` need.
`rust-crypto` would build for iOS too. With dimpl 0.9 it also enables certificate generation
through `rcgen`, which pulls in `aws-lc-rs` (seen with `cargo tree` on 2026-12-01).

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

`start` returns before ICE, DTLS and SCTP are up. Send on a channel once the handler's
`channel_open` has reported it, because a message sent earlier is dropped.

After a gap in the RTP sequence, the session holds frames back until the next key frame and
sends a picture loss indication (RFC 4585) at most every 300 ms. So every access unit it hands
over decodes.

## Use from Swift

Build the library first. No binary is checked in.

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-xcframework.sh
```

Then add the package by path, add the `RorkStream` product, and use it like this:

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

The package needs iOS 17 and runs on devices and Apple silicon simulators.

## Test

```sh
cargo test
```

`crates/rork-stream/tests/streaming.rs` connects the client to the dev server over
127.0.0.1. It checks that 30 KB frames arrive whole and in order and that a data channel
message comes back.

## Demo

```sh
scripts/build-xcframework.sh
scripts/make-test-video.sh            # needs ffmpeg with libx264
cargo run --release -p rork-stream-dev-server -- build/test-638x1386.h264
cd demo && xcodegen generate && open RorkStreamDemo.xcodeproj
```

Run `RorkStreamDemo` on a simulator and tap Connect. The simulator reaches the dev server on the Mac at
127.0.0.1. The app posts its offer to `/offer` and shows the video. Each touch goes out on an
unreliable data channel and comes back as an echo, which gives a round trip time. The launch
arguments `-connect <URL> -touches YES -report-after <seconds>` run the session unattended
and print its numbers as one `METRICS` line.

## Measured

On 2026-12-01, with Xcode 27.2 on an M5 Max, a 638×1386 Constrained Baseline stream at 30 fps
and 2 Mbit/s, and the iOS 26.5 simulator over loopback:

| What | Result |
|---|---|
| Added to the executable of a Release arm64 app, stripped | 3.0 MB |
| Added to that app zipped | 1.5 MB |
| Connect tap to first frame on screen, Release, 5 cold launches | 64–98 ms |
| Of which the offer and answer over HTTP | 45–69 ms |
| Video shown | 30.0–30.2 fps, 1.6–2.2 ms average decode |
| Demo app CPU over 30 s, as one core's share | 14–17% |
| Library CPU alone, without decoding, in an 8 s session | 1.6% |
| Touch echo round trip, 673 of 674 messages | 2 ms p50, 3 ms p95 |

The executable sizes come from `demo/RorkStreamSizeLinked` and `demo/RorkStreamSizeEmpty`, two apps that differ
only in linking the package. The simulator decodes H.264 in software inside the app, so the demo's
CPU figure includes decoding, which a device does in hardware. It also includes redrawing the
numbers on screen 30 times a second. The library's own figure comes from a Rust client that
received the same stream on macOS, timed with `time`.

## Not yet supported

- **Relayed candidates.** str0m has no TURN client, so the session gathers host candidates only
  and needs a sender reachable over UDP. `add_ice_server` stores servers for when it does.
- **NAT64.** On an IPv6-only network an IPv4 sender candidate needs its synthesized IPv6 address
  (RFC 6052), which the session does not derive yet.
- **Trickle ICE** and ICE restarts.
- **Audio playback.** Audio packets are received and dropped.
