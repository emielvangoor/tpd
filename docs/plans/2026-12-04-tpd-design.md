# tpd: a native Wayland desktop environment for macOS

> **Superseded in part** by `2026-12-04-nested-hyprland.md` (plan B): the desktop is Omarchy's
> Hyprland, nested in the Linux VM as one fullscreen client of tpd, and tpd becomes the thin host
> (display, input, login, the VM). That plan replaces the decisions on paradigm, native and macOS
> apps, the application lanes and milestones M6/M7 below. Takeover, session, probes, the
> performance rule and the development harness stay valid.

## Problem

The macOS window manager does not fit a keyboard-driven tiling workflow. The goal is a tiling
Wayland desktop on Apple Silicon that replaces the macOS desktop entirely (no Finder, Dock, menu
bar, loginwindow or WindowServer pixel is ever drawn) and runs Linux applications.

- **Display server and compositor are ours and native**: tpd runs directly on macOS, owns the
  panel (IOMFB), the GPU (Metal) and input. No VM is involved in anything you see.
- **Linux applications run in one headless Linux VM**: no desktop of its own; each app's window
  is forwarded over Wayland and appears in tpd as an ordinary native window (the ChromeOS/Crostini
  model).
- **No performance hit, ever.** Nothing tpd adds may cost CPU, GPU, memory bandwidth, latency or
  battery that the same work costs natively: an idle desktop wakes nothing, frames are drawn only
  when something changed, and the Linux lane must reach native-equivalent rendering and display
  paths (GPU through Venus, zero-copy buffers) rather than accept the VM's overhead. Where the
  current implementation still pays a cost, it is listed as a gap to close, not a trade-off.
- **Hyprland is not a goal** (superseded: plan B runs Omarchy's Hyprland nested in the VM; tpd's
  own tiling stays only until that is proven).
- **Reuse Linux programs wherever possible.** The shell (bar, launcher, notifications,
  terminal) is existing Linux Wayland software (waybar, fuzzel, mako, foot, …), unchanged in the
  Linux VM or recompiled for macOS, not tpd-specific clients. tpd's job is to speak the protocols
  those programs expect (layer-shell, xdg-output, foreign-toplevel, ext-workspace, data-device,
  …) and to behave like a Linux compositor towards clients: evdev keycodes, xkeyboard-config
  keymaps, `BTN_*` buttons. Where macOS has no Linux equivalent underneath (libinput, DRM), tpd
  translates the native source into the same semantics.
- **macOS apps are a bonus**, not a requirement (superseded: plan B drops them).

## Decisions

| Decision | Choice |
|---|---|
| Paradigm | Keyboard-driven tiling (dwindle/master), workspaces, keybinds, layer-shell shell; Hyprland-like UX, implemented by tpd. Superseded: Hyprland nested in the VM (plan B) |
| Takeover depth | Replace WindowServer and loginwindow; tpd is the display server from boot |
| Linux apps | One headless Linux VM (libkrun) started at login; app windows forwarded to tpd with waypipe over vsock; launching an app from tpd runs it in the VM transparently |
| Native apps | Optional: Wayland clients compiled for macOS run natively in tpd. Superseded: Linux apps only (plan B) |
| macOS apps | Dropped (plan B) |
| Development | macOS guest VMs driven by our own Virtualization.framework harness |
| Language | Rust, Smithay for the Wayland protocol layer |

## Architecture

```mermaid
flowchart TB
  subgraph Boot["launchd system domain"]
    D["tpd (replaces com.apple.WindowServer + loginwindow jobs)"]
  end
  subgraph tpd
    O["Output backend"]
    I["Input backend"]
    R["Renderer: headless Metal into IOSurfaces"]
    W["Wayland core: Smithay"]
    LY["Layout engine: Hyprland semantics"]
  end
  G["Greeter (Wayland client, PAM)"] --> W
  SH["Shell: waybar, fuzzel, mako, foot (Linux programs, unchanged)"] --> W
  VM["Linux VM (headless, libkrun): Linux apps, windows via waypipe over vsock; GPU Venus on KosmicKrisp"] --> W
  NA["Optional: Wayland apps compiled for macOS"] -.-> W
  MB["Bonus: Mac app bridge"] -.-> W
  O --- R --- W --- I
  W --- LY
```

### tpd daemon

One Rust process started by launchd at boot. Owns the displays, input devices, the Wayland
socket and the session lifecycle (the greetd/logind role). Research findings:
`docs/research/2026-12-04-findings.md`.

### Backends

Output and input sit behind one backend trait so the compositor, layout engine and shell are
identical everywhere.

| Backend | Output | Input | Used in |
|---|---|---|---|
| `nested` | window on the host macOS desktop | window events | host, fast iteration |
| `iomfb` | IOMobileFramebuffer page flips (`IOMobileFramebufferOpen` on the `IOMobileFramebuffer` service, then `SwapBegin`/`SwapSetLayer`/`SwapEnd` via the `dlopen`ed framework), vsync notifications | IOHIDManager (shared open, Input Monitoring TCC grant, tpd as its own launchd job; P4) + MultitouchSupport on hardware, xkbcommon with bundled xkeyboard-config | real hardware and the VM guest (`AppleParavirtDisplay` is an IOMFB subclass; proven by P1) |

P1 settled the guest display path: `iomfb` works in the VM, so there is no `stream` backend and
no `CAWindowServer` route. Results: `docs/probes/p1-iomfb.md`.

### Rendering and buffers

- Smithay (`default-features = false`, `wayland_frontend` + `desktop`) on the pure-Rust
  wayland-backend (kqueue on macOS); our own Metal `Renderer`/`Frame` implementation, running in
  tpd itself (P2: a launchd daemon gets the Metal device without WindowServer).
- Output: render into display-sized IOSurface-backed textures, present with IOMFB swaps paced by
  IOMFB vsync notifications; `SwapEnd` does not block (P2), so pacing and buffer release are tpd's
  job.
- `wl_shm` for software clients (`shm_open(SHM_ANON)` on Darwin).
- Zero-copy client buffers: an IOSurface protocol modelled on Owl's `zowl_iosurface_v1`, passing
  IOSurfaces as Mach send rights (`IOSurfaceCreateMachPort`), synchronized with
  `MTLSharedEvent`. The Darwin counterpart of `linux-dmabuf`.

### Session and boot

- Machine policy: Reduced Security boot policy, SIP disabled, boot-arg
  `amfi_get_out_of_my_way=1` (P5: the console user can only be written by a process with
  loginwindow's configd entitlement, which AMFI refuses an ad-hoc signature otherwise).
  `tpdvm/guest/takeover.sh on|off` sets and reverts the whole policy.
- `com.apple.WindowServer` and `com.apple.loginwindow` disabled with `launchctl disable system/…`
  (state persists on the data volume); tpd installed as a LaunchDaemon. P3: with the sticky
  disable WindowServer never starts (it is launched on demand through its Mach services, not at
  load), the guest ran 10 minutes without a panic, and `launchctl enable` + reboot restores Aqua
  cleanly. A non-sticky boot job running `bootout` is also stable, but WindowServer and
  loginwindow have already started by the time it runs (~5 s after kernel start).
- Userspace watchdog: no watchdog panic in any P3 run in the guest (`watchdogd` not running). It
  stays a real-hardware risk (M6), where Wawona saw the panics.
- WindowServer-hosted services tpd must provide: without WindowServer the guest busy-loops
  (`AppleVirtualPlatformHIDBridge` ~190% CPU retrying `com.apple.iohideventsystem`, launchd ~87%,
  `audiomxd` ~74%, `configd` ~49%). Hosting the HID event system belongs to M2/P4.
- Login is greetd-shaped (P5, `docs/probes/p5-session.md`): tpd serves greetd's IPC protocol to a
  greeter running as `nobody` (`tpd-greeter`, or any greetd greeter) and runs `tpd-session`, a
  root helper: PAM through `/etc/pam.d/tpd` (Apple's sshd stack: `pam_opendirectory`,
  `pam_launchd`), a new audit session, the `user/<uid>` launchd domain (session type
  Background), the console user published to configd, Aqua-only Apple agents that system daemons
  need loaded as Background agents, then an exec'd agent as the user that unlocks (or on the
  first login creates) the login keychain and runs every program tpd starts. There is no
  `gui/<uid>` domain: that one is created only by loginwindow.
- TCC grants (ListenEvent for tpd, and grants apps need) are pre-seeded in the golden image;
  without a GUI session TCC denies silently instead of prompting.
- Authorization prompts: tpd later provides the SecurityAgent service with a Wayland UI.
- Escape hatch: a boot-arg or held key at boot restores WindowServer; SSH always on; Recovery
  can delete the launchd disable state.

### Application lanes

1. **Linux apps (primary)**: one headless Linux VM (Alpine) that `tpd-linux` runs through
   libkrun's C API, booted at login. Inside, one `waypipe server` serves the VM's Wayland display
   and forwards every client over vsock to a `waypipe` client next to tpd (waypipe-darwin with
   a shm patch), so every app window is an individual tpd window; tpd's keybinds launch apps in
   the VM through `tpd-linux exec`. Apps install without root through multi-user Nix in the VM
   (`nix profile add nixpkgs#…`); the registry pins nixpkgs to the GPU drivers' revision, so apps
   and drivers share one glibc. The home directory is to be shared from macOS (virtiofs) so
   apps see the user's files. GPU: libkrun's virtio-gpu with Venus only, executed by
   virglrenderer 1.3.0 (macOS patches of startergo's tap and OmacVM, render server as a thread)
   on KosmicKrisp, Mesa's Vulkan driver on Metal, patched for transform feedback and RGB32 texel
   buffers. The guest's Mesa (Venus + Zink, no software renderer) comes from Nix with its own
   patches (third_party/README.md) and is linked to `/run/opengl-driver`: Vulkan 1.4 and OpenGL
   4.6 / ES 3.2 run on the Apple GPU ("zink Vulkan 1.4(Virtio-GPU Venus (Apple M4 Pro)
   (MESA_KOSMICKRISP))"), and GL textures export as dma-bufs (Metal heaps on the host). Apps
   present through Vulkan WSI into wl_shm buffers (`MESA_VK_WSI_DEBUG=sw`), since tpd takes no
   dma-bufs. Clipboard and drag-and-drop need a small bridge between tpd and the VM. libkrun's
   rutabaga cross-domain Wayland channel (zero-copy, ChromeOS style) replaces waypipe's copies
   (plan B).
2. **Shell**: waybar, fuzzel, mako and foot, unchanged, in the Linux VM; tpd implements the
   protocols they use (layer-shell, xdg-output, ext-workspace, foreign-toplevel). A lock screen
   and the greeter are tpd's own.
3. **Wayland apps compiled for macOS (optional)**: libwayland + epoll-shim, Qt6 qtwayland
   (macOS is an allowed platform), terminals and small C clients. GTK4 needs its Darwin Wayland
   gate patched. Toolchain recipes from Wawona's `wwn-toolchain`.
4. **macOS apps (bonus)**: a WindowServer kept alive but parked, or a headless one rendering into
   CGVirtualDisplay displays, captured as IOSurfaces and composited by tpd.

### Open performance gaps

Against the no-performance-hit rule, measured or known as of M5:

- Linux apps render on the Apple GPU, but each presented frame is copied twice: Vulkan WSI reads
  it back into a wl_shm buffer in the VM, and waypipe copies that to tpd. Zero-copy needs
  rutabaga cross-domain and IOSurface import in tpd. Measured against a headless weston in a
  dev VM (no waypipe): an idle Ghostty (blinking cursor, OpenGL 4.6 through Zink) costs ~1.5% CPU
  on the host and 0% in the guest; on llvmpipe in tpd it kept the VM at ~13%.
- Development only: tpd in a macOS guest reaches the host's Linux VM through TCP relays; on one
  Mac (M6) the vsock sockets connect directly.

Closed: frames are drawn on demand (tpd idles at 0.0% CPU); the console session (login screen
and user) stops the audiomxd/launchd/configd retry loops (~110% CPU before).

## Development harness: `tpdvm`

A Swift package in `tpdvm/` on Virtualization.framework: the `tpdvm` host CLI, the `tpd-guestd`
guest agent and the `TPDWire` frame protocol they share. Golden-image runbook:
`docs/m0-golden.md`.

| Command | Purpose |
|---|---|
| `tpdvm ipsw` | download the latest restore image the host supports into `~/.tpd/ipsw` |
| `tpdvm create <name> --ipsw <file>` | install a macOS guest into `~/.tpd/vms/<name>` |
| `tpdvm run <name> [--recovery] [--headless] [--clone]` | boot in a window (or headless); `--clone` boots a throwaway APFS clone deleted on stop |
| `tpdvm exec <name> -- <cmd>` | run a command as root in the guest through tpd-guestd over vsock; streams output, returns its exit status |
| `tpdvm clone <src> <dst>` / `rm` / `list` | clone (disk, aux storage, hardware model, config; fresh machine ID and MAC), delete, list |
| `tpdvm test <scenario>` | planned with the probes: boot clone, run a probe, capture frames, assert, tear down |

Golden provisioning is a runbook plus `guest/provision.sh` (run through `tpdvm exec`): Setup
Assistant and `csrutil disable` in Recovery are done by hand once per golden image.

Devices: `VZMacOSVirtualMachine`; `VZMacGraphicsDeviceConfiguration` (guest Metal, recovery and
IOMFB display); `VZMacKeyboardConfiguration` + `VZMacTrackpadConfiguration` (guest HID through
`AppleVirtualPlatformHIDBridge`); `VZVirtioSocketDevice` for control (guest AF_VSOCK; blocking
I/O and frames of at most 64 KiB because of a macOS 26 guest bug past ~5 MiB on non-blocking
writes); the read-only share `~/.tpd/share` automounted at `/Volumes/My Shared Files`.

No serial console: a macOS 27.2 guest writes nothing to a `VZVirtioConsoleDevice` serial port,
even with `boot-args="-v serial=3"`. Crash diagnosis goes through the guest disk instead: panic
reports and `log show` survive a reboot and are read with `tpdvm exec`.

Budget: at most two macOS guests run at once, so one test guest plus one spare. macOS guests
have no nested virtualization, so libkrun runs on the host and waypipe reaches the guest's tpd
over the network. Prior art to read: Tart `Sources/tart/VM.swift` and `Platform/Darwin.swift`.

## Milestones

| # | Milestone | Proves |
|---|---|---|
| M0 ✅ | `tpdvm` boots a golden guest: SIP off, SSH, vsock exec, clone reset | harness |
| P | Probes in the guest (below) | the takeover premises |
| M1 ✅ | tpd shows Wayland windows: minimal compositor on the `iomfb` backend in the guest, a Wayland client on screen (`docs/milestones/m1.md`) | Wayland core + output |
| M2 ✅ | Input: keyboard and pointer into tpd and its clients (`docs/milestones/m2.md`) | input path (P4) |
| M3 ✅ | Usable session: tiling, workspaces, keybinds; the bar, launcher, notifications and terminal are waybar, fuzzel, mako and foot (`docs/milestones/m3.md`) | the desktop |
| M4 ✅ | Linux VM lane: headless libkrun VM, Firefox from the VM as a tpd window via waypipe. During development libkrun runs on the host (macOS guests have no nested virtualization) and waypipe reaches the guest's tpd over the network (`docs/milestones/m4.md`) | Linux apps |
| M5 ✅ | Boot straight into tpd: LaunchDaemon, WindowServer/loginwindow removed, greeter login into `user/<uid>` (`docs/milestones/m5.md`) | takeover from boot (P3, P5) |
| M6 | Real hardware: `iomfb` + IOHID on a dedicated Mac: modes, hotplug, brightness, sleep. Core in plan B (stage 4), together with cross-domain buffers imported as IOSurfaces | bare metal |
| M7 | Mac app bridge: dropped (plan B) | — |

### Probes

Each probe is a small root LaunchDaemon in a fresh clone, so its result decides the design.

| Probe | Does | Decides |
|---|---|---|
| P1 ✅ | open the IOMobileFramebuffer service, swap a BGRA IOSurface onto layer 0 (`probe-iomfb`) | `iomfb` in the guest: works with and without WindowServer, no entitlement, no root needed |
| P2 ✅ | Metal render into IOSurface-backed textures from a launchd job, presented via IOMFB (`probe-metal`) | renderer in tpd: works as a daemon and as a user, with and without WindowServer; swaps need vsync pacing |
| P3 ✅ (guest) | boot without WindowServer 10+ minutes, both a non-sticky boot-time `bootout` and the sticky `launchctl disable`; re-enable and reboot | sticky disable: WindowServer never starts, no panic in 10 min, Aqua returns cleanly; non-sticky: stable, but WindowServer starts briefly first. No watchdog panic in the guest; the guest busy-loops without `com.apple.iohideventsystem` (P4). Results: `docs/probes/p3-no-windowserver.md` |
| P4 ✅ | input without WindowServer (`docs/probes/p4-input.md`) | IOHIDManager from tpd's own launchd job with a seeded ListenEvent grant; USB keyboard/pointer in the VM (the Mac keyboard/trackpad bridge needs WindowServer's `com.apple.iohideventsystem`) |
| P5 ✅ | PAM login through `/etc/pam.d/tpd`, `user/<uid>` session, keychain unlock (`docs/probes/p5-session.md`) | session bootstrap: works; the console user needs `amfi_get_out_of_my_way=1`, and Aqua-only agents daemons depend on are loaded as Background agents |
| P6 | on real hardware (a macOS guest cannot nest a VM): start a libkrun Linux VM from a process with WindowServer gone and forward one Wayland client over waypipe | Linux VM lane works without WindowServer |

## Prior art

Wawona (MIT, Rust) ships a per-session takeover ("Desktop Mode B / Classic"): from a running Aqua
session it covers the kernel watchdog, unloads WindowServer, and runs unmodified weston/niri on a
userspace DRM shim injected with `DYLD_INSERT_LIBRARIES`, presenting through `framebufferd`.
Logout restores Aqua. Its constraints differ from tpd's (App Store app first, unmodified Linux
compositors, GUI-only setup), but its incidents apply directly:

- Older builds unloaded WindowServer at login; this was removed after kernel panics around the
  watchdog and Aqua restore (2026-08-20, 2026-08-23).
- Their rule: never use sticky `launchctl disable` / `unload -w` on WindowServer ("same restore
  panic class"). P3 ran exactly that disable/enable cycle in the guest without a panic; real
  hardware still has to repeat it (M6).
- `iowatchdog-tools` (Path B sticky disable ACK) is the known way to cover the watchdog.
- Their planned "Path C" (WindowServer alive but parked, panel owned by the compositor, Cocoa apps
  still talk to WindowServer) is the shape of tpd's M6 Mac app bridge.

MacWSBootingGuide is the reference IOMFB call sequence; Owl is the reference IOSurface buffer
protocol; the Asahi DCP driver is the ground truth for display hardware.
