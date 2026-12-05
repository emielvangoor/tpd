#!/bin/sh
# The VM's workload, for as long as the VM runs. tpd-linux shares its guest/ directory from the
# Mac at /tpd (read-only) and starts this script from there, so the scripts under /tpd are the
# repo's at every boot: changing them needs no new image.
# - /home/tpd on its own disk (home.img), which a new image never touches;
# - the Nix daemon, which builds and installs apps for user tpd, whose Nix packages are kept in
#   the home disk's list and installed again on a new image (profile.sh);
# - the user session for `tpd`: a D-Bus session bus and, on tpd's display, the Wayland display
#   wayland-0, served by `waypipe server`, which forwards every client to tpd's waypipe client on
#   vsock port 6000;
# - udevd and seatd, for Hyprland on the virtio-gpu display (`tpd-linux run --display`): libinput
#   and aquamarine take device properties from udev, seatd hands out the DRM and input devices;
# - app launches on vsock port 6001: each connection carries one command line for launch.sh.
# `tpd-linux update` (TPD_LINUX_TASK=update) upgrades the GPU drivers and the desktop from the
# shared flake instead, then powers off.
set -eu
here=/tpd

hostname tpd-linux
mount -t tmpfs -o mode=755,nosuid,nodev tmpfs /run
install -d -o tpd -g tpd -m 700 /run/user/1000
mkdir -p /run/dbus
dbus-daemon --system --fork

# The home disk (/dev/vdb) is filled from the image's home on its first boot, once.
mkdir -p /mnt/home
mount -t ext4 /dev/vdb /mnt/home
if [ ! -e /mnt/home/.tpd-home ]; then
    cp -a /home/tpd/. /mnt/home/
    chown tpd:tpd /mnt/home
    chmod "$(stat -c %a /home/tpd)" /mnt/home
    touch /mnt/home/.tpd-home
fi
umount /mnt/home
mount -t ext4 /dev/vdb /home/tpd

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

if [ "${TPD_LINUX_TASK:-}" = update ]; then
    # The image's flake keeps its lock (the nixpkgs revision apps share); its patches and
    # derivations come from the repo.
    cp "$here/gpu/flake.nix" "$here"/gpu/*.patch /etc/tpd-linux/gpu/
    nix profile upgrade --profile /nix/var/nix/profiles/gpu --all
    nix profile upgrade --profile /nix/var/nix/profiles/default --all
    echo "tpd-linux: updated"
    # poweroff -f cuts power at once: the upgrade's writes must be on the disks first.
    sync
    poweroff -f
fi

su -s /bin/sh -c ". $here/session.sh; dbus-daemon --session --address=\$DBUS_SESSION_BUS_ADDRESS --fork --nopidfile" tpd
su -s /bin/sh -c ". $here/session.sh; exec sh $here/profile.sh" tpd </dev/null >/dev/console 2>&1 &
# The desktop's display (tpd-linux run): `virtio-gpu`, the VM's own display, where Hyprland takes
# the DRM backend; `waypipe`, tpd's, reached through the waypipe server below.
# Without a command `waypipe server` runs $SHELL; an idle child keeps the display socket, which
# accepts every client (no --oneshot), alive for the whole session.
if [ "$TPD_LINUX_DISPLAY" = waypipe ]; then
    su -s /bin/sh -c ". $here/session.sh; exec /nix/var/nix/profiles/default/bin/waypipe --vsock -s 2:6000 --compress none --display wayland-0 server -- tail -f /dev/null" tpd \
        </dev/null >/dev/console 2>&1 &
    waypipe=$!
    while [ ! -S /run/user/1000/wayland-0 ]; do
        kill -0 "$waypipe" 2>/dev/null || { echo "tpd-linux: waypipe server exited"; exit 1; }
        sleep 0.05
    done
fi

echo "tpd-linux: ready"
exec socat VSOCK-LISTEN:6001,reuseaddr,fork EXEC:"/bin/sh $here/launch.sh"
