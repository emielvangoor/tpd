#!/bin/sh
# Stage 4: installs tpd on this Mac, so that `sudo tpd-now` hands it to tpd until the next reboot.
# tpd's binaries and launchd job (install-tpd.sh, which also grants tpd Input Monitoring), and
# /etc/tpd/config.toml: the Linux VM in ~/.tpd/linux, run as you, shown on the panel, with
# Hyprland started at login. Needs SIP disabled (the TCC grant, IOMobileFramebuffer). Nothing runs
# until tpd-now; a reboot brings macOS back.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
csrutil status | grep -q disabled || {
    echo "SIP is enabled: disable it in Recovery (csrutil disable), then run this again" >&2
    exit 1
}
[ -f "$HOME/.tpd/linux/root.img" ] || { echo "no Linux VM image: make linux-image" >&2; exit 1; }

make -C "$root" build
# The image may be used by one VM at a time: the one tpd starts.
"$root/scripts/dev-linux.sh" stop
sudo sh "$HOME/.tpd/share/install-tpd.sh"
sudo mkdir -p /etc/tpd
sudo tee /etc/tpd/config.toml >/dev/null <<EOF
autostart = ["/usr/local/bin/tpd-linux exec start-hyprland --no-nixgl"]

[linux]
user = "$(id -un)"
dir = "$HOME/.tpd/linux"
EOF
echo "tpd installed: 'sudo tpd-now' hands this Mac to tpd until the next reboot (log: /var/log/tpd.log)"
