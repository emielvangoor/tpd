# tpd plan B: Hyprland on a Mac, in a VM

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
| Desktop | Hyprland runs in the Linux VM on its DRM backend, on the VM's virtio-gpu display, with virtio-input keyboard and pointer; it manages every Linux app, configured by the image's `hyprland.lua`. Chosen 2026-12-05 over Hyprland nested in tpd through cross-domain: on macOS libkrun's cross-domain is a stub, virglrenderer exports no Metal heap and the guest would need a Wayland proxy, while scanout needed one libkrun patch |
| tpd's role | Display (IOMobileFramebuffer + Metal), input (IOHID), login (greeter, tpd-session), the Linux VM's lifecycle; the VM's scanouts are its fullscreen content and its input goes to the VM's virtio-input devices |
| macOS apps | Dropped: no Mac app bridge (old M7). Only Linux apps |
| Takeover | Two modes: persistent (`takeover.sh on`, boot straight into tpd) and a one-shot "tpd now" (`tpd-now`) that boots out the desktop session, loginwindow, WindowServer and audiomxd from a running Mac and changes nothing on disk, so a reboot returns to macOS. SIP off is inherent to both: it is what removing WindowServer requires. AMFI stays enforcing (P7) |
| Security posture | As for any hypervisor host: the VM boundary is the wall. The macOS side runs only tpd, tpd-session, the VM runner and Apple's daemons; the VM runner runs in a macOS sandbox profile (the GPU path, virglrenderer + KosmicKrisp, is the largest host-side attack surface); FileVault on |
| Performance | Slower in the development VM is acceptable. The real-Mac path keeps the no-performance-hit rule: GPU rendering and zero-copy display are requirements, not optimizations |
| tpd's own tiling, workspaces, layer-shell | Removed. tpd's Wayland server keeps the greeter (an xdg toplevel) and, in development only, Hyprland nested through waypipe (a macOS guest cannot run the VM, so the scanout cannot reach tpd there): `wl_compositor` 6, `wl_shm`, linux-dmabuf, xdg-shell, `wl_seat` |

## Architecture

```mermaid
flowchart LR
  subgraph VM["Linux VM (libkrun, Alpine + Nix)"]
    APPS["Ghostty, Firefox, …"] --> H["Hyprland (DRM backend)"]
    H --> GL["Zink (GLES) → Venus (Vulkan), patched Mesa"]
  end
  GL -- "virtio-gpu: Vulkan on the Mac GPU via KosmicKrisp" --> GPU["Apple GPU"]
  H -- "SET_SCANOUT_BLOB: MTLTexture over the guest's memory" --> T["tpd-linux display backend: test window now, tpd (stage 4)"]
  T -- "virtio-input keyboard and pointer" --> H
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
  CPU drops from 12% to 2% against `wl_shm` presentation).
- **Scanout (copy-free)**: Hyprland's DRM backend allocates its output with GBM (Zink on Venus:
  Metal heaps on the host) and flips them on the virtio-gpu display. libkrun's
  `SET_SCANOUT_BLOB` (ours: `third_party/libkrun-scanout-blob-metal.patch`) hands each flip to
  the display backend as an `id<MTLTexture>` over the heap in the guest's exact layout
  (`metal-scanout-texture.patch`), kept per buffer. The display is the screen's native pixels
  (the viewer's: its fullscreen area below the notch, shown 1:1 in fullscreen); 220 dpi gives
  scale 2. The cursor is drawn into the frame (libkrun has no cursor plane). The macOS dev guest
  is sized the same way (tpdvm), so tpd and its nested Hyprland are 1:1 in a fullscreen window.
- **Display protocol (`tpd-display`)**: tpd-linux (`run --display <service>`) is an XPC client of
  whoever shows the display: tpd (`dev.tpd.display`, its launchd job's Mach service) or the test
  viewer (`tpd-linux view`, a launchd agent, `make window`). The server offers three
  display-sized IOSurfaces; tpd-linux blits each scanout into one it owns (the one GPU copy,
  ~0.1 ms, which IOMobileFramebuffer needs anyway: it shows IOSurfaces, not Metal heaps), waits
  for the GPU, and hands it over; the server hands it back once it is off screen. tpd swaps it
  to the panel without compositing. Input goes back as evdev events for a keyboard, an absolute
  pointer and a relative mouse. tpd-linux runs as the user who owns the image, so it stays out
  of tpd's process (crashes, a sandbox profile later). Measured with the viewer: VM ~19% and
  viewer ~1% CPU under continuous animation; over waypipe the Mac side spent 210–230%.
- **Nix**: multi-user Nix in Alpine (daemon started by init, `nixbld` users), a registry pin so
  apps, Hyprland and the GPU drivers share one nixpkgs revision and glibc. Hyprland and its
  programs come from nixpkgs.
- **What persists**: `/home/tpd` is on its own disk (`home.img`), which no new image touches;
  its first boot copied the image's home over once. The guest's scripts (`init.sh`, session,
  launcher, `bin/`) are the repo's `tpd-linux/guest`, shared read-only at `/tpd` and read at every
  boot; `make linux-update` upgrades the GPU drivers and Hyprland in place from its flake. User
  tpd's Nix packages live in the image's `/nix`, their list on the home disk: a new image installs
  them again. A new image is only needed for Alpine itself.
- **The Mac from inside**: `tpd-stats` in the VM shows the Mac's CPU, memory, swap and battery and
  the VM process's own CPU (tpd-linux samples them every second and serves them on vsock 6002).
- **Buffers (development, nested)**: in a macOS guest Hyprland still nests in tpd on aquamarine's
  Wayland backend (`TPD_LINUX_DISPLAY=waypipe`): `zwp_linux_dmabuf_v1` version 4 with a main
  device and `wl_compositor` version 6, GBM output buffers handed over as dma-bufs at tpd's scale
  (our aquamarine patch takes `wl_surface.preferred_buffer_scale`); waypipe in the VM reads each
  dma-buf, and waypipe-darwin recreates it in shared memory that tpd maps.
- **Session**: tpd's `autostart` starts Hyprland in the VM through its watchdog
  (`tpd-linux exec start-hyprland --no-nixgl`: the drivers are in `/run/opengl-driver`, as on
  NixOS) with the image's `hyprland.lua`; logout asks the session's windows to close.
- **Input**: on the VM's display, virtio-input devices: a keyboard and an absolute pointer
  (libinput through udev and seatd in the guest). tpd keeps one binding, Ctrl+Alt+Backspace
  (logout); Hyprland owns every other keybind.

## Stages

| # | Stage | Done when |
|---|---|---|
| 1 ✅ | Venus GPU + Nix in the VM | `vulkaninfo` shows the Venus device on the Apple GPU; `nix profile add nixpkgs#…` works as user tpd; idle CPU still 0 |
| 2 ✅ (probe) | Probe: Hyprland nested through waypipe in the development setup, rendering on the GPU (Zink) | Hyprland 0.57.2 runs nested in tpd, with Ghostty (OpenGL 4.6) inside it. Needed: linux-dmabuf v4 and wl_compositor v6 in tpd, waypipe-darwin's shared memory dma-bufs, GBM through Zink, and Metal resources attachable across Venus contexts |
| 3 ✅ (guest) | GPU memory export: Venus device memory exported (Metal heaps on the host); the guest gets dma_buf external memory and DRM modifiers; Zink accepts Venus | Zink runs on Venus in the guest: OpenGL 4.6 / ES 3.2 (`eglinfo`), Ghostty on GL; GL textures export as dma-bufs. Host-side hand-over to tpd moves to stage 4 |
| 4a ✅ (host window) | Copy-free hand-over in a test window: Hyprland on the VM's virtio-gpu display, scanouts as Metal textures, virtio-input from the window | `make window` on this Mac: Hyprland 0.57.2 on its DRM backend at 2880x1800, scale 2; keys (Shift included) and pointer land pixel-exact; ~2% CPU idle, ~22% under continuous animation for the whole VM process ![](../screenshots/scanout-window.png) |
| 4b ✅ (viewer + dev guest) | tpd shows the VM: the `tpd-display` protocol; tpd starts the VM as the image's owner (`[linux]` in its config), swaps its frames to the panel, sends IOHID input to it, stops Hyprland at logout | Host: `make window` over XPC between two processes, keys and pointer pixel-exact. Dev guest, with a fake VM client (`tpd-display/examples/fake-vm.rs`): after login tpd swaps its frames to the display, keys, clicks and absolute positions reach it as evdev, logout brings the greeter back and stops Hyprland |
| 4 | M6, real hardware: tpd on this MacBook (`make host-install`, then `sudo tpd-now`), the Linux VM on the same machine, its scanouts on the internal panel and IOHID input on its virtio-input devices | GPU-rendered Hyprland on the internal panel with no copy; built-in keyboard and trackpad; sleep and wake; no watchdog panic |
| 5 ✅ (guest) | "tpd now" one-shot takeover | from a logged-in Mac, one command reaches the tpd greeter; a reboot restores macOS. In the guest: from tpdtest's macOS session (Setup Assistant open) `tpd-now` reached tpd's greeter in 1 s, logging in again as tpdtest started the session and Hyprland, idle CPU ~0%, and the reboot brought WindowServer and loginwindow back with nothing disabled |
| P7 ✅ (guest) | Without `amfi_get_out_of_my_way`: drop the console user from tpd-session, or have configd write it without a restricted entitlement on our side | AMFI stays enforcing; with the console user gone, idle CPU must stay at 0.0% for 10 min. The audiomxd/launchd/configd retry loops (~110% CPU) the console user fixed must not return: each loop gets a root fix or P7 fails and the boot-arg stays. Result (`docs/probes/p7-no-amfi.md`): configd write-protects the console user for entitled writers only, so it is gone; the one loop that returned is inside audiomxd, which the takeover now stops; the Background agents and the greeter session went with the console user. 10 min logged in: nothing above 0.2% |

## Risks

- Real hardware panel (stage 4): tpd releases a VM surface two swaps after it was shown, on the
  assumption that an IOMobileFramebuffer swap latches within one refresh; a tear would show here.
- Cursor: libkrun has no cursor plane, so Hyprland redraws the cursor into the frame on every
  pointer move; a cursor plane is ours to add if that costs.
- Real hardware (stage 4): display controller behaviour, the trackpad without WindowServer's HID
  event system, and the watchdog panics Wawona saw.
- Runtime takeover (stage 5): `tpd-now` is proven in the guest; on hardware it is unproven.
