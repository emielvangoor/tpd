# Vendored crates

## smithay 0.7.0

Unmodified crates.io release except `src/utils/sealed_file.rs`: on non-Linux platforms
`SealedFile::with_data` wrote the keymap into a POSIX shared memory object with `write(2)`, which
macOS rejects (ENXIO, "Device not configured"), so no client received a keymap. The patch sizes the
object with `set_len` and copies through `mmap`. To be proposed upstream; drop the vendored copy
once a release contains it.

## waypipe-darwin (patch only)

`scripts/build-waypipe.sh` builds [waypipe-darwin](https://github.com/J-x-Z/waypipe-darwin) at a
pinned commit with `waypipe-darwin-shm-readonly.patch`: waypipe maps read-once files (keymaps, ICC
profiles) `MAP_PRIVATE`, which macOS rejects for POSIX shared memory (EINVAL). tpd sends its
keymap in POSIX shm, so every Linux app's connection failed. On macOS the patch maps them
`MAP_SHARED` with `PROT_READ`, which is equally read-only.

## libkrun (patch only)

`scripts/build-libkrun.sh` builds libkrun 1.19.8 the way Homebrew's formula does (slp's
`virglrenderer-0.10.4e-krunkit` with Venus, linked statically) plus
`libkrun-tsi-dgram-connected.patch`: with libkrunfw 5.6.4 (guest kernel 6.12.115) the guest
kernel drops replies to connected UDP sockets that TSI proxies, because libkrun sends them from
port 0. c-ares resolves over connected UDP, so curl and Nix could not resolve any host. The patch
is the fix tested in [libkrunfw#157](https://github.com/libkrun/libkrunfw/issues/157); drop it
once a libkrun release contains it.

## Mesa (guest, patch only)

`tpd-linux/guest/gpu/flake.nix` builds nixpkgs' Mesa with only the Venus Vulkan driver and Zink,
plus `mesa-venus-blob-alignment.patch`: libkrun maps host-visible GPU blobs with `hv_vm_map`,
which needs 16 KiB-aligned sizes. Mesa aligns blobs to what the kernel reports in
`VIRTGPU_PARAM_BLOB_ALIGNMENT`, but the 6.12 guest kernel predates that parameter, so Mesa
aligned to 1 and `vkCreateInstance` failed with `VK_ERROR_OUT_OF_HOST_MEMORY`
([krunkit#114](https://github.com/libkrun/krunkit/issues/114)). The patch defaults the alignment
to 16 KiB; a kernel that reports it still overrides it.
