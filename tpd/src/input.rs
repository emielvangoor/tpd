//! Keyboards and pointers through IOHIDManager (docs/probes/p4-input.md).
//!
//! A dedicated thread runs a CFRunLoop with an IOHIDManager that matches keyboards, mice and
//! pointers, and forwards decoded events to the compositor over a calloop channel. Keys are
//! translated from HID usages to evdev keycodes, which is what xkb keymaps use.
//!
//! TCC gates opening keyboards behind Input Monitoring (kTCCServiceListenEvent) and attributes the
//! request to the responsible process: tpd must run as its own launchd job with that grant.

use std::ffi::c_void;
use std::thread;

use anyhow::{Context, Result, ensure};
use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CFRunLoop, CFString, kCFRunLoopDefaultMode};
use smithay::reexports::calloop::channel::{self, Channel, Sender};
use tracing::info;

/// What tpd needs from a HID value, already decoded.
#[derive(Debug, Clone, Copy)]
pub enum InputEvent {
    /// `code` is an evdev keycode (xkb keycode minus 8).
    Key {
        code: u32,
        pressed: bool,
    },
    /// Absolute pointer position as a fraction of the device range (0..=1).
    PointerAbsolute {
        x: Option<f64>,
        y: Option<f64>,
    },
    PointerRelative {
        dx: f64,
        dy: f64,
    },
    /// `button` is the HID button number (1 = primary).
    Button {
        button: u32,
        pressed: bool,
    },
    /// Wheel detents; positive is away from the user.
    Scroll {
        vertical: f64,
    },
}

type IOHIDManagerRef = *mut c_void;
type IOHIDValueRef = *mut c_void;
type IOHIDElementRef = *mut c_void;
type ValueCallback = extern "C" fn(context: *mut c_void, result: i32, sender: *mut c_void, value: IOHIDValueRef);

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDManagerCreate(allocator: *const c_void, options: u32) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatchingMultiple(manager: IOHIDManagerRef, multiple: &CFArray);
    fn IOHIDManagerRegisterInputValueCallback(manager: IOHIDManagerRef, callback: ValueCallback, context: *mut c_void);
    fn IOHIDManagerScheduleWithRunLoop(manager: IOHIDManagerRef, run_loop: &CFRunLoop, mode: &CFString);
    fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: u32) -> i32;
    fn IOHIDValueGetElement(value: IOHIDValueRef) -> IOHIDElementRef;
    fn IOHIDValueGetIntegerValue(value: IOHIDValueRef) -> isize;
    fn IOHIDElementGetUsagePage(element: IOHIDElementRef) -> u32;
    fn IOHIDElementGetUsage(element: IOHIDElementRef) -> u32;
    fn IOHIDElementGetLogicalMin(element: IOHIDElementRef) -> isize;
    fn IOHIDElementGetLogicalMax(element: IOHIDElementRef) -> isize;
    fn IOHIDElementIsRelative(element: IOHIDElementRef) -> u8;
}

const PAGE_GENERIC_DESKTOP: u32 = 0x01;
const PAGE_KEYBOARD: u32 = 0x07;
const PAGE_BUTTON: u32 = 0x09;
const USAGE_POINTER: u32 = 0x01;
const USAGE_MOUSE: u32 = 0x02;
const USAGE_KEYBOARD: u32 = 0x06;
const USAGE_X: u32 = 0x30;
const USAGE_Y: u32 = 0x31;
const USAGE_WHEEL: u32 = 0x38;

/// Starts the HID thread. Events arrive on the returned channel.
pub fn start() -> Result<Channel<InputEvent>> {
    let (sender, channel) = channel::channel();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    thread::Builder::new()
        .name("tpd-hid".into())
        .spawn(move || match open_manager(sender) {
            Ok(()) => {
                ready_tx.send(Ok(())).expect("main thread waits for the HID thread");
                CFRunLoop::run();
            }
            Err(error) => ready_tx.send(Err(error)).expect("main thread waits for the HID thread"),
        })?;
    ready_rx.recv().context("HID thread exited")??;
    Ok(channel)
}

fn matching(page: u32, usage: u32) -> CFRetained<CFDictionary<CFString, CFNumber>> {
    let keys = [
        &*CFString::from_static_str("DeviceUsagePage"),
        &*CFString::from_static_str("DeviceUsage"),
    ];
    let values = [CFNumber::new_i32(page as i32), CFNumber::new_i32(usage as i32)];
    CFDictionary::from_slices(&keys, &[&*values[0], &*values[1]])
}

fn open_manager(sender: Sender<InputEvent>) -> Result<()> {
    let manager = unsafe { IOHIDManagerCreate(std::ptr::null(), 0) };
    ensure!(!manager.is_null(), "IOHIDManagerCreate failed");
    let criteria = [
        matching(PAGE_GENERIC_DESKTOP, USAGE_KEYBOARD),
        matching(PAGE_GENERIC_DESKTOP, USAGE_MOUSE),
        matching(PAGE_GENERIC_DESKTOP, USAGE_POINTER),
    ];
    let criteria: Vec<&CFDictionary<CFString, CFNumber>> = criteria.iter().map(|c| &**c).collect();
    let array = CFArray::from_objects(&criteria);
    // The manager and the boxed sender live for the rest of the process.
    let context = Box::into_raw(Box::new(sender)).cast::<c_void>();
    unsafe {
        IOHIDManagerSetDeviceMatchingMultiple(manager, array.as_opaque());
        IOHIDManagerRegisterInputValueCallback(manager, on_value, context);
        let run_loop = CFRunLoop::current().context("no current run loop")?;
        IOHIDManagerScheduleWithRunLoop(
            manager,
            &run_loop,
            kCFRunLoopDefaultMode.context("no default run loop mode")?,
        );
        // A shared open: with WindowServer gone nobody else consumes these events, and seizing
        // fails with kIOReturnExclusiveAccess while the kernel's HID event drivers hold the device.
        let opened = IOHIDManagerOpen(manager, 0);
        ensure!(
            opened == 0,
            "IOHIDManagerOpen: {:#010x} (Input Monitoring / ListenEvent TCC denied?)",
            opened as u32
        );
    }
    info!("HID input opened (keyboards, mice, pointers)");
    Ok(())
}

extern "C" fn on_value(context: *mut c_void, _result: i32, _sender: *mut c_void, value: IOHIDValueRef) {
    let sender = unsafe { &*context.cast::<Sender<InputEvent>>() };
    if let Some(event) = unsafe { decode(value) } {
        // The compositor exiting closes the channel; the process is about to end anyway.
        let _ = sender.send(event);
    }
}

unsafe fn decode(value: IOHIDValueRef) -> Option<InputEvent> {
    let element = unsafe { IOHIDValueGetElement(value) };
    let page = unsafe { IOHIDElementGetUsagePage(element) };
    let usage = unsafe { IOHIDElementGetUsage(element) };
    let integer = unsafe { IOHIDValueGetIntegerValue(value) };
    match page {
        PAGE_KEYBOARD => evdev_keycode(usage).map(|code| InputEvent::Key {
            code,
            pressed: integer != 0,
        }),
        PAGE_BUTTON if usage >= 1 => Some(InputEvent::Button {
            button: usage,
            pressed: integer != 0,
        }),
        PAGE_GENERIC_DESKTOP if usage == USAGE_X || usage == USAGE_Y => {
            if unsafe { IOHIDElementIsRelative(element) } != 0 {
                let delta = integer as f64;
                Some(if usage == USAGE_X {
                    InputEvent::PointerRelative { dx: delta, dy: 0.0 }
                } else {
                    InputEvent::PointerRelative { dx: 0.0, dy: delta }
                })
            } else {
                let min = unsafe { IOHIDElementGetLogicalMin(element) } as f64;
                let max = unsafe { IOHIDElementGetLogicalMax(element) } as f64;
                let fraction = ((integer as f64 - min) / (max - min)).clamp(0.0, 1.0);
                Some(if usage == USAGE_X {
                    InputEvent::PointerAbsolute {
                        x: Some(fraction),
                        y: None,
                    }
                } else {
                    InputEvent::PointerAbsolute {
                        x: None,
                        y: Some(fraction),
                    }
                })
            }
        }
        PAGE_GENERIC_DESKTOP if usage == USAGE_WHEEL && integer != 0 => Some(InputEvent::Scroll {
            vertical: integer as f64,
        }),
        _ => None,
    }
}

/// HID keyboard usage (page 7) to evdev keycode, as in Linux's `hid_keyboard` table.
pub fn evdev_keycode(usage: u32) -> Option<u32> {
    const LETTERS: [u32; 26] = [
        30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44,
    ];
    let code = match usage {
        0x04..=0x1D => LETTERS[(usage - 0x04) as usize],
        0x1E..=0x26 => usage - 0x1E + 2,  // 1..9
        0x27 => 11,                       // 0
        0x28 => 28,                       // enter
        0x29 => 1,                        // escape
        0x2A => 14,                       // backspace
        0x2B => 15,                       // tab
        0x2C => 57,                       // space
        0x2D => 12,                       // minus
        0x2E => 13,                       // equal
        0x2F => 26,                       // left brace
        0x30 => 27,                       // right brace
        0x31 | 0x32 => 43,                // backslash, non-US hash
        0x33 => 39,                       // semicolon
        0x34 => 40,                       // apostrophe
        0x35 => 41,                       // grave
        0x36 => 51,                       // comma
        0x37 => 52,                       // dot
        0x38 => 53,                       // slash
        0x39 => 58,                       // caps lock
        0x3A..=0x43 => usage - 0x3A + 59, // F1..F10
        0x44 => 87,                       // F11
        0x45 => 88,                       // F12
        0x46 => 99,                       // print screen
        0x47 => 70,                       // scroll lock
        0x48 => 119,                      // pause
        0x49 => 110,                      // insert
        0x4A => 102,                      // home
        0x4B => 104,                      // page up
        0x4C => 111,                      // delete
        0x4D => 107,                      // end
        0x4E => 109,                      // page down
        0x4F => 106,                      // right
        0x50 => 105,                      // left
        0x51 => 108,                      // down
        0x52 => 103,                      // up
        0x53 => 69,                       // num lock
        0x54 => 98,                       // keypad slash
        0x55 => 55,                       // keypad asterisk
        0x56 => 74,                       // keypad minus
        0x57 => 78,                       // keypad plus
        0x58 => 96,                       // keypad enter
        0x59..=0x61 => [79, 80, 81, 75, 76, 77, 71, 72, 73][(usage - 0x59) as usize], // keypad 1..9
        0x62 => 82,                       // keypad 0
        0x63 => 83,                       // keypad dot
        0x64 => 86,                       // 102nd
        0xE0 => 29,                       // left ctrl
        0xE1 => 42,                       // left shift
        0xE2 => 56,                       // left alt (option)
        0xE3 => 125,                      // left meta (command)
        0xE4 => 97,                       // right ctrl
        0xE5 => 54,                       // right shift
        0xE6 => 100,                      // right alt
        0xE7 => 126,                      // right meta
        _ => return None,
    };
    Some(code)
}

#[cfg(test)]
mod tests {
    use super::evdev_keycode;

    #[test]
    fn maps_hid_usages_to_evdev_keycodes() {
        assert_eq!(evdev_keycode(0x04), Some(30)); // a
        assert_eq!(evdev_keycode(0x1D), Some(44)); // z
        assert_eq!(evdev_keycode(0x1E), Some(2)); // 1
        assert_eq!(evdev_keycode(0x26), Some(10)); // 9
        assert_eq!(evdev_keycode(0x27), Some(11)); // 0
        assert_eq!(evdev_keycode(0x28), Some(28)); // enter
        assert_eq!(evdev_keycode(0x43), Some(68)); // F10
        assert_eq!(evdev_keycode(0x5A), Some(80)); // keypad 2
        assert_eq!(evdev_keycode(0xE3), Some(125)); // command → left meta (Super)
    }

    #[test]
    fn ignores_reserved_and_rollover_usages() {
        assert_eq!(evdev_keycode(0x00), None);
        assert_eq!(evdev_keycode(0x01), None); // error roll-over
        assert_eq!(evdev_keycode(0xE8), None);
    }
}
