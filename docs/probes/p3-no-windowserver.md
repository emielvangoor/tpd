# P3: booting without WindowServer (2026-12-04)

**Result (guest): safe.** In a macOS 27.2.1 guest, WindowServer and loginwindow can be kept from
starting with a sticky `launchctl disable`. The guest ran 10 minutes without a panic, and
re-enabling them brings the normal login screen back after a reboot. The userspace watchdog never
fired. One new problem: without WindowServer, several daemons spin on the services it hosts.

Real hardware still has to repeat the disable/enable cycle (M6): Wawona's watchdog and restore
panics happened there.

## How WindowServer starts

`/System/Library/LaunchDaemons/com.apple.WindowServer.plist` has no `RunAtLoad`/`KeepAlive`.
launchd starts WindowServer on demand when a client looks up one of its Mach services:

`com.apple.windowserver`, `com.apple.windowserver.active`, `com.apple.windowserver.watchdog`,
`com.apple.CARenderServer`, `com.apple.CoreDisplay.master`, `com.apple.CoreDisplay.Notification`,
`com.apple.VirtualDisplay`, `com.apple.SpatialConnect.host`,
**`com.apple.iohideventsystem`**, `com.apple.backboard.hid-services.xpc`.

loginwindow's lookups start it during boot.

## Runs

All runs were in throwaway clones (`tpdvm run golden --clone`), watched from the host through
`tpdvm exec` every 30–60 s (boot time, WindowServer, loginwindow, uptime).

| Run | Setup | Result |
|---|---|---|
| Runtime `bootout` (P1/P2) | `launchctl bootout system/com.apple.WindowServer` in a running guest | WindowServer exits ~6 s later; loginwindow relaunches every ~10 s and fails its lookups; no panic in ~5 min |
| S2: non-sticky boot job | RunAtLoad LaunchDaemon running `bootout` of WindowServer and loginwindow | Job ran 5 s after kernel start; WindowServer (pid 164) and loginwindow (168) had already started, and `bootout` removed both. 11 min stable, no reboot, no panic. Display stays black; `probe-metal` draws normally. ![](p3-no-windowserver.png) |
| S3: sticky disable | `launchctl disable system/com.apple.WindowServer` + `com.apple.loginwindow`, reboot | WindowServer and loginwindow never started (0 log lines this boot). 10 min stable, no reboot, no panic. |
| S3: restore | `launchctl enable` both, reboot | WindowServer (pid 168) and loginwindow (169) back after 27 s; login screen shown; no panic reports. ![](p3-aqua-restored.png) |

Diagnostic reports after S3:
- `logind` crashed once during the disabled boot (EXC_BREAKPOINT, ASI "API Misuse") and did not
  crash again. It presumably expects loginwindow's session (not investigated further).
- The reboot back into Aqua logged a `shutdownStall`, as every reboot in these clones does.
- No `.panic` files.

## WindowServer-hosted services are missing

Without WindowServer (sticky-disabled boot, 5 minutes up):

| Process | CPU |
|---|---|
| `AppleVirtualPlatformHIDBridge` | ~190% |
| `launchd` | ~87% |
| `audiomxd` | ~74% |
| `configd` | ~49% |

launchd's failed lookups over 20 s were dominated by `AppleVirtualPlatformHIDBridge` →
`com.apple.iohideventsystem`. The VM's host-input bridge keeps retrying the HID event system,
which WindowServer hosts. tpd, or a helper it starts, has to provide that service (or the guest has
to stop the bridge). That is part of M2/P4 (input), and it also matters on real hardware, where
other daemons are clients of the same service.

## Choice for M5

| Option | WindowServer ever runs | Recovery if tpd fails |
|---|---|---|
| Sticky `launchctl disable` | never | `launchctl enable` over SSH or `tpdvm exec`, or from Recovery |
| Non-sticky boot-time `bootout` | for ~5 s at boot | remove tpd's job; a normal reboot then gives Aqua |

The sticky disable is the only option where WindowServer never touches the panel, and it reverts
cleanly in the guest.
