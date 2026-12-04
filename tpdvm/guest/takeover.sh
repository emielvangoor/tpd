#!/bin/sh
# Boots the Mac straight into tpd, or back into the macOS desktop (run as root after
# install-tpd.sh; takes effect at the next boot):
#   sh takeover.sh on    tpd starts at boot and stays up; WindowServer and loginwindow never start
#   sh takeover.sh off   the macOS login window returns (tpd-now still hands the Mac over until a reboot)
#
# Machine policy for `on` (docs/plans/2026-12-04-tpd-design.md, "Session and boot"): launchd
# disable state (persists on the data volume) for WindowServer, loginwindow and audiomxd. A tpd
# session has no console user (configd lets only Apple's entitled loginwindow write it), and
# audiomxd busy-loops without one (tpd-now.sh).
set -eu

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
plist=/Library/LaunchDaemons/dev.tpd.tpd.plist
[ -f "$plist" ] || { echo "install tpd first (install-tpd.sh)" >&2; exit 1; }
jobs="com.apple.WindowServer com.apple.loginwindow com.apple.audiomxd"

set_key() { /usr/libexec/PlistBuddy -c "Delete :$1" "$plist" 2>/dev/null || true; [ -z "${2:-}" ] || /usr/libexec/PlistBuddy -c "Add :$1 bool $2" "$plist"; }

case "${1:-}" in
on)
    set_key RunAtLoad true
    set_key KeepAlive true
    for job in $jobs; do launchctl disable "system/$job"; done
    echo "takeover on: reboot to start in tpd"
    ;;
off)
    set_key RunAtLoad
    set_key KeepAlive
    for job in $jobs; do launchctl enable "system/$job"; done
    echo "takeover off: reboot to return to the macOS login window"
    ;;
*)
    echo "usage: takeover.sh on|off" >&2
    exit 2
    ;;
esac
