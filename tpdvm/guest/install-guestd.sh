#!/bin/sh
# Run once inside the guest: sudo "/Volumes/My Shared Files/install-guestd.sh"
# Installs tpd-guestd as a root LaunchDaemon listening on vsock port 1024.
set -eu

[ "$(id -u)" = 0 ] || { echo "run with sudo" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)

install -d -m 755 /usr/local/libexec
install -m 755 "$here/tpd-guestd" /usr/local/libexec/tpd-guestd
install -m 644 "$here/dev.tpd.guestd.plist" /Library/LaunchDaemons/dev.tpd.guestd.plist

# When guestd is already loaded this script may be running under it (`tpdvm exec`), so the
# restart must be the last thing it does: launchd kills the job's process group.
if launchctl print system/dev.tpd.guestd >/dev/null 2>&1; then
    echo "tpd-guestd updated; restarting"
    launchctl kickstart -k system/dev.tpd.guestd
else
    launchctl bootstrap system /Library/LaunchDaemons/dev.tpd.guestd.plist
    echo "tpd-guestd installed; log: /var/log/tpd-guestd.log"
fi
