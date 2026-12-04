#!/bin/sh
# Boots the Mac straight into tpd, or back into the macOS desktop (run as root after
# install-tpd.sh; takes effect at the next boot):
#   sh takeover.sh on    tpd starts at boot and stays up; WindowServer and loginwindow never start
#   sh takeover.sh off   the macOS login window returns
#
# Machine policy for `on` (docs/plans/2026-12-04-tpd-design.md, "Session and boot"):
# - launchd disable state for WindowServer and loginwindow (persists on the data volume);
# - boot-arg amfi_get_out_of_my_way=1: tpd-session publishes the console user with configd's
#   loginwindow entitlement, which AMFI otherwise refuses an ad-hoc signature (needs SIP off).
set -eu

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
plist=/Library/LaunchDaemons/dev.tpd.tpd.plist
[ -f "$plist" ] || { echo "install tpd first (install-tpd.sh)" >&2; exit 1; }
amfi=amfi_get_out_of_my_way=1
args=$(nvram boot-args 2>/dev/null | cut -f2- || true)

set_key() { /usr/libexec/PlistBuddy -c "Delete :$1" "$plist" 2>/dev/null || true; [ -z "${2:-}" ] || /usr/libexec/PlistBuddy -c "Add :$1 bool $2" "$plist"; }

case "${1:-}" in
on)
    set_key RunAtLoad true
    set_key KeepAlive true
    launchctl disable system/com.apple.WindowServer
    launchctl disable system/com.apple.loginwindow
    case " $args " in *" $amfi "*) ;; *) nvram boot-args="${args:+$args }$amfi" ;; esac
    echo "takeover on: reboot to start in tpd"
    ;;
off)
    set_key RunAtLoad
    set_key KeepAlive
    launchctl enable system/com.apple.WindowServer
    launchctl enable system/com.apple.loginwindow
    rest=$(printf '%s\n' $args | grep -v -x "$amfi" | tr '\n' ' ' | sed 's/ $//')
    if [ -n "$rest" ]; then nvram boot-args="$rest"; else nvram -d boot-args; fi
    echo "takeover off: reboot to return to the macOS login window"
    ;;
*)
    echo "usage: takeover.sh on|off" >&2
    exit 2
    ;;
esac
