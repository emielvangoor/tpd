//! The guest's keyboard and pointer: two virtio-input devices that the window's events feed.
//!
//! The pointer is absolute, like QEMU's tablet: the guest sees where the Mac's cursor is in the
//! window rather than relative motion, so there is no pointer capture and no acceleration to
//! disagree about. libinput takes an absolute device with BTN_LEFT for a mouse.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};

use crate::keymap;
use crate::krun::{self, InputEvent};

// linux/input-event-codes.h
const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const EV_REP: u16 = 0x14;
const SYN_REPORT: u16 = 0;
const REP_DELAY: u16 = 0;
const REP_PERIOD: u16 = 1;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const REL_WHEEL_HI_RES: u16 = 0x0b;
const REL_HWHEEL_HI_RES: u16 = 0x0c;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BUS_VIRTUAL: u16 = 0x06;

/// The events a device has produced that the guest has not read yet, and a pipe that is readable
/// while that may be so. libkrun polls the pipe level-triggered and never reads it; `pop` drains it
/// once the queue is empty. Pushing and draining happen under the queue's lock, so a push that
/// races a drain either lands in the queue before the drain (and the drain's caller sees it) or
/// writes its byte after the drain (and the pipe is readable again): no wakeup is lost, and a
/// reader that has caught up is not woken.
struct Queue {
    events: Mutex<VecDeque<InputEvent>>,
    wake_read: OwnedFd,
    wake_write: OwnedFd,
}

impl Queue {
    fn new() -> Result<Self> {
        let mut fds = [0; 2];
        ensure!(
            unsafe { libc::pipe(fds.as_mut_ptr()) } == 0,
            "pipe: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: pipe(2) returned two new descriptors that nothing else owns.
        let (wake_read, wake_write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        for fd in [&wake_read, &wake_write] {
            let fd = fd.as_raw_fd();
            ensure!(
                unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } == 0
                    && unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == 0,
                "fcntl: {}",
                std::io::Error::last_os_error()
            );
        }
        Ok(Self {
            events: Mutex::default(),
            wake_read,
            wake_write,
        })
    }

    fn push(&self, events: impl IntoIterator<Item = InputEvent>) {
        let mut queue = self.events.lock().expect("input queue lock");
        queue.extend(events);
        // A full pipe is already readable, so a failed write loses nothing.
        unsafe { libc::write(self.wake_write.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
    }

    fn pop(&self) -> Option<InputEvent> {
        let mut queue = self.events.lock().expect("input queue lock");
        let event = queue.pop_front();
        if event.is_none() {
            let mut sink = [0u8; 64];
            while unsafe { libc::read(self.wake_read.as_raw_fd(), sink.as_mut_ptr().cast(), sink.len()) } > 0 {}
        }
        event
    }
}

/// One virtio-input device: what it is (answers to the guest driver's queries) and its event queue.
pub struct Device {
    name: &'static str,
    product: u16,
    /// The event codes the device can produce per event type; EV_SYN is implicit.
    capabilities: Vec<(u16, Vec<u16>)>,
    /// The absolute axes: (code, maximum); the minimum is 0.
    axes: Vec<(u16, u32)>,
    queue: Queue,
}

impl Device {
    fn keyboard() -> Result<Self> {
        Ok(Self {
            name: "tpd keyboard",
            product: 1,
            capabilities: vec![
                (EV_KEY, keymap::KEYS.iter().map(|&(_, linux)| linux).collect()),
                // The guest repeats held keys itself (the Mac's repeats are dropped); this tells
                // the guest's input layer to.
                (EV_REP, vec![REP_DELAY, REP_PERIOD]),
            ],
            axes: vec![],
            queue: Queue::new()?,
        })
    }

    /// A pointer over a `width`x`height` display. No input properties: QEMU's tablet sets none
    /// either (INPUT_PROP_DIRECT would make libinput treat it as a touchscreen).
    fn pointer(width: u32, height: u32) -> Result<Self> {
        Ok(Self {
            name: "tpd pointer",
            product: 2,
            capabilities: vec![
                (EV_KEY, vec![BTN_LEFT, BTN_RIGHT, BTN_MIDDLE]),
                (EV_REL, vec![REL_HWHEEL, REL_WHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES]),
                (EV_ABS, vec![ABS_X, ABS_Y]),
            ],
            axes: vec![(ABS_X, width - 1), (ABS_Y, height - 1)],
            queue: Queue::new()?,
        })
    }

    /// Queues `events` as one batch: the guest acts on them at the SYN_REPORT that ends it.
    fn send(&self, events: &[(u16, u16, i32)]) {
        if events.is_empty() {
            return;
        }
        let report = (EV_SYN, SYN_REPORT, 0);
        self.queue.push(
            events
                .iter()
                .copied()
                .chain([report])
                .map(|(type_, code, value)| InputEvent {
                    type_,
                    code,
                    value: value as u32,
                }),
        );
    }

    /// Writes the capability bitmap of `event_type` (a bit per event code; per event type for type
    /// 0, as EVIOCGBIT(0) answers) into `bitmap`, which is zeroed; returns its length in bytes,
    /// trailing zero bytes cut.
    fn capability_bitmap(&self, event_type: u8, bitmap: &mut [u8]) -> usize {
        let mut length = 0;
        let mut set = |code: u16| {
            let byte = code as usize / 8;
            bitmap[byte] |= 1 << (code % 8);
            length = length.max(byte + 1);
        };
        if event_type == EV_SYN as u8 {
            set(EV_SYN);
            self.capabilities.iter().for_each(|&(type_, _)| set(type_));
        } else if let Some((_, codes)) = self.capabilities.iter().find(|&&(type_, _)| type_ == event_type as u16) {
            codes.iter().for_each(|&code| set(code));
        }
        length
    }

    fn axis_max(&self, code: u16) -> Option<u32> {
        self.axes.iter().find(|&&(axis, _)| axis == code).map(|&(_, max)| max)
    }

    /// Adds the device to `vm`. libkrun's config and event halves each own a reference to it (their
    /// `destroy` releases it); the caller keeps this one to feed it.
    fn register(self, vm: &krun::Vm) -> Result<Arc<Self>> {
        let device = Arc::new(self);
        let reference = || Arc::into_raw(device.clone()).cast::<c_void>();
        vm.input_device(
            &krun::InputConfig {
                features: krun::INPUT_CONFIG_FEATURE_QUERY,
                create_userdata: reference(),
                create: Some(krun::adopt_userdata),
                vtable: krun::InputConfigVtable {
                    destroy: Some(destroy),
                    query_device_name: Some(query_device_name),
                    query_serial_name: Some(query_serial_name),
                    query_device_ids: Some(query_device_ids),
                    query_event_capabilities: Some(query_event_capabilities),
                    query_abs_info: Some(query_abs_info),
                    query_properties: Some(query_properties),
                },
            },
            &krun::InputEventProvider {
                features: krun::INPUT_EVENT_PROVIDER_FEATURE_QUEUE,
                create_userdata: reference(),
                create: Some(krun::adopt_userdata),
                vtable: krun::InputEventProviderVtable {
                    destroy: Some(destroy),
                    get_ready_efd: Some(get_ready_efd),
                    next_event: Some(next_event),
                },
            },
        )?;
        Ok(device)
    }
}

/// SAFETY of the callbacks: `instance` is the reference to the `Device` that `register` gave
/// libkrun, which keeps it valid until `destroy`, and their buffers are valid for the lengths
/// libkrun passes.
fn device<'a>(instance: *mut c_void) -> &'a Device {
    unsafe { &*instance.cast::<Device>() }
}

unsafe extern "C" fn destroy(instance: *mut c_void) -> i32 {
    drop(unsafe { Arc::from_raw(instance.cast::<Device>()) });
    0
}

unsafe extern "C" fn query_device_name(instance: *mut c_void, name_buf: *mut u8, name_buf_len: usize) -> i32 {
    let name = device(instance).name.as_bytes();
    let length = name.len().min(name_buf_len);
    unsafe { std::ptr::copy_nonoverlapping(name.as_ptr(), name_buf, length) };
    length as i32
}

unsafe extern "C" fn query_serial_name(_: *mut c_void, _: *mut u8, _: usize) -> i32 {
    0
}

unsafe extern "C" fn query_device_ids(instance: *mut c_void, ids: *mut krun::InputDeviceIds) -> i32 {
    unsafe {
        *ids = krun::InputDeviceIds {
            bustype: BUS_VIRTUAL,
            vendor: 0,
            product: device(instance).product,
            version: 1,
        };
    }
    0
}

unsafe extern "C" fn query_event_capabilities(
    instance: *mut c_void,
    event_type: u8,
    bitmap_buf: *mut u8,
    bitmap_buf_len: usize,
) -> i32 {
    let bitmap = unsafe { std::slice::from_raw_parts_mut(bitmap_buf, bitmap_buf_len) };
    device(instance).capability_bitmap(event_type, bitmap) as i32
}

unsafe extern "C" fn query_abs_info(instance: *mut c_void, abs_axis: u8, abs_info: *mut krun::InputAbsInfo) -> i32 {
    let Some(max) = device(instance).axis_max(abs_axis as u16) else {
        return krun::INPUT_ERR_INVALID_PARAM;
    };
    unsafe {
        *abs_info = krun::InputAbsInfo {
            min: 0,
            max,
            fuzz: 0,
            flat: 0,
            res: 0,
        }
    };
    0
}

unsafe extern "C" fn query_properties(_: *mut c_void, _: *mut u8, _: usize) -> i32 {
    0
}

unsafe extern "C" fn get_ready_efd(instance: *mut c_void) -> i32 {
    device(instance).queue.wake_read.as_raw_fd()
}

unsafe extern "C" fn next_event(instance: *mut c_void, out_event: *mut InputEvent) -> i32 {
    match device(instance).queue.pop() {
        Some(event) => {
            unsafe { *out_event = event };
            1
        }
        None => 0,
    }
}

/// Where an event happened in the window's content view, in points with AppKit's bottom-left origin.
#[derive(Clone, Copy, Debug)]
pub struct Location {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Location {
    fn inside(self) -> bool {
        (0.0..=self.width).contains(&self.x) && (0.0..=self.height).contains(&self.y)
    }

    /// The position on a device whose axes run 0..=`max_x` left to right and 0..=`max_y` top to
    /// bottom: the pixel under the point, since libinput scales a value by the axis's `max + 1`
    /// values (rounding to 0..=max put points up to a logical pixel short). A drag that leaves
    /// the window clamps to its edge.
    fn on_axes(self, max_x: u32, max_y: u32) -> (i32, i32) {
        let axis = |position: f64, extent: f64, max: u32| {
            ((position / extent).clamp(0.0, 1.0) * (max + 1) as f64).floor().min(max as f64) as i32
        };
        (
            axis(self.x, self.width, max_x),
            axis(self.height - self.y, self.height, max_y),
        )
    }
}

/// The keys the guest believes are down, so that none stays down when the window loses focus
/// (Cmd+Tab: the key-up goes to the other app).
pub struct Keyboard {
    device: Arc<Device>,
    down: BTreeSet<u16>,
}

impl Keyboard {
    pub fn register(vm: &krun::Vm) -> Result<Self> {
        Ok(Self::new(Device::keyboard()?.register(vm)?))
    }

    fn new(device: Arc<Device>) -> Self {
        Self {
            device,
            down: BTreeSet::new(),
        }
    }

    fn set(&mut self, key: u16, pressed: bool) {
        // Key-ups of keys pressed before the window had focus (the Return that started us) and
        // repeated downs are not the guest's business.
        let changed = if pressed {
            self.down.insert(key)
        } else {
            self.down.remove(&key)
        };
        if changed {
            self.device.send(&[(EV_KEY, key, pressed as i32)]);
        }
    }

    /// A keyDown or keyUp event of a non-modifier key (not an autorepeat).
    pub fn key(&mut self, mac_keycode: u16, pressed: bool) {
        if let Some(key) = keymap::linux_key(mac_keycode) {
            self.set(key, pressed);
        }
    }

    /// A flagsChanged event: a modifier key moved, or Caps Lock toggled. AppKit reports Caps Lock's
    /// state, not its travel, so each toggle is a tap and the guest's lock follows the Mac's.
    pub fn flags_changed(&mut self, mac_keycode: u16, modifier_flags: usize) {
        if mac_keycode == keymap::CAPS_LOCK {
            if let Some(key) = keymap::linux_key(mac_keycode) {
                self.set(key, true);
                self.set(key, false);
            }
        } else if let Some((key, pressed)) = keymap::modifier(mac_keycode, modifier_flags) {
            self.set(key, pressed);
        }
    }

    pub fn release_all(&mut self) {
        for key in std::mem::take(&mut self.down) {
            self.device.send(&[(EV_KEY, key, 0)]);
        }
    }
}

/// Wheel units per detent: REL_WHEEL_HI_RES counts 1/120 of a detent.
const HI_RES_PER_DETENT: f64 = 120.0;
/// A trackpad or smooth-scrolling mouse reports points; this many are a detent.
const POINTS_PER_DETENT: f64 = 40.0;

/// One scroll axis: converts scrolled detents into the hi-res units and whole detents evdev wants,
/// carrying what is left over.
#[derive(Default)]
struct Wheel {
    hi_res_fraction: f64,
    hi_res_since_detent: i32,
}

impl Wheel {
    /// (hi-res units, whole detents) to send for a scroll of `detents` (fractional, signed).
    fn scroll(&mut self, detents: f64) -> (i32, i32) {
        let exact = self.hi_res_fraction + detents * HI_RES_PER_DETENT;
        let hi_res = exact.trunc();
        self.hi_res_fraction = exact - hi_res;
        self.hi_res_since_detent += hi_res as i32;
        let whole = self.hi_res_since_detent / HI_RES_PER_DETENT as i32;
        self.hi_res_since_detent -= whole * HI_RES_PER_DETENT as i32;
        (hi_res as i32, whole)
    }
}

/// The buttons the guest believes are down, for the same reason as `Keyboard`, and the scroll state.
pub struct Pointer {
    device: Arc<Device>,
    max: (u32, u32),
    buttons_down: [bool; 3],
    wheels: [Wheel; 2],
}

impl Pointer {
    pub fn register(vm: &krun::Vm, width: u32, height: u32) -> Result<Self> {
        Ok(Self::new(Device::pointer(width, height)?.register(vm)?))
    }

    fn new(device: Arc<Device>) -> Self {
        let max = |code| device.axis_max(code).expect("a pointer has both axes");
        let max = (max(ABS_X), max(ABS_Y));
        Self {
            device,
            max,
            buttons_down: [false; 3],
            wheels: Default::default(),
        }
    }

    fn position(&self, at: Location) -> [(u16, u16, i32); 2] {
        let (x, y) = at.on_axes(self.max.0, self.max.1);
        [(EV_ABS, ABS_X, x), (EV_ABS, ABS_Y, y)]
    }

    /// The cursor moved (or dragged). Motion outside the window is the Mac's own business unless a
    /// button is held, when the guest's drag goes on.
    pub fn moved(&mut self, at: Location) {
        if at.inside() || self.buttons_down.contains(&true) {
            self.device.send(&self.position(at));
        }
    }

    /// A button went down or up; `number` is NSEvent's buttonNumber (0 left, 1 right, 2 middle;
    /// others are not forwarded). A press in the title bar is the window's; a release always
    /// reaches a guest that saw the press.
    pub fn button(&mut self, number: usize, pressed: bool, at: Location) {
        let (Some(&code), Some(down)) = (
            [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE].get(number),
            self.buttons_down.get_mut(number),
        ) else {
            return;
        };
        if pressed && !at.inside() || *down == pressed {
            return;
        }
        *down = pressed;
        let [x, y] = self.position(at);
        self.device.send(&[x, y, (EV_KEY, code, pressed as i32)]);
    }

    /// A scroll of `dx`, `dy` (AppKit's scrollingDelta; `precise` ones are points, others lines).
    /// AppKit's x grows leftwards and y upwards; evdev's REL_HWHEEL grows rightwards.
    pub fn scroll(&mut self, dx: f64, dy: f64, precise: bool, at: Location) {
        if !at.inside() {
            return;
        }
        let per_unit = if precise { 1.0 / POINTS_PER_DETENT } else { 1.0 };
        let [wheel_x, wheel_y] = &mut self.wheels;
        let (x_hi_res, x_whole) = wheel_x.scroll(-dx * per_unit);
        let (y_hi_res, y_whole) = wheel_y.scroll(dy * per_unit);
        // The kernel's order: the hi-res event of a detent comes before its whole one.
        let events: Vec<_> = [
            (REL_HWHEEL_HI_RES, x_hi_res),
            (REL_HWHEEL, x_whole),
            (REL_WHEEL_HI_RES, y_hi_res),
            (REL_WHEEL, y_whole),
        ]
        .into_iter()
        .filter(|&(_, value)| value != 0)
        .map(|(code, value)| (EV_REL, code, value))
        .collect();
        self.device.send(&events);
    }

    pub fn release_all(&mut self) {
        for (number, down) in self.buttons_down.into_iter().enumerate() {
            if down {
                self.buttons_down[number] = false;
                self.device
                    .send(&[(EV_KEY, [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE][number], 0)]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(device: &Device) -> Vec<(u16, u16, i32)> {
        std::iter::from_fn(|| device.queue.pop())
            .map(|event| (event.type_, event.code, event.value as i32))
            .collect()
    }

    fn readable(device: &Device) -> bool {
        let mut fd = libc::pollfd {
            fd: device.queue.wake_read.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut fd, 1, 0) == 1 }
    }

    const SYN: (u16, u16, i32) = (EV_SYN, SYN_REPORT, 0);

    fn at(x: f64, y: f64) -> Location {
        Location {
            x,
            y,
            width: 1440.0,
            height: 900.0,
        }
    }

    #[test]
    fn pipe_is_readable_exactly_while_events_wait() {
        let device = Device::keyboard().unwrap();
        assert!(!readable(&device));
        device.send(&[(EV_KEY, 30, 1)]);
        device.send(&[(EV_KEY, 30, 0)]);
        assert!(readable(&device));
        assert_eq!(device.queue.pop().map(|event| event.code), Some(30));
        // Level-triggered: still readable until the queue is found empty.
        assert!(readable(&device));
        assert_eq!(drain(&device), [SYN, (EV_KEY, 30, 0), SYN]);
        assert!(!readable(&device));
        device.send(&[(EV_KEY, 31, 1)]);
        assert!(readable(&device), "a push after a drain wakes the reader again");
        assert_eq!(drain(&device), [(EV_KEY, 31, 1), SYN]);
    }

    #[test]
    fn a_full_pipe_still_drains() {
        let device = Device::keyboard().unwrap();
        // Far more pushes than a pipe holds bytes.
        for _ in 0..100_000 {
            device.queue.push([InputEvent {
                type_: EV_SYN,
                code: SYN_REPORT,
                value: 0,
            }]);
        }
        assert_eq!(drain(&device).len(), 100_000);
        assert!(!readable(&device));
    }

    #[test]
    fn pushes_from_another_thread_are_never_missed() {
        let device = Arc::new(Device::keyboard().unwrap());
        let producer = {
            let device = device.clone();
            std::thread::spawn(move || (0..10_000).for_each(|i| device.send(&[(EV_KEY, 30, i % 2)])))
        };
        let mut seen = 0;
        while seen < 20_000 {
            if readable(&device) {
                seen += drain(&device).len();
            }
        }
        producer.join().unwrap();
        assert!(!readable(&device));
        assert!(device.queue.pop().is_none());
    }

    #[test]
    fn keyboard_capabilities() {
        let device = Device::keyboard().unwrap();
        let mut bitmap = [0u8; 128];
        assert_eq!(device.capability_bitmap(EV_SYN as u8, &mut bitmap), 3);
        assert_eq!(bitmap[0], 0b11, "EV_SYN, EV_KEY");
        assert_eq!(bitmap[2], 0b1_0000, "EV_REP");
        let mut bitmap = [0u8; 128];
        // The highest key is F20 = 190: byte 23.
        assert_eq!(device.capability_bitmap(EV_KEY as u8, &mut bitmap), 24);
        assert_ne!(bitmap[30 / 8] & (1 << (30 % 8)), 0, "KEY_A");
        let mut bitmap = [0u8; 128];
        assert_eq!(device.capability_bitmap(EV_REP as u8, &mut bitmap), 1);
        assert_eq!(device.capability_bitmap(EV_ABS as u8, &mut bitmap), 0, "no axes");
    }

    #[test]
    fn pointer_capabilities() {
        let device = Device::pointer(2880, 1800).unwrap();
        let mut bitmap = [0u8; 128];
        assert_eq!(device.capability_bitmap(EV_KEY as u8, &mut bitmap), 0x112 / 8 + 1);
        assert_eq!(bitmap[0x110 / 8], 0b111, "BTN_LEFT starts a byte");
        let mut bitmap = [0u8; 128];
        assert_eq!(device.capability_bitmap(EV_ABS as u8, &mut bitmap), 1);
        assert_eq!(bitmap[0], 0b11);
        assert_eq!(device.axis_max(ABS_X), Some(2879));
        assert_eq!(device.axis_max(ABS_Y), Some(1799));
        assert_eq!(device.axis_max(2), None);
    }

    #[test]
    fn locations_map_with_flipped_y_and_clamp() {
        // AppKit's origin is the bottom left; the axes' is the top left.
        assert_eq!(at(0.0, 900.0).on_axes(2879, 1799), (0, 0));
        assert_eq!(at(1440.0, 0.0).on_axes(2879, 1799), (2879, 1799));
        assert_eq!(at(720.0, 450.0).on_axes(2879, 1799), (1440, 900));
        assert_eq!(at(360.0, 675.0).on_axes(2879, 1799), (720, 450));
        // Lands on the guest's logical (1080, 778) at scale 2, not one pixel short.
        assert_eq!(at(1080.0, 122.0).on_axes(2879, 1799), (2160, 1556));
        // A drag out of the window pins to the edge.
        assert_eq!(at(-30.0, 1000.0).on_axes(2879, 1799), (0, 0));
        assert_eq!(at(5000.0, -5.0).on_axes(2879, 1799), (2879, 1799));
        assert!(at(1440.0, 900.0).inside());
        assert!(!at(-0.5, 10.0).inside());
    }

    #[test]
    fn pointer_presses_only_inside_and_releases_anywhere() {
        let device = Arc::new(Device::pointer(2880, 1800).unwrap());
        let mut pointer = Pointer::new(device.clone());
        pointer.moved(at(-10.0, 10.0));
        pointer.button(0, true, at(10.0, 905.0)); // title bar
        assert_eq!(drain(&device), []);
        pointer.button(0, true, at(0.0, 900.0));
        assert_eq!(
            drain(&device),
            [(EV_ABS, ABS_X, 0), (EV_ABS, ABS_Y, 0), (EV_KEY, BTN_LEFT, 1), SYN]
        );
        pointer.moved(at(1500.0, 450.0)); // dragging out of the window
        assert_eq!(drain(&device), [(EV_ABS, ABS_X, 2879), (EV_ABS, ABS_Y, 900), SYN]);
        pointer.button(0, false, at(1500.0, 450.0));
        assert_eq!(
            drain(&device),
            [(EV_ABS, ABS_X, 2879), (EV_ABS, ABS_Y, 900), (EV_KEY, BTN_LEFT, 0), SYN]
        );
        pointer.button(0, false, at(1.0, 1.0)); // the release of a press the guest never saw
        pointer.button(3, true, at(1.0, 1.0)); // back button
        assert_eq!(drain(&device), []);
        pointer.button(2, true, at(1.0, 1.0));
        drain(&device);
        pointer.release_all();
        assert_eq!(drain(&device), [(EV_KEY, BTN_MIDDLE, 0), SYN]);
    }

    #[test]
    fn wheel_carries_fractions_into_detents() {
        let mut wheel = Wheel::default();
        assert_eq!(wheel.scroll(1.0), (120, 1));
        assert_eq!(wheel.scroll(-2.0), (-240, -2));
        // A quarter of a detent four times: the whole detent arrives with the fourth.
        for _ in 0..3 {
            assert_eq!(wheel.scroll(0.25), (30, 0));
        }
        assert_eq!(wheel.scroll(0.25), (30, 1));
        // Fractions of a hi-res unit are carried too.
        let total: i32 = (0..5).map(|_| wheel.scroll(0.004).0).sum();
        assert_eq!(total, 2, "5 x 0.48 hi-res units");
    }

    #[test]
    fn scroll_directions_and_precision() {
        let device = Arc::new(Device::pointer(2880, 1800).unwrap());
        let mut pointer = Pointer::new(device.clone());
        pointer.scroll(0.0, 1.0, false, at(100.0, 100.0));
        assert_eq!(
            drain(&device),
            [(EV_REL, REL_WHEEL_HI_RES, 120), (EV_REL, REL_WHEEL, 1), SYN]
        );
        // AppKit's positive x is leftwards.
        pointer.scroll(2.0, 0.0, false, at(100.0, 100.0));
        assert_eq!(
            drain(&device),
            [(EV_REL, REL_HWHEEL_HI_RES, -240), (EV_REL, REL_HWHEEL, -2), SYN]
        );
        pointer.scroll(0.0, -10.0, true, at(100.0, 100.0));
        assert_eq!(drain(&device), [(EV_REL, REL_WHEEL_HI_RES, -30), SYN]);
        pointer.scroll(0.0, 1.0, false, at(-1.0, 100.0));
        assert_eq!(drain(&device), []);
    }

    #[test]
    fn keyboard_forwards_each_transition_once_and_releases_all() {
        let device = Arc::new(Device::keyboard().unwrap());
        let mut keyboard = Keyboard::new(device.clone());
        keyboard.key(0x24, false); // the Return that started us
        keyboard.key(0x00, true);
        keyboard.key(0x00, true);
        keyboard.key(0x00, false);
        keyboard.key(0x3F, true); // Fn
        assert_eq!(drain(&device), [(EV_KEY, 30, 1), SYN, (EV_KEY, 30, 0), SYN]);
        keyboard.flags_changed(0x37, 0x8); // Command down
        keyboard.key(0x08, true); // C
        keyboard.flags_changed(0x38, 0x2); // Shift down
        drain(&device);
        keyboard.release_all();
        assert_eq!(
            drain(&device),
            [(EV_KEY, 42, 0), SYN, (EV_KEY, 46, 0), SYN, (EV_KEY, 125, 0), SYN]
        );
        keyboard.release_all();
        assert_eq!(drain(&device), []);
    }

    #[test]
    fn caps_lock_is_a_tap() {
        let device = Arc::new(Device::keyboard().unwrap());
        let mut keyboard = Keyboard::new(device.clone());
        keyboard.flags_changed(keymap::CAPS_LOCK, 0x1_0000);
        assert_eq!(drain(&device), [(EV_KEY, 58, 1), SYN, (EV_KEY, 58, 0), SYN]);
    }
}
