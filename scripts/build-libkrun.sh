#!/bin/sh
# Builds libkrun for macOS into .deps/libkrun as Homebrew's formula does (BLK NET GPU TIMESYNC, a
# static virglrenderer with Venus) plus INPUT (virtio-input for `tpd-linux run --display`), and
# third_party/libkrun-*.patch. virglrenderer is 1.3.0 with
# the macOS patches of startergo's Homebrew tap and OmacVM, then tpd's own
# (third_party/virglrenderer-patches.txt, see third_party/README.md): a current Venus protocol
# (Vulkan 1.4, what Zink needs) and Metal memory export, emulating dma-buf for the guest.
# It loads the Vulkan loader from beside libkrun.dylib; tpd-linux picks the driver
# (KosmicKrisp). The guest kernel stays Homebrew's libkrunfw, which libkrun dlopens.
set -eu

LIBKRUN_TAG=v1.19.8
VIRGL_VERSION=1.3.0
VIRGL_SHA256=065bc56e89e6f631f96101cd62eba0748e48eb888b434edc86e89d05395e76f3
TAP_COMMIT=de31b78a88b2f9eea04dff32438e6283b400edf7
TAP_SHA256=373db13456610847b97a2d442f1b7cd2ffa0c9a60c6850dc2185d40b09dfa5e4
OMACVM_COMMIT=6dc5d2aa03fb5ddf2013caf929f2191204695373
OMACVM_SHA256=d5a912caf755d2491968550885324ddc4ffff7d324334ff18ae1290ce45179ea
EPOXY_VERSION=1.5.10
EPOXY_SHA256=a7ced37f4102b745ac86d6a70a9da399cc139ff168ba6b8002b4d8d43c900c15
EGL_REGISTRY_COMMIT=aa39a34729e6d20b0b982e279c351976a5c91075
EGL_REGISTRY_SHA256=30de85cedb5be74632ac283c9a645705016e2779845fc4e15d8bea0dd0ad44c4
SPIRV_TOOLS_VERSION=2026.3
SPIRV_TOOLS_SHA256=fff0667b25dfb98177da3cc4cc61ac277d076786df42baaf8d9635a25bdf9226
SPIRV_HEADERS_COMMIT=29981f65241605e08b0ede4cfeb999fe3b723c6a
SPIRV_HEADERS_SHA256=232899f1ad4104fb5bc377b94596c7621575eee62ad9a9e8f929b63a7dd8a7ad
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/.deps/libkrun"
src="$root/.deps/src"
mkdir -p "$src"
# As in Homebrew's build environment: the dependencies' bare -l flags resolve there.
export LIBRARY_PATH="$(brew --prefix)/lib"
# virglrenderer's gallium code generators need pyyaml.
venv="$root/.deps/venv"
[ -x "$venv/bin/python" ] || python3 -m venv "$venv"
"$venv/bin/pip" install -q pyyaml
export PATH="$venv/bin:$PATH"

# fetch <url> <sha256> <archive>: downloads once, verified.
fetch() {
    if [ ! -f "$3" ]; then
        curl -sSfL -o "$3.part" "$1"
        echo "$2  $3.part" | shasum -a 256 -c -s
        mv "$3.part" "$3"
    fi
}
fetch "https://gitlab.freedesktop.org/virgl/virglrenderer/-/archive/$VIRGL_VERSION/virglrenderer-$VIRGL_VERSION.tar.gz" \
    "$VIRGL_SHA256" "$src/virglrenderer-$VIRGL_VERSION.tar.gz"
fetch "https://codeload.github.com/startergo/homebrew-virglrenderer/tar.gz/$TAP_COMMIT" "$TAP_SHA256" \
    "$src/homebrew-virglrenderer-$TAP_COMMIT.tar.gz"
fetch "https://codeload.github.com/gillesgoetsch/OmacVM/tar.gz/$OMACVM_COMMIT" "$OMACVM_SHA256" \
    "$src/OmacVM-$OMACVM_COMMIT.tar.gz"
fetch "https://github.com/anholt/libepoxy/archive/refs/tags/$EPOXY_VERSION.tar.gz" "$EPOXY_SHA256" \
    "$src/libepoxy-$EPOXY_VERSION.tar.gz"
fetch "https://codeload.github.com/KhronosGroup/EGL-Registry/tar.gz/$EGL_REGISTRY_COMMIT" \
    "$EGL_REGISTRY_SHA256" "$src/EGL-Registry-$EGL_REGISTRY_COMMIT.tar.gz"
fetch "https://codeload.github.com/KhronosGroup/SPIRV-Tools/tar.gz/refs/tags/v$SPIRV_TOOLS_VERSION" \
    "$SPIRV_TOOLS_SHA256" "$src/SPIRV-Tools-$SPIRV_TOOLS_VERSION.tar.gz"
fetch "https://codeload.github.com/KhronosGroup/SPIRV-Headers/tar.gz/$SPIRV_HEADERS_COMMIT" \
    "$SPIRV_HEADERS_SHA256" "$src/SPIRV-Headers-$SPIRV_HEADERS_COMMIT.tar.gz"

# virglrenderer's dependencies, as pkg-config packages:
# - egl: Khronos' EGL headers. The macOS patches build virglrenderer's OpenGL renderer with EGL;
#   Venus never uses it, and libepoxy loads an EGL library only when it is used.
# - epoxy: libepoxy with EGL (Homebrew's has none on macOS), static, linked into libkrun.
# - omacvm-spirv-tools: SPIRV-Tools with OmacVM's validator entry point (spirv-tools-*.patch),
#   static with hidden symbols: OmacVM's Venus validates guest SPIR-V with it.
deps="$src/virglrenderer-deps"
rm -rf "$deps"
mkdir -p "$deps/pkgconfig" "$deps/include" "$deps/lib" "$deps/epoxy-src"
tar -xzf "$src/EGL-Registry-$EGL_REGISTRY_COMMIT.tar.gz" -C "$deps/include" --strip-components=2 \
    "EGL-Registry-$EGL_REGISTRY_COMMIT/api/EGL" "EGL-Registry-$EGL_REGISTRY_COMMIT/api/KHR"
cat >"$deps/pkgconfig/egl.pc" <<EOF
Name: egl
Description: Khronos EGL headers
Version: 1.5
Cflags: -I$deps/include
EOF
mkdir -p "$deps/spirv-tools-src" "$deps/spirv-headers"
tar -xzf "$src/SPIRV-Tools-$SPIRV_TOOLS_VERSION.tar.gz" -C "$deps/spirv-tools-src" --strip-components=1
tar -xzf "$src/SPIRV-Headers-$SPIRV_HEADERS_COMMIT.tar.gz" -C "$deps/spirv-headers" --strip-components=1
tar -xzf "$src/OmacVM-$OMACVM_COMMIT.tar.gz" -C "$deps/spirv-tools-src" --strip-components=4 \
    --include='*/spirv-tools-*.patch' "OmacVM-$OMACVM_COMMIT/app/runtime/patches"
for patch in "$deps"/spirv-tools-src/spirv-tools-*.patch; do
    patch -s -f -d "$deps/spirv-tools-src" -p1 -i "$patch"
done
cmake -S "$deps/spirv-tools-src" -B "$deps/spirv-tools-build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_CXX_VISIBILITY_PRESET=hidden -DCMAKE_VISIBILITY_INLINES_HIDDEN=ON \
    -DSPIRV-Headers_SOURCE_DIR="$deps/spirv-headers" -DSPIRV_SKIP_TESTS=ON -DSPIRV_SKIP_EXECUTABLES=ON \
    -DSPIRV_WERROR=OFF -DBUILD_SHARED_LIBS=OFF >/dev/null
ninja -C "$deps/spirv-tools-build" SPIRV-Tools-static >/dev/null
cp "$deps/spirv-tools-build/source/libSPIRV-Tools.a" "$deps/lib/"
cat >"$deps/pkgconfig/omacvm-spirv-tools.pc" <<EOF
Name: omacvm-spirv-tools
Description: SPIRV-Tools $SPIRV_TOOLS_VERSION with OmacVM's validator entry point, static
Version: $SPIRV_TOOLS_VERSION
Libs: $deps/lib/libSPIRV-Tools.a -lc++
Cflags: -I$deps/spirv-tools-src/include
EOF
tar -xzf "$src/libepoxy-$EPOXY_VERSION.tar.gz" -C "$deps/epoxy-src" --strip-components=1
patch -s -f -d "$deps/epoxy-src" -p1 -i "$root/third_party/libepoxy-macos-egl.patch"
PKG_CONFIG_PATH="$deps/pkgconfig" meson setup "$deps/epoxy-build" "$deps/epoxy-src" --buildtype=release \
    --prefix="$deps" --libdir=lib -Ddefault_library=static -Degl=yes -Dglx=no -Dx11=false \
    -Dtests=false >/dev/null
meson compile -C "$deps/epoxy-build" >/dev/null
meson install --quiet -C "$deps/epoxy-build"
export PKG_CONFIG_PATH="$deps/lib/pkgconfig:$deps/pkgconfig"

virgl="$src/virglrenderer-$VIRGL_VERSION"
patches="$src/virglrenderer-patches"
rm -rf "$virgl" "$patches"
mkdir -p "$virgl" "$patches/tap" "$patches/omacvm"
tar -xzf "$src/virglrenderer-$VIRGL_VERSION.tar.gz" -C "$virgl" --strip-components=1
tar -xzf "$src/homebrew-virglrenderer-$TAP_COMMIT.tar.gz" -C "$patches/tap" --strip-components=2 \
    "homebrew-virglrenderer-$TAP_COMMIT/patches"
tar -xzf "$src/OmacVM-$OMACVM_COMMIT.tar.gz" -C "$patches/omacvm" --strip-components=4 \
    "OmacVM-$OMACVM_COMMIT/app/runtime/patches"
ln -s "$root/third_party/virglrenderer" "$patches/tpd"
grep -v '^#' "$root/third_party/virglrenderer-patches.txt" | while read -r patch; do
    patch -s -f -d "$virgl" -p1 -i "$patches/$patch"
done

meson setup "$virgl/build" "$virgl" --buildtype=release --prefix="$virgl/prefix" --libdir=lib \
    -Dc_args="-I$deps/include" -Ddefault_library=static -Ddrm-renderers=[] -Dvenus=true \
    -Drender-server-worker=thread -Dvideo=false -Dtests=false -Dtracing=none >/dev/null
meson compile -C "$virgl/build" >/dev/null
meson install --quiet -C "$virgl/build"
# A static library: its private dependencies go into the .pc file libkrun links by.
pc="$virgl/prefix/lib/pkgconfig/virglrenderer.pc"
sed -i '' "s|^Libs: -L\${libdir} -lvirglrenderer\(.*\)\$|Libs: -L\${libdir} -lvirglrenderer\1 -L$deps/lib -lepoxy $deps/lib/libSPIRV-Tools.a -lc++ -framework Metal -framework CoreFoundation -framework IOSurface -framework OpenGL -lobjc|" "$pc"
grep -q libSPIRV-Tools.a "$pc"

[ -d "$src/libkrun" ] || git clone -q --depth 1 --branch "$LIBKRUN_TAG" https://github.com/containers/libkrun.git "$src/libkrun"
git -C "$src/libkrun" checkout -q --force "$LIBKRUN_TAG"
for patch in "$root"/third_party/libkrun-*.patch; do
    git -C "$src/libkrun" apply "$patch"
done
# Zig provides static musl for the guest init; a non-empty SYSROOT_LINUX disables the Makefile's
# Debian sysroot.
mkdir -p "$src/libkrun/.empty"
# rutabaga links virglrenderer statically; Cargo does not notice the rebuilt library.
cargo clean -q --release -p krun-rutabaga-gfx --manifest-path "$src/libkrun/Cargo.toml"
PKG_CONFIG_PATH="$virgl/prefix/lib/pkgconfig:$PKG_CONFIG_PATH" make -C "$src/libkrun" BLK=1 NET=1 GPU=1 TIMESYNC=1 INPUT=1 \
    CC_LINUX="zig cc -target aarch64-linux-musl" SYSROOT_LINUX="$src/libkrun/.empty"
rm -rf "$out"
make -C "$src/libkrun" PREFIX="$out" install
# An absolute install name, like Homebrew's: tpd-linux finds this libkrun without an rpath.
install_name_tool -id "$out/lib/libkrun.1.dylib" "$out/lib/libkrun.1.19.8.dylib"
# virglrenderer loads the Vulkan loader from beside the library it is linked into.
ln -sf "$(brew --prefix vulkan-loader)/lib/libvulkan.1.dylib" "$out/lib/libvulkan.1.dylib"
echo "built $out ($LIBKRUN_TAG, virglrenderer $VIRGL_VERSION + $(grep -cv '^#' "$root/third_party/virglrenderer-patches.txt") patches)"
