#!/bin/sh
# Sets how the Mac boots (run as root after install-tpd.sh; takes effect at the next boot):
#   sh takeover.sh on        tpd starts at boot and stays up; WindowServer and loginwindow never start
#   sh takeover.sh prepare   the macOS desktop as usual, ready for tpd-now (tpd until the next reboot)
#   sh takeover.sh off       the macOS desktop, nothing of tpd's machine policy left
#
# Machine policy (docs/plans/2026-12-04-tpd-design.md, "Session and boot"):
# - launchd disable state for WindowServer and loginwindow (`on`; persists on the data volume);
# - boot-arg amfi_get_out_of_my_way=1 (`on`, `prepare`): tpd-session publishes the console user
#   with configd's loginwindow entitlement, which AMFI otherwise refuses an ad-hoc signature
#   (needs SIP off).
set -eu

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
plist=/Library/LaunchDaemons/dev.tpd.tpd.plist
[ -f "$plist" ] || { echo "install tpd first (install-tpd.sh)" >&2; exit 1; }
amfi=amfi_get_out_of_my_way=1
args=$(nvram boot-args 2>/dev/null | cut -f2- || true)

set_key() { /usr/libexec/PlistBuddy -c "Delete :$1" "$plist" 2>/dev/null || true; [ -z "${2:-}" ] || /usr/libexec/PlistBuddy -c "Add :$1 bool $2" "$plist"; }
amfi_on() { case " $args " in *" $amfi "*) ;; *) nvram boot-args="${args:+$args }$amfi" ;; esac; }
desktop_boot() {
    set_key RunAtLoad
    set_key KeepAlive
    launchctl enable system/com.apple.WindowServer
    launchctl enable system/com.apple.loginwindow
}

case "${1:-}" in
on)
    set_key RunAtLoad true
    set_key KeepAlive true
    launchctl disable system/com.apple.WindowServer
    launchctl disable system/com.apple.loginwindow
    amfi_on
    echo "takeover on: reboot to start in tpd"
    ;;
prepare)
    desktop_boot
    amfi_on
    echo "takeover prepare: reboot to the macOS desktop; then tpd-now hands the Mac to tpd"
    ;;
off)
    desktop_boot
    rest=$(printf '%s\n' $args | grep -v -x "$amfi" | tr '\n' ' ' | sed 's/ $//')
    if [ -n "$rest" ]; then nvram boot-args="$rest"; else nvram -d boot-args; fi
    echo "takeover off: reboot to return to the macOS login window"
    ;;
*)
    echo "usage: takeover.sh on|prepare|off" >&2
    exit 2
    ;;
esac
