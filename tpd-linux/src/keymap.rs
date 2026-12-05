//! macOS virtual keycodes (HIToolbox `kVK_*`; they name physical key positions, not layouts) to
//! Linux evdev key codes (linux/input-event-codes.h). The guest applies its own layout, so a US
//! keyboard types what its keycaps say and others follow the guest's configured layout.

/// (macOS keycode, Linux `KEY_*`): the full US-ANSI board, the ISO extra key, the keypad, function
/// keys up to F20, the navigation block and the modifiers.
pub const KEYS: &[(u16, u16)] = &[
    (0x00, 30),  // A
    (0x01, 31),  // S
    (0x02, 32),  // D
    (0x03, 33),  // F
    (0x04, 35),  // H
    (0x05, 34),  // G
    (0x06, 44),  // Z
    (0x07, 45),  // X
    (0x08, 46),  // C
    (0x09, 47),  // V
    (0x0A, 86),  // ISO section: KEY_102ND
    (0x0B, 48),  // B
    (0x0C, 16),  // Q
    (0x0D, 17),  // W
    (0x0E, 18),  // E
    (0x0F, 19),  // R
    (0x10, 21),  // Y
    (0x11, 20),  // T
    (0x12, 2),   // 1
    (0x13, 3),   // 2
    (0x14, 4),   // 3
    (0x15, 5),   // 4
    (0x16, 7),   // 6
    (0x17, 6),   // 5
    (0x18, 13),  // =
    (0x19, 10),  // 9
    (0x1A, 8),   // 7
    (0x1B, 12),  // -
    (0x1C, 9),   // 8
    (0x1D, 11),  // 0
    (0x1E, 27),  // ]
    (0x1F, 24),  // O
    (0x20, 22),  // U
    (0x21, 26),  // [
    (0x22, 23),  // I
    (0x23, 25),  // P
    (0x24, 28),  // Return
    (0x25, 38),  // L
    (0x26, 36),  // J
    (0x27, 40),  // '
    (0x28, 37),  // K
    (0x29, 39),  // ;
    (0x2A, 43),  // \
    (0x2B, 51),  // ,
    (0x2C, 53),  // /
    (0x2D, 49),  // N
    (0x2E, 50),  // M
    (0x2F, 52),  // .
    (0x30, 15),  // Tab
    (0x31, 57),  // Space
    (0x32, 41),  // `
    (0x33, 14),  // Delete (backspace)
    (0x35, 1),   // Escape
    (0x36, 126), // Right Command: KEY_RIGHTMETA
    (0x37, 125), // Command: KEY_LEFTMETA
    (0x38, 42),  // Shift
    (0x39, 58),  // Caps Lock
    (0x3A, 56),  // Option: KEY_LEFTALT
    (0x3B, 29),  // Control
    (0x3C, 54),  // Right Shift
    (0x3D, 100), // Right Option: KEY_RIGHTALT
    (0x3E, 97),  // Right Control
    (0x40, 187), // F17
    (0x41, 83),  // Keypad .
    (0x43, 55),  // Keypad *
    (0x45, 78),  // Keypad +
    (0x47, 69),  // Keypad Clear: KEY_NUMLOCK, which the Mac keypad lacks
    (0x48, 115), // Volume Up
    (0x49, 114), // Volume Down
    (0x4A, 113), // Mute
    (0x4B, 98),  // Keypad /
    (0x4C, 96),  // Keypad Enter
    (0x4E, 74),  // Keypad -
    (0x4F, 188), // F18
    (0x50, 189), // F19
    (0x51, 117), // Keypad =
    (0x52, 82),  // Keypad 0
    (0x53, 79),  // Keypad 1
    (0x54, 80),  // Keypad 2
    (0x55, 81),  // Keypad 3
    (0x56, 75),  // Keypad 4
    (0x57, 76),  // Keypad 5
    (0x58, 77),  // Keypad 6
    (0x59, 71),  // Keypad 7
    (0x5A, 190), // F20
    (0x5B, 72),  // Keypad 8
    (0x5C, 73),  // Keypad 9
    (0x60, 63),  // F5
    (0x61, 64),  // F6
    (0x62, 65),  // F7
    (0x63, 61),  // F3
    (0x64, 66),  // F8
    (0x65, 67),  // F9
    (0x67, 87),  // F11
    (0x69, 183), // F13
    (0x6A, 186), // F16
    (0x6B, 184), // F14
    (0x6D, 68),  // F10
    (0x6E, 127), // Context menu: KEY_COMPOSE, which xkb names Menu
    (0x6F, 88),  // F12
    (0x71, 185), // F15
    (0x72, 110), // Help, in the position of Insert
    (0x73, 102), // Home
    (0x74, 104), // Page Up
    (0x75, 111), // Forward Delete
    (0x76, 62),  // F4
    (0x77, 107), // End
    (0x78, 60),  // F2
    (0x79, 109), // Page Down
    (0x7A, 59),  // F1
    (0x7B, 105), // Left
    (0x7C, 106), // Right
    (0x7D, 108), // Down
    (0x7E, 103), // Up
];

pub fn linux_key(mac_keycode: u16) -> Option<u16> {
    KEYS.iter()
        .find(|&&(mac, _)| mac == mac_keycode)
        .map(|&(_, linux)| linux)
}

/// The Caps Lock key: AppKit reports its toggling, not its travel.
pub const CAPS_LOCK: u16 = 0x39;

/// The other modifiers as `flagsChanged` reports them: (macOS keycode, device-dependent bit of
/// `NSEvent.modifierFlags` that is set while that very key is down; the device-independent flags
/// merge left and right).
const MODIFIERS: [(u16, usize); 8] = [
    (0x3B, 0x0000_0001), // Control
    (0x38, 0x0000_0002), // Shift
    (0x3C, 0x0000_0004), // Right Shift
    (0x37, 0x0000_0008), // Command
    (0x36, 0x0000_0010), // Right Command
    (0x3A, 0x0000_0020), // Option
    (0x3D, 0x0000_0040), // Right Option
    (0x3E, 0x0000_2000), // Right Control
];

/// What a `flagsChanged` event with this keycode and `modifierFlags` did to a modifier key: the
/// Linux key and whether it went down. None for keys that are not modifiers (Fn).
pub fn modifier(mac_keycode: u16, flags: usize) -> Option<(u16, bool)> {
    let &(_, mask) = MODIFIERS.iter().find(|&&(mac, _)| mac == mac_keycode)?;
    Some((linux_key(mac_keycode)?, flags & mask != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycodes_and_linux_codes_are_unique() {
        for (i, &(mac, linux)) in KEYS.iter().enumerate() {
            for &(other_mac, other_linux) in &KEYS[i + 1..] {
                assert_ne!(mac, other_mac);
                assert_ne!(linux, other_linux, "mac {mac:#x} and {other_mac:#x}");
            }
        }
    }

    #[test]
    fn letters_digits_and_modifiers() {
        // The Mac codes of Q..P, A..L and Z..M, left to right, against the Linux codes they become.
        let rows: [(&[u16], u16); 3] = [
            (&[0x0C, 0x0D, 0x0E, 0x0F, 0x11, 0x10, 0x20, 0x22, 0x1F, 0x23], 16),
            (&[0x00, 0x01, 0x02, 0x03, 0x05, 0x04, 0x26, 0x28, 0x25], 30),
            (&[0x06, 0x07, 0x08, 0x09, 0x0B, 0x2D, 0x2E], 44),
        ];
        for (codes, first) in rows {
            for (i, &mac) in codes.iter().enumerate() {
                assert_eq!(linux_key(mac), Some(first + i as u16), "mac {mac:#x}");
            }
        }
        // 1234567890 sit at KEY_1..KEY_0 = 2..11; the Mac codes are not in order.
        let digits = [0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D];
        for (i, mac) in digits.into_iter().enumerate() {
            assert_eq!(linux_key(mac), Some(2 + i as u16));
        }
        assert_eq!(linux_key(0x37), Some(125), "left Command is the left Super");
        assert_eq!(linux_key(0x36), Some(126));
        assert_eq!(linux_key(0x3A), Some(56), "Option is Alt");
        assert_eq!(linux_key(0x3D), Some(100));
        assert_eq!(linux_key(0x3F), None, "Fn has no Linux key");
        // F1..F12 take Mac codes in a scrambled order.
        let function = [0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F];
        let linux: Vec<_> = function.iter().map(|&mac| linux_key(mac).unwrap()).collect();
        assert_eq!(linux, [59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88]);
    }

    #[test]
    fn modifiers_follow_their_own_key_not_the_merged_flag() {
        // Both Shifts down, then the right one released: the left bit stays.
        assert_eq!(modifier(0x38, 0x2 | 0x4), Some((42, true)));
        assert_eq!(modifier(0x3C, 0x2), Some((54, false)));
        assert_eq!(modifier(0x37, 0x8), Some((125, true)));
        assert_eq!(modifier(0x36, 0), Some((126, false)));
        assert_eq!(modifier(0x3E, 0x2000), Some((97, true)));
        assert_eq!(modifier(0x3F, 0x80_0000), None);
        assert_eq!(modifier(CAPS_LOCK, 0x1_0000), None, "Caps Lock is handled apart");
    }
}
