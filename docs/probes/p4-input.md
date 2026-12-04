# P4: input without WindowServer (2026-12-04)

**Result: IOHIDManager, run as its own launchd job with a pre-seeded Input Monitoring grant.**

## How input reaches the guest

| VZ device | In the guest | Without WindowServer |
|---|---|---|
| `VZMacKeyboardConfiguration`, `VZMacTrackpadConfiguration` | `AppleVirtualPlatformHIDBridge` injects events into the HID event system (`com.apple.iohideventsystem`), which WindowServer hosts | the bridge spins at ~190% CPU retrying the lookup; no device for anyone else |
| `VZUSBKeyboardConfiguration`, `VZUSBScreenCoordinatePointingDeviceConfiguration` | plain IOHID devices ("Virtual USB Keyboard", "Virtual USB Digitizer") | readable with IOHIDManager |

`tpdvm` now gives every VM the USB keyboard and pointer, so the bridge never starts.

Hosting `com.apple.iohideventsystem` ourselves was the other option. Only WindowServer's job
declares that Mach service, and serving it takes the `com.apple.iohideventsystem.server`
entitlement (held by WindowServer and `hidd`). IOHIDManager is public API and is the same path a
real Mac's keyboard takes, so tpd uses it.

## What it takes

| Step | Finding |
|---|---|
| Open as root from `tpd-guestd` | `IOHIDManagerOpen` → `0xe00002e2` (not permitted). tccd attributes the request to the *responsible* process (tpd-guestd) and `kTCCServiceListenEvent` "does not allow prompting" for daemons. |
| Grant | Row in `/Library/Application Support/com.apple.TCC/TCC.db`: `kTCCServiceListenEvent`, client `/usr/local/bin/tpd`, `client_type` 1 (path), `auth_value` 2, `auth_reason` 4; restart `tccd`. Writable with SIP off. |
| Run tpd as its own job | `/Library/LaunchDaemons/dev.tpd.tpd.plist`; then tpd is the responsible process and the grant applies. |
| Seize | `kIOHIDOptionsTypeSeizeDevice` → `0xe00002c5` (exclusive access): the kernel HID event drivers hold the devices. A shared open (option 0) receives every event, and with WindowServer gone nothing else consumes them. |

## Other daemons without a session

With WindowServer and loginwindow gone, `audiomxd` (~70% CPU) loops on "No user logged in / no
console user" and restarts `audioaccessoryd`; `storagekitd`, `corebrightnessd` and `biometrickitd`
keep looking up `com.apple.windowserver(.active)`. Publishing a console user, which loginwindow
normally does, belongs to M5.
