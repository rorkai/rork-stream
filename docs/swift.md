# Using RorkStream from Swift

## Add the package

Add the package to `Package.swift`, or by its URL in Xcode, and depend on the `RorkStream`
product:

```swift
.package(url: "https://github.com/rorkai/rork-stream", from: "0.5.0"),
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

## Decode and display

The delegate is called on the session's thread. Hand each `AccessUnit` to `VideoDecoder`, which
decodes it, H.264 or H.265 as its `codec` says, with a `VTDecompressionSession` and returns a
sample buffer marked for immediate display. Enqueue that buffer on a `StreamVideoView`, which is
backed by an `AVSampleBufferDisplayLayer`. When decoding falls more than eight frames behind, the
decoder drops frames up to the next key frame and calls its `keyframeNeeded` closure, which can
call `requestKeyframe()` on the session.

`StreamSession(offersH265: true)` offers H.265 ahead of H.264. The sender's answer picks the
format, so a sender with H.264 alone still streams, and each `AccessUnit` says in `codec` which one
arrived. Turn it on only for senders that end each picture with its only slice, as
[Not yet supported](limitations.md) explains. Before H.265 the decoder was `H264Decoder`, which
stays as a deprecated alias of `VideoDecoder`. Code that makes its own `AccessUnit` gets
H.264 unless it passes `codec`.

`AccessUnit` and the decoder's `Frame` carry the sender's `rotation` as a `VideoRotation`, one of
four quarter turns. `StreamVideoView` shows a frame as it is, so an app that receives turned
pictures applies the rotation itself.

## Requirements

The package needs iOS 17 and runs on devices and Apple silicon simulators. It carries a privacy
manifest, `PrivacyInfo.xcprivacy`, that declares no tracking and no collected data.
