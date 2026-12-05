#!/bin/sh
# Removes everything install-tpd.sh (and host-install.sh, takeover.sh) put on a Mac:
#   sudo sh tpdvm/guest/uninstall-tpd.sh
# the launchd job dev.tpd.tpd, the binaries in /usr/local/bin, /usr/local/share/tpd,
# /etc/pam.d/tpd, /etc/tpd, the Input Monitoring grant in the system TCC database (SIP must still
# be off to remove it) and tpd's log; WindowServer, loginwindow and audiomxd are enabled again in
# case takeover.sh on disabled them. SIP itself and the Linux VM image (~/.tpd/linux) stay.
set -eu

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
# Taking tpd away while it has the display would leave the screen black until a reboot.
pgrep -x WindowServer >/dev/null || { echo "run this from the macOS desktop (reboot first)" >&2; exit 1; }

if launchctl print system/dev.tpd.tpd >/dev/null 2>&1; then
    launchctl bootout system/dev.tpd.tpd
fi
rm -f /Library/LaunchDaemons/dev.tpd.tpd.plist
for job in com.apple.WindowServer com.apple.loginwindow com.apple.audiomxd; do
    launchctl enable "system/$job"
done

rm -f /usr/local/bin/tpd /usr/local/bin/tpd-session /usr/local/bin/tpd-greeter /usr/local/bin/tpd-demo-client \
    /usr/local/bin/tpd-linux /usr/local/bin/waypipe /usr/local/bin/tpd-now
rm -rf /usr/local/share/tpd /etc/tpd
rm -f /etc/pam.d/tpd /var/log/tpd.log

db="/Library/Application Support/com.apple.TCC/TCC.db"
sqlite3 "$db" "delete from access where service = 'kTCCServiceListenEvent' and client = '/usr/local/bin/tpd';"
killall tccd 2>/dev/null || true # reload the database; launchd restarts tccd on demand

echo "tpd uninstalled. SIP is unchanged: in Recovery, csrutil enable (and Full Security in Startup Security Utility) turns it back on."
