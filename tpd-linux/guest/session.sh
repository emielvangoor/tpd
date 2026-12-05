# The environment of user tpd's session (sourced by init and launch; installed as
# /etc/tpd-linux/session): Wayland, D-Bus, and the Nix profiles apps are installed into.
export HOME=/home/tpd XDG_RUNTIME_DIR=/run/user/1000 \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus NIX_REMOTE=daemon
# On tpd's display (TPD_LINUX_DISPLAY=waypipe, init.sh) clients, Hyprland among them, connect to
# the waypipe server. On the VM's own display Hyprland is the only display server.
[ "$TPD_LINUX_DISPLAY" != waypipe ] || export WAYLAND_DISPLAY=wayland-0
export PATH="$HOME/.nix-profile/bin:/nix/var/nix/profiles/default/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export XDG_DATA_DIRS="$HOME/.nix-profile/share:/nix/var/nix/profiles/default/share:/usr/local/share:/usr/share"
# Apps render on the Mac GPU (Venus; OpenGL through Zink). Mesa's loader picks a render node's
# driver by kernel driver, virtio_gpu's being virgl, which the host does not run: Zink takes it
# (GBM for Hyprland, EGL and Vulkan windows presented to Hyprland as dma-bufs).
export MESA_LOADER_DRIVER_OVERRIDE=zink
