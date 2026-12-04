#!/bin/sh
# Builds KosmicKrisp, Mesa's Vulkan driver on Metal 4 (macOS 26+), into .deps/kosmickrisp: the
# Vulkan driver virglrenderer runs the Linux VM's Venus on. Unlike MoltenVK it has what Zink needs
# (nullDescriptor, logicOp, geometry and tessellation shaders), so the VM gets OpenGL on the GPU.
# Mesa main at a pinned commit: KosmicKrisp is young and the features above are recent. On top,
# what Zink needs beyond OpenGL 2.1 that KosmicKrisp main lacks: transform feedback (3.3) and,
# on M1-M4, RGB32 texel buffers (4.0 and up).
set -eu

MESA_COMMIT=3cab3758c7c12fccd7beaa23a1e1101f4f6efb82
MESA_SHA256=4ebba46cb370d231eafb415838178d9da4f1f618c66dc03a334a0098aed842a8
root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/.deps/kosmickrisp"
tarball="$root/.deps/src/mesa-$MESA_COMMIT.tar.gz"
src="$root/.deps/src/mesa-$MESA_COMMIT"
venv="$root/.deps/venv"

if [ ! -f "$tarball" ]; then
    mkdir -p "$(dirname "$tarball")"
    curl -sSfL "https://gitlab.freedesktop.org/mesa/mesa/-/archive/$MESA_COMMIT/mesa-$MESA_COMMIT.tar.gz" \
        -o "$tarball.part"
    mv "$tarball.part" "$tarball"
fi
echo "$MESA_SHA256  $tarball" | shasum -a 256 -c --status
rm -rf "$src"
tar -xzf "$tarball" -C "$(dirname "$src")"
for p in transform-feedback rgb32-texel-buffers; do
    patch -d "$src" -p1 -s < "$root/third_party/kosmickrisp-$p.patch"
done
# Mesa's generators need mako, pyyaml and packaging; its OpenCL C compiler (for the compute
# kernels that emulate geometry and tessellation shaders) needs Homebrew's LLVM, libclc and
# SPIRV-LLVM-Translator, at build time only.
[ -x "$venv/bin/python" ] || python3 -m venv "$venv"
"$venv/bin/pip" install -q mako pyyaml packaging
export PATH="$venv/bin:$(brew --prefix llvm)/bin:$PATH"

rm -rf "$src/build" "$out"
meson setup "$src/build" "$src" --buildtype=release --prefix="$out" --libdir=lib \
    -Dplatforms=macos -Dvulkan-drivers=kosmickrisp -Dgallium-drivers= -Dopengl=false \
    -Dzstd=disabled --prefer-static >/dev/null
meson compile -C "$src/build" >/dev/null
meson install --quiet -C "$src/build"
echo "built $out (Mesa $MESA_COMMIT): $(ls "$out"/share/vulkan/icd.d/)"
