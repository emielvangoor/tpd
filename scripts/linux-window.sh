#!/bin/sh
# The copy-free display path on this Mac, without tpd: the Linux VM shows its virtio-gpu display
# in a window of its own (`tpd-linux run --window`) and Hyprland runs on its DRM backend. Its
# frames reach the window as Metal textures over the guest's memory
# (third_party/libkrun-scanout-blob-metal.patch); keyboard and pointer go back as virtio-input.
# Stops the Linux VM a development guest uses (scripts/dev-linux.sh); closing the window stops
# this one.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
tpd_linux="$root/target/release/tpd-linux"
dir="$HOME/.tpd/linux"

"$root/scripts/dev-linux.sh" stop
rm -f "$dir/console.log"
"$tpd_linux" run --window >"$dir/run.log" 2>&1 &
# dev-linux.sh stop stops it too.
echo $! >"$dir/dev.pids"
for _ in $(seq 1 100); do grep -q "tpd-linux: ready" "$dir/console.log" 2>/dev/null && break; sleep 0.2; done
grep -q "tpd-linux: ready" "$dir/console.log" || { cat "$dir/run.log" >&2; exit 1; }
# With no Wayland display to nest in (TPD_LINUX_DISPLAY=virtio-gpu), Hyprland takes its DRM backend.
"$tpd_linux" exec "start-hyprland --no-nixgl"
echo "Hyprland on the VM's display (console: $dir/console.log)"
