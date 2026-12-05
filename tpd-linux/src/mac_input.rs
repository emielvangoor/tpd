//! The viewer's translation of a Mac window's input into the display protocol's evdev events for
//! the VM's keyboard and absolute pointer.
//!
//! The pointer is absolute, like QEMU's tablet: the guest sees where the Mac's cursor is in the
//! window rather than relative motion, so there is no pointer capture and no acceleration to
//! disagree about. libinput takes an absolute device with BTN_LEFT for a mouse.
//!
//! Each method appends the batches it produces to `out`; every batch ends with EV_SYN/SYN_REPORT,
//! at which the guest acts on it.

use std::collections::BTreeSet;

use tpd_display::{Device, InputEvent};

use crate::input::{
    ABS_X, ABS_Y, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, EV_ABS, EV_KEY, EV_REL, EV_SYN, REL_HWHEEL, REL_HWHEEL_HI_RES,
    REL_WHEEL, REL_WHEEL_HI_RES, SYN_REPORT,
};
use crate::keymap;

/// Appends `events` (type, code, value) as one batch for `device`.
fn batch(out: &mut Vec<InputEvent>, device: Device, events: &[(u16, u16, i32)]) {
    if events.is_empty() {
        return;
    }
    out.extend(
        events
            .iter()
            .copied()
            .chain([(EV_SYN, SYN_REPORT, 0)])
            .map(|(kind, code, value)| InputEvent {
                device,
                kind,
                code,
                value,
            }),
    );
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
            ((position / extent).clamp(0.0, 1.0) * (max + 1) as f64)
                .floor()
                .min(max as f64) as i32
        };
        (
            axis(self.x, self.width, max_x),
            axis(self.height - self.y, self.height, max_y),
        )
    }
}

/// The keys the guest believes are down, so that none stays down when the window loses focus
/// (Cmd+Tab: the key-up goes to the other app).
#[derive(Default)]
pub struct Keyboard {
    down: BTreeSet<u16>,
}

impl Keyboard {
    fn set(&mut self, key: u16, pressed: bool, out: &mut Vec<InputEvent>) {
        // Key-ups of keys pressed before the window had focus (the Return that started us) and
        // repeated downs are not the guest's business.
        let changed = if pressed {
            self.down.insert(key)
        } else {
            self.down.remove(&key)
        };
        if changed {
            batch(out, Device::Keyboard, &[(EV_KEY, key, pressed as i32)]);
        }
    }

    /// A keyDown or keyUp event of a non-modifier key (not an autorepeat).
    pub fn key(&mut self, mac_keycode: u16, pressed: bool, out: &mut Vec<InputEvent>) {
        if let Some(key) = keymap::linux_key(mac_keycode) {
            self.set(key, pressed, out);
        }
    }

    /// A flagsChanged event: a modifier key moved, or Caps Lock toggled. AppKit reports Caps Lock's
    /// state, not its travel, so each toggle is a tap and the guest's lock follows the Mac's.
    pub fn flags_changed(&mut self, mac_keycode: u16, modifier_flags: usize, out: &mut Vec<InputEvent>) {
        if mac_keycode == keymap::CAPS_LOCK {
            if let Some(key) = keymap::linux_key(mac_keycode) {
                self.set(key, true, out);
                self.set(key, false, out);
            }
        } else if let Some((key, pressed)) = keymap::modifier(mac_keycode, modifier_flags) {
            self.set(key, pressed, out);
        }
    }

    pub fn release_all(&mut self, out: &mut Vec<InputEvent>) {
        for key in std::mem::take(&mut self.down) {
            batch(out, Device::Keyboard, &[(EV_KEY, key, 0)]);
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

/// The absolute pointer over the display: the buttons the guest believes are down, for the same
/// reason as `Keyboard`, and the scroll state.
pub struct Pointer {
    max: (u32, u32),
    buttons_down: [bool; 3],
    wheels: [Wheel; 2],
}

impl Pointer {
    /// A pointer over a display of `width`x`height` pixels.
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            max: (width - 1, height - 1),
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
    pub fn moved(&mut self, at: Location, out: &mut Vec<InputEvent>) {
        if at.inside() || self.buttons_down.contains(&true) {
            batch(out, Device::Pointer, &self.position(at));
        }
    }

    /// A button went down or up; `number` is NSEvent's buttonNumber (0 left, 1 right, 2 middle;
    /// others are not forwarded). A press in the title bar is the window's; a release always
    /// reaches a guest that saw the press.
    pub fn button(&mut self, number: usize, pressed: bool, at: Location, out: &mut Vec<InputEvent>) {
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
        batch(out, Device::Pointer, &[x, y, (EV_KEY, code, pressed as i32)]);
    }

    /// A scroll of `dx`, `dy` (AppKit's scrollingDelta; `precise` ones are points, others lines).
    /// AppKit's x grows leftwards and y upwards; evdev's REL_HWHEEL grows rightwards.
    pub fn scroll(&mut self, dx: f64, dy: f64, precise: bool, at: Location, out: &mut Vec<InputEvent>) {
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
        batch(out, Device::Pointer, &events);
    }

    pub fn release_all(&mut self, out: &mut Vec<InputEvent>) {
        for (number, down) in self.buttons_down.into_iter().enumerate() {
            if down {
                self.buttons_down[number] = false;
                batch(
                    out,
                    Device::Pointer,
                    &[(EV_KEY, [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE][number], 0)],
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `f` appended, as (device, type, code, value).
    fn events(f: impl FnOnce(&mut Vec<InputEvent>)) -> Vec<(Device, u16, u16, i32)> {
        let mut out = Vec::new();
        f(&mut out);
        out.into_iter().map(|e| (e.device, e.kind, e.code, e.value)).collect()
    }

    const SYN_P: (Device, u16, u16, i32) = (Device::Pointer, EV_SYN, SYN_REPORT, 0);
    const SYN_K: (Device, u16, u16, i32) = (Device::Keyboard, EV_SYN, SYN_REPORT, 0);

    fn at(x: f64, y: f64) -> Location {
        Location {
            x,
            y,
            width: 1440.0,
            height: 900.0,
        }
    }

    fn pointer() -> Pointer {
        Pointer::new(2880, 1800)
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
        let mut pointer = pointer();
        let abs = |x, y| [(Device::Pointer, EV_ABS, ABS_X, x), (Device::Pointer, EV_ABS, ABS_Y, y)];
        assert_eq!(events(|out| pointer.moved(at(-10.0, 10.0), out)), []);
        assert_eq!(events(|out| pointer.button(0, true, at(10.0, 905.0), out)), []); // title bar
        let [x, y] = abs(0, 0);
        assert_eq!(
            events(|out| pointer.button(0, true, at(0.0, 900.0), out)),
            [x, y, (Device::Pointer, EV_KEY, BTN_LEFT, 1), SYN_P]
        );
        let [x, y] = abs(2879, 900);
        // Dragging out of the window.
        assert_eq!(events(|out| pointer.moved(at(1500.0, 450.0), out)), [x, y, SYN_P]);
        assert_eq!(
            events(|out| pointer.button(0, false, at(1500.0, 450.0), out)),
            [x, y, (Device::Pointer, EV_KEY, BTN_LEFT, 0), SYN_P]
        );
        // The release of a press the guest never saw, and the back button.
        assert_eq!(events(|out| pointer.button(0, false, at(1.0, 1.0), out)), []);
        assert_eq!(events(|out| pointer.button(3, true, at(1.0, 1.0), out)), []);
        events(|out| pointer.button(2, true, at(1.0, 1.0), out));
        assert_eq!(
            events(|out| pointer.release_all(out)),
            [(Device::Pointer, EV_KEY, BTN_MIDDLE, 0), SYN_P]
        );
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
        let mut pointer = pointer();
        let rel = |code, value| (Device::Pointer, EV_REL, code, value);
        assert_eq!(
            events(|out| pointer.scroll(0.0, 1.0, false, at(100.0, 100.0), out)),
            [rel(REL_WHEEL_HI_RES, 120), rel(REL_WHEEL, 1), SYN_P]
        );
        // AppKit's positive x is leftwards.
        assert_eq!(
            events(|out| pointer.scroll(2.0, 0.0, false, at(100.0, 100.0), out)),
            [rel(REL_HWHEEL_HI_RES, -240), rel(REL_HWHEEL, -2), SYN_P]
        );
        assert_eq!(
            events(|out| pointer.scroll(0.0, -10.0, true, at(100.0, 100.0), out)),
            [rel(REL_WHEEL_HI_RES, -30), SYN_P]
        );
        assert_eq!(events(|out| pointer.scroll(0.0, 1.0, false, at(-1.0, 100.0), out)), []);
    }

    #[test]
    fn keyboard_forwards_each_transition_once_and_releases_all() {
        let mut keyboard = Keyboard::default();
        let key = |code, value| (Device::Keyboard, EV_KEY, code, value);
        assert_eq!(events(|out| keyboard.key(0x24, false, out)), []); // the Return that started us
        assert_eq!(events(|out| keyboard.key(0x00, true, out)), [key(30, 1), SYN_K]);
        assert_eq!(events(|out| keyboard.key(0x00, true, out)), []);
        assert_eq!(events(|out| keyboard.key(0x00, false, out)), [key(30, 0), SYN_K]);
        assert_eq!(events(|out| keyboard.key(0x3F, true, out)), []); // Fn
        events(|out| {
            keyboard.flags_changed(0x37, 0x8, out); // Command down
            keyboard.key(0x08, true, out); // C
            keyboard.flags_changed(0x38, 0x2, out); // Shift down
        });
        assert_eq!(
            events(|out| keyboard.release_all(out)),
            [key(42, 0), SYN_K, key(46, 0), SYN_K, key(125, 0), SYN_K]
        );
        assert_eq!(events(|out| keyboard.release_all(out)), []);
    }

    #[test]
    fn caps_lock_is_a_tap() {
        let mut keyboard = Keyboard::default();
        assert_eq!(
            events(|out| keyboard.flags_changed(keymap::CAPS_LOCK, 0x1_0000, out)),
            [
                (Device::Keyboard, EV_KEY, 58, 1),
                SYN_K,
                (Device::Keyboard, EV_KEY, 58, 0),
                SYN_K
            ]
        );
    }
}
