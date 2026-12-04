# P2: Metal from a daemon, presented through IOMFB (2026-12-04)

**Result: works.** In a macOS 27.2.1 guest, a launchd system job (and a plain user process) gets
the paravirtual Metal device, renders into IOSurface-backed textures and presents them through
IOMobileFramebuffer, with WindowServer running or gone. No sandbox denial was logged. The renderer
lives in tpd itself; no user-session render job is needed.

Probe: `tpdvm/Sources/probe-metal` (shares `tpdvm/Sources/IOMFB` with `probe-iomfb`). It renders a
full-screen fragment shader into two IOSurface-backed `bgra8Unorm` textures (`.shared` storage),
waits for each command buffer, reads back a marker pixel from the IOSurface on the first frame and
presents through `Framebuffer.present` (`SwapBegin` / `SwapSetLayer` / `SwapEnd`).

![](p2-metal.png)

## Runs

| Context | WindowServer | Device | Read-back | Throughput |
|---|---|---|---|---|
| root, child of tpd-guestd (LaunchDaemon) | running | Apple Paravirtual device | exact | 877 fps, GPU 0.60 ms/frame |
| root, child of tpd-guestd | gone (`bootout`, exited after 6 s) | Apple Paravirtual device | exact | 902 fps, GPU 0.59 ms/frame |
| user `emiel` | gone | Apple Paravirtual device | exact | 859 fps, GPU 0.63 ms/frame |
| own launchd system job (`launchctl bootstrap system`, `RunAtLoad`) | gone | Apple Paravirtual device | exact | 861 fps, GPU 0.61 ms/frame |

- Both `MTLCopyAllDevices` and `MTLCreateSystemDefaultDevice` return the device in every context.
- First shader compile after boot: 871 ms (root) / 404 ms (user, separate cache); cached: 1–2 ms.
- `log show` for the last 5 minutes contains no `iokit-open`/`deny` entries for the probe or the
  GPU user clients. The sandbox denial reported for an iOS-based research guest does not apply to
  a macOS guest.

## Consequences for M2

- **Swaps are not paced.** `SwapEnd` returns in ~0.04 ms and the loop ran at ~900 fps, so frames
  are replaced before scan-out. tpd must pace frames itself from IOMFB vsync notifications
  (`IOMobileFramebufferEnableVSyncNotifications`) and only present when a frame is due and its
  surface is no longer on screen.
- **Buffer reuse needs swap completion.** The probe double-buffers without knowing when the
  display released a surface; M2 needs the swap-complete notification (or a triple buffer with
  vsync pacing) before rendering into a surface again.
- Rendering at 2560x1600 costs ~0.6 ms GPU per full-screen pass on the paravirtual device, ample
  headroom for compositing.
