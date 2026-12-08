#!/bin/sh
# Builds the C ABI crate, rork-stream-ffi, for iOS devices and the Apple silicon simulator and
# packs it with its C header into build/CRorkStream.xcframework, which Package.swift links.
#
# The crate is a Rust library in its manifest, so Rust callers can depend on it. This script asks
# for a static library instead. Building both from one crate type list turns LTO off for the
# static library, which then grows from 12 MB to 93 MB.
#
# Needs Xcode, rustup and the two targets:
#   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/build"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-17.0}"

# The Apple crypto backend compiles a small Swift bridge with whatever `swiftc` is first on PATH.
# A toolchain that is not Xcode's lacks the iOS SDK's modules, so pin Xcode's through xcrun.
shim=$(mktemp -d)
trap 'rm -rf "$shim"' EXIT
printf '#!/bin/sh\nexec xcrun swiftc "$@"\n' > "$shim/swiftc"
chmod +x "$shim/swiftc"
export PATH="$shim:$PATH"

targets="aarch64-apple-ios aarch64-apple-ios-sim"
for target in $targets; do
    cargo rustc --manifest-path "$root/Cargo.toml" --release -p rork-stream-ffi --target "$target" \
        --crate-type staticlib
    mkdir -p "$out/lib/$target"
    cp "$target_dir/$target/release/librork_stream_ffi.a" "$out/lib/$target/librork_stream.a"
done

rm -rf "$out/CRorkStream.xcframework" "$out/headers"
mkdir -p "$out/headers/CRorkStream"
cp "$root/crates/rork-stream-ffi/include/rork_stream.h" "$out/headers/CRorkStream/"
cat > "$out/headers/CRorkStream/module.modulemap" <<'MAP'
module CRorkStream {
    header "rork_stream.h"
    link "rork_stream"
    link framework "Security"
    export *
}
MAP

set --
for target in $targets; do
    set -- "$@" -library "$out/lib/$target/librork_stream.a" -headers "$out/headers"
done
xcodebuild -create-xcframework "$@" -output "$out/CRorkStream.xcframework"
echo "built $out/CRorkStream.xcframework"
