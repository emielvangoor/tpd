//! The Linux VM's display and input.
//!
//! With a `[linux]` config section tpd offers the panel to the VM runner (`tpd-linux run
//! --display`) through `tpd-display`: three panel-sized surfaces the runner draws the guest's
//! scanouts into. While a session runs and the VM has handed over a frame, the panel shows the
//! VM's surfaces directly (no compositing) and IOHID events go to the VM's virtio-input devices.
//! Before login and after logout tpd composites its own Wayland clients (the greeter) as usual.

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_int};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use objc2_core_foundation::CFRetained;
use objc2_io_surface::IOSurfaceRef;
use smithay::reexports::calloop::LoopHandle;
use smithay::reexports::calloop::channel::{self, Event};
use tpd_display::{Device, DisplayConfig, InputEvent as VmInput, SURFACES, Server, ServerEvent};
use tracing::{info, warn};

use crate::config::Linux;
use crate::input::InputEvent;
use crate::iomfb::Framebuffer;
use crate::login::log_output;
use crate::state::Tpd;

/// The launchd Mach service tpd serves the display on (`MachServices` in tpd's plist).
const SERVICE: &str = "dev.tpd.display";
const TPD_LINUX: &str = "/usr/local/bin/tpd-linux";
/// Ends the session's Hyprland. `start-hyprland` is its watchdog and restarts a killed Hyprland,
/// so it goes first; the bracket keeps the pattern from matching the shell that runs it.
const STOP_DESKTOP: &str = "pkill -f '[s]tart-hyprland'; pkill -x Hyprland";

// MARK: surfaces

/// Who holds which of the display's surfaces on the server's side; the client has every other.
///
/// A swap latches at the next vsync and tpd paces swaps one refresh apart, so when a swap is
/// issued the one before it has latched, and the surface shown by the swap before that is off
/// the panel: that one is handed back. The client thus always has a surface to draw into while
/// one is shown and one is leaving.
#[derive(Debug, Default, PartialEq, Eq)]
struct Frames {
    /// The newest frame handed over and not shown yet.
    pending: Option<usize>,
    /// What the last swap put on the panel (`None` after a composited frame).
    shown: Option<usize>,
    /// Shown by the swap before the last: off the panel once the last swap has latched.
    leaving: Option<usize>,
}

impl Frames {
    /// The client handed over `surface`; returns what goes back right away: a frame nothing
    /// shows (`show` is false), or the older pending frame a newer one replaces.
    fn handed_over(&mut self, surface: usize, show: bool) -> Vec<usize> {
        if !show {
            return vec![surface];
        }
        self.pending.replace(surface).into_iter().collect()
    }

    /// A swap to `to` was issued (`None`: tpd's own composited frame); returns what is off the
    /// panel now, including a pending frame that is never shown.
    fn swapped(&mut self, to: Option<usize>) -> Vec<usize> {
        let mut released: Vec<usize> = self.leaving.take().into_iter().collect();
        if to.is_none() {
            released.extend(self.pending.take());
        }
        self.leaving = std::mem::replace(&mut self.shown, to);
        released
    }

    fn has_frame(&self) -> bool {
        self.shown.is_some() || self.pending.is_some()
    }

    /// Something is on the panel or still leaving it, and only more swaps hand it back.
    fn holds(&self) -> bool {
        self.shown.is_some() || self.leaving.is_some()
    }
}

// MARK: input

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_REL: u16 = 2;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;
const REL_X: u16 = 0;
const REL_Y: u16 = 1;
const REL_WHEEL: u16 = 8;
const REL_WHEEL_HI_RES: u16 = 0x0b;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const KEY_BACKSPACE: u32 = 14;
const KEY_LEFTCTRL: u32 = 29;
const KEY_RIGHTCTRL: u32 = 97;
const KEY_LEFTALT: u32 = 56;
const KEY_RIGHTALT: u32 = 100;
/// The kernel takes at most this many supplementary groups (setgroups(2)); initgroups(3) cuts
/// the list there too.
const NGROUPS_MAX: usize = 16;
/// REL_WHEEL_HI_RES units per wheel detent.
const DETENT: f64 = 120.0;

/// What the VM is sent for one IOHID event.
#[derive(Debug, Default, PartialEq, Eq)]
struct Translation {
    events: Vec<VmInput>,
    /// The event was tpd's logout binding (Ctrl+Alt+Backspace); `events` release what was held.
    logout: bool,
}

/// IOHID events as the evdev events of the VM's virtio-input devices.
///
/// Remembers what the VM believes is down, so a key or button that goes up is only reported if
/// it went down here, and so everything can be let go when the VM stops being shown.
struct Translator {
    /// Panel size in pixels: the absolute pointer's range.
    width: u32,
    height: u32,
    keys: HashSet<u32>,
    buttons: HashSet<u16>,
    /// Backspace presses taken as logout: their release is swallowed too.
    intercepted: HashSet<u32>,
    /// Fractions of a pixel the integer relative motion left over.
    remainder: (f64, f64),
    /// Hi-res wheel units not yet reported as whole detents.
    wheel: i32,
}

fn batch(device: Device, mut events: Vec<(u16, u16, i32)>) -> Vec<VmInput> {
    events.push((EV_SYN, SYN_REPORT, 0));
    events
        .into_iter()
        .map(|(kind, code, value)| VmInput { device, kind, code, value })
        .collect()
}

impl Translator {
    fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            intercepted: HashSet::new(),
            remainder: (0.0, 0.0),
            wheel: 0,
        }
    }

    /// Key release events for everything held, in one batch per device.
    fn release_all(&mut self) -> Vec<VmInput> {
        let mut keys: Vec<u32> = self.keys.drain().collect();
        keys.sort_unstable();
        let mut buttons: Vec<u16> = self.buttons.drain().collect();
        buttons.sort_unstable();
        let mut events = Vec::new();
        if !keys.is_empty() {
            events.extend(batch(
                Device::Keyboard,
                keys.into_iter().map(|key| (EV_KEY, key as u16, 0)).collect(),
            ));
        }
        if !buttons.is_empty() {
            events.extend(batch(
                Device::Mouse,
                buttons.into_iter().map(|button| (EV_KEY, button, 0)).collect(),
            ));
        }
        events
    }

    fn reset(&mut self) {
        *self = Self::new(self.width, self.height);
    }

    fn translate(&mut self, event: InputEvent) -> Translation {
        let events = match event {
            InputEvent::Key { code, pressed } => return self.key(code, pressed),
            InputEvent::Button { button, pressed } => {
                let code = match button {
                    1 => BTN_LEFT,
                    2 => BTN_RIGHT,
                    3 => BTN_MIDDLE,
                    _ => return Translation::default(),
                };
                // Devices may report a button in several elements.
                let changed = if pressed { self.buttons.insert(code) } else { self.buttons.remove(&code) };
                if !changed {
                    return Translation::default();
                }
                batch(Device::Mouse, vec![(EV_KEY, code, i32::from(pressed))])
            }
            InputEvent::PointerRelative { dx, dy } => {
                self.remainder.0 += dx;
                self.remainder.1 += dy;
                let (x, y) = (self.remainder.0.round(), self.remainder.1.round());
                self.remainder = (self.remainder.0 - x, self.remainder.1 - y);
                let moves: Vec<_> = [(REL_X, x), (REL_Y, y)]
                    .into_iter()
                    .filter(|&(_, delta)| delta != 0.0)
                    .map(|(code, delta)| (EV_REL, code, delta as i32))
                    .collect();
                if moves.is_empty() {
                    return Translation::default();
                }
                batch(Device::Mouse, moves)
            }
            InputEvent::Scroll { vertical } => {
                let hi_res = (vertical * DETENT).round() as i32;
                if hi_res == 0 {
                    return Translation::default();
                }
                self.wheel += hi_res;
                let detents = self.wheel / DETENT as i32;
                self.wheel -= detents * DETENT as i32;
                let mut wheel = vec![(EV_REL, REL_WHEEL_HI_RES, hi_res)];
                if detents != 0 {
                    wheel.push((EV_REL, REL_WHEEL, detents));
                }
                batch(Device::Mouse, wheel)
            }
            InputEvent::PointerAbsolute { x, y } => {
                let axis = |fraction: Option<f64>, size: u32, code| {
                    fraction.map(|f| (EV_ABS, code, (f * (size - 1) as f64).round() as i32))
                };
                let position: Vec<_> = [axis(x, self.width, ABS_X), axis(y, self.height, ABS_Y)]
                    .into_iter()
                    .flatten()
                    .collect();
                if position.is_empty() {
                    return Translation::default();
                }
                batch(Device::Pointer, position)
            }
        };
        Translation { events, logout: false }
    }

    fn key(&mut self, code: u32, pressed: bool) -> Translation {
        if !pressed && self.intercepted.remove(&code) {
            return Translation::default();
        }
        let changed = if pressed { self.keys.insert(code) } else { self.keys.remove(&code) };
        if !changed {
            return Translation::default();
        }
        let down = |keys: [u32; 2]| keys.iter().any(|key| self.keys.contains(key));
        if pressed && code == KEY_BACKSPACE && down([KEY_LEFTCTRL, KEY_RIGHTCTRL]) && down([KEY_LEFTALT, KEY_RIGHTALT]) {
            // The VM never saw this press; it gets the release of everything else.
            self.keys.remove(&code);
            self.intercepted.insert(code);
            return Translation {
                events: self.release_all(),
                logout: true,
            };
        }
        Translation {
            events: batch(Device::Keyboard, vec![(EV_KEY, code as u16, i32::from(pressed))]),
            logout: false,
        }
    }
}

// MARK: the VM

/// The Mac account that runs the VM.
struct Account {
    user: String,
    uid: libc::uid_t,
    gid: libc::gid_t,
    home: String,
    groups: Vec<libc::gid_t>,
}

impl Account {
    fn lookup(user: &str) -> Result<Self> {
        let name = CString::new(user).context("user name")?;
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buffer = vec![0; 4096];
        let mut found = std::ptr::null_mut();
        let status =
            unsafe { libc::getpwnam_r(name.as_ptr(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found) };
        ensure!(status == 0, "getpwnam {user}: {}", std::io::Error::from_raw_os_error(status));
        ensure!(!found.is_null(), "no account {user:?}");
        ensure!(entry.pw_uid != 0, "the VM does not run as root ({user:?})");

        let mut groups: Vec<c_int> = vec![0; 32];
        loop {
            let mut count = groups.len() as c_int;
            if unsafe { libc::getgrouplist(name.as_ptr(), entry.pw_gid as c_int, groups.as_mut_ptr(), &mut count) } >= 0 {
                groups.truncate(count as usize);
                break;
            }
            ensure!(groups.len() < 4096, "{user:?} is in too many groups");
            groups.resize(groups.len() * 2, 0);
        }
        groups.truncate(NGROUPS_MAX);
        Ok(Self {
            user: user.to_owned(),
            uid: entry.pw_uid,
            gid: entry.pw_gid,
            home: unsafe { CStr::from_ptr(entry.pw_dir) }.to_string_lossy().into_owned(),
            groups: groups.into_iter().map(|group| group as libc::gid_t).collect(),
        })
    }
}

/// The display tpd serves to the VM, and the VM's process.
pub struct Vm {
    server: Server,
    surfaces: Vec<CFRetained<IOSurfaceRef>>,
    account: Account,
    dir: PathBuf,
    connected: bool,
    frames: Frames,
    input: Translator,
}

impl Vm {
    /// Serves the panel on `dev.tpd.display` to the configured user and starts `tpd-linux run`.
    /// The server's events arrive on XPC queues; they are forwarded into tpd's event loop.
    pub fn start(linux: &Linux, framebuffer: &Framebuffer, handle: &LoopHandle<'static, Tpd>) -> Result<Self> {
        let account = Account::lookup(&linux.user)?;
        let (width, height) = (framebuffer.width as u32, framebuffer.height as u32);
        let surfaces = (0..SURFACES)
            .map(|_| framebuffer.make_surface())
            .collect::<Result<Vec<_>>>()?;
        let (sender, events) = channel::channel();
        let server = Server::listen(
            SERVICE,
            account.uid,
            DisplayConfig {
                width,
                height,
                dpi: linux.dpi,
            },
            surfaces.clone(),
            // The loop exiting closes the channel; the process is about to end anyway.
            move |event| drop(sender.send(event)),
        )
        .with_context(|| format!("serve {SERVICE}"))?;
        handle
            .insert_source(events, |event, _, tpd| {
                if let Event::Msg(event) = event {
                    tpd.vm_event(event);
                }
            })
            .map_err(|e| e.error)?;
        let vm = Self {
            server,
            surfaces,
            account,
            dir: linux.dir.clone(),
            connected: false,
            frames: Frames::default(),
            input: Translator::new(width, height),
        };
        vm.run(handle, "tpd-linux", &["run", "--display", SERVICE], |_| {
            warn!("tpd-linux exited: there is no VM until tpd restarts");
        })?;
        Ok(vm)
    }

    /// Starts `tpd-linux args…` as the VM's user; its output goes to tpd's log as `name: line`.
    fn run(
        &self,
        handle: &LoopHandle<'static, Tpd>,
        name: &'static str,
        args: &[&str],
        on_exit: impl FnOnce(&mut Tpd) + 'static,
    ) -> Result<()> {
        let (output, writer) = std::io::pipe()?;
        let errors = writer.try_clone()?;
        let (uid, gid, groups) = (self.account.uid, self.account.gid, self.account.groups.clone());
        let mut command = Command::new(TPD_LINUX);
        command
            .args(args)
            .env_clear()
            .env("HOME", &self.account.home)
            .env("USER", &self.account.user)
            .env("LOGNAME", &self.account.user)
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("TPD_LINUX_DIR", &self.dir)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(errors);
        // SAFETY: only async-signal-safe system calls between fork and exec.
        unsafe {
            command.pre_exec(move || {
                if libc::setgroups(groups.len() as c_int, groups.as_ptr()) == -1
                    || libc::setgid(gid) == -1
                    || libc::setuid(uid) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            })
        };
        command.spawn().with_context(|| format!("start {TPD_LINUX}"))?;
        info!("started: {TPD_LINUX} {}", args.join(" "));
        log_output(handle, name, output, on_exit)
    }

    /// What the server told: returns whether the panel needs a new frame.
    /// `session` is whether a session is running (only then is the VM shown).
    pub fn event(&mut self, event: ServerEvent, session: bool) -> bool {
        match event {
            ServerEvent::Connected => {
                info!("VM display connected");
                self.connected = true;
                self.frames = Frames::default();
                self.input.reset();
                false
            }
            ServerEvent::Frame(surface) => {
                let show = session && self.connected;
                for released in self.frames.handed_over(surface, show) {
                    self.server.release(released);
                }
                show
            }
            ServerEvent::Disconnected => {
                info!("VM display disconnected");
                // Every surface is the server's again; nothing is owed to the client.
                self.connected = false;
                self.frames = Frames::default();
                self.input.reset();
                true
            }
        }
    }

    /// The VM has drawn something to show.
    pub fn shows(&self) -> bool {
        self.connected && self.frames.has_frame()
    }

    /// Swaps in the newest frame the VM handed over, if any, and hands back what that took off
    /// the panel.
    pub fn present(&mut self, framebuffer: &Framebuffer) -> Result<()> {
        let Some(surface) = self.frames.pending.take() else {
            return Ok(());
        };
        if let Err(error) = framebuffer.present(&self.surfaces[surface]) {
            self.server.release(surface);
            return Err(error);
        }
        for released in self.frames.swapped(Some(surface)) {
            self.server.release(released);
        }
        Ok(())
    }

    /// tpd put a composited frame on the panel: the VM's surfaces are off it, or leaving it.
    pub fn composited(&mut self) {
        for released in self.frames.swapped(None) {
            self.server.release(released);
        }
    }

    /// More composited frames are needed to hand back the VM's last surfaces.
    pub fn holds_surfaces(&self) -> bool {
        self.frames.holds()
    }

    /// Sends an IOHID event to the VM; returns whether it was tpd's logout binding.
    pub fn input(&mut self, event: InputEvent) -> bool {
        let translation = self.input.translate(event);
        self.send(&translation.events);
        translation.logout
    }

    fn send(&self, events: &[VmInput]) {
        if !events.is_empty() {
            self.server.input(events);
        }
    }

    /// The session ended: nothing stays pressed in the VM, and its desktop stops so that the next
    /// login starts a fresh one on the VM's display (a Hyprland that outlives its session would
    /// keep the DRM device).
    pub fn session_ended(&mut self, handle: &LoopHandle<'static, Tpd>) {
        let released = self.input.release_all();
        self.send(&released);
        if let Err(error) = self.run(handle, "tpd-linux exec", &["exec", STOP_DESKTOP], |_| {}) {
            warn!("stopping the VM's desktop: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: u16, value: i32) -> VmInput {
        VmInput { device: Device::Keyboard, kind: EV_KEY, code, value }
    }

    fn mouse(kind: u16, code: u16, value: i32) -> VmInput {
        VmInput { device: Device::Mouse, kind, code, value }
    }

    fn syn(device: Device) -> VmInput {
        VmInput { device, kind: EV_SYN, code: SYN_REPORT, value: 0 }
    }

    fn translator() -> Translator {
        Translator::new(2880, 1800)
    }

    #[test]
    fn keys_are_evdev_key_events_ended_by_a_sync() {
        let mut t = translator();
        assert_eq!(t.translate(InputEvent::Key { code: 30, pressed: true }).events, [key(30, 1), syn(Device::Keyboard)]);
        assert_eq!(t.translate(InputEvent::Key { code: 30, pressed: false }).events, [key(30, 0), syn(Device::Keyboard)]);
        // A release without a press, and a press twice: not the VM's business.
        assert!(t.translate(InputEvent::Key { code: 31, pressed: false }).events.is_empty());
        t.translate(InputEvent::Key { code: 32, pressed: true });
        assert!(t.translate(InputEvent::Key { code: 32, pressed: true }).events.is_empty());
    }

    #[test]
    fn relative_motion_carries_its_remainder() {
        let mut t = translator();
        let step = |t: &mut Translator, dx| t.translate(InputEvent::PointerRelative { dx, dy: 0.0 }).events;
        // Binary fractions, so the sums are exact: 0.375, 0.75 (one pixel, -0.25 left), 0.125.
        assert!(step(&mut t, 0.375).is_empty());
        assert_eq!(step(&mut t, 0.375), [mouse(EV_REL, REL_X, 1), syn(Device::Mouse)]);
        assert!(step(&mut t, 0.375).is_empty());
        // 0.125 carried, -1.0 more: -0.875 rounds to -1 and leaves 0.125.
        assert_eq!(step(&mut t, -1.0), [mouse(EV_REL, REL_X, -1), syn(Device::Mouse)]);
        assert_eq!(step(&mut t, 0.875), [mouse(EV_REL, REL_X, 1), syn(Device::Mouse)]);
    }

    #[test]
    fn relative_motion_rounds_and_keeps_the_sign() {
        let mut t = translator();
        let events = t.translate(InputEvent::PointerRelative { dx: -3.0, dy: 7.0 }).events;
        assert_eq!(events, [mouse(EV_REL, REL_X, -3), mouse(EV_REL, REL_Y, 7), syn(Device::Mouse)]);
        let events = t.translate(InputEvent::PointerRelative { dx: 0.0, dy: -2.0 }).events;
        assert_eq!(events, [mouse(EV_REL, REL_Y, -2), syn(Device::Mouse)]);
        assert!(t.translate(InputEvent::PointerRelative { dx: 0.2, dy: -0.2 }).events.is_empty());
    }

    #[test]
    fn hid_buttons_are_evdev_buttons() {
        let mut t = translator();
        for (hid, code) in [(1, BTN_LEFT), (2, BTN_RIGHT), (3, BTN_MIDDLE)] {
            let down = t.translate(InputEvent::Button { button: hid, pressed: true }).events;
            assert_eq!(down, [mouse(EV_KEY, code, 1), syn(Device::Mouse)]);
            let up = t.translate(InputEvent::Button { button: hid, pressed: false }).events;
            assert_eq!(up, [mouse(EV_KEY, code, 0), syn(Device::Mouse)]);
        }
        assert!(t.translate(InputEvent::Button { button: 4, pressed: true }).events.is_empty());
        // Reported twice (two HID elements): once.
        t.translate(InputEvent::Button { button: 1, pressed: true });
        assert!(t.translate(InputEvent::Button { button: 1, pressed: true }).events.is_empty());
    }

    #[test]
    fn scroll_is_hi_res_with_a_wheel_event_per_whole_detent() {
        let mut t = translator();
        let one = t.translate(InputEvent::Scroll { vertical: 1.0 }).events;
        assert_eq!(
            one,
            [mouse(EV_REL, REL_WHEEL_HI_RES, 120), mouse(EV_REL, REL_WHEEL, 1), syn(Device::Mouse)]
        );
        let back = t.translate(InputEvent::Scroll { vertical: -2.0 }).events;
        assert_eq!(
            back,
            [mouse(EV_REL, REL_WHEEL_HI_RES, -240), mouse(EV_REL, REL_WHEEL, -2), syn(Device::Mouse)]
        );
        // Smooth scrolling: hi-res units each time, a detent once 120 have gathered.
        let mut wheel = 0;
        for _ in 0..4 {
            let events = t.translate(InputEvent::Scroll { vertical: 0.3 }).events;
            assert_eq!(events[0], mouse(EV_REL, REL_WHEEL_HI_RES, 36));
            wheel += events.iter().filter(|e| e.code == REL_WHEEL).map(|e| e.value).sum::<i32>();
        }
        assert_eq!(wheel, 1);
    }

    #[test]
    fn absolute_pointer_is_in_panel_pixels() {
        let mut t = translator();
        let both = t.translate(InputEvent::PointerAbsolute { x: Some(1.0), y: Some(0.5) }).events;
        let abs = |code, value| VmInput { device: Device::Pointer, kind: EV_ABS, code, value };
        assert_eq!(both, [abs(ABS_X, 2879), abs(ABS_Y, 900), syn(Device::Pointer)]);
        let only_y = t.translate(InputEvent::PointerAbsolute { x: None, y: Some(0.0) }).events;
        assert_eq!(only_y, [abs(ABS_Y, 0), syn(Device::Pointer)]);
    }

    #[test]
    fn ctrl_alt_backspace_is_logout_and_releases_what_was_held() {
        let mut t = translator();
        t.translate(InputEvent::Key { code: KEY_LEFTCTRL, pressed: true });
        t.translate(InputEvent::Key { code: KEY_LEFTALT, pressed: true });
        t.translate(InputEvent::Button { button: 1, pressed: true });
        let logout = t.translate(InputEvent::Key { code: KEY_BACKSPACE, pressed: true });
        assert!(logout.logout);
        assert_eq!(
            logout.events,
            [
                key(KEY_LEFTCTRL as u16, 0),
                key(KEY_LEFTALT as u16, 0),
                syn(Device::Keyboard),
                mouse(EV_KEY, BTN_LEFT, 0),
                syn(Device::Mouse),
            ]
        );
        // The release of Backspace is tpd's too; nothing is left held.
        assert!(t.translate(InputEvent::Key { code: KEY_BACKSPACE, pressed: false }).events.is_empty());
        assert!(t.release_all().is_empty());
        // Backspace alone is an ordinary key.
        let plain = t.translate(InputEvent::Key { code: KEY_BACKSPACE, pressed: true });
        assert!(!plain.logout);
        assert_eq!(plain.events, [key(KEY_BACKSPACE as u16, 1), syn(Device::Keyboard)]);
    }

    #[test]
    fn a_frame_nothing_shows_goes_straight_back() {
        let mut frames = Frames::default();
        assert_eq!(frames.handed_over(1, false), [1]);
        assert!(!frames.has_frame());
    }

    #[test]
    fn only_the_newest_pending_frame_is_shown() {
        let mut frames = Frames::default();
        assert!(frames.handed_over(0, true).is_empty());
        assert_eq!(frames.handed_over(1, true), [0]);
        assert_eq!(frames.pending, Some(1));
    }

    #[test]
    fn a_surface_goes_back_one_swap_after_the_swap_that_replaced_it() {
        let mut frames = Frames::default();
        // Shown 0, 1, 2, 0: the surface shown two swaps ago goes back at each swap.
        assert!(frames.swapped(Some(0)).is_empty());
        assert!(frames.swapped(Some(1)).is_empty());
        assert_eq!(frames.swapped(Some(2)), [0]);
        assert_eq!(frames.swapped(Some(0)), [1]);
        // Back to compositing: the VM's last surfaces drain over two composited frames.
        assert!(frames.holds());
        assert_eq!(frames.swapped(None), [2]);
        assert!(frames.holds());
        assert_eq!(frames.swapped(None), [0]);
        assert!(!frames.holds());
    }

    #[test]
    fn a_pending_frame_is_never_shown_once_compositing_resumes() {
        let mut frames = Frames::default();
        frames.handed_over(2, true);
        assert!(frames.has_frame());
        assert_eq!(frames.swapped(None), [2]);
        assert!(!frames.has_frame());
    }
}
