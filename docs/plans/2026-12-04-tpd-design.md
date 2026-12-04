# tpd: a native Wayland desktop environment for macOS

## Problem

The macOS window manager does not fit a keyboard-driven tiling workflow. The goal is an
Omarchy/Hyprland-class desktop running natively on Apple Silicon, replacing the macOS
desktop entirely: no Finder, Dock, menu bar, loginwindow or WindowServer pixel is ever drawn.

Wayland is the plumbing: by speaking the protocol we inherit toolkits (GTK4, Qt6), terminals,
bars and launchers, and spend our effort on the display server and the experience.

## Decisions

| Decision | Choice |
|---|---|
| Paradigm | Omarchy/Hyprland semantics: dwindle/master tiling, workspaces, keybinds, layer-shell shell |
| Takeover depth | Replace WindowServer and loginwindow; tpd is the display server from boot |
| App support | Linux/Wayland apps first; macOS apps via a bridge in a later phase |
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
  SH["Shell: bar, launcher, notifications, lock (Rust, smithay-client-toolkit)"] --> W
  NA["Darwin-native Wayland apps"] --> W
  VM["Linux VM: libkrun, waypipe over vsock, Venus to MoltenVK"] --> W
  MB["Mac app bridge: headless WindowServer to CGVirtualDisplay"] -.-> W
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
| `iomfb` | IOMobileFramebuffer page flips (`IOMobileFramebufferOpen` on the `IOMobileFramebuffer` service, then `SwapBegin`/`SwapSetLayer`/`SwapEnd` via the `dlopen`ed framework), vsync notifications | IOHIDManager (seized) + MultitouchSupport, xkbcommon | real hardware and the VM guest (`AppleParavirtDisplay` is an IOMFB subclass; proven by P1) |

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

- Machine policy: Reduced Security boot policy, SIP disabled.
- `com.apple.WindowServer` and `com.apple.loginwindow` disabled with `launchctl disable system/…`
  (state persists on the data volume); tpd installed as a LaunchDaemon.
- Userspace watchdog: tpd satisfies the WindowServer check-in (or the watchdog is disabled, see
  Wawona `iowatchdog-tools`); otherwise the kernel panics.
- Greeter is a Wayland client; tpd authenticates through `/etc/pam.d/tpd` (Apple's sshd stack:
  `pam_opendirectory`, `pam_launchd`), which creates `user/<uid>`. There is no `gui/<uid>`
  domain: that one is created only by loginwindow.
- In the user session tpd unlocks the login keychain (`SecKeychainUnlock` with the PAM
  password), sets `WAYLAND_DISPLAY` and starts the shell.
- TCC grants (ListenEvent for tpd, and grants apps need) are pre-seeded in the golden image;
  without a GUI session TCC denies silently instead of prompting.
- Authorization prompts: tpd later provides the SecurityAgent service with a Wayland UI.
- Escape hatch: a boot-arg or held key at boot restores WindowServer; SSH always on; Recovery
  can delete the launchd disable state.

### Application lanes

1. **Darwin-native Wayland clients**: libwayland + epoll-shim, Qt6 qtwayland (macOS is an
   allowed platform), terminals and C clients such as mako. GTK4 needs its Darwin Wayland gate
   patched. Toolchain recipes from Wawona's `wwn-toolchain`.
2. **Own shell**: bar, launcher, notifications and lock written in Rust on
   smithay-client-toolkit, because waybar and walker have no Darwin ports.
3. **Linux binaries**: krunkit/libkrun on the host; `waypipe` (Darwin port: `waypipe-darwin` or
   Wawona `wwn-waypipe`) bridged through krunkit's `virtio-vsock,socketURL=` unix socket into
   tpd; GPU via Venus to MoltenVK (krunkit ≥ 1.3.2, libkrun ≥ 1.19.6, patched guest Mesa).
   libkrun's rutabaga cross-domain Wayland channel is an experiment for later.
4. **macOS apps** (later phase): a headless WindowServer rendering into CGVirtualDisplay
   displays, captured as IOSurfaces and composited by tpd, with input injected back.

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
| M0 | `tpdvm` boots a golden guest: SIP off, SSH, vsock exec, clone reset | harness |
| P | Probes in the guest with WindowServer + loginwindow disabled (below) | the takeover premises |
| M1 | tpd `nested` on host: a terminal running, dwindle tiling, workspaces, keybinds | Wayland core + layout |
| M2 | tpd as LaunchDaemon in the guest, `iomfb` backend, headless Metal, greeter login into `user/<uid>` | takeover from boot |
| M3 | own bar, launcher and notifications via layer-shell; hyprland-style config file | Omarchy feel |
| M4 | Firefox from an Arch guest via krunkit + waypipe | Linux binary lane |
| M5 | `iomfb` + IOHID backends on a dedicated Mac: modes, hotplug, brightness, trackpad | bare metal |
| M6 | Mac app bridge | macOS apps |

### Probes

Each probe is a small root LaunchDaemon in a fresh clone, so its result decides the design.

| Probe | Does | Decides |
|---|---|---|
| P1 ✅ | open the IOMobileFramebuffer service, swap a BGRA IOSurface onto layer 0 (`probe-iomfb`) | `iomfb` in the guest: works with and without WindowServer, no entitlement, no root needed |
| P2 ✅ | Metal render into IOSurface-backed textures from a launchd job, presented via IOMFB (`probe-metal`) | renderer in tpd: works as a daemon and as a user, with and without WindowServer; swaps need vsync pacing |
| P3 | boot with WindowServer disabled and run 10 minutes; cover the kernel watchdog from boot (tpd checks in as the WindowServer job, or `iowatchdog-tools` Path B armed before WindowServer would start); then reboot with WindowServer re-enabled and confirm Aqua returns cleanly | watchdog strategy and safe enable/disable |
| P4 | IOHIDManager seize of the guest keyboard/trackpad with a pre-seeded ListenEvent grant | guest input path |
| P5 | PAM login through `/etc/pam.d/tpd`, `user/<uid>` session, keychain unlock | session bootstrap |

## Prior art

Wawona (MIT, Rust) ships a per-session takeover ("Desktop Mode B / Classic"): from a running Aqua
session it covers the kernel watchdog, unloads WindowServer, and runs unmodified weston/niri on a
userspace DRM shim injected with `DYLD_INSERT_LIBRARIES`, presenting through `framebufferd`.
Logout restores Aqua. Its constraints differ from tpd's (App Store app first, unmodified Linux
compositors, GUI-only setup), but its incidents apply directly:

- Older builds unloaded WindowServer at login; this was removed after kernel panics around the
  watchdog and Aqua restore (2026-08-20, 2026-08-23).
- Their rule: never use sticky `launchctl disable` / `unload -w` on WindowServer ("same restore
  panic class"). tpd's boot design uses exactly that, so P3 must prove the disable/enable cycle
  in the VM before any real hardware.
- `iowatchdog-tools` (Path B sticky disable ACK) is the known way to cover the watchdog.
- Their planned "Path C" (WindowServer alive but parked, panel owned by the compositor, Cocoa apps
  still talk to WindowServer) is the shape of tpd's M6 Mac app bridge.

MacWSBootingGuide is the reference IOMFB call sequence; Owl is the reference IOSurface buffer
protocol; the Asahi DCP driver is the ground truth for display hardware.
