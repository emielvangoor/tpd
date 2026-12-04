use std::path::PathBuf;

/// Links the static libxkbcommon built by scripts/build-xkbcommon.sh (Smithay links xkbcommon
/// unconditionally, and macOS ships none).
fn main() {
    let lib = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.deps/xkbcommon/lib");
    assert!(
        lib.join("libxkbcommon.a").exists(),
        "missing {}/libxkbcommon.a: run scripts/build-xkbcommon.sh",
        lib.display()
    );
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rerun-if-changed={}", lib.join("libxkbcommon.a").display());
}
