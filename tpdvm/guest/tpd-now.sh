#!/bin/sh
# tpd now: hands a running Mac to tpd until the next reboot (run as root after install-tpd.sh;
# installed as /usr/local/bin/tpd-now). The macOS desktop session ends hard: its apps are not
# asked to save. Nothing is written to disk or NVRAM: a non-sticky launchctl bootout of
# WindowServer and loginwindow lasts until the next boot (docs/probes/p3-no-windowserver.md), so
# a reboot brings back the macOS login window. `takeover.sh on` is the persistent mode instead.
set -eu

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
launchctl print system/dev.tpd.tpd >/dev/null 2>&1 || { echo "install tpd first (install-tpd.sh)" >&2; exit 1; }
# tpd-session publishes the console user with configd's loginwindow entitlement, which AMFI
# refuses an ad-hoc signature without this boot-arg; it takes effect at boot only.
amfi=amfi_get_out_of_my_way=1
case " $(sysctl -n kern.bootargs) " in
*" $amfi "*) ;;
*)
    echo "tpd needs boot-arg $amfi active (nvram boot-args, then reboot once)" >&2
    exit 1
    ;;
esac

# The desktop session's launchd domain first (its processes are WindowServer's clients), then
# loginwindow (it would start a new session), then WindowServer, which releases the display.
console=$(stat -f %u /dev/console)
if [ "$console" != 0 ] && launchctl print "gui/$console" >/dev/null 2>&1; then
    launchctl bootout "gui/$console" 2>/dev/null || true
fi
launchctl bootout system/com.apple.loginwindow 2>/dev/null || true
launchctl bootout system/com.apple.WindowServer 2>/dev/null || true
for _ in $(seq 1 100); do
    pgrep -x WindowServer >/dev/null || break
    sleep 0.2
done
pgrep -x WindowServer >/dev/null && { echo "WindowServer did not exit" >&2; exit 1; }

launchctl kickstart system/dev.tpd.tpd
echo "tpd now: tpd has the display until the next reboot"
