{
  description = "tpd-linux: the GPU drivers (Venus, Zink) and the desktop tpd shows (Hyprland, Noctalia)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    # The desktop shell (bar, launcher, notifications, panels), built from the drivers' nixpkgs.
    noctalia = {
      url = "github:noctalia-dev/noctalia/v5.6.0";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, noctalia, ... }:
    let
      pkgs = nixpkgs.legacyPackages.aarch64-linux;
    in
    {
      # Linked to /run/opengl-driver, where Nix-built apps look for their GPU drivers. Only what
      # the VM can run, so the one Mesa build that is not in the binary cache stays small: Venus
      # (Vulkan on the Mac GPU) and Zink (OpenGL on Venus). No software renderer: OpenGL runs on
      # the GPU or fails.
      packages.aarch64-linux.default =
        (pkgs.mesa.override {
          galliumDrivers = [ "zink" ];
          vulkanDrivers = [ "virtio" ];
          vulkanLayers = [ ];
        }).overrideAttrs
          (old: {
            patches = old.patches ++ [
              ./mesa-venus-blob-alignment.patch
              ./mesa-wsi-wayland-native-usage.patch
              ./mesa-zink-linear-modifier-usage.patch
              ./mesa-zink-kopper-window-destroyed.patch
            ];
            # VA (video) needs a hardware or virgl driver this build leaves out. Meson keeps the
            # last value of an option. OpenCL and the CLC tools stay: nixpkgs' install scripts
            # expect their outputs, and they are only built, not installed into the profile.
            mesonFlags = old.mesonFlags ++ [ "-Dgallium-va=disabled" ];
          });

      # The desktop: Hyprland nested in tpd (aquamarine's Wayland backend). Patched to render at
      # tpd's preferred buffer scale; unpatched it renders at the logical size and tpd stretches it.
      packages.aarch64-linux.hyprland = pkgs.hyprland.override {
        aquamarine = pkgs.aquamarine.overrideAttrs (old: {
          patches = (old.patches or [ ]) ++ [ ./aquamarine-wayland-buffer-scale.patch ];
        });
      };

      packages.aarch64-linux.noctalia = noctalia.packages.aarch64-linux.default;
    };
}
