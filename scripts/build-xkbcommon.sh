#!/bin/sh
# Builds a static libxkbcommon into .deps/xkbcommon so tpd links it into its own binary: the macOS
# guest (and target Macs) have no libxkbcommon. Smithay links xkbcommon unconditionally.
# Needs: meson, ninja, bison >= 3 (brew install meson bison).
set -eu

VERSION=1.13.2
root=$(cd "$(dirname "$0")/.." && pwd)
deps="$root/.deps"
prefix="$deps/xkbcommon"

[ -f "$prefix/lib/libxkbcommon.a" ] && { echo "libxkbcommon $VERSION already built in $prefix"; exit 0; }

mkdir -p "$deps/src"
cd "$deps/src"
[ -d "libxkbcommon-xkbcommon-$VERSION" ] || \
    curl -fsSL "https://github.com/xkbcommon/libxkbcommon/archive/refs/tags/xkbcommon-$VERSION.tar.gz" | tar xz
cd "libxkbcommon-xkbcommon-$VERSION"

PATH="/opt/homebrew/opt/bison/bin:$PATH" meson setup build --wipe \
    --prefix "$prefix" --libdir lib \
    -Ddefault_library=static -Dbuildtype=release \
    -Denable-x11=false -Denable-wayland=false -Denable-docs=false \
    -Denable-tools=false -Denable-xkbregistry=false -Denable-bash-completion=false
ninja -C build install
echo "built $prefix/lib/libxkbcommon.a"
