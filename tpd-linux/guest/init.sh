#!/bin/sh
# The VM's workload, for as long as the VM runs:
# - the Nix daemon, which builds and installs apps for user tpd;
# - the user session for `tpd`: a D-Bus session bus and the Wayland display wayland-0, served by
#   `waypipe server`, which forwards every client to tpd's waypipe client on vsock port 6000;
# - udevd and seatd, for Hyprland on the virtio-gpu display (`tpd-linux run --window`): libinput
#   and aquamarine take device properties from udev, seatd hands out the DRM and input devices;
# - app launches on vsock port 6001: each connection carries one command line for
#   tpd-linux-launch.
set -eu

hostname tpd-linux
mount -t tmpfs -o mode=755,nosuid,nodev tmpfs /run
install -d -o tpd -g tpd -m 700 /run/user/1000
mkdir -p /run/dbus
dbus-daemon --system --fork
# The GPU (virtio-gpu, Venus) for the render group, as udev rules would on a full distribution;
# Nix-built apps find its drivers in /run/opengl-driver, as on NixOS.
chgrp render /dev/dri/renderD128
chmod 660 /dev/dri/renderD128
ln -s /nix/var/nix/profiles/gpu /run/opengl-driver
udevd --daemon
udevadm trigger --action=add
udevadm settle
seatd -g seat </dev/null >/dev/console 2>&1 &

nix-daemon </dev/null >/dev/console 2>&1 &
while [ ! -S /nix/var/nix/daemon-socket/socket ]; do sleep 0.05; done

su -s /bin/sh -c ". /etc/tpd-linux/session; dbus-daemon --session --address=\$DBUS_SESSION_BUS_ADDRESS --fork --nopidfile" tpd
# The desktop's display (tpd-linux run): `window`, the VM's own virtio-gpu display, where
# Hyprland takes the DRM backend; `waypipe`, tpd's, reached through the waypipe server below.
# Without a command `waypipe server` runs $SHELL; an idle child keeps the display socket, which
# accepts every client (no --oneshot), alive for the whole session.
if [ "$TPD_LINUX_DISPLAY" = waypipe ]; then
    su -s /bin/sh -c ". /etc/tpd-linux/session; exec /nix/var/nix/profiles/default/bin/waypipe --vsock -s 2:6000 --compress none --display wayland-0 server -- tail -f /dev/null" tpd \
        </dev/null >/dev/console 2>&1 &
    waypipe=$!
    while [ ! -S /run/user/1000/wayland-0 ]; do
        kill -0 "$waypipe" 2>/dev/null || { echo "tpd-linux: waypipe server exited"; exit 1; }
        sleep 0.05
    done
fi

echo "tpd-linux: ready"
exec socat VSOCK-LISTEN:6001,reuseaddr,fork EXEC:/usr/local/libexec/tpd-linux-launch
