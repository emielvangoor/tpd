#!/bin/sh
# Builds libkrun for macOS into .deps/libkrun, exactly as Homebrew's formula does (slp's virglrenderer
# with Venus, linked statically; BLK NET GPU TIMESYNC), plus third_party/libkrun-*.patch (see
# third_party/README.md). The guest kernel stays Homebrew's libkrunfw, which libkrun dlopens.
set -eu

LIBKRUN_TAG=v1.19.8
VIRGL=virglrenderer-0.10.4e-krunkit
VIRGL_URL=https://gitlab.freedesktop.org/slp/virglrenderer/-/archive/0.10.4e-krunkit/$VIRGL.tar.gz
VIRGL_SHA256=09d000623fbdb966cb604eb48c962a0815e8142383e6066d6494809335b76dbb
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/.deps/libkrun"
src="$root/.deps/src"
mkdir -p "$src"
# As in Homebrew's build environment: the dependencies' bare -l flags (-lMoltenVK) resolve there.
export LIBRARY_PATH="$(brew --prefix)/lib"

# virglrenderer, static: as a static library its MoltenVK dependency goes into the .pc file.
virgl="$src/$VIRGL"
if [ ! -d "$virgl" ]; then
    curl -sSfL -o "$virgl.tar.gz" "$VIRGL_URL"
    echo "$VIRGL_SHA256  $virgl.tar.gz" | shasum -a 256 -c -s
    tar -xzf "$virgl.tar.gz" -C "$src"
    rm "$virgl.tar.gz"
fi
meson setup "$virgl/build" "$virgl" -Dvenus=true -Drender-server=false -Ddefault_library=static \
    --buildtype=release --prefix="$virgl/prefix" --libdir=lib >/dev/null
meson compile -C "$virgl/build" >/dev/null
meson install --quiet -C "$virgl/build"
pc="$virgl/prefix/lib/pkgconfig/virglrenderer.pc"
sed -i '' "s|^Libs: -L\${libdir} -lvirglrenderer -lm\$|& -L$(brew --prefix molten-vk)/lib -lMoltenVK|" "$pc"
grep -q MoltenVK "$pc"

[ -d "$src/libkrun" ] || git clone -q --depth 1 --branch "$LIBKRUN_TAG" https://github.com/containers/libkrun.git "$src/libkrun"
git -C "$src/libkrun" checkout -q --force "$LIBKRUN_TAG"
for patch in "$root"/third_party/libkrun-*.patch; do
    git -C "$src/libkrun" apply "$patch"
done
# Zig provides static musl for the guest init; a non-empty SYSROOT_LINUX disables the Makefile's
# Debian sysroot.
mkdir -p "$src/libkrun/.empty"
PKG_CONFIG_PATH="$virgl/prefix/lib/pkgconfig" make -C "$src/libkrun" BLK=1 NET=1 GPU=1 TIMESYNC=1 \
    CC_LINUX="zig cc -target aarch64-linux-musl" SYSROOT_LINUX="$src/libkrun/.empty"
rm -rf "$out"
make -C "$src/libkrun" PREFIX="$out" install
# An absolute install name, like Homebrew's: tpd-linux finds this libkrun without an rpath.
install_name_tool -id "$out/lib/libkrun.1.dylib" "$out/lib/libkrun.1.19.8.dylib"
echo "built $out ($LIBKRUN_TAG + $(ls "$root"/third_party/libkrun-*.patch | wc -l | tr -d ' ') patch)"
