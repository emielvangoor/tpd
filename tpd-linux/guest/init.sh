#!/bin/sh
# The VM's workload, for as long as the VM runs:
# - the user session for `tpd`: a D-Bus session bus and the Wayland display wayland-0, served by
#   `waypipe server`, which forwards every client to tpd's waypipe client on vsock port 6000;
# - app launches on vsock port 6001: each connection carries one command line for
#   tpd-linux-launch.
set -eu

hostname tpd-linux
mount -t tmpfs -o mode=755,nosuid,nodev tmpfs /run
install -d -o tpd -g tpd -m 700 /run/user/1000
mkdir -p /run/dbus
dbus-daemon --system --fork

session="HOME=/home/tpd XDG_RUNTIME_DIR=/run/user/1000"
su -s /bin/sh -c "$session dbus-daemon --session --address=unix:path=/run/user/1000/bus --fork --nopidfile" tpd
# Without a command `waypipe server` runs $SHELL; an idle child keeps the display socket, which
# accepts every client (no --oneshot), alive for the whole session.
su -s /bin/sh -c "$session exec waypipe --vsock -s 2:6000 --compress none --display wayland-0 server -- tail -f /dev/null" tpd \
    </dev/null >/dev/console 2>&1 &
waypipe=$!
while [ ! -S /run/user/1000/wayland-0 ]; do
    kill -0 "$waypipe" 2>/dev/null || { echo "tpd-linux: waypipe server exited"; exit 1; }
    sleep 0.05
done

echo "tpd-linux: ready"
exec socat VSOCK-LISTEN:6001,reuseaddr,fork EXEC:/usr/local/libexec/tpd-linux-launch
