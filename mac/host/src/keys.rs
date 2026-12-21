// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! macOS key codes (the `kVK_` constants of Carbon's `Events.h`, which `NSEvent.keyCode`
//! gives) to QEMU's key names (`QKeyCode` in QEMU's `qapi/ui.json`). Both name a key by its
//! place on the keyboard, not by the letter printed on it, so the guest's own layout decides
//! what a key types.

/// The Caps Lock key. macOS reports it as one change of state per press, so it is sent to the
/// guest as a press and a release each time.
pub const CAPS_LOCK: u16 = 0x39;

/// QEMU's name for the key with macOS key code `code`, or `None` for a key the guest has no
/// name for (such as Fn).
pub fn qcode(code: u16) -> Option<&'static str> {
    let name = match code {
        0x00 => "a",
        0x01 => "s",
        0x02 => "d",
        0x03 => "f",
        0x04 => "h",
        0x05 => "g",
        0x06 => "z",
        0x07 => "x",
        0x08 => "c",
        0x09 => "v",
        // The extra key of ISO boards. Apple's ISO boards swap it with the key left of 1,
        // which then reports as 0x32; macOS cannot tell us which board this is.
        0x0A => "less",
        0x0B => "b",
        0x0C => "q",
        0x0D => "w",
        0x0E => "e",
        0x0F => "r",
        0x10 => "y",
        0x11 => "t",
        0x12 => "1",
        0x13 => "2",
        0x14 => "3",
        0x15 => "4",
        0x16 => "6",
        0x17 => "5",
        0x18 => "equal",
        0x19 => "9",
        0x1A => "7",
        0x1B => "minus",
        0x1C => "8",
        0x1D => "0",
        0x1E => "bracket_right",
        0x1F => "o",
        0x20 => "u",
        0x21 => "bracket_left",
        0x22 => "i",
        0x23 => "p",
        0x24 => "ret",
        0x25 => "l",
        0x26 => "j",
        0x27 => "apostrophe",
        0x28 => "k",
        0x29 => "semicolon",
        0x2A => "backslash",
        0x2B => "comma",
        0x2C => "slash",
        0x2D => "n",
        0x2E => "m",
        0x2F => "dot",
        0x30 => "tab",
        0x31 => "spc",
        0x32 => "grave_accent",
        0x33 => "backspace",
        0x35 => "esc",
        // Command is the Windows key.
        0x36 => "meta_r",
        0x37 => "meta_l",
        0x38 => "shift",
        CAPS_LOCK => "caps_lock",
        0x3A => "alt",
        0x3B => "ctrl",
        0x3C => "shift_r",
        0x3D => "alt_r",
        0x3E => "ctrl_r",
        0x40 => "f17",
        0x41 => "kp_decimal",
        0x43 => "kp_multiply",
        0x45 => "kp_add",
        // Clear, where a PC keyboard has Num Lock.
        0x47 => "num_lock",
        0x48 => "volumeup",
        0x49 => "volumedown",
        0x4A => "audiomute",
        0x4B => "kp_divide",
        0x4C => "kp_enter",
        0x4E => "kp_subtract",
        0x4F => "f18",
        0x50 => "f19",
        0x51 => "kp_equals",
        0x52 => "kp_0",
        0x53 => "kp_1",
        0x54 => "kp_2",
        0x55 => "kp_3",
        0x56 => "kp_4",
        0x57 => "kp_5",
        0x58 => "kp_6",
        0x59 => "kp_7",
        0x5A => "f20",
        0x5B => "kp_8",
        0x5C => "kp_9",
        0x5D => "yen",
        0x5E => "ro",
        0x5F => "kp_comma",
        0x60 => "f5",
        0x61 => "f6",
        0x62 => "f7",
        0x63 => "f3",
        0x64 => "f8",
        0x65 => "f9",
        0x66 => "lang2",
        0x67 => "f11",
        0x68 => "lang1",
        0x69 => "f13",
        // Print Screen, which a Mac keyboard has no key for: a code of ours, for Send Keys.
        PRINT_SCREEN => "print",
        0x6A => "f16",
        0x6B => "f14",
        0x6D => "f10",
        // The context menu key of PC keyboards.
        0x6E => "compose",
        0x6F => "f12",
        0x71 => "f15",
        // Help sits where a PC keyboard has Insert.
        0x72 => "insert",
        0x73 => "home",
        0x74 => "pgup",
        0x75 => "delete",
        0x76 => "f4",
        0x77 => "end",
        0x78 => "f2",
        0x79 => "pgdn",
        0x7A => "f1",
        0x7B => "left",
        0x7C => "right",
        0x7D => "down",
        0x7E => "up",
        _ => return None,
    };
    Some(name)
}

/// The code Send Keys uses for Print Screen. macOS key codes stop at 0x7F or so; this is not one.
pub const PRINT_SCREEN: u16 = 0xF001;

/// Linux evdev keycode (`KEY_*` in `linux/input-event-codes.h`) for macOS key code `code`.
/// Matches QEMU's `qemu_input_map_qcode_to_linux` for every key `qcode(code)` names, so the
/// binary input ring delivers identical keys to QMP `input-send-event`.
pub fn linux_keycode(code: u16) -> Option<u16> {
    let key = match code {
        0x00 => 30,         // KEY_A
        0x01 => 31,         // KEY_S
        0x02 => 32,         // KEY_D
        0x03 => 33,         // KEY_F
        0x04 => 35,         // KEY_H
        0x05 => 34,         // KEY_G
        0x06 => 44,         // KEY_Z
        0x07 => 45,         // KEY_X
        0x08 => 46,         // KEY_C
        0x09 => 47,         // KEY_V
        0x0A => 86,         // KEY_102ND (less)
        0x0B => 48,         // KEY_B
        0x0C => 16,         // KEY_Q
        0x0D => 17,         // KEY_W
        0x0E => 18,         // KEY_E
        0x0F => 19,         // KEY_R
        0x10 => 21,         // KEY_Y
        0x11 => 20,         // KEY_T
        0x12 => 2,          // KEY_1
        0x13 => 3,          // KEY_2
        0x14 => 4,          // KEY_3
        0x15 => 5,          // KEY_4
        0x16 => 7,          // KEY_6
        0x17 => 6,          // KEY_5
        0x18 => 13,         // KEY_EQUAL
        0x19 => 10,         // KEY_9
        0x1A => 8,          // KEY_7
        0x1B => 12,         // KEY_MINUS
        0x1C => 9,          // KEY_8
        0x1D => 11,         // KEY_0
        0x1E => 27,         // KEY_RIGHTBRACE
        0x1F => 24,         // KEY_O
        0x20 => 22,         // KEY_U
        0x21 => 26,         // KEY_LEFTBRACE
        0x22 => 23,         // KEY_I
        0x23 => 25,         // KEY_P
        0x24 => 28,         // KEY_ENTER
        0x25 => 38,         // KEY_L
        0x26 => 36,         // KEY_J
        0x27 => 40,         // KEY_APOSTROPHE
        0x28 => 37,         // KEY_K
        0x29 => 39,         // KEY_SEMICOLON
        0x2A => 43,         // KEY_BACKSLASH
        0x2B => 51,         // KEY_COMMA
        0x2C => 53,         // KEY_SLASH
        0x2D => 49,         // KEY_N
        0x2E => 50,         // KEY_M
        0x2F => 52,         // KEY_DOT
        0x30 => 15,         // KEY_TAB
        0x31 => 57,         // KEY_SPACE
        0x32 => 41,         // KEY_GRAVE
        0x33 => 14,         // KEY_BACKSPACE
        0x35 => 1,          // KEY_ESC
        0x36 => 126,        // KEY_RIGHTMETA
        0x37 => 125,        // KEY_LEFTMETA
        0x38 => 42,         // KEY_LEFTSHIFT
        CAPS_LOCK => 58,    // KEY_CAPSLOCK
        0x3A => 56,         // KEY_LEFTALT
        0x3B => 29,         // KEY_LEFTCTRL
        0x3C => 54,         // KEY_RIGHTSHIFT
        0x3D => 100,        // KEY_RIGHTALT
        0x3E => 97,         // KEY_RIGHTCTRL
        0x40 => 187,        // KEY_F17
        0x41 => 83,         // KEY_KPDOT
        0x43 => 55,         // KEY_KPASTERISK
        0x45 => 78,         // KEY_KPPLUS
        0x47 => 69,         // KEY_NUMLOCK
        0x48 => 115,        // KEY_VOLUMEUP
        0x49 => 114,        // KEY_VOLUMEDOWN
        0x4A => 113,        // KEY_MUTE
        0x4B => 98,         // KEY_KPSLASH
        0x4C => 96,         // KEY_KPENTER
        0x4E => 74,         // KEY_KPMINUS
        0x4F => 188,        // KEY_F18
        0x50 => 189,        // KEY_F19
        0x51 => 117,        // KEY_KPEQUAL
        0x52 => 82,         // KEY_KP0
        0x53 => 79,         // KEY_KP1
        0x54 => 80,         // KEY_KP2
        0x55 => 81,         // KEY_KP3
        0x56 => 75,         // KEY_KP4
        0x57 => 76,         // KEY_KP5
        0x58 => 77,         // KEY_KP6
        0x59 => 71,         // KEY_KP7
        0x5A => 190,        // KEY_F20
        0x5B => 72,         // KEY_KP8
        0x5C => 73,         // KEY_KP9
        0x5D => 124,        // KEY_YEN
        0x5E => 89,         // KEY_RO
        0x5F => 121,        // KEY_KPCOMMA
        0x60 => 63,         // KEY_F5
        0x61 => 64,         // KEY_F6
        0x62 => 65,         // KEY_F7
        0x63 => 61,         // KEY_F3
        0x64 => 66,         // KEY_F8
        0x65 => 67,         // KEY_F9
        0x66 => 123,        // KEY_HANJA (lang2)
        0x67 => 87,         // KEY_F11
        0x68 => 122,        // KEY_HANGEUL (lang1)
        0x69 => 183,        // KEY_F13
        PRINT_SCREEN => 99, // KEY_SYSRQ (print)
        0x6A => 186,        // KEY_F16
        0x6B => 184,        // KEY_F14
        0x6D => 68,         // KEY_F10
        0x6E => 127,        // KEY_COMPOSE
        0x6F => 88,         // KEY_F12
        0x71 => 185,        // KEY_F15
        0x72 => 110,        // KEY_INSERT
        0x73 => 102,        // KEY_HOME
        0x74 => 104,        // KEY_PAGEUP
        0x75 => 111,        // KEY_DELETE
        0x76 => 62,         // KEY_F4
        0x77 => 107,        // KEY_END
        0x78 => 60,         // KEY_F2
        0x79 => 109,        // KEY_PAGEDOWN
        0x7A => 59,         // KEY_F1
        0x7B => 105,        // KEY_LEFT
        0x7C => 106,        // KEY_RIGHT
        0x7D => 108,        // KEY_DOWN
        0x7E => 103,        // KEY_UP
        _ => return None,
    };
    Some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_modifiers() {
        assert_eq!(qcode(0x00), Some("a"));
        assert_eq!(qcode(0x0C), Some("q"));
        assert_eq!(qcode(0x37), Some("meta_l"));
        assert_eq!(qcode(0x3B), Some("ctrl"));
        assert_eq!(qcode(0x3E), Some("ctrl_r"));
        assert_eq!(qcode(CAPS_LOCK), Some("caps_lock"));
    }

    #[test]
    fn function_and_arrow_keys() {
        assert_eq!(qcode(0x7A), Some("f1"));
        assert_eq!(qcode(0x6F), Some("f12"));
        assert_eq!(qcode(0x7E), Some("up"));
        assert_eq!(qcode(0x75), Some("delete"));
    }

    #[test]
    fn print_screen_is_our_own_code() {
        assert_eq!(qcode(PRINT_SCREEN), Some("print"));
        assert_eq!(linux_keycode(PRINT_SCREEN), Some(99));
    }

    #[test]
    fn fn_and_gaps_have_no_name() {
        // Fn, and codes macOS leaves unused.
        assert_eq!(qcode(0x3F), None);
        assert_eq!(qcode(0x34), None);
        assert_eq!(qcode(0x80), None);
        assert_eq!(linux_keycode(0x3F), None);
    }

    #[test]
    fn no_two_keys_share_a_name_or_linux_keycode() {
        let mut names: Vec<_> = (0..=0x7F).filter_map(qcode).collect();
        let all = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all);

        let mut codes = Vec::new();
        for mac in (0..=0x7F).chain([PRINT_SCREEN]) {
            assert_eq!(qcode(mac).is_some(), linux_keycode(mac).is_some(), "mismatch for {mac:#x}");
            if let Some(ev) = linux_keycode(mac) {
                assert!(ev > 0);
                codes.push(ev);
            }
        }
        let n = codes.len();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), n);
    }
}
