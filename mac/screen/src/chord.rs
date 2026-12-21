// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Control+Option release chord state machine and Send Keys menu items.

pub const MOD_CAPS_LOCK: u64 = 1 << 16;
pub const MOD_SHIFT: u64 = 1 << 17;
pub const MOD_CONTROL: u64 = 1 << 18;
pub const MOD_OPTION: u64 = 1 << 19;
pub const MOD_COMMAND: u64 = 1 << 20;

const WATCHED: u64 = MOD_CONTROL | MOD_OPTION | MOD_COMMAND | MOD_SHIFT;
const CHORD: u64 = MOD_CONTROL | MOD_OPTION;

#[derive(Debug, Default)]
pub struct ReleaseChord {
    armed: bool,
    spoiled: bool,
    held: u64,
}

impl ReleaseChord {
    pub fn modifiers_changed(&mut self, flags: u64) -> bool {
        self.held = flags & WATCHED;
        if (self.held & CHORD) != CHORD {
            let tapped = self.armed;
            self.armed = false;
            self.spoiled = false;
            return tapped;
        }
        if self.held == CHORD {
            self.armed = !self.spoiled;
        } else {
            self.armed = false;
            self.spoiled = true;
        }
        false
    }

    pub fn key_down(&mut self) {
        if (self.held & CHORD) != 0 {
            self.armed = false;
            self.spoiled = true;
        }
    }
}

pub fn modifier_flag_for_key(code: u16) -> u64 {
    match code {
        0x38 | 0x3C => MOD_SHIFT,
        0x3B | 0x3E => MOD_CONTROL,
        0x3A | 0x3D => MOD_OPTION,
        0x37 | 0x36 => MOD_COMMAND,
        0x39 => MOD_CAPS_LOCK,
        _ => 1 << 23,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SendKeysItem {
    pub title: &'static str,
    pub symbols: &'static str,
    pub modifiers: &'static [u16],
    pub key: u16,
    pub linux_only: bool,
}

const CTRL: u16 = 0x3B;
const OPT: u16 = 0x3A;
const CMD: u16 = 0x37;
const FWD_DEL: u16 = 0x75;
const TAB: u16 = 0x30;
const F4: u16 = 0x76;
const F3: u16 = 0x63;
const F2: u16 = 0x78;
const KEY_L: u16 = 0x25;
const PRINT_SCREEN: u16 = 0xF001;

pub const SEND_KEYS_ALL: &[SendKeysItem] = &[
    SendKeysItem {
        title: "Control-Alt-Delete",
        symbols: "Ctrl Alt Del",
        modifiers: &[CTRL, OPT],
        key: FWD_DEL,
        linux_only: false,
    },
    SendKeysItem { title: "Windows key", symbols: "Win", modifiers: &[], key: CMD, linux_only: false },
    SendKeysItem {
        title: "Windows key and L, lock",
        symbols: "Win L",
        modifiers: &[CMD],
        key: KEY_L,
        linux_only: false,
    },
    SendKeysItem {
        title: "Print Screen",
        symbols: "PrtSc",
        modifiers: &[],
        key: PRINT_SCREEN,
        linux_only: false,
    },
    SendKeysItem { title: "Alt-Tab", symbols: "Alt Tab", modifiers: &[OPT], key: TAB, linux_only: false },
    SendKeysItem { title: "Alt-F4", symbols: "Alt F4", modifiers: &[OPT], key: F4, linux_only: false },
    SendKeysItem {
        title: "Switch to a text console",
        symbols: "Ctrl Alt F3",
        modifiers: &[CTRL, OPT],
        key: F3,
        linux_only: true,
    },
    SendKeysItem {
        title: "Back to the desktop",
        symbols: "Ctrl Alt F2",
        modifiers: &[CTRL, OPT],
        key: F2,
        linux_only: true,
    },
];

pub fn send_keys_for_kind(kind: &str) -> Vec<SendKeysItem> {
    SEND_KEYS_ALL.iter().copied().filter(|item| !item.linux_only || kind != "windows").collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(chord: &mut ReleaseChord, steps: &[u64]) -> Vec<bool> {
        steps.iter().map(|&s| chord.modifiers_changed(s)).collect()
    }

    #[test]
    fn tap_of_both_releases_when_either_goes_up() {
        let mut chord = ReleaseChord::default();
        assert_eq!(given(&mut chord, &[MOD_CONTROL, CHORD, MOD_OPTION]), vec![false, false, true]);

        let mut other = ReleaseChord::default();
        assert_eq!(given(&mut other, &[MOD_OPTION, CHORD, MOD_CONTROL]), vec![false, false, true]);
    }

    #[test]
    fn releases_only_once() {
        let mut chord = ReleaseChord::default();
        assert_eq!(given(&mut chord, &[MOD_CONTROL, CHORD, MOD_OPTION, 0]), vec![false, false, true, false]);
    }

    #[test]
    fn control_option_key_is_not_a_tap() {
        let mut chord = ReleaseChord::default();
        assert_eq!(given(&mut chord, &[MOD_CONTROL, CHORD]), vec![false, false]);
        chord.key_down();
        assert_eq!(given(&mut chord, &[MOD_OPTION, 0]), vec![false, false]);
    }

    #[test]
    fn key_before_second_modifier_is_not_a_tap() {
        let mut chord = ReleaseChord::default();
        chord.modifiers_changed(MOD_CONTROL);
        chord.key_down();
        assert_eq!(given(&mut chord, &[CHORD, MOD_OPTION]), vec![false, false]);
    }

    #[test]
    fn key_without_modifiers_changes_nothing() {
        let mut chord = ReleaseChord::default();
        chord.key_down();
        assert_eq!(given(&mut chord, &[MOD_CONTROL, CHORD, MOD_OPTION]), vec![false, false, true]);
    }

    #[test]
    fn shift_or_command_spoils_tap() {
        let mut c1 = ReleaseChord::default();
        assert_eq!(
            given(&mut c1, &[MOD_CONTROL, CHORD, CHORD | MOD_SHIFT, CHORD, MOD_OPTION]),
            vec![false, false, false, false, false]
        );
        let mut c2 = ReleaseChord::default();
        assert_eq!(
            given(&mut c2, &[MOD_CONTROL, CHORD, CHORD | MOD_COMMAND, MOD_OPTION]),
            vec![false, false, false, false]
        );
    }

    #[test]
    fn rearm_after_spoiled_hold_and_command_shortcuts_untouched() {
        let mut chord = ReleaseChord::default();
        assert_eq!(
            given(&mut chord, &[MOD_CONTROL, CHORD, CHORD | MOD_SHIFT, CHORD]),
            vec![false, false, false, false]
        );
        assert_eq!(given(&mut chord, &[MOD_OPTION, CHORD, MOD_OPTION]), vec![false, false, true]);

        let mut cmd = ReleaseChord::default();
        assert_eq!(
            given(&mut cmd, &[MOD_COMMAND, MOD_COMMAND | MOD_SHIFT, MOD_COMMAND, 0]),
            vec![false, false, false, false]
        );
        cmd.key_down();
        assert_eq!(
            given(&mut cmd, &[MOD_COMMAND, MOD_COMMAND | MOD_CONTROL, MOD_COMMAND]),
            vec![false, false, false]
        );
    }
}
