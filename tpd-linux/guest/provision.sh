#!/bin/sh
# Runs once in the new root (chroot): installs the Linux programs tpd uses, Nix for apps, the GPU
# drivers, and the app user.
set -eu

apk update
apk add --no-progress \
    socat dbus tzdata jq \
    foot fuzzel waybar mako libnotify \
    firefox \
    mesa-dri-gallium font-dejavu font-noto-cjk adwaita-icon-theme \
    nix
adduser -D -u 1000 -s /bin/sh tpd

# Nix, multi-user: Alpine's package sets up the daemon's build users and admits group nix; user
# tpd installs apps without root (`nix profile add nixpkgs#ghostty`). Group render opens the
# GPU's render node.
addgroup tpd nix
addgroup tpd render
echo "experimental-features = nix-command flakes" >>/etc/nix/nix.conf

# The GPU drivers (/etc/tpd-linux/gpu: Mesa's Venus and Zink, patched), as a system profile that
# init links to /run/opengl-driver. The registry pins nixpkgs to the drivers' revision, so apps
# installed from it share their glibc. In this chroot the build sandbox cannot pivot_root, so this
# one build runs unsandboxed (same derivation and store path); the daemon sandboxes later builds.
nix flake lock path:/etc/tpd-linux/gpu
nix profile add --option sandbox false --profile /nix/var/nix/profiles/gpu path:/etc/tpd-linux/gpu
jq '{version: 2, flakes: [{from: {type: "indirect", id: "nixpkgs"}, to: .nodes.nixpkgs.locked}]}' \
    /etc/tpd-linux/gpu/flake.lock >/etc/nix/registry.json
# waypipe from the same nixpkgs: it reads GPU buffers (DMABUFs) through Vulkan, and only a glibc
# program can load the Nix-built Venus driver.
nix profile add --profile /nix/var/nix/profiles/default nixpkgs#waypipe
# The Mesa build's toolchain (LLVM, clang, rustc: ~5.7 GB) is not part of the drivers' closure.
nix store gc
echo "tpd-linux: provisioned $(apk info | wc -l) packages, $(nix --version), nixpkgs $(jq -r .nodes.nixpkgs.locked.rev /etc/tpd-linux/gpu/flake.lock)"
