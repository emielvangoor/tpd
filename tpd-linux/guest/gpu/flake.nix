{
  description = "tpd-linux GPU drivers: Venus (Vulkan on the Mac GPU), Zink and llvmpipe (OpenGL)";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      pkgs = nixpkgs.legacyPackages.aarch64-linux;
    in
    {
      # Linked to /run/opengl-driver, where Nix-built apps look for their GPU drivers. Only what
      # the VM can run, so the one Mesa build that is not in the binary cache stays small: Venus
      # (Vulkan on the Mac GPU), Zink (OpenGL on Venus, once Venus memory can be exported as
      # dma-buf) and llvmpipe, which renders OpenGL in software until then.
      packages.aarch64-linux.default =
        (pkgs.mesa.override {
          galliumDrivers = [
            "zink"
            "llvmpipe"
          ];
          vulkanDrivers = [ "virtio" ];
          vulkanLayers = [ ];
        }).overrideAttrs
          (old: {
            patches = old.patches ++ [ ./mesa-venus-blob-alignment.patch ];
            # VA (video) needs a hardware or virgl driver this build leaves out. Meson keeps the
            # last value of an option. OpenCL and the CLC tools stay: nixpkgs' install scripts
            # expect their outputs, and they are only built, not installed into the profile.
            mesonFlags = old.mesonFlags ++ [ "-Dgallium-va=disabled" ];
          });
    };
}
