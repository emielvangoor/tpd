# Vendored crates

## smithay 0.7.0

Unmodified crates.io release except `src/utils/sealed_file.rs`: on non-Linux platforms
`SealedFile::with_data` wrote the keymap into a POSIX shared memory object with `write(2)`, which
macOS rejects (ENXIO, "Device not configured"), so no client received a keymap. The patch sizes the
object with `set_len` and copies through `mmap`. It also cuts the object's name to macOS's 31-byte
limit (PSHMNAMLEN): the DMABUF format table's name is longer, and tpd failed to start with
ENAMETOOLONG. To be proposed upstream; drop the vendored copy once a release contains it.

## waypipe-darwin (patch only)

`scripts/build-waypipe.sh` builds [waypipe-darwin](https://github.com/J-x-Z/waypipe-darwin) at a
pinned commit with two patches:

- `waypipe-darwin-shm-readonly.patch`: waypipe maps read-once files (keymaps, ICC profiles)
  `MAP_PRIVATE`, which macOS rejects for POSIX shared memory (EINVAL). tpd sends its keymap in
  POSIX shm, so every Linux app's connection failed. On macOS the patch maps them `MAP_SHARED`
  with `PROT_READ`, which is equally read-only.
- `waypipe-darwin-memory-dmabuf.patch`: macOS has no dma-bufs, so waypipe ran without GPU
  buffers and nested Hyprland, which requires them, could not start. A display-side "Memory"
  device recreates each dma-buf the Linux side sends as a LINEAR ARGB/XRGB buffer in shared
  memory, laid out as the wire data, so changes land in it directly; tpd maps it.

## libkrun (patch only)

`scripts/build-libkrun.sh` builds libkrun 1.19.8 the way Homebrew's formula does, linked
statically against its own virglrenderer, libepoxy and SPIRV-Tools, plus four patches:

- `libkrun-tsi-dgram-connected.patch`: with libkrunfw 5.6.4 (guest kernel 6.12.115) the guest
  kernel drops replies to connected UDP sockets that TSI proxies, because libkrun sends them from
  port 0. c-ares resolves over connected UDP, so curl and Nix could not resolve any host. The
  patch is the fix tested in [libkrunfw#157](https://github.com/libkrun/libkrunfw/issues/157);
  drop it once a libkrun release contains it.
- `libkrun-macos-resource-map.patch`: rutabaga took a blob's host address from
  `virgl_renderer_resource_get_map_ptr` and mapped only blobs exported as `APPLE`, both only in
  slp's virglrenderer fork. It now takes the address from upstream's
  `virgl_renderer_resource_map` and maps any blob by it (shm, Metal heap, IOSurface).
- `libkrun-macos-no-resource-uuid.patch`: the virtio-gpu device offered resource UUIDs, which
  tell the guest that blobs can be shared with other virtio devices as dma-bufs. Venus then asked
  for cross-device blobs, which virglrenderer cannot make on macOS, so every exportable allocation
  was refused once before its retry. Off on macOS.
- `libkrun-scanout-blob-metal.patch`: `SET_SCANOUT_BLOB` panicked as unimplemented, and a
  display backend only got CPU copies of 2D resources (`transfer_read` per flush). A blob
  scanout now reaches the backend as an `id<MTLTexture>` over the guest's memory: a display
  feature `KRUN_DISPLAY_FEATURE_METAL_TEXTURE` with `present_texture`, the texture made by
  virglrenderer's `virgl_renderer_create_handle_for_scanout` and kept per resource until it is
  unreferenced. Hyprland's frames are shown without a copy this way.

## virglrenderer (patch only)

virglrenderer 1.3.0 with the patches in `virglrenderer-patches.txt`, applied in that order:

- startergo's [homebrew-virglrenderer](https://github.com/startergo/homebrew-virglrenderer) tap
  (`tap/`): the macOS port.
- [OmacVM](https://github.com/gillesgoetsch/OmacVM)'s runtime patches (`omacvm/`, MIT): Venus on
  macOS with KosmicKrisp, dma-buf emulated by Metal heap export, the render server as a thread,
  eventfd emulated for its fence threads.
- tpd's own (`virglrenderer/`): `venus-dma-buf-emulation.patch`. An emulated dma-buf image asked
  for `MTLTEXTURE` handles, which KosmicKrisp refuses for images, so no guest image could be
  exportable; it now asks for `MTLHEAP`, as its memory is exported. The emulated LINEAR modifier
  had fixed features without transfer, so waypipe could not import the guest's dma-bufs; it now
  has the driver's linear tiling features.
- tpd's own: `metal-heap-map.patch`. A Metal heap blob was mapped for the guest by importing it
  into a separate Vulkan device; KosmicKrisp puts every allocation into the device's residency
  set and commits the set only on a queue submit, which that device never makes, so the set grew
  with every mapping until Metal aborted the VM ("Unable to add allocation to set, current
  resource count: 841568"). The mapping is now the contents of a buffer over the heap.
- tpd's own: `metal-scanout-texture.patch`. `virgl_renderer_create_handle_for_scanout` ignored
  the plane offset, realigned the row stride and swapped BGRA to RGBA; the texture now aliases
  the guest's pixels exactly, or is refused when Metal cannot lay a linear texture over them.

libepoxy 1.5.10 is built with EGL (`libepoxy-macos-egl.patch`: libepoxy compiles its EGL code on
Apple only for X11); virglrenderer's build needs the EGL entry points, which Venus never calls.

## KosmicKrisp (patch only)

`scripts/build-kosmickrisp.sh` builds Mesa's Vulkan driver on Metal at a pinned main commit, the
Vulkan driver virglrenderer runs Venus on. Two patches take Zink on it from OpenGL 2.1 to 4.6
(ES 3.2):

- `kosmickrisp-transform-feedback.patch`: `VK_EXT_transform_feedback`, Mesa
  [!44928](https://gitlab.freedesktop.org/mesa/mesa/-/merge_requests/44928) (not yet merged), code
  only. Drop it once the pinned commit contains it.
- `kosmickrisp-rgb32-texel-buffers.patch`: RGB32 uniform texel buffers below Apple GPU family 11
  (M1-M4), which Metal only has natively from M5: an R32 texture buffer of three times the
  elements whose fetches read the three channels. Zink needs them
  (`ARB_texture_buffer_object_rgb32`) for OpenGL 4.0 and up. To be proposed upstream.

## Mesa (guest, patch only)

`tpd-linux/guest/gpu/flake.nix` builds nixpkgs' Mesa with only the Venus Vulkan driver and Zink,
plus:

- `mesa-venus-blob-alignment.patch`: libkrun maps host-visible GPU blobs with `hv_vm_map`, which
  needs 16 KiB-aligned sizes. Mesa aligns blobs to what the kernel reports in
  `VIRTGPU_PARAM_BLOB_ALIGNMENT`, but the 6.12 guest kernel predates that parameter, so Mesa
  aligned to 1 and `vkCreateInstance` failed with `VK_ERROR_OUT_OF_HOST_MEMORY`
  ([krunkit#114](https://github.com/libkrun/krunkit/issues/114)). The patch defaults the alignment
  to 16 KiB; a kernel that reports it still overrides it.
- `mesa-wsi-wayland-native-usage.patch`: the Wayland WSI advertised storage, input attachment and
  feedback-loop swapchain usage regardless of the dma-buf modifiers that native images get. Zink
  asks for what is advertised, and LINEAR (the only modifier the host emulates) has no input
  attachments on KosmicKrisp, so every Zink window failed on the dma-buf path and apps had to copy
  each frame into `wl_shm` (`MESA_VK_WSI_DEBUG=sw`). Those usages are now advertised only where
  every surface format has an offered modifier allowing them; Zink renders into the dma-buf.
- `mesa-zink-linear-modifier-usage.patch`: Zink's LINEAR modifier fallback asked for
  `INPUT_ATTACHMENT`, which Zink itself leaves out of linear shared images and KosmicKrisp cannot
  give a linear image, so every such image was refused: `EGL_MESA_image_dma_buf_export` returned
  fd -1, and importing a dma-buf as a render target failed (nested Hyprland could not render).
- `mesa-zink-kopper-window-destroyed.patch`: when an EGL window went away, `eglDestroySurface`
  returned while a present was still on its way (Venus presents on a thread of its own), which
  then attached and committed to a `wl_surface` the app had already destroyed; and its
  displaytarget, alive until its last resource reference, stayed in Zink's table, so a new
  `wl_surface` at the same address got the old swapchain. Either way the compositor ended the
  client ("invalid object"): Noctalia died closing or reopening any panel. Destroying a window
  drawable now waits until the queue is idle (as Zink does before recreating a swapchain) and
  takes the displaytarget out of the table. Upstream `main` has both gaps; to be proposed there.

## aquamarine (guest, patch only)

The same flake builds nixpkgs' Hyprland against a patched aquamarine (its backend library):

- `aquamarine-wayland-buffer-scale.patch`: the Wayland backend (Hyprland nested in tpd) ignored
  the parent's scale. It rendered at the logical window size, so tpd stretched it 2x on a Retina
  panel. It now takes `wl_surface.preferred_buffer_scale` (wl_compositor 6): the output mode is
  the configured size times that scale, every commit declares its buffer scale, and pointer
  positions stay in the parent's logical coordinates. To be proposed upstream.
