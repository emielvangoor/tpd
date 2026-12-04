#!/bin/sh
# Builds waypipe for macOS into .deps/waypipe/waypipe: the waypipe client that runs next to tpd and
# receives each Linux app's Wayland connection. Upstream waypipe is Linux-only (memfd, pipe2,
# ppoll); waypipe-darwin is upstream 0.11.2 with the Darwin shared-memory and socket changes, plus
# third_party/waypipe-darwin-*.patch (see third_party/README.md).
# Compression is left out: apps connect over local vsock. DMABUFs arrive in shared memory.
set -eu

REPO=https://github.com/J-x-Z/waypipe-darwin.git
COMMIT=ac82084
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/.deps/waypipe"
src="$root/.deps/src/waypipe-darwin"

mkdir -p "$out" "$(dirname "$src")"
[ -d "$src" ] || git clone -q "$REPO" "$src"
git -C "$src" checkout -q --force "$COMMIT"
git -C "$src" clean -q -f -d
for patch in "$root"/third_party/waypipe-darwin-*.patch; do
    git -C "$src" apply "$patch"
done
cargo build --release --no-default-features --manifest-path "$src/Cargo.toml"
cp "$src/target/release/waypipe" "$out/waypipe"
echo "built $out/waypipe ($("$out/waypipe" --version | head -1))"
