#!/bin/sh
# One app launch: reads a shell command line from the agent connection and runs it as user tpd in
# the session init.sh set up, so its windows reach tpd through waypipe like native ones.
set -eu

read -r command
[ -n "$command" ] || { echo "error empty command"; exit 0; }

export TPD_COMMAND="$command"
setsid su -m -s /bin/sh -c '. /etc/tpd-linux/session; cd "$HOME" && exec /bin/sh -c "$TPD_COMMAND"' tpd \
    </dev/null >>/dev/console 2>&1 &
echo "ok $!"
# Close only after the host has read the reply: a vsock closed right after writing can lose it.
read -r _ || true
