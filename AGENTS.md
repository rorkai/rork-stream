# rork-stream

A receive-only WebRTC client, with a Rust core on str0m and a Swift package that decodes with VideoToolbox. [README.md](README.md) explains the design, and [docs/](docs) holds the Rust, Swift, testing and limitations references.

## Nothing internal in a public repository

This repository is public. Nothing internal to its maintainers may appear in it. That means no internal products, services, vendors, infrastructure or stack, no people, conversations, thread or ticket IDs, machine paths, regions or customer data, and none of the history behind a change. The rule covers code, tests, examples, fixtures, docs, commit messages, pull request text, issues and review replies. Use invented names such as example.com and Acme. Before you push, search everything you are about to publish, the tree and the new commits alike, for the names you know from your own work.

## Write US English

Code, identifiers, tests, docs, commit messages, pull request text and review replies are written in US English, such as color, behavior, license and canceled. CI runs [typos](https://github.com/crate-ci/typos) 1.53.0 with the configuration in [`.typos.toml`](.typos.toml), which also rejects British spellings that typos accepts on its own, and `typos -w` fixes what it reports. Names that come from a dependency or an Apple API keep their spelling, such as `touchesCancelled`.

## Build and test

These are the commands CI runs.

```sh
typos
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

On macOS, CI also builds the xcframework, the Swift package and the demo app:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-xcframework.sh
xcodebuild -scheme RorkStream -destination 'generic/platform=iOS Simulator' build
(cd ios/RorkStreamDemo && mise exec -- tuist generate --no-open)
xcodebuild -workspace ios/RorkStreamDemo/RorkStreamDemo.xcworkspace -scheme RorkStreamDemo \
  -destination 'generic/platform=iOS Simulator' build
```

[docs/building.md](docs/building.md) explains the layout, the toolchain the crypto bridge needs on macOS, the xcframework and releases, signed ones included. [docs/testing.md](docs/testing.md) covers the network lab, which needs Docker, and the demo with its test sender.

## Pull requests

A pull request title follows Conventional Commits, like the commit subjects. The description has the shape of [.github/pull_request_template.md](.github/pull_request_template.md).

It opens with a summary of at most 40 words that says what the pull request does, with no label, heading or bold, so it stands alone for someone skimming the list. Then come `## Problem`, `## Solution` and `## Verification` in that order, and an optional `## Notes`. There are no other headings and no bold run-in labels. A small change keeps every section and may give each one a single sentence.

The description stays at or under 200 words, not counting code blocks, pictures and table markup. It is written in plain sentences, and a list appears only for parallel items, at most three to a section.

Verification says where the change was checked and what was seen, with its numbers. It never lists where the change was not checked. A real limit of the change, such as an input it does not handle, goes in Notes in one sentence.

The description never asks the reader to act. It has no request to review, merge or release, and says nothing about who decided on the change or asked for it. A declined review finding is answered in its review thread, not in the description.
