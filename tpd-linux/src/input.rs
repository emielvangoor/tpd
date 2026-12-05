//! The guest's input: three virtio-input devices (a keyboard, an absolute pointer and a relative
//! mouse) that the display server's events feed.
//!
//! The absolute pointer is for a window of the test viewer, like QEMU's tablet: the guest sees
//! where the Mac's cursor is in the window rather than relative motion, so there is no pointer
//! capture and no acceleration to disagree about. libinput takes an absolute device with BTN_LEFT
//! for a mouse. The relative mouse is for a display that owns the pointer (tpd's IOHID input).

use std::collections::VecDeque;
use std::ffi::c_void;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};

use crate::keymap;
use crate::krun::{self, InputEvent};

// linux/input-event-codes.h
pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const EV_REP: u16 = 0x14;
pub const SYN_REPORT: u16 = 0;
const REP_DELAY: u16 = 0;
const REP_PERIOD: u16 = 1;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
pub const REL_HWHEEL: u16 = 0x06;
pub const REL_WHEEL: u16 = 0x08;
pub const REL_WHEEL_HI_RES: u16 = 0x0b;
pub const REL_HWHEEL_HI_RES: u16 = 0x0c;
pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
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
        let waiting = queue.len();
        queue.extend(events);
        if queue.len() == waiting {
            return;
        }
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
pub struct InputDevice {
    name: &'static str,
    product: u16,
    /// The event codes the device can produce per event type; EV_SYN is implicit.
    capabilities: Vec<(u16, Vec<u16>)>,
    /// The absolute axes: (code, maximum); the minimum is 0.
    axes: Vec<(u16, u32)>,
    queue: Queue,
}

impl InputDevice {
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

    /// A relative mouse with a wheel; a pointer that moves by deltas, as a trackpad or mouse does.
    fn mouse() -> Result<Self> {
        Ok(Self {
            name: "tpd mouse",
            product: 3,
            capabilities: vec![
                (EV_KEY, vec![BTN_LEFT, BTN_RIGHT, BTN_MIDDLE]),
                (
                    EV_REL,
                    vec![REL_X, REL_Y, REL_HWHEEL, REL_WHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES],
                ),
            ],
            axes: vec![],
            queue: Queue::new()?,
        })
    }

    /// Queues `events`, which carry their own EV_SYN/SYN_REPORT batch ends.
    fn push(&self, events: impl IntoIterator<Item = InputEvent>) {
        self.queue.push(events);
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

/// SAFETY of the callbacks: `instance` is the reference to the `InputDevice` that `register` gave
/// libkrun, which keeps it valid until `destroy`, and their buffers are valid for the lengths
/// libkrun passes.
fn device<'a>(instance: *mut c_void) -> &'a InputDevice {
    unsafe { &*instance.cast::<InputDevice>() }
}

unsafe extern "C" fn destroy(instance: *mut c_void) -> i32 {
    drop(unsafe { Arc::from_raw(instance.cast::<InputDevice>()) });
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

/// The VM's input devices, fed by the display server's events.
pub struct Devices {
    keyboard: Arc<InputDevice>,
    pointer: Arc<InputDevice>,
    mouse: Arc<InputDevice>,
}

impl Devices {
    /// Adds the devices to `vm`; the pointer's axes span a `width`x`height` display.
    pub fn register(vm: &krun::Vm, width: u32, height: u32) -> Result<Self> {
        Ok(Self {
            keyboard: InputDevice::keyboard()?.register(vm)?,
            pointer: InputDevice::pointer(width, height)?.register(vm)?,
            mouse: InputDevice::mouse()?.register(vm)?,
        })
    }

    /// Queues each event on the device it names, in order per device, waking each device's reader
    /// once.
    pub fn dispatch(&self, events: &[tpd_display::InputEvent]) {
        for (device, target) in [
            (tpd_display::Device::Keyboard, &self.keyboard),
            (tpd_display::Device::Pointer, &self.pointer),
            (tpd_display::Device::Mouse, &self.mouse),
        ] {
            target.push(
                events
                    .iter()
                    .filter(|event| event.device == device)
                    .map(|event| InputEvent {
                        type_: event.kind,
                        code: event.code,
                        value: event.value as u32,
                    }),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drain(device: &InputDevice) -> Vec<(u16, u16, i32)> {
        std::iter::from_fn(|| device.queue.pop())
            .map(|event| (event.type_, event.code, event.value as i32))
            .collect()
    }

    fn readable(device: &InputDevice) -> bool {
        let mut fd = libc::pollfd {
            fd: device.queue.wake_read.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        unsafe { libc::poll(&mut fd, 1, 0) == 1 }
    }

    const SYN: (u16, u16, i32) = (EV_SYN, SYN_REPORT, 0);

    /// Queues `events` as one batch, as the display server's clients do.
    fn send(device: &InputDevice, events: &[(u16, u16, i32)]) {
        device.push(
            events
                .iter()
                .copied()
                .chain([SYN])
                .map(|(type_, code, value)| InputEvent {
                    type_,
                    code,
                    value: value as u32,
                }),
        );
    }

    #[test]
    fn pipe_is_readable_exactly_while_events_wait() {
        let device = InputDevice::keyboard().unwrap();
        assert!(!readable(&device));
        send(&device, &[(EV_KEY, 30, 1)]);
        send(&device, &[(EV_KEY, 30, 0)]);
        assert!(readable(&device));
        assert_eq!(device.queue.pop().map(|event| event.code), Some(30));
        // Level-triggered: still readable until the queue is found empty.
        assert!(readable(&device));
        assert_eq!(drain(&device), [SYN, (EV_KEY, 30, 0), SYN]);
        assert!(!readable(&device));
        send(&device, &[(EV_KEY, 31, 1)]);
        assert!(readable(&device), "a push after a drain wakes the reader again");
        assert_eq!(drain(&device), [(EV_KEY, 31, 1), SYN]);
    }

    #[test]
    fn pushing_nothing_wakes_nobody() {
        let device = InputDevice::keyboard().unwrap();
        device.push([]);
        assert!(!readable(&device));
    }

    #[test]
    fn a_full_pipe_still_drains() {
        let device = InputDevice::keyboard().unwrap();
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
        let device = Arc::new(InputDevice::keyboard().unwrap());
        let producer = {
            let device = device.clone();
            std::thread::spawn(move || (0..10_000).for_each(|i| send(&device, &[(EV_KEY, 30, i % 2)])))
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
        let device = InputDevice::keyboard().unwrap();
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
        let device = InputDevice::pointer(2880, 1800).unwrap();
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
    fn mouse_is_relative_with_buttons_and_wheels() {
        let device = InputDevice::mouse().unwrap();
        let mut bitmap = [0u8; 128];
        assert_eq!(device.capability_bitmap(EV_SYN as u8, &mut bitmap), 1);
        assert_eq!(bitmap[0], 0b111, "EV_SYN, EV_KEY, EV_REL");
        let mut bitmap = [0u8; 128];
        assert_eq!(device.capability_bitmap(EV_REL as u8, &mut bitmap), 2);
        // REL_X, REL_Y, REL_HWHEEL | REL_WHEEL, REL_WHEEL_HI_RES, REL_HWHEEL_HI_RES
        assert_eq!(bitmap[..2], [0b0100_0011, 0b0001_1001]);
        let mut bitmap = [0u8; 128];
        assert_eq!(device.capability_bitmap(EV_KEY as u8, &mut bitmap), 0x112 / 8 + 1);
        assert_eq!(bitmap[0x110 / 8], 0b111, "BTN_LEFT, BTN_RIGHT, BTN_MIDDLE");
        let mut bitmap = [0u8; 128];
        assert_eq!(
            device.capability_bitmap(EV_ABS as u8, &mut bitmap),
            0,
            "no axes: libinput sees a mouse"
        );
        assert_eq!(device.axis_max(ABS_X), None);
    }

    #[test]
    fn events_reach_the_device_they_name_in_order() {
        let (keyboard, pointer, mouse) = (
            Arc::new(InputDevice::keyboard().unwrap()),
            Arc::new(InputDevice::pointer(2880, 1800).unwrap()),
            Arc::new(InputDevice::mouse().unwrap()),
        );
        let devices = Devices {
            keyboard: keyboard.clone(),
            pointer: pointer.clone(),
            mouse: mouse.clone(),
        };
        let event = |device, kind, code, value| tpd_display::InputEvent {
            device,
            kind,
            code,
            value,
        };
        use tpd_display::Device::{Keyboard, Mouse, Pointer};
        devices.dispatch(&[
            event(Mouse, EV_REL, REL_X, -5),
            event(Keyboard, EV_KEY, 30, 1),
            event(Mouse, EV_REL, REL_Y, 7),
            event(Mouse, EV_SYN, SYN_REPORT, 0),
            event(Keyboard, EV_SYN, SYN_REPORT, 0),
        ]);
        assert_eq!(drain(&keyboard), [(EV_KEY, 30, 1), SYN]);
        assert_eq!(drain(&mouse), [(EV_REL, REL_X, -5), (EV_REL, REL_Y, 7), SYN]);
        assert!(!readable(&pointer), "a device nothing is addressed to is not woken");
        devices.dispatch(&[
            event(Pointer, EV_ABS, ABS_X, 2879),
            event(Pointer, EV_SYN, SYN_REPORT, 0),
        ]);
        assert_eq!(drain(&pointer), [(EV_ABS, ABS_X, 2879), SYN]);
    }
}
