#!/bin/sh
# Builds the C ABI crate, rork-stream-ffi, for iOS devices and the Apple silicon simulator and
# packs it with its C header into build/CRorkStream.xcframework, which Package.swift links.
#
# The crate is a Rust library in its manifest, so Rust callers can depend on it. This script asks
# for a static library instead. Building both from one crate type list turns LTO off for the
# static library, which then grows from 12 MB to 93 MB.
#
# Every Rust static library carries its own copy of the Rust standard library and runtime. So that
# an app can link this library next to any other Rust library, the script prelinks the Rust code
# and the C it compiles with `ld -r` into one object that exports only the C API. The runtime
# stays local to that object and every Rust reference resolves inside it. The object of the Swift
# CryptoKit bridge stays outside the prelink, because an app link fails an ld assertion on
# Objective-C data that went through `ld -r`. The build fails if a library exports anything beyond
# the C API, keeps a Rust runtime symbol global or leaves a Rust symbol undefined.
#
# Needs Xcode, rustup and the two targets:
#   rustup target add aarch64-apple-ios aarch64-apple-ios-sim
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/build"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-17.0}"
header="$root/crates/rork-stream-ffi/include/rork_stream.h"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The Apple crypto backend compiles a small Swift bridge with whatever `swiftc` is first on PATH.
# A toolchain that is not Xcode's lacks the iOS SDK's modules, so pin Xcode's through xcrun.
mkdir "$work/bin"
printf '#!/bin/sh\nexec xcrun swiftc "$@"\n' > "$work/bin/swiftc"
chmod +x "$work/bin/swiftc"
export PATH="$work/bin:$PATH"

grep -oE 'rork_stream_[a-z0-9_]+\(' "$header" | tr -d '(' | sed 's/^/_/' | sort -u > "$work/exports.txt"

platform() {
    case $1 in
    aarch64-apple-ios) echo ios ;;
    aarch64-apple-ios-sim) echo ios-simulator ;;
    esac
}

# Members that hold Objective-C or Swift metadata, which must not go through `ld -r`.
kept_members() {
    nm -m "$1" 2>/dev/null |
        awk '/^[^ ].*\.o:$/ { name = $0; sub(/:$/, "", name); next } /__objc_|__swift5/ { print name }' |
        sort -u
}

prelink() {
    archive=$1
    target=$2
    output=$3
    dir="$work/$target"
    mkdir -p "$dir/kept"
    cp "$archive" "$dir/input.a"
    crate=$(ar -t "$archive" | grep '^rork_stream_ffi-' | head -n 1)
    (cd "$dir" && ar -x input.a "$crate")
    kept=$(kept_members "$archive")
    for name in $kept; do
        (cd "$dir/kept" && ar -x ../input.a "$name")
        ar -d "$dir/input.a" "$name"
    done
    xcrun ranlib "$dir/input.a" 2>/dev/null
    xcrun ld -r -arch arm64 \
        -platform_version "$(platform "$target")" "$IPHONEOS_DEPLOYMENT_TARGET" "$IPHONEOS_DEPLOYMENT_TARGET" \
        -exported_symbols_list "$work/exports.txt" "$dir/$crate" "$dir/input.a" -o "$dir/prelinked.o"
    rm -f "$output"
    # shellcheck disable=SC2046
    libtool -static -no_warning_for_no_symbols -o "$output" "$dir/prelinked.o" \
        $(for name in $kept; do echo "$dir/kept/$name"; done)
}

rust_symbol='^__ZN[0-9].*17h[0-9a-f]{16}E$|^__R[A-Z]|(^|_)rust_|__rdl_|__rg_'
runtime_symbol='rust_eh_personality|__rust_alloc|__rust_panic_cleanup|rust_begin_unwind'

check() {
    archive=$1
    target=$2
    dir="$work/$target/check"
    mkdir -p "$dir"
    (cd "$dir" && ar -x "$archive")
    kept=$(kept_members "$archive")
    : > "$dir/defined.txt"
    unreadable=
    for member in "$dir"/*.o; do
        name=$(basename "$member")
        if ! symbols=$(nm -gUj "$member" 2>/dev/null); then
            unreadable="$unreadable $name"
        elif echo "$kept" | grep -qxF "$name"; then
            if echo "$symbols" | grep -qE "$rust_symbol"; then
                echo "$target: $name stays outside the prelink but defines Rust symbols" >&2
                exit 1
            fi
        else
            echo "$symbols" >> "$dir/defined.txt"
        fi
    done
    sed '/^$/d' "$dir/defined.txt" | sort -u > "$dir/sorted.txt"
    if ! diff -u "$work/exports.txt" "$dir/sorted.txt" > "$dir/defined.diff"; then
        echo "$target: the library exports $(wc -l < "$dir/sorted.txt" | tr -d ' ') symbols instead of the C API in rork_stream.h" >&2
        head -n 20 "$dir/defined.diff" >&2
        exit 1
    fi
    if [ -n "$unreadable" ]; then
        echo "$target: nm cannot read$unreadable" >&2
        exit 1
    fi
    undefined=$(nm -guj "$archive" 2>/dev/null | grep -E "$rust_symbol" || true)
    if [ -n "$undefined" ]; then
        echo "$target: the library leaves Rust symbols for another library to define:" >&2
        echo "$undefined" >&2
        exit 1
    fi
    global=$(nm -m "$archive" 2>/dev/null | grep -E "$runtime_symbol" | grep -v -e 'non-external' -e 'undefined' || true)
    if [ -n "$global" ]; then
        echo "$target: the library keeps Rust runtime symbols global:" >&2
        echo "$global" >&2
        exit 1
    fi
    echo "$target: exports only the $(wc -l < "$work/exports.txt" | tr -d ' ') functions of the C API"
}

targets="aarch64-apple-ios aarch64-apple-ios-sim"
for target in $targets; do
    cargo rustc --manifest-path "$root/Cargo.toml" --release -p rork-stream-ffi --target "$target" \
        --crate-type staticlib
    mkdir -p "$out/lib/$target"
    prelink "$target_dir/$target/release/librork_stream_ffi.a" "$target" "$out/lib/$target/librork_stream.a"
    check "$out/lib/$target/librork_stream.a" "$target"
done

rm -rf "$out/CRorkStream.xcframework" "$out/headers"
mkdir -p "$out/headers/CRorkStream"
cp "$header" "$out/headers/CRorkStream/"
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
