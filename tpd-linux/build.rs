/// Links tpd's libkrun build (scripts/build-libkrun.sh: Homebrew's build plus third_party patches),
/// which dlopens Homebrew's libkrunfw (the guest kernel).
/// Weakly: `exec` and `relay` also run where libkrun is absent (tpd inside a development VM).
fn main() {
    let prefix = std::env::var("LIBKRUN_PREFIX")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../.deps/libkrun").into());
    let lib = std::path::Path::new(&prefix).join("lib");
    assert!(
        lib.join("libkrun.dylib").exists(),
        "no libkrun in {}: scripts/build-libkrun.sh",
        lib.display()
    );
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-arg=-weak-lkrun");
    println!("cargo:rerun-if-env-changed=LIBKRUN_PREFIX");
    println!("cargo:rerun-if-changed={}", lib.join("libkrun.dylib").display());
}
