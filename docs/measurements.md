# Measurements

## Latency, frame rate and CPU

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

Nothing in the library holds the rate down. The session hands over every access unit as it
completes, and the decoder and the view take each frame as it comes. The rate is the clip's and
the test sender's. The offer allows H.264 up to level 5.2. A 720×1566 picture is 45×98, or 4,410
macroblocks, and level 3.1, str0m's default, allows at most 3,600 a frame, so this resolution
needs a higher level at any frame rate.

The demo's CPU figure is the app's CPU time over 30 s of streaming, from `ps`. It includes
decoding, which the simulator does in software inside the app (`H264SW.videocodec` is mapped
into its process), and redrawing the numbers on screen. The library's own figure is `time` of a
Rust process on macOS that ran a session against the test sender, with the Mac under other load
at the time.

## H.265 against H.264

On 2026-12-09 a libwebrtc sender that streams a cloud iOS simulator at 900×1962 sent the same
swipes through a TURN relay over UDP, with a 14 ms round trip, to an iOS 26.5 simulator. Three
rounds alternated the two codecs, 25 taps and 12 swipes each.

| What | H.264 | H.265 |
|---|---|---|
| Frame arrival after its capture time, above the run's fastest frame, median | 15.2 ms | 10.1 ms |
| The same at p90 | 65.8 ms | 36.6 ms |
| The same at p99 | 120 ms | 84 ms |
| Access unit size, median and largest | 4.1 KB, 68.5 KB | 1.7 KB, 44 KB |
| Touch sent to its frame handed to the display layer, median | 156 ms | 153 ms |
| Frames per second while the picture moves | 27.2 | 26.9 |

Chrome showed where the difference comes from. Its timing frames from the same sender took 22 ms
to encode in H.264 and 13 ms in H.265, and an H.264 frame waited up to 31 ms in the sender's
pacer, while an H.265 frame did not wait. With both clients on H.265 at once, the library
received each frame within 11 ms of Chrome, and half of them within 0.3 ms.

## Size

The sizes compare `ios/RorkStreamDemo/RorkStreamSizeLinked`, which calls every part of the
package so the linker keeps all of it, with `ios/RorkStreamDemo/RorkStreamSizeEmpty`, which shows
only text. Both are built with `xcodebuild -configuration Release -destination
'generic/platform=iOS' CODE_SIGNING_ALLOWED=NO`, their executables stripped with `strip -x` and
their apps zipped with `zip -9`.

On 2026-12-08, with Xcode 27.2 on the same Mac, the two apps were built against the 0.3.0
xcframework and against one built from this layout. Since 0.4.0 the C ABI is its own crate,
`rork-stream-ffi`, and the xcframework builds it as a static library alone. Before, one crate
was built as a Rust library and a static library together, which turns LTO off for the static
library.

On 2026-12-11, with Xcode 27.2, the two apps were built against the 0.5.1 release. Since 0.5.1
the build script prelinks the Rust code into one object that exports only the C API, as
[building](building.md#build-the-xcframework) describes. That cuts the static library from 12 MB
to 8 MB, and an app grows by 17 KB more than with the same code built without the prelink.

| What | 0.3.0 | 0.4.0 to 0.5.0 | Since 0.5.1 |
|---|---|---|---|
| Static library in the xcframework, per platform | 93 MB | 12 MB | 8.0 MB |
| Release zip of the xcframework | 44 MB | 7.2 MB | 4.6 MB |
| Added to the executable of a Release arm64 app, stripped | 6.79 MB | 2.34 MB | 2.35 MB |
| Added to that app zipped | 2.31 MB | 1.44 MB | 1.44 MB |

On 2026-12-02, an earlier version of the library, before trickle ICE and negotiated data
channels, added 4.47 MB to the stripped executable and 2.29 MB to the zipped app.
