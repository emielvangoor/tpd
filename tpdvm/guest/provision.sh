#!/bin/sh
# Golden-image provisioning, run from the host after tpd-guestd is installed:
#   tpdvm exec golden -- sh "/Volumes/My Shared Files/provision.sh"
# Requires SIP disabled (done from Recovery, see docs/m0-golden.md).
set -eu

if ! csrutil status | grep -q "disabled"; then
    echo "SIP is still enabled: run 'csrutil disable' in Recovery first" >&2
    exit 1
fi

# SSH, for when guestd itself is the thing being debugged.
launchctl enable system/com.openssh.sshd
if ! launchctl print system/com.openssh.sshd >/dev/null 2>&1; then
    launchctl bootstrap system /System/Library/LaunchDaemons/ssh.plist
fi

# Verbose boot, so kernel and launchd output reaches the console during takeover experiments.
nvram boot-args="-v"

echo "provisioned: $(sw_vers -productVersion) ($(sw_vers -buildVersion)), SIP disabled, sshd on, boot-args=-v"
