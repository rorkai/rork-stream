# Building from source and releasing

## Repository layout

| Path | What it is |
|---|---|
| `crates/rork-stream` | The client library's Rust API |
| `crates/rork-stream-ffi` | The C ABI (`include/rork_stream.h`), a Rust library that `scripts/build-xcframework.sh` builds as the xcframework's static library |
| `crates/test-sender` | The sender the tests and the demo stream from: an ICE-lite peer that loops an H.264 file and echoes data channel messages |
| `Package.swift`, `ios/RorkStream/` | `RorkStream`, the Swift package: the session, a VideoToolbox decoder and a display view |
| `scripts/build-xcframework.sh` | Builds the library from source into `build/CRorkStream.xcframework` |
| `scripts/release.sh` | Publishes a release whose prebuilt xcframework SwiftPM downloads |
| `scripts/net-lab/` | A Docker lab that streams through coturn and NAT64, and across a change of network |
| `ios/RorkStreamDemo/` | A Tuist workspace with `RorkStreamDemo`, an iOS app that connects to the test sender, shows the video and measures touch round trips, and the two apps that [measure the package's size](measurements.md#size) |

`Package.swift` stays at the root, because SwiftPM resolves a package by URL only from a manifest
there. Its target reads the Swift sources from `ios/RorkStream`.

## Build and test the Rust crates

```sh
cargo test
```

The workspace builds on macOS and Linux. On Apple targets the crypto backend compiles a Swift
bridge with the first `swiftc` on `PATH`, which has to be Xcode's. A toolchain installed with
swiftly fails there with `unknown argument: '-target-arch-variant'`.

## Build the xcframework

On a branch, or in a checkout where `scripts/build-xcframework.sh` has run, the package links
`build/CRorkStream.xcframework` instead of downloading it. No binary is checked in.

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-xcframework.sh
```

The script prelinks the Rust code of each platform's static library with `ld -r` into one object
that exports only the functions in `include/rork_stream.h` and keeps the Rust runtime private, so
an app can link rork-stream next to any other Rust library. The crypto backend's Swift CryptoKit
bridge stays a separate object, because Xcode's linker fails on Swift metadata inside a
prelinked object. The script fails when the prelinked object exports anything else, or when the
bridge object defines a Rust symbol.

Then add the checkout by path. If Xcode resolved the package before the build, reset its package
caches so it reads the manifest again.

## Release

The Release workflow, run by hand with a version, calls `scripts/release.sh`. The script builds
and zips the xcframework, writes the version and the zip's checksum into `Package.swift` in a
commit of its own, tags that commit, and uploads the zip to the GitHub release. The tag has to
hold the checksum of its own asset, so the script makes the tag rather than reacting to one.

`scripts/release.sh --dry-run <version>` stops after the checksum and leaves `Package.swift`
unchanged. The Release workflow runs it on every pull request that changes the manifest or the
build and release scripts.

The workflow does not sign the xcframework, because the repository holds no signing identity.
To sign a release, run the script on a Mac whose keychain has an Apple Distribution identity:

```sh
SIGNING_IDENTITY="Apple Distribution: Example (TEAMID)" scripts/release.sh 1.2.3
```
