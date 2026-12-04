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
