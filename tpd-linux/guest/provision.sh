#!/bin/sh
# Runs once in the new root (chroot): installs the Linux programs tpd uses and the app user.
set -eu

apk update
apk add --no-progress \
    waypipe socat dbus tzdata \
    foot fuzzel waybar mako libnotify \
    firefox \
    mesa-dri-gallium font-dejavu font-noto-cjk adwaita-icon-theme
adduser -D -u 1000 -s /bin/sh tpd
echo "tpd-linux: provisioned $(apk info | wc -l) packages"
