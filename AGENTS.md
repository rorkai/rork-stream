# rork-stream

A receive-only WebRTC client, with a Rust core on str0m and a Swift package that decodes with VideoToolbox. [README.md](README.md) explains the design, and [docs/](docs) holds the Rust, Swift, testing and limitations references.

## Nothing internal in a public repository

This repository is public. Nothing internal to its maintainers may appear in it. That means no internal products, services, vendors, infrastructure or stack, no people, conversations, thread or ticket IDs, machine paths, regions or customer data, and none of the history behind a change. The rule covers code, tests, examples, fixtures, docs, commit messages, pull request text, issues and review replies. Use invented names such as example.com and Acme. Before you push, search everything you are about to publish, the tree and the new commits alike, for the names you know from your own work.

## Build and test

These are the commands CI runs.

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

On macOS, CI also builds the xcframework, the Swift package and the demo app:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-xcframework.sh
xcodebuild -scheme RorkStream -destination 'generic/platform=iOS Simulator' build
(cd demo && mise exec -- tuist generate --no-open)
xcodebuild -workspace demo/RorkStreamDemo.xcworkspace -scheme RorkStreamDemo \
  -destination 'generic/platform=iOS Simulator' build
```

[docs/building.md](docs/building.md) explains the layout, the toolchain the crypto bridge needs on macOS, the xcframework and releases, signed ones included. [docs/testing.md](docs/testing.md) covers the network lab, which needs Docker, and the demo with its test sender.
