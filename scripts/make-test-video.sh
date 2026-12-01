#!/bin/sh
# Writes build/test-638x1386.h264: 10 s of a moving test pattern at 30 fps, H.264 Constrained
# Baseline level 3.1 with an IDR every 2 s and access unit delimiters, the shape a phone-sized
# screen stream has. Needs ffmpeg with libx264.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$root/build"
ffmpeg -loglevel error -y -f lavfi -i testsrc2=size=638x1386:rate=30 -t 10 \
    -c:v libx264 -profile:v baseline -level 3.1 -pix_fmt yuv420p -tune zerolatency \
    -x264-params aud=1:keyint=60:min-keyint=60:scenecut=0 -b:v 2M \
    -bsf:v h264_mp4toannexb -f h264 "$root/build/test-638x1386.h264"
echo "wrote $root/build/test-638x1386.h264"
