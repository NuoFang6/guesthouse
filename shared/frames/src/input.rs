//! The keyboard and pointer a viewer sends its guest, in Linux's evdev numbers, a line each, as the
//! Linux host has sent them to its GPU guests' sessions (`linux/app-core/src/forwarded_input.rs`):
//!
//! - `m X Y`: the pointer is at X, Y in the picture's own pixels.
//! - `b BUTTON 0|1`: a mouse button (evdev's `BTN_*`) up or down.
//! - `k KEY 0|1`: a key (evdev's `KEY_*`) up or down.
//! - `a AXIS STEPS`: wheel steps, axis 0 up and down (positive is down), 1 left and right
//!   (positive is right).
//!
//! On a Hyper-V socket a line travels as [`Packet::Input`](crate::wire::Packet::Input). The key
//! tables here turn a Windows keyboard's scan codes into evdev's numbers and back, for a viewer on a
//! Windows host and for a Windows guest's side that injects them.

/// evdev's numbers for the mouse buttons.
pub const BUTTON_LEFT: u32 = 272;
pub const BUTTON_RIGHT: u32 = 273;
pub const BUTTON_MIDDLE: u32 = 274;
pub const BUTTON_SIDE: u32 = 275;
pub const BUTTON_EXTRA: u32 = 276;

/// The wheel's axes.
pub const AXIS_VERTICAL: u32 = 0;
pub const AXIS_HORIZONTAL: u32 = 1;

/// The highest key number a guest takes (evdev's `KEY_MAX` is higher; nothing past this is sent).
pub const MOST_KEY: u32 = 0x2ff;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Input {
    MoveTo { x: f64, y: f64 },
    Button { code: u32, down: bool },
    Key { code: u32, down: bool },
    Scroll { axis: u32, steps: i32 },
}

impl Input {
    /// The line, without its newline.
    pub fn line(&self) -> String {
        match *self {
            Self::MoveTo { x, y } => format!("m {x:.1} {y:.1}"),
            Self::Button { code, down } => format!("b {code} {}", u8::from(down)),
            Self::Key { code, down } => format!("k {code} {}", u8::from(down)),
            Self::Scroll { axis, steps } => format!("a {axis} {steps}"),
        }
    }

    /// A line as [`Input::line`] makes it, or `None` for anything else. Lines can come from the
    /// other side, so numbers out of range are refused rather than passed on.
    pub fn parse(line: &str) -> Option<Self> {
        let mut words = line.split(' ');
        let kind = words.next()?;
        let first = words.next()?;
        let second = words.next()?;
        if words.next().is_some() {
            return None;
        }
        let down = || match second {
            "0" => Some(false),
            "1" => Some(true),
            _ => None,
        };
        let input = match kind {
            "m" => {
                let (x, y) = (first.parse::<f64>().ok()?, second.parse::<f64>().ok()?);
                if !x.is_finite() || !y.is_finite() {
                    return None;
                }
                Self::MoveTo { x, y }
            }
            "b" => Self::Button { code: first.parse().ok()?, down: down()? },
            "k" => Self::Key { code: first.parse().ok().filter(|code| *code <= MOST_KEY)?, down: down()? },
            "a" => Self::Scroll {
                axis: first.parse().ok().filter(|axis| *axis <= AXIS_HORIZONTAL)?,
                steps: second.parse().ok()?,
            },
            _ => return None,
        };
        Some(input)
    }
}

/// Keys a Windows keyboard sends with the E0 prefix ("extended"), by scan code, and their evdev
/// numbers. Without the prefix a scan code below 0x59 is already evdev's number: Linux numbered its
/// keys after the PC keyboard's first set. The codes are those of Microsoft's table in "Keyboard Input
/// Overview". The power, sleep and wake keys (0x5e, 0x5f, 0x63) are left out: they are this PC's.
const EXTENDED: &[(u32, u32)] = &[
    (0x10, 165), // previous track
    (0x19, 163), // next track
    (0x1c, 96),  // keypad Enter
    (0x1d, 97),  // right Ctrl
    (0x20, 113), // mute
    (0x21, 140), // calculator
    (0x22, 164), // play/pause
    (0x24, 166), // stop playing
    (0x2e, 114), // volume down
    (0x30, 115), // volume up
    (0x32, 172), // browser home
    (0x35, 98),  // keypad /
    (0x37, 99),  // Print Screen
    (0x38, 100), // right Alt
    (0x45, 69),  // Num Lock (Windows marks it extended)
    (0x46, 119), // Pause, as Ctrl+Break sends it
    (0x47, 102), // Home
    (0x48, 103), // Up
    (0x49, 104), // Page Up
    (0x4b, 105), // Left
    (0x4d, 106), // Right
    (0x4f, 107), // End
    (0x50, 108), // Down
    (0x51, 109), // Page Down
    (0x52, 110), // Insert
    (0x53, 111), // Delete
    (0x5b, 125), // left Windows
    (0x5c, 126), // right Windows
    (0x5d, 127), // Menu
    (0x65, 217), // search
    (0x66, 156), // bookmarks
    (0x67, 173), // refresh
    (0x68, 128), // stop loading
    (0x69, 159), // forward
    (0x6a, 158), // back
    (0x6b, 157), // this computer
    (0x6c, 155), // mail
    (0x6d, 226), // media player
];

/// Keys past the first set's plain range without the prefix: F13 to F24, and the Japanese, Korean and
/// Brazilian keys.
const PLAIN: &[(u32, u32)] = &[
    (0x59, 117), // keypad =
    (0x64, 183), // F13
    (0x65, 184),
    (0x66, 185),
    (0x67, 186),
    (0x68, 187),
    (0x69, 188),
    (0x6a, 189),
    (0x6b, 190),
    (0x6c, 191),
    (0x6d, 192),
    (0x6e, 193), // F23
    (0x70, 93),  // katakana/hiragana
    (0x71, 123), // Hanja
    (0x72, 122), // Hangul
    (0x73, 89),  // ro
    (0x76, 194), // F24
    (0x79, 92),  // henkan
    (0x7b, 94),  // muhenkan
    (0x7d, 124), // yen
    (0x7e, 121), // keypad , (Brazilian)
    // As a window's messages have the two Korean keys.
    (0xf1, 123),
    (0xf2, 122),
];

/// Print Screen, which is another scan code while Alt is held.
const PRINT_SCREEN: u32 = 99;
const PRINT_SCREEN_WITH_ALT: u32 = 0x54;

/// Pause, which a keyboard sends as E1 1D 45 and Windows reports as scan code 0x45 without the
/// prefix (and Num Lock as 0x45 with it).
pub const KEY_PAUSE: u32 = 119;

/// The evdev key for a Windows scan code (set 1) and its extended flag.
pub fn key_from_scan_code(scan_code: u32, extended: bool) -> Option<u32> {
    if extended {
        return EXTENDED.iter().find(|(scan, _)| *scan == scan_code).map(|(_, key)| *key);
    }
    match scan_code {
        0x45 => Some(KEY_PAUSE),
        PRINT_SCREEN_WITH_ALT => Some(PRINT_SCREEN),
        1..=0x58 => Some(scan_code),
        _ => PLAIN.iter().find(|(scan, _)| *scan == scan_code).map(|(_, key)| *key),
    }
}

/// The Windows scan code and extended flag for an evdev key: [`key_from_scan_code`] the other way.
pub fn scan_code_from_key(key: u32) -> Option<(u32, bool)> {
    if let Some((scan, _)) = EXTENDED.iter().find(|(_, code)| *code == key) {
        // Num Lock and Pause go back as Windows itself has them.
        return Some(match key {
            69 => (0x45, true),
            KEY_PAUSE => (0x45, false),
            _ => (*scan, true),
        });
    }
    match key {
        1..=0x58 => Some((key, false)),
        _ => PLAIN.iter().find(|(_, code)| *code == key).map(|(scan, _)| (*scan, false)),
    }
}

#[cfg(test)]
mod tests;
