#!/bin/sh
# Installs tpd into the guest from the shared folder:
#   tpdvm exec <vm> -- sh "/Volumes/My Shared Files/install-tpd.sh"
# Binaries go to /usr/local/bin (with tpd-now, the one-shot takeover), the bundled xkeyboard-config
# database to /usr/local/share/tpd/xkb, and the launchd job dev.tpd.tpd (start: launchctl kickstart
# system/dev.tpd.tpd, log: /var/log/tpd.log).
#
# tpd reads keyboards and pointers with IOHIDManager, which TCC gates behind Input Monitoring
# (kTCCServiceListenEvent) even for root. TCC attributes the request to the responsible process,
# so tpd must run as its own launchd job, and a daemon never gets a prompt: the grant is written
# into the system TCC database directly (requires SIP disabled).
set -eu

[ "$(id -u)" = 0 ] || { echo "run as root" >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd)

install -d -m 755 /usr/local/bin /usr/local/share/tpd
install -m 755 "$here/tpd" "$here/tpd-session" "$here/tpd-greeter" "$here/tpd-demo-client" "$here/tpd-linux" \
    "$here/waypipe" /usr/local/bin/
install -m 755 "$here/tpd-now.sh" /usr/local/bin/tpd-now
rm -rf /usr/local/share/tpd/xkb
cp -R "$here/xkb" /usr/local/share/tpd/xkb
install -m 644 "$here/tpd.pam" /etc/pam.d/tpd

db="/Library/Application Support/com.apple.TCC/TCC.db"
sqlite3 "$db" "delete from access where service = 'kTCCServiceListenEvent' and client = '/usr/local/bin/tpd';
    insert into access (service, client, client_type, auth_value, auth_reason, auth_version, flags)
    values ('kTCCServiceListenEvent', '/usr/local/bin/tpd', 1, 2, 4, 1, 0);"
killall tccd 2>/dev/null || true # reload the database; launchd restarts tccd on demand
echo "TCC: Input Monitoring granted to /usr/local/bin/tpd"

install -m 644 "$here/dev.tpd.tpd.plist" /Library/LaunchDaemons/dev.tpd.tpd.plist
if launchctl print system/dev.tpd.tpd >/dev/null 2>&1; then
    launchctl bootout system/dev.tpd.tpd
fi
launchctl bootstrap system /Library/LaunchDaemons/dev.tpd.tpd.plist
echo "tpd installed: binaries in /usr/local/bin, xkb data in /usr/local/share/tpd/xkb, launchd job dev.tpd.tpd"
