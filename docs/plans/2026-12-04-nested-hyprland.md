# tpd plan B: Hyprland on a Mac, nested

Supersedes the desktop parts of `2026-12-04-tpd-design.md` (decisions, architecture, application
lanes, milestones M6/M7). Its takeover, session and probe results stay valid.

## Goal

Hyprland as the desktop of an Apple Silicon MacBook that Asahi Linux does not support. tpd stops
being the window manager and becomes the thin host underneath: the display, input, login and the
Linux VM.

**Purpose: macOS is the bare-metal hypervisor, nothing more.** It keeps the hardware drivers and
the hypervisor; WindowServer, loginwindow and the Aqua session are gone, and Linux runs on top as
close to bare metal as possible. Not this project: tpd as a fullscreen app on a running
WindowServer. That is functionally Parallels with Hyprland, whatever it saves in SIP or effort.

## Decisions

| Decision | Choice |
|---|---|
| Desktop | Hyprland runs nested in the Linux VM as one fullscreen Wayland client of tpd; it manages every Linux app, configured by the image's `hyprland.lua` |
| tpd's role | Display (IOMobileFramebuffer + Metal), input (IOHID), login (greeter, tpd-session), the Linux VM's lifecycle, and showing Hyprland's output fullscreen |
| macOS apps | Dropped: no Mac app bridge (old M7). Only Linux apps |
| Takeover | Two modes: persistent (`takeover.sh on`, boot straight into tpd) and a one-shot "tpd now" (`tpd-now`) that boots out the desktop session, loginwindow, WindowServer and audiomxd from a running Mac and changes nothing on disk, so a reboot returns to macOS. SIP off is inherent to both: it is what removing WindowServer requires. AMFI stays enforcing (P7) |
| Security posture | As for any hypervisor host: the VM boundary is the wall. The macOS side runs only tpd, tpd-session, the VM runner and Apple's daemons; the VM runner runs in a macOS sandbox profile (the GPU path, virglrenderer + KosmicKrisp, is the largest host-side attack surface); FileVault on |
| Performance | Slower in the development VM is acceptable. The real-Mac path keeps the no-performance-hit rule: GPU rendering and zero-copy display are requirements, not optimizations |
| tpd's own tiling, workspaces, layer-shell | Removed. tpd shows one fullscreen window, the greeter (an xdg toplevel) and then the session's Hyprland, and offers only what aquamarine binds: `wl_compositor` 6, `wl_shm`, linux-dmabuf, xdg-shell, `wl_seat` |

## Architecture

```mermaid
flowchart LR
  subgraph VM["Linux VM (libkrun, Alpine + Nix)"]
    APPS["Ghostty, Firefox, …"] --> H["Hyprland (nested Wayland backend)"]
    H --> GL["Zink (GLES) → Venus (Vulkan), patched Mesa"]
  end
  GL -- "virtio-gpu: Vulkan on the Mac GPU via KosmicKrisp" --> GPU["Apple GPU"]
  H -- "stage 2: waypipe; stage 4: cross-domain, dmabuf = Metal memory" --> T["tpd: fullscreen surface, scanout"]
  T -- "every key and pointer event" --> H
```

- **GPU**: libkrun's virtio-gpu with Venus only, executed by virglrenderer 1.3.0 (startergo's
  tap and OmacVM's macOS patches plus ours, render server as a thread) on KosmicKrisp, Mesa's
  Vulkan driver on Metal, patched for transform feedback and RGB32 texel buffers; libkrun,
  virglrenderer, KosmicKrisp and the guest's Mesa (Venus + Zink only) are built by us
  (`third_party/README.md`). Proven: Zink
  reports OpenGL 4.6 / ES 3.2 on "Virtio-GPU Venus (Apple M4 Pro) (MESA_KOSMICKRISP)", Ghostty
  renders on it, idle at ~1.5% host CPU.
- **GPU memory export (guest side done)**: Venus offers `VK_KHR_external_memory_fd`,
  `VK_EXT_external_memory_dma_buf` and `VK_EXT_image_drm_format_modifier` (LINEAR), emulated on
  the host by Metal heap export; Zink exports GL textures as dma-bufs
  (`EGL_MESA_image_dma_buf_export`). Apps inside Hyprland present their windows to it as
  dma-bufs, rendered on the GPU in place (no read-back; with a fullscreen animation Hyprland's
  CPU drops from 12% to 2% against `wl_shm` presentation). Open: handing Hyprland's output to tpd
  without a copy (cross-domain, stage 4); in development waypipe carries every frame of it.
- **Nix**: multi-user Nix in Alpine (daemon started by init, `nixbld` users), a registry pin so
  apps, Hyprland and the GPU drivers share one nixpkgs revision and glibc. Hyprland and its
  programs come from nixpkgs.
- **Buffers**: Hyprland's nested backend (aquamarine's Wayland backend) requires
  `zwp_linux_dmabuf_v1` version 4 with a main device and `wl_compositor` version 6 from its
  parent, allocates its output buffers with GBM on that device, and hands them over as dma-bufs.
  It renders at tpd's scale: our aquamarine patch takes `wl_surface.preferred_buffer_scale`.
  In development: tpd offers both (LINEAR ARGB/XRGB); waypipe in the VM (from Nix, so it loads
  Venus) reads each dma-buf, and waypipe-darwin recreates it in shared memory that tpd maps. On
  real hardware libkrun's rutabaga cross-domain channel carries the exported Metal memory to
  tpd instead, with no copy.
- **Session**: tpd's `autostart` starts Hyprland in the VM through its watchdog
  (`tpd-linux exec start-hyprland --no-nixgl`: the drivers are in `/run/opengl-driver`, as on
  NixOS) with the image's `hyprland.lua`; logout asks the session's windows to close.
- **Input**: tpd forwards all keyboard and pointer input to the fullscreen window and keeps one
  binding, Ctrl+Alt+Backspace (logout). Hyprland owns every other keybind.

## Stages

| # | Stage | Done when |
|---|---|---|
| 1 ✅ | Venus GPU + Nix in the VM | `vulkaninfo` shows the Venus device on the Apple GPU; `nix profile add nixpkgs#…` works as user tpd; idle CPU still 0 |
| 2 ✅ (probe) | Probe: Hyprland nested through waypipe in the development setup, rendering on the GPU (Zink) | Hyprland 0.57.2 runs nested in tpd, with Ghostty (OpenGL 4.6) inside it. Needed: linux-dmabuf v4 and wl_compositor v6 in tpd, waypipe-darwin's shared memory dma-bufs, GBM through Zink, and Metal resources attachable across Venus contexts |
| 3 ✅ (guest) | GPU memory export: Venus device memory exported (Metal heaps on the host); the guest gets dma_buf external memory and DRM modifiers; Zink accepts Venus | Zink runs on Venus in the guest: OpenGL 4.6 / ES 3.2 (`eglinfo`), Ghostty on GL; GL textures export as dma-bufs. Host-side hand-over to tpd moves to stage 4 |
| 4 | M6, real hardware: tpd on a dedicated Mac, the Linux VM on the same machine, cross-domain carrying the exported buffers to tpd | GPU-rendered Hyprland on the internal panel with no copy; built-in keyboard and trackpad; sleep and wake; no watchdog panic |
| 5 ✅ (guest) | "tpd now" one-shot takeover | from a logged-in Mac, one command reaches the tpd greeter; a reboot restores macOS. In the guest: from tpdtest's macOS session (Setup Assistant open) `tpd-now` reached tpd's greeter in 1 s, logging in again as tpdtest started the session and Hyprland, idle CPU ~0%, and the reboot brought WindowServer and loginwindow back with nothing disabled |
| P7 ✅ (guest) | Without `amfi_get_out_of_my_way`: drop the console user from tpd-session, or have configd write it without a restricted entitlement on our side | AMFI stays enforcing; with the console user gone, idle CPU must stay at 0.0% for 10 min. The audiomxd/launchd/configd retry loops (~110% CPU) the console user fixed must not return: each loop gets a root fix or P7 fails and the boot-arg stays. Result (`docs/probes/p7-no-amfi.md`): configd write-protects the console user for entitled writers only, so it is gone; the one loop that returned is inside audiomxd, which the takeover now stops; the Background agents and the greeter session went with the console user. 10 min logged in: nothing above 0.2% |

## Risks

- Zero-copy hand-over (stage 4): Venus memory is exported as Metal heaps on the host; tpd has to
  scan out from them (or IOSurfaces made from them) through cross-domain. Until then each frame is
  read back into shared memory in the VM.
- Cross-domain on macOS: libkrun's rutabaga support is proven on Linux hosts; carrying IOSurfaces
  through it is ours to build.
- Real hardware (stage 4): display controller behaviour, the trackpad without WindowServer's HID
  event system, and the watchdog panics Wawona saw.
- Runtime takeover (stage 5): `tpd-now` is proven in the guest; on hardware it is unproven.
