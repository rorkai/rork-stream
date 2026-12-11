# Testing, the network lab and the demo

## Tests

```sh
cargo test
```

`crates/rork-stream/tests/streaming.rs` connects the client to the test sender over
127.0.0.1. It checks that 30 KB frames arrive whole and in order and that a data channel
message comes back. It also turns the picture while streaming and checks that every frame after
each turn reports it, including the frames that do not carry the extension.
`crates/rork-stream/tests/relay.rs` runs a TURN server in the test process and checks that a
relay-only session streams through it, that the direct path wins the race when it works, that a
relay over UDP takes over from a relay over TCP that allocated first, and that a relay-only session
fails when its relay is unreachable. With `Sender::set_signaled_only` the test sender lets in
packets only from candidates that signaling named, so a relay-only session reaches it only once the
relayed candidate that `local_candidate` reported is passed to `Sender::add_remote_candidate`.

`scripts/net-lab/turn.sh` runs the receiver through [coturn](https://github.com/coturn/coturn)
in Docker, with the sender's address unreachable and with all UDP blocked, and prints the path,
the first frame and the frame rate of each case. It fails when a case takes another path than
expected or streams below 55 fps. `scripts/net-lab/nat64.sh` runs it on an IPv6-only network
behind [TAYGA](http://www.litech.org/tayga/) and CoreDNS's dns64, directly and through each
kind of relay. `scripts/net-lab/roam.sh` takes the media network away from a streaming client
and gives it to another, which restart ICE when their addresses change, and fails when either
ends on the wrong path or goes a second without a frame.

## Demo

Build the library and the test clips, then start the test sender and leave it running:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
scripts/build-xcframework.sh
scripts/make-test-video.sh            # needs ffmpeg with libx264
cargo run --release -p test-sender -- --fps 30 build/sample-30fps.h264
```

`make-test-video.sh` renders a sample scene from `scripts/test-video`, a list that scrolls while
two shapes cross it, as a 720×1566 portrait clip at 30 and 60 fps. An H.264 file carries no frame
rate, so the test sender's `--fps` sets the pace and should match the clip. `--rotation 90`
marks every frame as turned, so a receiver shows it upright by turning it 90 degrees clockwise.

In a second terminal, generate the demo project with [Tuist](https://tuist.dev), which
[mise](https://mise.jdx.dev) installs at the version `ios/RorkStreamDemo/mise.toml` and
`ios/RorkStreamDemo/mise.lock` pin, and open it:

```sh
cd ios/RorkStreamDemo && mise install && mise exec -- tuist generate
```

Run `RorkStreamDemo` on a simulator and tap Connect. The simulator reaches the test sender on the
Mac at 127.0.0.1. The app posts its offer to `/offer` and shows the video. Each touch goes out on
an unreliable data channel and comes back as an echo, which gives a round trip time. The launch
arguments `-connect <URL> -touches YES -report-after <seconds>` run the session unattended and
print its numbers as one `METRICS` line. `-turn <URL> -turn-username <name> -turn-credential
<password>` adds a TURN server and `-relay-only YES` uses only it, such as the lab's coturn after
`scripts/net-lab/turn.sh --keep`. When the device's network changes or the session reports
`disconnected`, the app restarts ICE with a `PATCH` of a new offer to the session URL the test
sender gave in `Location`, trying three times, and the `METRICS` line counts the restarts and
the longest gap between frames.
