# P7: tpd without `amfi_get_out_of_my_way` (2026-12-05)

**Result (guest): AMFI stays enforcing.** tpd-session no longer publishes a console user, so it
carries no restricted entitlement. The one busy-loop that returned is inside audiomxd, and the
takeover stops audiomxd. Login, session and logout idle at 0.0–0.2% CPU, and macOS audio plays.

## Why the console user cannot stay

P5 found that configd refuses root a write to `State:/Users/ConsoleUser`. Apple's configd source
shows why: `install_console_user_write_restriction()` (`configd.tproj/_SCD.c`, rdar://64659598)
write-protects that key, and `checkWriteAccess()` checks the key-specific entitlement
`com.apple.SystemConfiguration.SCDynamicStore-write-access` *before* the root check. Only
loginwindow, logind and sessionlogoutd carry it. logind's SPI needs `com.apple.private.logind.spi`.
AMFI allows either one on an ad-hoc signature only with the boot-arg. So there is no route to the
console user, and tpd has no console user at all.

## What loops without it

Measured in a guest with boot-args `-v` and tpd-session built without the console user and
without its entitlement:

| Process | CPU | Cause |
|---|---|---|
| `audiomxd` | ~71% | Bluetooth audio routing (`BTAudioRoutingRequest`): `TargetUserSession NULL` → "No user logged in" → it reports `audioaccessoryd died` → `MXSessionManager` resyncs → `UpdateAudioState` again, in a tight loop |
| `configd` | ~43% | audiomxd asking for the console user on every turn |

The log line `### TargetUserSession, but no console user?` comes from CoreUtils' XPC helper,
which is linked into eight images of the shared cache. There is no setting around it. macOS
itself never runs without a console user while loginwindow runs, so nothing in audiomxd handles
that case.

## Fix

audiomxd (`com.apple.audiomxd`) stops with WindowServer and loginwindow: `launchctl disable` in
`takeover.sh on`, `launchctl bootout` in `tpd-now`. launchd does not restart it on demand.

| Check (guest `golden-3475`, AMFI enforcing, virtio sound device) | Result |
|---|---|
| Login screen, after boot | top process `top` 0.3%; everything else ≤0.1% |
| Logged in, 10 minutes (5 samples) | nothing above 0.2% (`kernel_task`); tpd 0.1% |
| After logout | ≤0.1% |
| `afplay -v 0` (1.49 s clip), as root and as the session user | exit 0 after 3 s: CoreAudio plays without audiomxd |
| `State:/Users/ConsoleUser` | absent; login and keychain work |
| `tpd-now` from tpdtest's macOS session | WindowServer, loginwindow and audiomxd gone; login starts the session; idle ≤0.1% |

## Removed with the console user

- `tpd-session/src/console.rs` and `tpd-session.entitlements`.
- The Background copies of Aqua-only agents (`agents.rs`, audioaccessoryd). They existed so that
  audiomxd found its partner in the console user's session. With both gone, unloading them keeps
  idle at ≤0.1% and audioaccessoryd does not return.
- `tpd-session --greeter`, which only loaded those agents for `nobody`.
- `takeover.sh` sets no boot-arg; `off` no longer has one to remove.
