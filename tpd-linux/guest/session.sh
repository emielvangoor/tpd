# The environment of user tpd's session (sourced by init and launch; installed as
# /etc/tpd-linux/session): Wayland, D-Bus, and the Nix profiles apps are installed into.
export HOME=/home/tpd XDG_RUNTIME_DIR=/run/user/1000 WAYLAND_DISPLAY=wayland-0 \
    DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus NIX_REMOTE=daemon
export PATH="$HOME/.nix-profile/bin:/nix/var/nix/profiles/default/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export XDG_DATA_DIRS="$HOME/.nix-profile/share:/nix/var/nix/profiles/default/share:/usr/local/share:/usr/share"
# Apps render on the Mac GPU (Venus; OpenGL through Zink) and present into shared memory: tpd
# takes no dma-bufs, so Vulkan's Wayland presentation copies each frame into a wl_shm buffer.
export MESA_VK_WSI_DEBUG=sw
