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
  SH["Shell: waybar, walker, mako, hyprlock (Darwin builds)"] --> W
  NA["Darwin-native Wayland apps"] --> W
  VM["Linux VM: libkrun, waypipe over vsock, Venus to MoltenVK"] --> W
  MB["Mac app bridge: headless WindowServer to CGVirtualDisplay"] -.-> W
  O --- R --- W --- I
  W --- LY
```

### tpd daemon

One Rust process started by launchd at boot. Owns the displays, input devices, the Wayland
socket and the session lifecycle (the greetd/logind role).

### Backends

Output and input sit behind one backend trait so the compositor, layout engine and shell are
identical everywhere.

| Backend | Output | Input | Used in |
|---|---|---|---|
| `nested` | window on the host macOS desktop | window events | host, fast iteration |
| `stream` | headless Metal to IOSurface, frames over vsock to a host viewer | events from the viewer | macOS guest VM |
| `iomfb` | IOMobileFramebuffer/DCP page flips, vsync callbacks | IOHIDManager + MultitouchSupport, xkbcommon | real hardware |

### Rendering and buffers

- Smithay renderer trait implemented on Metal (direct, or via wgpu).
- `wl_shm` for software clients.
- Zero-copy client buffers: a small protocol passing IOSurface IDs, the Darwin counterpart of
  `linux-dmabuf`.

### Session and boot

- Machine policy: Reduced Security boot policy, SIP disabled.
- `com.apple.WindowServer` and `com.apple.loginwindow` disabled at the launchd level; tpd
  installed as a LaunchDaemon.
- Greeter is a Wayland client; authentication through PAM/OpenDirectory; tpd spawns the user
  session with the user's environment and `WAYLAND_DISPLAY`.
- Escape hatch: a boot-arg or held key at boot restores WindowServer; SSH always on.

### Application lanes

1. **Darwin-native Wayland clients**: foot, GTK4/Qt6 apps, waybar, walker, mako built against
   libwayland for Darwin (Nix on darwin).
2. **Linux binaries**: libkrun on Hypervisor.framework, waypipe over vsock into tpd, GPU via
   Venus to MoltenVK.
3. **macOS apps** (later phase): a headless WindowServer rendering into CGVirtualDisplay
   displays, captured as IOSurfaces and composited by tpd, with input injected back.

## Development harness: `tpdvm`

A Swift CLI on Virtualization.framework, built from day one.

| Command | Purpose |
|---|---|
| `tpdvm create --ipsw <file>` | install a macOS guest |
| `tpdvm golden` | boot to recovery, disable SIP, set Reduced Security, enable SSH, disable WindowServer/loginwindow, install tpd |
| `tpdvm run [--clone]` | boot a fresh APFS clone (`clonefile`) of the golden image |
| `tpdvm view` | host viewer for the `stream` backend: shows frames, forwards input |
| `tpdvm test <scenario>` | boot clone, wait for first frame, capture frames, assert, tear down |

Devices: `VZMacOSVirtualMachine`, paravirtualized graphics (needed for guest Metal and for
recovery), `VZVirtioSocketDevice` for frames/input/control, a virtio console serial port
captured to a log for crash diagnosis, save/restore of VM state for fast resets.

Linux-lane testing in the VM: libkrun runs on the host; waypipe connects to the guest's tpd.

## Milestones

| # | Milestone | Proves |
|---|---|---|
| M0 | `tpdvm` boots a golden guest, SSH, vsock round trip, clone reset | harness |
| M1 | tpd `nested` on host: foot running, dwindle tiling, workspaces, keybinds | Wayland core + layout |
| M2 | tpd as LaunchDaemon in the guest with WindowServer/loginwindow disabled, `stream` backend, headless Metal, greeter login | takeover from boot |
| M3 | waybar, walker, mako via layer-shell; hyprland-style config file | Omarchy feel |
| M4 | Firefox from an Arch guest via libkrun + waypipe | Linux binary lane |
| M5 | `iomfb` + IOHID backends on a dedicated Mac | bare metal |
| M6 | Mac app bridge | macOS apps |

## Research questions

- IOMobileFramebuffer/DCP user-client API on current macOS; Asahi's DCP documentation as map.
- Metal device creation from a LaunchDaemon with WindowServer disabled (host and guest).
- AF_VSOCK support inside a macOS guest; transport choice for `stream`.
- Which system daemons and prompts (SecurityAgent, coreauthd, TCC) expect WindowServer, and
  how tpd provides or replaces them.
- PAM session setup on macOS for a non-loginwindow login.
- Porting status of libwayland, GTK4 and Qt6 Wayland backends to Darwin.
