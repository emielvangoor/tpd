#!/bin/sh
# Starts a throwaway guest that boots straight into tpd, for development: builds and stages
# everything, boots a windowed clone of `golden`, installs tpd with the full machine policy
# (takeover.sh on) and reboots it into tpd's login screen.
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

# The full machine policy (takeover.sh on: WindowServer and loginwindow off, tpd at boot, the AMFI
# boot-arg tpd-session's console-user entitlement needs), then a reboot into tpd's login screen.
"$tpdvm" exec "$clone" -- sh -c '
    sh "/Volumes/My Shared Files/install-tpd.sh" >/dev/null
    sh "/Volumes/My Shared Files/takeover.sh" on >/dev/null
    : > /var/log/tpd.log
    (sleep 1; reboot) >/dev/null 2>&1 &'
sleep 30
for _ in $(seq 1 60); do
    "$tpdvm" exec "$clone" -- grep -q "greeter started" /var/log/tpd.log 2>/dev/null && break
    sleep 3
done
"$tpdvm" exec "$clone" -- grep -q "greeter started" /var/log/tpd.log || {
    "$tpdvm" exec "$clone" -- cat /var/log/tpd.log >&2
    exit 1
}
echo "$clone"
