# tpd

**A Linux desktop on an Apple Silicon Mac, with macOS reduced to the hypervisor underneath.**

tpd replaces WindowServer and loginwindow. It owns the display, the GPU and the input devices
itself, logs users in, and shows one fullscreen window: a Hyprland desktop running in a Linux VM on
the same machine, rendered on the Mac's GPU. No Finder, Dock, menu bar or macOS login screen is
ever drawn. The goal is a Hyprland desktop on MacBooks that Asahi Linux does not support.

![Hyprland with Ghostty, shown by tpd](docs/screenshots/desktop.png)

*Hyprland 0.57 with Ghostty, running in the Linux VM and shown fullscreen
by tpd in a macOS guest without WindowServer. Everything is rendered on the Mac's GPU.*

> **Status: development, in VMs only.** Everything here runs in a macOS *guest* VM driven by our
> own harness (`tpdvm`). tpd needs SIP off and a boot-arg on the machine it runs on and takes the
> display away from macOS: **never run it on your own Mac**. Real hardware is the next stage.

## How it works

```mermaid
flowchart LR
  subgraph Mac["macOS (no WindowServer, no loginwindow)"]
    T["tpd: IOMobileFramebuffer + Metal, IOHID input, login (PAM)"]
    S["tpd-session: the user's macOS session"]
    K["tpd-linux: libkrun VM runner, virtio-gpu"]
    G["virglrenderer (Venus) on KosmicKrisp: Vulkan on Metal"]
  end
  subgraph VM["Linux VM (Alpine + Nix)"]
    H["Hyprland (DRM backend)"]
    A["Ghostty, Firefox, …"]
    Z["Mesa: Zink (OpenGL 4.6) on Venus (Vulkan)"]
  end
  A -- "dma-bufs" --> H
  A --> Z
  H --> Z
  Z -- "virtio-gpu" --> G
  G --> GPU["Apple GPU"]
  H -- "virtio-gpu scanout: Metal textures, no copy" --> T
  T -- "virtio-input keys, pointer" --> H
  T --> S
  K --> VM
```

- **Display, GPU, input on macOS without WindowServer.** tpd opens the panel through the private
  `IOMobileFramebuffer` API, composites with Metal into IOSurfaces, and reads keyboards and
  pointers through IOHIDManager ([P1](docs/probes/p1-iomfb.md), [P2](docs/probes/p2-metal.md),
  [P4](docs/probes/p4-input.md)).
- **Booting without WindowServer.** WindowServer, loginwindow and audiomxd are kept from
  starting with a sticky `launchctl disable`; tpd runs as a launchd system job in their place
  ([P3](docs/probes/p3-no-windowserver.md), [M5](docs/milestones/m5.md)). SIP is off; AMFI stays
  enforcing ([P7](docs/probes/p7-no-amfi.md)).
- **Login.** tpd serves the greetd IPC protocol to its own login screen (`tpd-greeter`), and
  `tpd-session` creates the session loginwindow would, minus the console user: PAM, audit
  session, the user's launchd domain, unlocked keychain ([P5](docs/probes/p5-session.md)).
  Every phase idles at 0.0% CPU.
- **The desktop is Hyprland, in a VM.** A Linux VM (libkrun) runs Hyprland on its DRM backend,
  on the VM's virtio-gpu display: each flip reaches the Mac as a Metal texture over the guest's
  memory, and keyboard and pointer go back as virtio-input devices. Hyprland owns every keybind;
  tpd keeps only Ctrl+Alt+Backspace (log out). In development, where tpd runs in a macOS guest
  that cannot run the VM, Hyprland nests in tpd through waypipe instead.
- **The GPU path.** Apps in the VM render with Mesa's Venus (Vulkan) and Zink (OpenGL 4.6 / ES 3.2
  on Venus). libkrun's virtio-gpu hands the Vulkan commands to virglrenderer on the Mac, which runs
  them on KosmicKrisp, Mesa's Vulkan driver on Metal. Apps present to Hyprland as dma-bufs that the
  GPU renders in place; the host emulates dma-bufs with exported Metal heaps.

## What works

| | |
|---|---|
| Boot straight into tpd, login screen, real macOS user session, logout | ✅ ([M5](docs/milestones/m5.md)) |
| Hyprland 0.57 nested in tpd, rendered at the panel's scale | ✅ |
| OpenGL 4.6 / ES 3.2 and Vulkan 1.4 in the VM on the Apple GPU (M4 Pro) | ✅ |
| Ghostty in Hyprland on the GPU; Firefox (Alpine's build, which renders on the CPU) | ✅ |
| Apps present to Hyprland as GPU dma-bufs, no read-back | ✅ |
| Apps installed with Nix (`nix profile add nixpkgs#…`) share the GPU drivers' glibc | ✅ |
| Idle Linux VM with Hyprland | ~0.3% host CPU |
| Hyprland's output without a copy: virtio-gpu scanouts as Metal textures, virtio-input back (`make window`) | ✅ (test window) |
| tpd runs the VM and shows its frames on the display, IOHID input to it (`tpd-display` over XPC) | ✅ (viewer, dev guest with a fake VM) |
| Real hardware: internal panel, keyboard and trackpad, sleep | stage 4 |
| "tpd now": hand a logged-in Mac to tpd until the next reboot (`tpd-now`) | ✅ (guest) |

![GPU-rendered apps in nested Hyprland](docs/screenshots/gpu-apps.png)

*es2gears (OpenGL ES through Zink on Venus) presenting to Hyprland as a dma-buf, next to
Ghostty.*

![Hyprland on the VM's virtio-gpu display, in tpd-linux's test window](docs/screenshots/scanout-window.png)

*`make window`: Hyprland on its DRM backend, each frame a Metal texture over the guest's memory,
keyboard and pointer through virtio-input.*

The full plan, decisions and risks are in
[docs/plans/2026-12-04-nested-hyprland.md](docs/plans/2026-12-04-nested-hyprland.md).

## What we patched

Making the GPU path work on a Mac took changes across the stack. Each patch is documented, with
the failure it fixes, in [third_party/README.md](third_party/README.md). The main ones:

| Where | What |
|---|---|
| KosmicKrisp (Mesa's Vulkan on Metal) | RGB32 texel buffers on Apple GPUs before family 11 (needed for OpenGL 4.x through Zink); transform feedback (upstream MR) |
| virglrenderer 1.3.0 | dma-buf emulation with Metal heaps and the emulated LINEAR modifier; Metal resources shared across Venus contexts; Metal heap blobs mapped without a Vulkan import (a residency-set leak that killed the VM after ~70 min); scanout textures in the guest's exact layout |
| libkrun | host-visible GPU memory mapping on macOS; `SET_SCANOUT_BLOB` with scanouts handed to the display as Metal textures |
| Mesa in the VM | Venus blob alignment for libkrun; Zink's LINEAR modifier usage for dma-buf import and export; the Wayland WSI advertising only usage a native dma-buf image can have; Zink waiting for a window's in-flight presents before it goes |
| aquamarine (Hyprland's backend library) | the Wayland backend renders at the parent's preferred buffer scale |
| waypipe-darwin | dma-bufs recreated in shared memory on macOS |
| Smithay | macOS fixes (keymaps in POSIX shm, shm name length) |

## Repository

| Path | What |
|---|---|
| [`tpd/`](tpd) | the compositor host: IOMFB output, Metal renderer, IOHID input, login, Wayland (Smithay) |
| [`tpd-greeter/`](tpd-greeter) | the login screen, a fullscreen Wayland client speaking greetd IPC |
| [`tpd-session/`](tpd-session) | root helper that creates a macOS login session (PAM, audit, launchd, keychain) |
| [`tpd-linux/`](tpd-linux) | the Linux VM: image builder, libkrun runner with virtio-gpu, launch agent, relays; [`guest/`](tpd-linux/guest) holds the VM's provisioning, Hyprland config and the Mesa/Hyprland flake |
| [`tpd-demo-client/`](tpd-demo-client) | a minimal Wayland client for bring-up |
| [`tpdvm/`](tpdvm) | Swift harness on Virtualization.framework: golden macOS guests, clones, `exec` over vsock, the takeover script |
| [`scripts/`](scripts) | builds of libkrun + virglrenderer, KosmicKrisp, waypipe, xkbcommon; dev wiring |
| [`third_party/`](third_party) | vendored Smithay and all patches |
| [`docs/`](docs) | probes P1–P5, milestones M1–M5, the design and plan B |

## Development

Requirements: an Apple Silicon Mac on macOS 27, Xcode command line tools, Rust, Homebrew. All of
tpd runs in macOS guest VMs; the Linux VM runs on the host next to them.

```sh
make setup        # once: Homebrew packages, build libkrun/virglrenderer/KosmicKrisp/waypipe, the Linux VM image
make up           # a macOS guest that boots into tpd, wired to the Linux VM: tpd's login screen in a window
make user         # a test account in the guest (tpdtest / tpd-login-2026)
```

The golden macOS guest every clone starts from is built once per macOS version
([docs/m0-golden.md](docs/m0-golden.md)). Day to day:

| Command | |
|---|---|
| `make deploy` | build and install tpd into the running guest (restarts tpd) |
| `make linux` | restart the Linux VM and wire it to the guest (restarts tpd) |
| `make window` | the Linux VM shown by a viewer window on this Mac, Hyprland on its display (the copy-free path, over the same protocol as tpd) |
| `make host-install` | install tpd on this Mac (SIP off) for stage 4; `sudo tpd-now` then hands the Mac to it until the next reboot |
| `make host-uninstall` | remove everything `host-install` put on this Mac: launchd job, binaries, PAM file, config, the Input Monitoring grant (from the macOS desktop; SIP stays as it is) |
| `make linux-update` | upgrade the VM's GPU drivers and Hyprland in place from the repo's flake; nothing of yours is touched |
| `make linux-image` | a new system disk for the VM: Alpine, Nix, the patched Mesa, Hyprland (~20–30 min); `/home/tpd` is on its own disk (`home.img`) and stays, your Nix packages are installed again from the list kept there |
| `make app APP=…` | start an app in the session's Hyprland |
| `make desktop` / `make now` | boot the guest to the macOS desktop / tpd now: hand it to tpd until its next reboot |
| `make boot` | the guest boots straight into tpd again |
| `make log` / `make status` | tpd's log, guest and VM state |
| `make check` | clippy and all tests |
| `make stop` | stop the Linux VM and the guest |

In the session, `nix profile add nixpkgs#<app>` installs an app that survives VM restarts; an
image rebuild starts the VM from scratch.

## Prior art and thanks

[Smithay](https://github.com/Smithay/smithay), [libkrun](https://github.com/containers/libkrun),
[virglrenderer](https://gitlab.freedesktop.org/virgl/virglrenderer) with startergo's
[macOS tap](https://github.com/startergo/homebrew-virglrenderer) and
[OmacVM](https://github.com/gillesgoetsch/OmacVM)'s runtime patches,
[Mesa](https://gitlab.freedesktop.org/mesa/mesa) (KosmicKrisp, Venus, Zink),
[waypipe-darwin](https://github.com/J-x-Z/waypipe-darwin), [Hyprland](https://hypr.land),
[MacWSBootingGuide](https://github.com/khanhduytran0/MacWSBootingGuide) (IOMobileFramebuffer),
Wawona and [Asahi Linux](https://asahilinux.org) for what they documented about Apple's display
stack.

## License

No license has been chosen yet: all rights reserved. Third-party code and patches keep their own
licenses (see [third_party/README.md](third_party/README.md)).
