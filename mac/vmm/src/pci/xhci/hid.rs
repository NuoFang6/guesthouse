// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Virtual USB 2.0 HID Boot Keyboard (Port 1) and Absolute Tablet (Port 2) for pre-OS UEFI
//! menus, Windows 11 Setup (WinPE), manual Linux ISOs, and pre-`0.4.0` Windows guests.

use std::collections::{BTreeSet, VecDeque};

use super::device::{
    ControlResult, DESC_CONFIG, DESC_DEVICE, DESC_ENDPOINT, DESC_HID, DESC_HID_REPORT, DESC_INTERFACE,
    DESC_STRING, REQ_GET_DESCRIPTOR, SetupPacket, TransferResult, UsbDevice, handle_common_standard_control,
    string_descriptor,
};
use super::regs::SPEED_HIGH;

// HID class-specific requests.
const HID_GET_REPORT: u8 = 0x01;
const HID_GET_IDLE: u8 = 0x02;
const HID_GET_PROTOCOL: u8 = 0x03;
const HID_SET_REPORT: u8 = 0x09;
const HID_SET_IDLE: u8 = 0x0a;
const HID_SET_PROTOCOL: u8 = 0x0b;

const MAX_QUEUED_REPORTS: usize = 64;

/// Standard 63-byte USB HID Boot Keyboard report descriptor (8-byte report).
const KEYBOARD_REPORT_DESC: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, 0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01, 0x75,
    0x01, 0x95, 0x08, 0x81, 0x02, 0x95, 0x01, 0x75, 0x08, 0x81, 0x01, 0x95, 0x05, 0x75, 0x01, 0x05, 0x08,
    0x19, 0x01, 0x29, 0x05, 0x91, 0x02, 0x95, 0x01, 0x75, 0x03, 0x91, 0x01, 0x95, 0x06, 0x75, 0x08, 0x15,
    0x00, 0x25, 0x65, 0x05, 0x07, 0x19, 0x00, 0x29, 0x65, 0x81, 0x00, 0xc0,
];

/// Absolute USB HID Tablet report descriptor (6 bytes: buttons, x u16, y u16, wheel i8).
const TABLET_REPORT_DESC: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x02, // Usage (Mouse)
    0xa1, 0x01, // Collection (Application)
    0x09, 0x01, //   Usage (Pointer)
    0xa1, 0x00, //   Collection (Physical)
    0x05, 0x09, //     Usage Page (Button)
    0x19, 0x01, //     Usage Minimum (1)
    0x29, 0x03, //     Usage Maximum (3)
    0x15, 0x00, //     Logical Minimum (0)
    0x25, 0x01, //     Logical Maximum (1)
    0x95, 0x03, //     Report Count (3)
    0x75, 0x01, //     Report Size (1)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0x95, 0x01, //     Report Count (1)
    0x75, 0x05, //     Report Size (5)
    0x81, 0x01, //     Input (Const)
    0x05, 0x01, //     Usage Page (Generic Desktop)
    0x09, 0x30, //     Usage (X)
    0x09, 0x31, //     Usage (Y)
    0x15, 0x00, //     Logical Minimum (0)
    0x26, 0xff, 0x7f, // Logical Maximum (32767)
    0x35, 0x00, //     Physical Minimum (0)
    0x46, 0xff, 0x7f, // Physical Maximum (32767)
    0x75, 0x10, //     Report Size (16)
    0x95, 0x02, //     Report Count (2)
    0x81, 0x02, //     Input (Data,Var,Abs)
    0x09, 0x38, //     Usage (Wheel)
    0x15, 0x81, //     Logical Minimum (-127)
    0x25, 0x7f, //     Logical Maximum (127)
    0x75, 0x08, //     Report Size (8)
    0x95, 0x01, //     Report Count (1)
    0x81, 0x06, //     Input (Data,Var,Rel)
    0xc0, //   End Collection
    0xc0, // End Collection
];

const KBD_STRINGS: &[&str] = &["Guesthouse", "USB HID Keyboard", "GH-KBD-1"];
const TAB_STRINGS: &[&str] = &["Guesthouse", "USB HID Tablet", "GH-TAB-1"];

fn build_hid_device_desc(product_id: u16) -> Vec<u8> {
    vec![
        18,
        DESC_DEVICE,
        0x00,
        0x02, // bcdUSB 2.00
        0x00,
        0x00,
        0x00,
        64, // bMaxPacketSize0
        0x27,
        0x06, // idVendor 0x0627 (QEMU/Adomax convention)
        (product_id & 0xff) as u8,
        (product_id >> 8) as u8,
        0x01,
        0x00, // bcdDevice 0.01
        1,
        2,
        3,
        1, // bNumConfigurations
    ]
}

fn build_hid_config_desc(subclass: u8, protocol: u8, report_len: u16, max_pkt: u16) -> Vec<u8> {
    vec![
        // Configuration (9)
        9,
        DESC_CONFIG,
        34,
        0,
        1,
        1,
        0,
        0xa0,
        50,
        // Interface (9)
        9,
        DESC_INTERFACE,
        0,
        0,
        1,
        0x03,
        subclass,
        protocol,
        0,
        // HID (9)
        9,
        DESC_HID,
        0x11,
        0x01,
        0,
        1,
        DESC_HID_REPORT,
        (report_len & 0xff) as u8,
        (report_len >> 8) as u8,
        // Endpoint IN 0x81 Interrupt (7)
        7,
        DESC_ENDPOINT,
        0x81,
        0x03,
        (max_pkt & 0xff) as u8,
        (max_pkt >> 8) as u8,
        10, // bInterval
    ]
}

/// USB 2.0 HID Boot Keyboard (`EP 0x81` Interrupt IN, 8-byte boot reports).
pub(super) struct UsbHidKeyboard {
    config_value: u8,
    idle: u8,
    protocol: u8,
    modifiers: u8,
    pressed: BTreeSet<u8>,
    reports: VecDeque<[u8; 8]>,
}

impl UsbHidKeyboard {
    pub(super) fn new() -> Self {
        Self {
            config_value: 0,
            idle: 0,
            protocol: 1,
            modifiers: 0,
            pressed: BTreeSet::new(),
            reports: VecDeque::new(),
        }
    }

    pub(super) fn is_configured(&self) -> bool {
        self.config_value != 0
    }

    pub(super) fn push_evdev(&mut self, evdev: u16, down: bool) {
        if let Some(bit) = evdev_to_modifier_bit(evdev) {
            if down {
                self.modifiers |= bit;
            } else {
                self.modifiers &= !bit;
            }
            self.enqueue_report();
            return;
        }
        if let Some(usage) = evdev_to_hid_usage(evdev) {
            if down {
                if self.pressed.len() < 6 {
                    self.pressed.insert(usage);
                }
            } else {
                self.pressed.remove(&usage);
            }
            self.enqueue_report();
        }
    }

    pub(super) fn release_all(&mut self) -> bool {
        if self.modifiers == 0 && self.pressed.is_empty() {
            return false;
        }
        self.modifiers = 0;
        self.pressed.clear();
        self.enqueue_report();
        true
    }

    fn current_report(&self) -> [u8; 8] {
        let mut r = [0u8; 8];
        r[0] = self.modifiers;
        for (i, &usage) in self.pressed.iter().take(6).enumerate() {
            r[2 + i] = usage;
        }
        r
    }

    fn enqueue_report(&mut self) {
        if self.reports.len() >= MAX_QUEUED_REPORTS {
            self.reports.pop_front();
        }
        self.reports.push_back(self.current_report());
    }
}

impl UsbDevice for UsbHidKeyboard {
    fn speed(&self) -> u32 {
        SPEED_HIGH
    }

    fn reset(&mut self) {
        self.config_value = 0;
        self.idle = 0;
        self.protocol = 1;
        self.modifiers = 0;
        self.pressed.clear();
        self.reports.clear();
    }

    fn handle_control(&mut self, setup: SetupPacket, _data_out: &[u8]) -> ControlResult {
        if let Some(res) = handle_common_standard_control(setup, &mut self.config_value) {
            return res;
        }
        match (setup.bm_request_type & 0x60, setup.b_request) {
            (0x00, REQ_GET_DESCRIPTOR) => match setup.desc_type() {
                DESC_DEVICE => ControlResult::DataIn(build_hid_device_desc(0x0001)),
                DESC_CONFIG => {
                    ControlResult::DataIn(build_hid_config_desc(1, 1, KEYBOARD_REPORT_DESC.len() as u16, 8))
                }
                DESC_STRING => string_descriptor(setup.desc_index(), KBD_STRINGS)
                    .map_or(ControlResult::Stall, ControlResult::DataIn),
                DESC_HID_REPORT => ControlResult::DataIn(KEYBOARD_REPORT_DESC.to_vec()),
                _ => ControlResult::Stall,
            },
            (0x20, HID_GET_REPORT) => ControlResult::DataIn(self.current_report().to_vec()),
            (0x20, HID_GET_IDLE) => ControlResult::DataIn(vec![self.idle]),
            (0x20, HID_GET_PROTOCOL) => ControlResult::DataIn(vec![self.protocol]),
            (0x20, HID_SET_REPORT) => ControlResult::Ack,
            (0x20, HID_SET_IDLE) => {
                self.idle = (setup.w_value >> 8) as u8;
                ControlResult::Ack
            }
            (0x20, HID_SET_PROTOCOL) => {
                self.protocol = (setup.w_value & 0xff) as u8;
                ControlResult::Ack
            }
            _ => ControlResult::Stall,
        }
    }

    fn handle_transfer(&mut self, ep_addr: u8, _data_out: &[u8], _max_in_len: usize) -> TransferResult {
        if ep_addr != 0x81 {
            return TransferResult::Stall;
        }
        match self.reports.pop_front() {
            Some(r) => TransferResult::Complete(r.to_vec()),
            None => TransferResult::Nak,
        }
    }
}

/// USB 2.0 HID Absolute Tablet (`EP 0x81` Interrupt IN, 6-byte reports in `0..32767`).
pub(super) struct UsbHidTablet {
    config_value: u8,
    idle: u8,
    protocol: u8,
    buttons: u8,
    x: u16,
    y: u16,
    reports: VecDeque<[u8; 6]>,
}

impl UsbHidTablet {
    pub(super) fn new() -> Self {
        Self { config_value: 0, idle: 0, protocol: 1, buttons: 0, x: 0, y: 0, reports: VecDeque::new() }
    }

    pub(super) fn is_configured(&self) -> bool {
        self.config_value != 0
    }

    pub(super) fn set_abs(&mut self, axis: u32, value: i32) {
        let clamped = value.clamp(0, 32767) as u16;
        match axis {
            0 => self.x = clamped,
            1 => self.y = clamped,
            _ => {}
        }
    }

    pub(super) fn set_button(&mut self, code: u32, down: bool) {
        // Button bits match TABLET_REPORT_DESC (1 = Left, 2 = Right, 3 = Middle).
        // Canonical Kosm-Input codes: LEFT=0, MIDDLE=1, RIGHT=2.
        // Linux evdev codes: BTN_LEFT=0x110, BTN_RIGHT=0x111, BTN_MIDDLE=0x112.
        let bit = match code {
            0x110 | 0 => 1 << 0, // Left
            0x111 | 2 => 1 << 1, // Right
            0x112 | 1 => 1 << 2, // Middle
            _ => return,
        };
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
    }

    pub(super) fn push_wheel(&mut self, delta: i32) {
        self.enqueue_report(delta.clamp(-127, 127) as i8);
    }

    pub(super) fn sync(&mut self) {
        self.enqueue_report(0);
    }

    pub(super) fn release_all(&mut self) -> bool {
        if self.buttons == 0 {
            return false;
        }
        self.buttons = 0;
        self.sync();
        true
    }

    fn current_report(&self, wheel: i8) -> [u8; 6] {
        let x = self.x.to_le_bytes();
        let y = self.y.to_le_bytes();
        [self.buttons, x[0], x[1], y[0], y[1], wheel as u8]
    }

    fn enqueue_report(&mut self, wheel: i8) {
        if self.reports.len() >= MAX_QUEUED_REPORTS {
            self.reports.pop_front();
        }
        self.reports.push_back(self.current_report(wheel));
    }
}

impl UsbDevice for UsbHidTablet {
    fn speed(&self) -> u32 {
        SPEED_HIGH
    }

    fn reset(&mut self) {
        self.config_value = 0;
        self.idle = 0;
        self.protocol = 1;
        self.buttons = 0;
        self.x = 0;
        self.y = 0;
        self.reports.clear();
    }

    fn handle_control(&mut self, setup: SetupPacket, _data_out: &[u8]) -> ControlResult {
        if let Some(res) = handle_common_standard_control(setup, &mut self.config_value) {
            return res;
        }
        match (setup.bm_request_type & 0x60, setup.b_request) {
            (0x00, REQ_GET_DESCRIPTOR) => match setup.desc_type() {
                DESC_DEVICE => ControlResult::DataIn(build_hid_device_desc(0x0002)),
                DESC_CONFIG => {
                    ControlResult::DataIn(build_hid_config_desc(0, 0, TABLET_REPORT_DESC.len() as u16, 8))
                }
                DESC_STRING => string_descriptor(setup.desc_index(), TAB_STRINGS)
                    .map_or(ControlResult::Stall, ControlResult::DataIn),
                DESC_HID_REPORT => ControlResult::DataIn(TABLET_REPORT_DESC.to_vec()),
                _ => ControlResult::Stall,
            },
            (0x20, HID_GET_REPORT) => ControlResult::DataIn(self.current_report(0).to_vec()),
            (0x20, HID_GET_IDLE) => ControlResult::DataIn(vec![self.idle]),
            (0x20, HID_GET_PROTOCOL) => ControlResult::DataIn(vec![self.protocol]),
            (0x20, HID_SET_REPORT) => ControlResult::Ack,
            (0x20, HID_SET_IDLE) => {
                self.idle = (setup.w_value >> 8) as u8;
                ControlResult::Ack
            }
            (0x20, HID_SET_PROTOCOL) => {
                self.protocol = (setup.w_value & 0xff) as u8;
                ControlResult::Ack
            }
            _ => ControlResult::Stall,
        }
    }

    fn handle_transfer(&mut self, ep_addr: u8, _data_out: &[u8], _max_in_len: usize) -> TransferResult {
        if ep_addr != 0x81 {
            return TransferResult::Stall;
        }
        match self.reports.pop_front() {
            Some(r) => TransferResult::Complete(r.to_vec()),
            None => TransferResult::Nak,
        }
    }
}

fn evdev_to_modifier_bit(code: u16) -> Option<u8> {
    match code {
        29 => Some(1 << 0),  // KEY_LEFTCTRL
        42 => Some(1 << 1),  // KEY_LEFTSHIFT
        56 => Some(1 << 2),  // KEY_LEFTALT
        125 => Some(1 << 3), // KEY_LEFTMETA
        97 => Some(1 << 4),  // KEY_RIGHTCTRL
        54 => Some(1 << 5),  // KEY_RIGHTSHIFT
        100 => Some(1 << 6), // KEY_RIGHTALT
        126 => Some(1 << 7), // KEY_RIGHTMETA
        _ => None,
    }
}

fn evdev_to_hid_usage(code: u16) -> Option<u8> {
    match code {
        1 => Some(0x29),                           // ESC
        2..=10 => Some((code - 2 + 0x1e) as u8),   // 1..9
        11 => Some(0x27),                          // 0
        12 => Some(0x2d),                          // -
        13 => Some(0x2e),                          // =
        14 => Some(0x2a),                          // Backspace
        15 => Some(0x2b),                          // Tab
        16 => Some(0x14),                          // Q
        17 => Some(0x1a),                          // W
        18 => Some(0x08),                          // E
        19 => Some(0x15),                          // R
        20 => Some(0x17),                          // T
        21 => Some(0x1c),                          // Y
        22 => Some(0x18),                          // U
        23 => Some(0x0c),                          // I
        24 => Some(0x12),                          // O
        25 => Some(0x13),                          // P
        26 => Some(0x2f),                          // [
        27 => Some(0x30),                          // ]
        28 => Some(0x28),                          // Enter
        30 => Some(0x04),                          // A
        31 => Some(0x16),                          // S
        32 => Some(0x07),                          // D
        33 => Some(0x09),                          // F
        34 => Some(0x0a),                          // G
        35 => Some(0x0b),                          // H
        36 => Some(0x0d),                          // J
        37 => Some(0x0e),                          // K
        38 => Some(0x0f),                          // L
        39 => Some(0x33),                          // ;
        40 => Some(0x34),                          // '
        41 => Some(0x35),                          // `
        43 => Some(0x31),                          // \
        44 => Some(0x1d),                          // Z
        45 => Some(0x1b),                          // X
        46 => Some(0x06),                          // C
        47 => Some(0x19),                          // V
        48 => Some(0x05),                          // B
        49 => Some(0x11),                          // N
        50 => Some(0x10),                          // M
        51 => Some(0x36),                          // ,
        52 => Some(0x37),                          // .
        53 => Some(0x38),                          // /
        57 => Some(0x2c),                          // Space
        58 => Some(0x39),                          // CapsLock
        59..=68 => Some((code - 59 + 0x3a) as u8), // F1..F10
        87 => Some(0x44),                          // F11
        88 => Some(0x45),                          // F12
        102 => Some(0x4a),                         // Home
        103 => Some(0x52),                         // Up
        104 => Some(0x4b),                         // PageUp
        105 => Some(0x50),                         // Left
        106 => Some(0x4f),                         // Right
        107 => Some(0x4d),                         // End
        108 => Some(0x51),                         // Down
        109 => Some(0x4e),                         // PageDown
        110 => Some(0x49),                         // Insert
        111 => Some(0x4c),                         // Delete
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next_buttons(tablet: &mut UsbHidTablet) -> u8 {
        tablet.sync();
        match tablet.handle_transfer(0x81, &[], 6) {
            TransferResult::Complete(bytes) => bytes[0],
            other => panic!("expected Complete tablet report, got {other:?}"),
        }
    }

    #[test]
    fn tablet_set_button_maps_kosm_and_evdev_codes_to_hid_bits() {
        let mut tablet = UsbHidTablet::new();

        // Canonical Kosm-Input codes: LEFT=0, MIDDLE=1, RIGHT=2.
        tablet.set_button(0, true);
        assert_eq!(next_buttons(&mut tablet), 1 << 0);
        tablet.set_button(0, false);
        assert_eq!(next_buttons(&mut tablet), 0);

        tablet.set_button(1, true);
        assert_eq!(next_buttons(&mut tablet), 1 << 2);
        tablet.set_button(1, false);
        assert_eq!(next_buttons(&mut tablet), 0);

        tablet.set_button(2, true);
        assert_eq!(next_buttons(&mut tablet), 1 << 1);
        tablet.set_button(2, false);
        assert_eq!(next_buttons(&mut tablet), 0);

        // Linux evdev codes: BTN_LEFT=0x110, BTN_RIGHT=0x111, BTN_MIDDLE=0x112.
        tablet.set_button(0x110, true);
        assert_eq!(next_buttons(&mut tablet), 1 << 0);
        tablet.set_button(0x111, true);
        assert_eq!(next_buttons(&mut tablet), (1 << 0) | (1 << 1));
        tablet.set_button(0x112, true);
        assert_eq!(next_buttons(&mut tablet), (1 << 0) | (1 << 1) | (1 << 2));
        tablet.set_button(0x111, false);
        assert_eq!(next_buttons(&mut tablet), (1 << 0) | (1 << 2));
        tablet.set_button(0x112, false);
        assert_eq!(next_buttons(&mut tablet), 1 << 0);
        tablet.set_button(0x110, false);
        assert_eq!(next_buttons(&mut tablet), 0);

        // Unknown button codes are ignored.
        tablet.set_button(99, true);
        assert_eq!(next_buttons(&mut tablet), 0);
    }
}
