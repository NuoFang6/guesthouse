//! `guesthouse-guest take-over [WIDTH HEIGHT HZ]`: makes the display driver's display the only one.
//! It runs in the session at Windows' console, as that session's user, as Windows only lets a session
//! change its own displays; take-over-display.ps1 has it do so, at a sign-in and when the screen's mode
//! is set. It says what it did, a line each with the time, and whatever ran it keeps that.
//!
//! Once ours is the only display it does nothing: Windows remembers the arrangement for this set of
//! monitors. Beside a display on a real GPU it does nothing either (see [`Display::on_real_gpu`]).

use std::fmt;
use std::time::Duration;

#[cfg(test)]
mod tests;
#[cfg(windows)]
pub mod windows;

/// How often to look for the driver's monitor, which can take a while after a start.
const TRIES: u32 = 30;
const PAUSE: Duration = Duration::from_secs(1);

/// The size the display is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl Size {
    /// From up to three words; one that isn't there is what a full HD monitor has.
    pub fn parse(words: &[String]) -> Option<Size> {
        let mut numbers = [1920, 1080, 60];
        if words.len() > numbers.len() {
            return None;
        }
        for (number, word) in numbers.iter_mut().zip(words) {
            *number = word.parse().ok()?;
        }
        let [width, height, hz] = numbers;
        Some(Size { width, height, hz })
    }
}

/// What Windows has of our display's device. Only one that is up can have its monitor come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    /// The driver isn't in.
    None,
    /// Someone disabled it.
    Off,
    /// Windows couldn't start it, for the reason with this number.
    Problem(u32),
    Up,
}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Device::None => f.write_str("none"),
            Device::Off => f.write_str("off"),
            Device::Problem(number) => write!(f, "problem {number}"),
            Device::Up => f.write_str("up"),
        }
    }
}

/// A display as Windows lists them, on the desktop or not.
#[derive(Clone, Debug, Default)]
pub struct Display {
    pub name: String,
    /// The device ID of the adapter it is on.
    pub adapter: String,
    /// Whether it has the driver's monitor.
    pub ours: bool,
    /// Whether it is part of the desktop.
    pub on: bool,
    pub primary: bool,
}

impl Display {
    /// Whether it is on a real GPU: one on PCI other than QEMU's VGA, the VM's own screen. Then this
    /// Windows was started on a real PC, as in a dual boot, where nothing shows our display. One with no
    /// PCI adapter, as remoteman's, is the VM's. Not by name: a real GPU with no driver is Basic Display
    /// too.
    fn on_real_gpu(&self) -> bool {
        let adapter = self.adapter.to_ascii_uppercase();
        adapter.starts_with(r"PCI\") && !adapter.starts_with(r"PCI\VEN_1234&DEV_1111&")
    }
}

/// What this asks of Windows. A change answers with Windows' own number, 0 for done.
pub trait Displays {
    fn device(&mut self) -> Device;
    fn list(&mut self) -> Vec<Display>;
    fn pause(&mut self, time: Duration);
    /// Has it be the primary display at this size, from the next `apply` on.
    fn make_primary(&mut self, name: &str, size: Size) -> i32;
    /// Has it be no part of the desktop, from the next `apply` on.
    fn turn_off(&mut self, name: &str) -> i32;
    fn apply(&mut self) -> i32;
}

pub fn take_over(displays: &mut impl Displays, size: Size, mut say: impl FnMut(String)) {
    // Waiting for a monitor that can't come would only hold up the rest of the console's work.
    let device = displays.device();
    if device != Device::Up {
        return say(format!("our display's device is {device}, leaving things as they are"));
    }
    let Some((ours, others)) = find(displays) else {
        return say("our display never came up, leaving things as they are".into());
    };
    if ours.primary && others.is_empty() {
        return say(format!("{} is already the only display", ours.name));
    }
    if let Some(real) = others.iter().find(|other| other.on_real_gpu()) {
        return say(format!("{} is on a real GPU ({}), leaving things as they are", real.name, real.adapter));
    }
    let done = displays.make_primary(&ours.name, size);
    say(format!("making {} primary: {done}", ours.name));
    // Both in one change: done apart, Windows drops ours to 800x600 at 30, where a mode change fails.
    for other in &others {
        let done = displays.turn_off(&other.name);
        say(format!("turning off {}: {done}", other.name));
    }
    let done = displays.apply();
    say(format!("applying: {done}"));
}

/// Our display, once it is there, and the others that are on the desktop with it.
fn find(displays: &mut impl Displays) -> Option<(Display, Vec<Display>)> {
    for tried in 0..TRIES {
        if tried > 0 {
            displays.pause(PAUSE);
        }
        let mut all = displays.list();
        if let Some(at) = all.iter().position(|display| display.ours) {
            let ours = all.remove(at);
            all.retain(|other| other.on);
            return Some((ours, all));
        }
    }
    None
}
