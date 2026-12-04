#!/bin/sh
# Runs in the bootstrap VM (root: the Alpine minirootfs shared from the host). Unpacks Alpine into
# the empty ext4 disk as Linux root, so ownership and modes are right, then provisions it.
set -eu

mkdir -p /mnt/root
mount -t ext4 /dev/vda /mnt/root
tar xzpf /tpd/alpine-minirootfs.tar.gz -C /mnt/root
echo "nameserver 1.1.1.1" > /mnt/root/etc/resolv.conf

install -d /mnt/root/usr/local/libexec
install -m 755 /tpd/guest/provision.sh /mnt/root/usr/local/libexec/tpd-linux-provision
install -m 755 /tpd/guest/init.sh /mnt/root/usr/local/libexec/tpd-linux-init
install -m 755 /tpd/guest/launch.sh /mnt/root/usr/local/libexec/tpd-linux-launch
install -D -m 644 /tpd/guest/session.sh /mnt/root/etc/tpd-linux/session
install -D -m 644 /tpd/guest/gpu-flake.nix /mnt/root/etc/tpd-linux/gpu/flake.nix
install -D -m 644 /tpd/guest/mesa-venus-blob-alignment.patch /mnt/root/etc/tpd-linux/gpu/mesa-venus-blob-alignment.patch
install -D -m 644 /tpd/guest/waybar.jsonc /mnt/root/etc/xdg/waybar/config.jsonc
install -D -m 644 /tpd/guest/waybar.css /mnt/root/etc/xdg/waybar/style.css
# mako reads only per-user configuration; adduser copies /etc/skel into the new home.
install -D -m 644 /tpd/guest/mako.conf /mnt/root/etc/skel/.config/mako/config
# Without a settings daemon, GTK and fuzzel ask for the theme named "default" (cursors, icons).
install -d /mnt/root/usr/share/icons/default
printf '[Icon Theme]\nInherits=Adwaita\n' > /mnt/root/usr/share/icons/default/index.theme

mount -t proc proc /mnt/root/proc
mount -t sysfs sys /mnt/root/sys
mount -o bind /dev /mnt/root/dev
# Nix's build sandbox opens pseudoterminals.
mkdir -p /mnt/root/dev/pts
mount -t devpts devpts /mnt/root/dev/pts
chroot /mnt/root /usr/local/libexec/tpd-linux-provision
umount /mnt/root/dev/pts /mnt/root/dev /mnt/root/sys /mnt/root/proc
# Hands the blocks of deleted files (the store GC) back to the sparse image on the Mac.
fstrim /mnt/root
sync
umount /mnt/root
echo "tpd-linux: bootstrap complete"
