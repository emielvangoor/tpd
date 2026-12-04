/// Links Homebrew's libkrun (brew install libkrun), which pulls in libkrunfw (the guest kernel).
/// Weakly: `exec` and `relay` also run where libkrun is absent (tpd inside a development VM).
fn main() {
    let prefix = std::env::var("LIBKRUN_PREFIX").unwrap_or_else(|_| "/opt/homebrew/opt/libkrun".into());
    let lib = std::path::Path::new(&prefix).join("lib");
    assert!(
        lib.join("libkrun.dylib").exists(),
        "no libkrun in {}: brew install libkrun",
        lib.display()
    );
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-arg=-weak-lkrun");
    println!("cargo:rerun-if-env-changed=LIBKRUN_PREFIX");
}
