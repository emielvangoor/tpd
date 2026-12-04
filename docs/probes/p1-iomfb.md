# P1: IOMobileFramebuffer in the guest (2026-12-04)

**Result: works.** A process in a macOS 27.2.1 guest (host 27.0) opens the paravirtual display
through IOMobileFramebuffer and swaps its own IOSurface onto the panel, with or without
WindowServer. The guest display path for tpd is the `iomfb` backend; no `stream` backend and no
`CAWindowServer` route are needed.

Probe: `tpdvm/Sources/probe-iomfb` (staged to `/Volumes/My Shared Files/probe-iomfb`), run via
`tpdvm exec` in a `--clone` VM, judged by host screenshots of the VM window.

## Guest display stack

```
AppleParavirtGPU
└─ AppleParavirtDisplay           external = Yes, 2560x1600, CursorPlane = 1, DPTimingModeId 1000
   └─ IOMobileFramebufferUserClient ×2   (pid 165 WindowServer, IOUserClientEntitlements = No)
```

`IOServiceMatching("IOMobileFramebuffer")` returns `AppleParavirtDisplay`.

## API (from the exported trampolines on macOS 27.0)

Each `IOMobileFramebufferSwap*` export jumps through a per-display function table; the register it
uses as scratch shows the argument count, matching the iOS-era signatures:

| Function | Signature |
|---|---|
| `IOMobileFramebufferOpen` | `(io_service_t, task_port_t, uint32_t type, IOMobileFramebufferRef *)`: wraps `IOServiceOpen` |
| `IOMobileFramebufferGetDisplaySize` | `(fb, CGSize *)` |
| `IOMobileFramebufferSwapBegin` | `(fb, int *token)` |
| `IOMobileFramebufferSwapSetLayer` | `(fb, int layer, IOSurfaceRef, CGRect bounds, CGRect frame, int flags)` |
| `IOMobileFramebufferSwapEnd` | `(fb)` |

`IOMobileFramebufferGetMainDisplay` fails with `0xe00002c0` in the VM: it only returns displays that
are not flagged external, and `AppleParavirtDisplay` is. Open the service directly instead.

## Runs

| Scenario | Result |
|---|---|
| WindowServer running, probe as root | Open ok; 76 swaps / 6 s, 0 failures; our frames replace the login screen. After the probe exits WindowServer's content is back. ![](p1-ws-running.png) |
| WindowServer stopped (`launchctl bootout system/com.apple.WindowServer`), probe as root | Open ok; 95 swaps / 6 s, 0 failures. The last swapped frame stays on the panel after the probe exits. ![](p1-ws-stopped.png) (before, during, after) |
| Same, probe as user `emiel` | Open ok, swaps ok: neither root nor an entitlement is required. |

Swap rate is bounded by the probe repainting 4 M pixels per frame on the CPU, not by IOMFB; vsync
pacing is not measured yet (M2).

## Side observations (input for P3)

- `launchctl bootout system/com.apple.WindowServer` returns 0 immediately; the process exits a
  little later (still running 3 s after).
- Without WindowServer, loginwindow is relaunched every ~10 s and fails its lookups of
  `com.apple.windowserver` / `com.apple.windowserver.active`.
- No userspace-watchdog panic during ~5 minutes without WindowServer after a runtime `bootout`
  (no sticky disable, WindowServer had started normally at boot). P3 still has to cover a boot
  where WindowServer never starts, and longer runs.
- The bootout is not persistent: a clone reboot brings Aqua back (clones are discarded anyway).
