#!/bin/sh
# Connects the Linux VM to tpd running in a development guest (scripts/dev-guest.sh):
#
#   scripts/dev-linux.sh <clone>    boot the Linux VM on the host and wire it to the guest's tpd
#   scripts/dev-linux.sh stop       stop the VM and the relays
#
# On one Mac, tpd-linux's vsock sockets connect to waypipe and tpd directly. In development tpd
# runs inside a macOS guest, and macOS guests cannot run VMs themselves, so the Linux VM runs on
# the host and two relays carry its connections across the guest's NAT network:
#   VM vsock 6000 → host waypipe.sock → guest TCP 7000 → guest waypipe client → tpd
#   tpd's `tpd-linux exec` → host 192.168.64.1:7001 → host agent.sock → VM vsock 6001
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
tpdvm="$root/tpdvm/.build/release/tpdvm"
tpd_linux="$root/target/release/tpd-linux"
dir="$HOME/.tpd/linux"
pids="$dir/dev.pids"
gateway=192.168.64.1

stop() {
    # The test viewer's window (scripts/linux-window.sh), if one is up.
    launchctl bootout "gui/$(id -u)/dev.tpd.viewer" 2>/dev/null || true
    [ -f "$pids" ] || return 0
    while read -r pid; do kill "$pid" 2>/dev/null || true; done <"$pids"
    rm -f "$pids"
}

if [ "${1:-}" = stop ]; then
    stop
    exit 0
fi
clone=${1:?usage: dev-linux.sh <clone> | stop}
stop

guest_ip=$("$tpdvm" exec "$clone" -- ipconfig getifaddr en0)
agent="TPD_LINUX_AGENT=tcp:$gateway:7001 /usr/local/bin/tpd-linux exec"

# Host: the VM's waypipe connections go to the guest; tpd's launches come in on the gateway.
"$tpd_linux" relay "unix:$dir/waypipe.sock" "tcp:$guest_ip:7000" >"$dir/relay-waypipe.log" 2>&1 &
echo $! >>"$pids"
rm -f "$dir/console.log"
"$tpd_linux" run >"$dir/run.log" 2>&1 &
echo $! >>"$pids"
for _ in $(seq 1 100); do grep -q "tpd-linux: ready" "$dir/console.log" 2>/dev/null && break; sleep 0.2; done
"$tpd_linux" relay "tcp:$gateway:7001" "unix:$dir/agent.sock" >"$dir/relay-agent.log" 2>&1 &
echo $! >>"$pids"

# Guest: waypipe client on tpd's display, reachable on TCP 7000; the session's desktop runs in the VM.
"$tpdvm" exec "$clone" -- sh -c "
    export XDG_RUNTIME_DIR=/tmp/tpd-runtime-0 WAYLAND_DISPLAY=wayland-1
    pkill -x waypipe 2>/dev/null; pkill -f 'tpd-linux relay' 2>/dev/null
    rm -f /tmp/tpd-waypipe.sock
    /usr/local/bin/waypipe --compress none -s /tmp/tpd-waypipe.sock client >/tmp/waypipe-client.log 2>&1 </dev/null &
    /usr/local/bin/tpd-linux relay tcp:0.0.0.0:7000 unix:/tmp/tpd-waypipe.sock >/tmp/relay.log 2>&1 </dev/null &
    mkdir -p /etc/tpd
    cat >/etc/tpd/config.toml <<EOF
autostart = [\"$agent start-hyprland --no-nixgl\"]
EOF
    launchctl kill TERM system/dev.tpd.tpd; sleep 1; launchctl kickstart system/dev.tpd.tpd"
echo "Linux VM wired to $clone ($guest_ip); console: $dir/console.log"
