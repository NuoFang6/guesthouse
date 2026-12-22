//! In place of window-size.ps1: runs in the user's session, with the user's ordinary rights, while a
//! viewer that sizes the screen to its window is open. It only answers: on loopback, and only a caller
//! that shows it has the key its start wrote it first, which is new at each start. A request is a
//! width, a height, a rate and the driver's list of modes. A size the driver's monitor doesn't list
//! has to be added to those, which makes the driver show Windows the monitor again, and only an
//! administrator may tell the driver: so the helper answers with the modes to give it, the agent
//! (window-size-ask.ps1) gives them, and asks again with `listed` after the modes, when the helper
//! waits for Windows to list the size and switches to it. While an app has the screen in fullscreen,
//! the screen is left alone: a game whose resolution changes under it can close, so the size waits
//! until the app leaves fullscreen.

use super::{read_key, serve};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

pub(crate) mod screen;
#[cfg(test)]
mod tests;

const PORT: u16 = 8768;
const LONGEST_REQUEST: usize = 4096;
/// The monitor is away for about a tenth of a second. This is for a Windows that is busy.
const LIST_WAIT: Duration = Duration::from_millis(4000);

pub fn run() -> i32 {
    let Some(key) = read_key() else { return 1 };
    let mut sizer = Sizer::new(LIST_WAIT);
    // The request, Windows' four seconds at most and the answer.
    serve(SocketAddr::from((Ipv4Addr::LOCALHOST, PORT)), &key, Duration::from_secs(10), |link| {
        // A request that makes no sense gets no answer, and the next one is heard.
        let Some(request) = link.read_line(LONGEST_REQUEST).and_then(|line| Request::parse(&line)) else {
            return;
        };
        let answer = sizer.size(&mut screen::Windows, &request);
        link.send(&answer);
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: i32,
    pub height: i32,
    pub rate: i32,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}x{}x{}", self.width, self.height, self.rate)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub mode: Mode,
    /// The driver's modes, as the host sent them.
    pub modes: String,
    /// Whether the agent has just given the driver the modes.
    pub listed: bool,
}

impl Request {
    /// Four words, or five with `listed` last; numbers as PowerShell read them.
    pub fn parse(line: &str) -> Option<Request> {
        let parts: Vec<&str> = line.split(' ').collect();
        let listed = parts.len() == 5 && parts[4].eq_ignore_ascii_case("listed");
        if parts.len() != 4 && !listed {
            return None;
        }
        let mode = Mode { width: to_int(parts[0])?, height: to_int(parts[1])?, rate: to_int(parts[2])? };
        Some(Request { mode, modes: parts[3].to_owned(), listed })
    }
}

/// A number as PowerShell gives an [int] parameter one from text: blanks around it passed over and
/// none at all as 0, a sign, decimal or 0x hex, and a fraction or exponent rounded half to even.
pub fn to_int(text: &str) -> Option<i32> {
    let text = text.trim();
    if text.is_empty() {
        return Some(0);
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if let Some(hex) = digits.strip_prefix("0x").or_else(|| digits.strip_prefix("0X")) {
        if hex.is_empty() || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        // As a literal: up to 32 bits, an int, the top one its sign.
        let value = i64::from(u32::try_from(u64::from_str_radix(hex, 16).ok()?).ok()? as i32);
        return i32::try_from(if negative { -value } else { value }).ok();
    }
    let number = |byte: u8| byte.is_ascii_digit() || matches!(byte, b'.' | b'e' | b'E' | b'+' | b'-');
    if !digits.starts_with(|c: char| c.is_ascii_digit() || c == '.') || !digits.bytes().all(number) {
        return None;
    }
    let value: f64 = digits.parse().ok()?;
    let value = if negative { -value } else { value }.round_ties_even();
    (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&value).then_some(value as i32)
}

/// What the helper asks of Windows: the screen of the driver's display.
pub trait Screen {
    /// The driver's display, if it is the one Windows shows on.
    fn find(&mut self) -> Option<Vec<u16>>;
    fn lists(&mut self, display: &[u16], mode: Mode) -> bool;
    fn is(&mut self, display: &[u16], mode: Mode) -> bool;
    /// Whether an app has the screen in fullscreen.
    fn app_fullscreen(&mut self) -> bool;
    /// Switches the display to the mode, saved as its own; Windows' answer, 0 for done.
    fn set(&mut self, display: &[u16], mode: Mode) -> i32;
    /// A wait before looking again for the mode on a display that is away.
    fn pause(&mut self);
}

pub struct Sizer {
    /// The size before this one stays in the list, so that Windows comes back to it, and not to some
    /// other size first, when the monitor returns.
    before: String,
    list_wait: Duration,
}

impl Sizer {
    pub fn new(list_wait: Duration) -> Self {
        Sizer { before: String::new(), list_wait }
    }

    /// The answer to a request.
    pub fn size(&mut self, screen: &mut impl Screen, request: &Request) -> String {
        let mode = request.mode;
        let mut display = screen.find();
        if request.listed {
            // The driver was just given the modes, and its monitor is away for a moment.
            let clock = Instant::now();
            while !display.as_deref().is_some_and(|display| screen.lists(display, mode))
                && clock.elapsed() < self.list_wait
            {
                screen.pause();
                display = screen.find();
            }
            let Some(display) = display.as_deref() else { return "no driver display".into() };
            if !screen.lists(display, mode) {
                return "not listed".into();
            }
            self.before = mode.to_string();
        }
        let Some(display) = display.as_deref() else { return "no driver display".into() };
        let set = format!("set {}x{}", mode.width, mode.height);
        if screen.is(display, mode) {
            return set;
        }
        if screen.app_fullscreen() {
            return "held by a fullscreen app".into();
        }
        if !screen.lists(display, mode) {
            return format!(
                "modes {}",
                with_modes(&request.modes, [self.before.as_str(), &mode.to_string()])
            );
        }
        match screen.set(display, mode) {
            0 => set,
            result => format!("refused {result}"),
        }
    }
}

/// The host's modes with those of the more that aren't among them yet, once each.
fn with_modes(modes: &str, more: [&str; 2]) -> String {
    let mut all = vec![modes];
    for mode in more {
        let listed = modes.split(',').any(|listed| listed.eq_ignore_ascii_case(mode));
        if !mode.is_empty() && !listed && !all[1..].contains(&mode) {
            all.push(mode);
        }
    }
    all.join(",")
}
