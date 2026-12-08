#!/bin/sh
# Renders the sample scene in scripts/test-video as the clips the test sender plays:
# build/sample-30fps.h264 and build/sample-60fps.h264. Each is 12 s of a 720×1566 portrait
# phone screen in H.264 Constrained Baseline at 2 Mbit/s, with an IDR every 2 s and access unit
# delimiters. Needs Xcode and ffmpeg with libx264.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/build"
width=720
height=1566
seconds=12
mkdir -p "$out"
xcrun swiftc -O -swift-version 5 -o "$out/test-video" "$root/scripts/test-video/main.swift" \
    "$root/scripts/test-video/SampleScene.swift"

for fps in 30 60; do
    "$out/test-video" "$fps" "$seconds" "$width" "$height" |
        ffmpeg -loglevel error -y -f rawvideo -pix_fmt bgra -s "${width}x${height}" -r "$fps" -i - \
            -c:v libx264 -profile:v baseline -pix_fmt yuv420p -tune zerolatency \
            -x264-params "aud=1:keyint=$((fps * 2)):min-keyint=$((fps * 2)):scenecut=0" \
            -b:v 2M -maxrate 2M -bufsize 2M -bsf:v h264_mp4toannexb -f h264 "$out/sample-${fps}fps.h264"
    echo "wrote $out/sample-${fps}fps.h264"
done
