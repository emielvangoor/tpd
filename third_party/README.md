# Vendored crates

## smithay 0.7.0

Unmodified crates.io release except `src/utils/sealed_file.rs`: on non-Linux platforms
`SealedFile::with_data` wrote the keymap into a POSIX shared memory object with `write(2)`, which
macOS rejects (ENXIO, "Device not configured"), so no client received a keymap. The patch sizes the
object with `set_len` and copies through `mmap`. To be proposed upstream; drop the vendored copy
once a release contains it.
