<div align="center">

# rork-stream

**Native WebRTC receiver for live video on iOS.**<br>
Live H.264 or H.265 video and data channels from any WebRTC sender, decoded with VideoToolbox.

[![CI](https://img.shields.io/github/actions/workflow/status/rorkai/rork-stream/ci.yml?branch=main&label=CI&style=flat-square)](https://github.com/rorkai/rork-stream/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/rorkai/rork-stream?label=release&style=flat-square)](https://github.com/rorkai/rork-stream/releases)
[![license](https://img.shields.io/badge/license-Apache--2.0-4c1?style=flat-square)](./LICENSE)
[![iOS](https://img.shields.io/badge/iOS-17%2B-000?style=flat-square)](./Package.swift)
[![SwiftPM](https://img.shields.io/badge/SwiftPM-compatible-f05138?style=flat-square)](./Package.swift)

[Installation](#installation) · [Quick start](#quick-start) · [Architecture](#architecture) · [How it works](#how-it-works) · [Docs](#going-deeper)

</div>

## Overview

rork-stream shows a live stream from a WebRTC sender in an iOS app. The sender can be anything
that speaks WebRTC, such as a server that streams a screen, a camera or a game. The app gets the
video on screen and a data channel back to the sender in a few lines of Swift.

It implements only the receiving half of WebRTC, so it stays small. It adds about 2.3 MB to a
Release app, and on Apple platforms it runs DTLS and SRTP on the system's crypto instead of
bundling OpenSSL or BoringSSL. The core is Rust on [str0m](https://github.com/algesten/str0m),
and a Swift package wraps it with a VideoToolbox decoder and a display view.

Signaling stays yours. The library writes an SDP offer and takes the answer, however your
sender exchanges them.

## Features

- **H.264 and H.265 video**, decoded with VideoToolbox, in hardware where the device has a
  decoder. A session can offer H.265 ahead of H.264, so a sender that has both can send the
  smaller frames. After a lost packet the session asks for a key frame, so every frame it hands over
  decodes.
- **Data channels** over SCTP, reliable or not, announced in band or negotiated by both sides.
- **Any network path.** Media comes straight over UDP, or through TURN over UDP, TCP or TLS,
  raced against the direct path.
- **IPv6-only networks**, through NAT64.
- **ICE restart** when the network changes, with media flowing on the old path until then.
- **Trickle ICE** in both directions.
- **Rotation** from the video orientation header extension.
- **Low latency.** The first decoded frame reached the display layer 17–31 ms after DTLS
  connected, on a simulator over loopback ([measurements](docs/measurements.md)).

## Installation

Add the package in Xcode by its URL, or in `Package.swift`, and depend on the `RorkStream`
product:

```swift
.package(url: "https://github.com/rorkai/rork-stream", from: "0.5.1"),
```

## Quick start

Make an offer, send it to your sender, apply its answer and start. The delegate decodes each
frame and shows it, and asks the sender for a key frame when the decoder falls behind. Keep the
session for as long as the stream plays, because releasing it stops the stream:

```swift
import Foundation
import RorkStream

final class Receiver: StreamSessionDelegate {
    private let decoder: VideoDecoder

    init(session: StreamSession, show: @escaping @MainActor (VideoDecoder.Frame) -> Void) {
        decoder = VideoDecoder(
            output: { frame in Task { @MainActor in show(frame) } },
            keyframeNeeded: { [weak session] in try? session?.requestKeyframe() }
        )
    }

    func session(_ session: StreamSession, didReceive accessUnit: AccessUnit) {
        decoder.decode(accessUnit)
    }

    func session(_ session: StreamSession, didChange state: StreamSession.State) {}
    func session(_ session: StreamSession, didOpen channel: StreamSession.Channel) {}
    func session(_ session: StreamSession, didClose channel: StreamSession.Channel) {}
    func session(_ session: StreamSession, didReceive data: Data, on channel: StreamSession.Channel, binary: Bool) {}
}

@MainActor
final class Player {
    let view = StreamVideoView()
    private var session: StreamSession?

    func connect() async throws {
        let session = StreamSession()
        try session.addVideo()
        let answer = try await yourSignaling(session.createOffer())
        try session.applyAnswer(answer)
        try session.start(delegate: Receiver(session: session) { [view] in view.enqueue($0.sampleBuffer) })
        self.session = session
    }

    func disconnect() {
        session?.stop()
        session = nil
    }
}
```

From Rust, depend on the `rork-stream` crate through Git, as [`docs/rust.md`](docs/rust.md) shows.

To try it without a sender of your own, run the demo app against the test sender in this
repository. Build the library and the test clips, then start the sender and leave it running:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-xcframework.sh && scripts/make-test-video.sh
cargo run --release -p test-sender -- --fps 30 build/sample-30fps.h264
```

In a second terminal, generate the demo project:

```sh
cd ios/RorkStreamDemo && mise install && mise exec -- tuist generate
```

Then run `RorkStreamDemo` on a simulator and tap Connect. [Testing](docs/testing.md#demo) has
the details.

## Architecture

```mermaid
flowchart TB
  SENDER["WebRTC sender"]

  subgraph APP["iOS app"]
    SIGNALING["Your signaling"]

    subgraph SWIFT["RorkStream · Swift"]
      direction LR
      SESSION["StreamSession"] --> DECODER["VideoDecoder<br/>VideoToolbox"] --> VIEW["StreamVideoView"]
    end

    subgraph RUST["CRorkStream.xcframework · Rust"]
      direction LR
      FFI["rork-stream-ffi<br/>C ABI"] <--> CORE["rork-stream<br/>ICE · DTLS-SRTP · SCTP · TURN · NAT64"]
    end
  end

  SENDER <-- "offer · answer" --> SIGNALING
  SIGNALING <--> SESSION
  SESSION <--> FFI
  SENDER -- "video" --> CORE
  SENDER <-- "data channels" --> CORE
```

| Part | What it is |
|---|---|
| `rork-stream` | The Rust library: the session, ICE, DTLS-SRTP, SCTP, TURN and NAT64, on str0m |
| `rork-stream-ffi` | Its C ABI, built into `CRorkStream.xcframework` |
| `RorkStream` | The Swift package: the session, a VideoToolbox decoder and a display view |
| `test-sender` | A sender that loops an H.264 file, which the tests and the demo stream from |

## How it works

The app creates a session and adds a video section and any data channels. Unless the session is
relay-only, creating the offer binds a socket on each local address and lists those host
candidates in it. The app sends the offer through its own signaling and applies the answer.
When it starts the session, the Rust core runs the ICE checks as the controlling agent. At the
same time it allocates relays on any TURN servers, adds each to the checks and reports it through
`didGather`. Once a pair works, the core finishes DTLS-SRTP, and from then on it turns RTP
packets into complete H.264 or H.265 access units on its own thread.

After a gap in the packets, the core holds frames back until the next key frame and asks the
sender for one, so every access unit it hands over decodes. The Swift layer decodes each one
with VideoToolbox, in hardware where the device has a decoder, and puts it on an
`AVSampleBufferDisplayLayer` for immediate display.

## Going deeper

- [`docs/swift.md`](docs/swift.md) covers the Swift API, decoding and display.
- [`docs/rust.md`](docs/rust.md) covers the Rust API, with channels, relays, trickle ICE,
  NAT64, ICE restart and rotation.
- [`docs/building.md`](docs/building.md) explains the repository layout, building the
  xcframework from source, and releasing.
- [`docs/crypto.md`](docs/crypto.md) explains the crypto backend and why it uses the system's.
- [`docs/testing.md`](docs/testing.md) covers the tests, the Docker network lab and the demo.
- [`docs/measurements.md`](docs/measurements.md) lists latency, frame rate, CPU and size.
- [`docs/limitations.md`](docs/limitations.md) lists what isn't supported yet.

## License

rork-stream is available under the [Apache License 2.0](./LICENSE).
