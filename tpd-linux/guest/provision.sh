#!/bin/sh
# Runs once in the new root (chroot): installs Nix, the GPU drivers, the desktop (Hyprland) and
# the app user.
set -eu

apk update
apk add --no-progress \
    socat dbus tzdata jq eudev seatd \
    firefox \
    mesa-dri-gallium font-dejavu font-noto-cjk adwaita-icon-theme \
    nix
adduser -D -u 1000 -s /bin/sh tpd

# Nix, multi-user: Alpine's package sets up the daemon's build users and admits group nix; user
# tpd installs apps without root (`nix profile add nixpkgs#ghostty`). Group render opens the
# GPU's render node; group seat may ask seatd for the display and input devices (Hyprland on the
# virtio-gpu display).
addgroup tpd nix
addgroup tpd render
addgroup tpd seat
echo "experimental-features = nix-command flakes" >>/etc/nix/nix.conf

# The GPU drivers (/etc/tpd-linux/gpu: Mesa's Venus and Zink, patched), as a system profile that
# init links to /run/opengl-driver. The registry pins nixpkgs to the drivers' revision, so apps
# installed from it share their glibc. In this chroot the build sandbox cannot pivot_root, so the
# builds here (Mesa, Hyprland) run unsandboxed (same derivations and store paths); the daemon
# sandboxes later builds.
nix flake lock path:/etc/tpd-linux/gpu
nix profile add --option sandbox false --profile /nix/var/nix/profiles/gpu path:/etc/tpd-linux/gpu
jq '{version: 2, flakes: [{from: {type: "indirect", id: "nixpkgs"}, to: .nodes.nixpkgs.locked}]}' \
    /etc/tpd-linux/gpu/flake.lock >/etc/nix/registry.json
# The legacy CLI (nix-shell -p, <nixpkgs>) resolves through the same pin.
echo "nix-path = nixpkgs=flake:nixpkgs" >>/etc/nix/nix.conf
# The desktop, from the same nixpkgs (one glibc, so all of it loads the Nix-built Venus driver):
# Hyprland (patched, /etc/tpd-linux/gpu#hyprland), its terminal and launcher, and waypipe, which
# reads Hyprland's GPU buffers (DMABUFs) through Vulkan.
nix profile add --option sandbox false --profile /nix/var/nix/profiles/default \
    path:/etc/tpd-linux/gpu#hyprland nixpkgs#ghostty nixpkgs#fuzzel nixpkgs#waypipe
# The builds' toolchains (LLVM, clang, rustc, …: several GB) are not part of the closures.
nix store gc
echo "tpd-linux: provisioned $(apk info | wc -l) packages, $(nix --version), nixpkgs $(jq -r .nodes.nixpkgs.locked.rev /etc/tpd-linux/gpu/flake.lock)"
