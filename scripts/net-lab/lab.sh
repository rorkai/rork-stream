# Shared by turn.sh and nat64.sh, which source it. It makes the lab's TLS certificate, builds
# the receiver and the dev server for Linux and defines start_lab and check.

lab=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$lab/../.." && pwd)
keep=""
[ "${1:-}" = "--keep" ] && keep=1

clip="$root/build/sample-60fps.h264"
if [ ! -f "$clip" ]; then
    echo "$clip is missing; run scripts/make-test-video.sh first" >&2
    exit 1
fi
state="$lab/.state"
mkdir -p "$state/certs" "$state/bin"
cp "$clip" "$state/sample.h264"

certs="$state/certs"
if ! openssl x509 -checkend 86400 -noout -in "$certs/server.pem" >/dev/null 2>&1; then
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30 \
        -keyout "$certs/ca.key" -out "$certs/ca.pem" -subj "/CN=rork-stream net-lab CA" 2>/dev/null
    openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
        -keyout "$certs/server.key" -out "$certs/server.csr" -subj "/CN=turn.test" 2>/dev/null
    printf 'subjectAltName=DNS:turn.test,IP:127.0.0.1\nextendedKeyUsage=serverAuth\n' > "$certs/server.ext"
    openssl x509 -req -in "$certs/server.csr" -CA "$certs/ca.pem" -CAkey "$certs/ca.key" \
        -CAcreateserial -days 30 -extfile "$certs/server.ext" -out "$certs/server.pem" 2>/dev/null
    chmod 644 "$certs/server.key"
fi

echo "building the receiver and the dev server for Linux"
docker run --rm -v "$root:/src:ro" -v rork-stream-net-lab-cargo:/usr/local/cargo/registry \
    -v rork-stream-net-lab-target:/target -v "$state/bin:/out" -e CARGO_TARGET_DIR=/target -w /src \
    rust:1-bookworm sh -c 'cargo build -q --release -p rork-stream --example receive \
        && cargo build -q --release -p rork-stream-dev-server \
        && cp /target/release/examples/receive /target/release/rork-stream-dev-server /out/'

# nat64.sh sets lab_extra to the compose file it adds.
compose() { docker compose -p rork-stream-net-lab -f "$lab/compose.yaml" ${lab_extra:+-f "$lab/$lab_extra"} "$@"; }

# Starts the services named, which take the lab down on exit unless --keep was given.
start_lab() {
    compose --profile client build -q client
    compose up -d --force-recreate "$@" 2>/dev/null
    [ -n "$keep" ] || trap 'compose --profile client down --remove-orphans 2>/dev/null' EXIT
    sleep 2
}

failures=0

# Prints a case's result and counts it as failed unless the last path matches the pattern in $1
# and the stream ran at 55 fps or more.
check() {
    want=$1
    shift
    out=$("$@") || out="$out
the receiver exited with an error"
    printf '%s\n' "$out" | grep -E 'path|restart|first frame|no frames|error'
    path=$(printf '%s\n' "$out" | sed -n 's/.*path //p' | tail -1)
    fps=$(printf '%s\n' "$out" | sed -n 's/.* \([0-9.]*\) fps.*/\1/p')
    case "$path" in
        $want) ;;
        *)
            echo "FAILED: expected path $want, got ${path:-none}"
            failures=$((failures + 1))
            return
            ;;
    esac
    if ! awk -v fps="${fps:-0}" 'BEGIN { exit !(fps >= 55) }'; then
        echo "FAILED: ${fps:-0} fps"
        failures=$((failures + 1))
    fi
}

# Exits with an error when a case failed.
finish() {
    [ "$failures" -eq 0 ] || { echo "$failures cases failed" >&2; exit 1; }
}
