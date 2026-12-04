#!/bin/sh
# Starts a throwaway guest running tpd instead of the macOS desktop, for development:
# builds and stages everything, boots a windowed clone of `golden`, installs tpd, boots out
# WindowServer and loginwindow and starts the dev.tpd.tpd job.
#
#   scripts/dev-guest.sh            # prints the clone name
#
# The clone's name and the pid of its `tpdvm run` go to ~/.tpd/guest and ~/.tpd/guest.pid (the
# Makefile's targets act on that guest); `kill -INT` the pid to stop it.
# Then: tpdvm exec <clone> -- ... / tpdvm input <clone> ... / tail /var/log/tpd.log in the guest.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
tpdvm="$root/tpdvm/.build/release/tpdvm"
make -C "$root/tpdvm" stage >/dev/null

log=$(mktemp -t tpd-dev-guest)
nohup "$tpdvm" run golden --clone >"$log" 2>&1 &
echo $! >"$HOME/.tpd/guest.pid"
for _ in $(seq 1 20); do
    clone=$(grep -o "golden-[0-9a-f]*" "$log" | head -1 || true)
    [ -n "$clone" ] && break
    sleep 0.5
done
[ -n "$clone" ] || { cat "$log" >&2; exit 1; }
echo "$clone" >"$HOME/.tpd/guest"

for _ in $(seq 1 100); do
    "$tpdvm" exec "$clone" -- true 2>/dev/null && break
    sleep 3
done

"$tpdvm" exec "$clone" -- sh -c '
    sh "/Volumes/My Shared Files/install-tpd.sh" >/dev/null
    launchctl bootout system/com.apple.WindowServer 2>/dev/null
    launchctl bootout system/com.apple.loginwindow 2>/dev/null
    for _ in $(seq 1 30); do pgrep -x WindowServer >/dev/null || break; sleep 1; done
    launchctl kickstart system/dev.tpd.tpd
    for _ in $(seq 1 30); do grep -q "HID input opened" /var/log/tpd.log 2>/dev/null && break; sleep 0.5; done
    grep -q "HID input opened" /var/log/tpd.log || { cat /var/log/tpd.log >&2; exit 1; }'
echo "$clone"
