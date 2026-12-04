#!/bin/sh
# tpd now: hands a running Mac to tpd until the next reboot (run as root after install-tpd.sh;
# installed as /usr/local/bin/tpd-now). The macOS desktop session ends hard: its apps are not
# asked to save. Nothing is written to disk or NVRAM: a non-sticky launchctl bootout lasts until
# the next boot (docs/probes/p3-no-windowserver.md), so a reboot brings back the macOS login
# window. `takeover.sh on` is the persistent mode instead.
set -eu

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
launchctl print system/dev.tpd.tpd >/dev/null 2>&1 || { echo "install tpd first (install-tpd.sh)" >&2; exit 1; }

# The desktop session's launchd domain first (its processes are WindowServer's clients), then
# loginwindow (it would start a new session), then WindowServer, which releases the display.
# audiomxd goes too: a tpd session has no console user (configd lets only Apple's entitled
# loginwindow write it), and audiomxd's Bluetooth audio routing retries its XPC to the console
# user's audioaccessoryd in a tight loop without one (~70% CPU, configd ~45%).
console=$(stat -f %u /dev/console)
if [ "$console" != 0 ] && launchctl print "gui/$console" >/dev/null 2>&1; then
    launchctl bootout "gui/$console" 2>/dev/null || true
fi
for job in com.apple.loginwindow com.apple.WindowServer com.apple.audiomxd; do
    launchctl bootout "system/$job" 2>/dev/null || true
done
for _ in $(seq 1 100); do
    pgrep -x WindowServer >/dev/null || break
    sleep 0.2
done
pgrep -x WindowServer >/dev/null && { echo "WindowServer did not exit" >&2; exit 1; }

launchctl kickstart system/dev.tpd.tpd
echo "tpd now: tpd has the display until the next reboot"
