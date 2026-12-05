#!/bin/sh
# The copy-free display path on this Mac, without tpd: the Linux VM draws its virtio-gpu display
# into the surfaces of a display server, the test viewer (`tpd-linux view`, a window), and
# Hyprland runs on its DRM backend. The frames reach the surfaces as Metal textures over the
# guest's memory (third_party/libkrun-scanout-blob-metal.patch); keyboard and pointer go back as
# virtio-input. Both are the display protocol of tpd-display over XPC, which needs a launchd Mach
# service: the viewer runs as a LaunchAgent that declares it.
# Stops the Linux VM a development guest uses (scripts/dev-linux.sh); closing the window stops
# the VM's display and so this one, and scripts/dev-linux.sh stop closes the window.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
tpd_linux="$root/target/release/tpd-linux"
dir="$HOME/.tpd/linux"
label=dev.tpd.viewer
service=dev.tpd.display.window
plist="$dir/viewer.plist"

"$root/scripts/dev-linux.sh" stop
mkdir -p "$dir"
rm -f "$dir/console.log"

cat >"$plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$label</string>
    <key>ProgramArguments</key>
    <array>
        <string>$tpd_linux</string>
        <string>view</string>
        <string>--service</string>
        <string>$service</string>
    </array>
    <key>MachServices</key>
    <dict>
        <key>$service</key>
        <true/>
    </dict>
    <key>RunAtLoad</key>
    <true/>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
    <key>StandardOutPath</key>
    <string>$dir/viewer.log</string>
    <key>StandardErrorPath</key>
    <string>$dir/viewer.log</string>
</dict>
</plist>
PLIST
# dev-linux.sh stop booted out the previous viewer, which bootstrap would otherwise fail on.
launchctl bootstrap "gui/$(id -u)" "$plist"

"$tpd_linux" run --display "$service" >"$dir/run.log" 2>&1 &
# dev-linux.sh stop stops it too.
echo $! >"$dir/dev.pids"
for _ in $(seq 1 100); do grep -q "tpd-linux: ready" "$dir/console.log" 2>/dev/null && break; sleep 0.2; done
grep -q "tpd-linux: ready" "$dir/console.log" || { cat "$dir/run.log" "$dir/viewer.log" >&2; exit 1; }
# With no Wayland display to nest in (TPD_LINUX_DISPLAY=virtio-gpu), Hyprland takes its DRM backend.
"$tpd_linux" exec "start-hyprland --no-nixgl"
echo "Hyprland on the VM's display (console: $dir/console.log)"
