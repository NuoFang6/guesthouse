//! Copy and paste of text between this PC and a Linux guest on Guesthouse's own VMM. The guest's own helper
//! (`guest/linux/setup/guest/clipboard.py`) speaks on a serial port of the machine, in the words that every host
//! uses (`guesthouse_clipboard_core`), and the service hands this window the other end of it.
//!
//! What may pass is [`share`]'s to say, [`guest`] talks to the helper on threads of its own, and [`pc`] is this
//! PC's clipboard, which the window's thread alone uses.

mod guest;
pub(crate) mod pc;
pub(crate) mod share;

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use guesthouse_hcs::serial::SerialPort;
use windows::Win32::Foundation::HANDLE;

use guest::Guest;
use pc::PcClipboard;
use share::Share;
pub(crate) use share::{Chord, chord};

/// How long the key that pastes waits for the text before it, which the guest's helper has to put on the
/// guest's clipboard first and doesn't say when it has.
const PASTE_PAUSE: Duration = Duration::from_millis(250);
/// As much text takes a millisecond more.
const PER_MILLISECOND: usize = 4096;
/// How often a helper that says hello while the window has the keyboard is given a text at most.
const BETWEEN_HELPERS: Duration = Duration::from_secs(1);

pub(crate) struct Clipboard {
    guest: Guest,
    share: Share,
    pc: Box<dyn PcClipboard>,
    /// The guest's helper, by how many have said hello, that was last looked at.
    helper: u64,
    has_focus: bool,
    /// This PC's last copy when the window got the keyboard or the person turned sharing on. A later one is
    /// shared once the window gets the keyboard again.
    shared_copy: Option<u32>,
    /// When a helper was last given a text for its hello.
    greeted_at: Option<Instant>,
}

impl Clipboard {
    /// `shares` is the machine's setting ([`read_shared`]).
    pub(crate) fn new(port: SerialPort, pc: Box<dyn PcClipboard>, shares: bool) -> io::Result<Self> {
        Ok(Self {
            guest: Guest::start(port)?,
            share: Share::new(shares),
            pc,
            helper: 0,
            has_focus: false,
            shared_copy: None,
            greeted_at: None,
        })
    }

    /// Set when the guest has said something; [`Clipboard::look`] then takes it.
    pub(crate) fn arrived(&self) -> HANDLE {
        self.guest.arrived()
    }

    /// Whether the guest's helper can still be reached. Once it can't, this is of no more use.
    pub(crate) fn is_over(&self) -> bool {
        self.guest.is_over()
    }

    /// When to look again although nothing has arrived.
    pub(crate) fn next_look(&self) -> Option<Instant> {
        self.share.next_look()
    }

    /// Takes what the guest has copied, and gives it what this PC has if that's shared and the window just got the
    /// keyboard, or the guest its helper. Whether a text of the guest's is on this PC's clipboard now.
    pub(crate) fn look(&mut self, has_focus: bool, now: Instant) -> bool {
        let heard = self.guest.take();
        let mut is_here = self.share.look_again(&mut *self.pc, now);
        if let Some(copied) = heard.copied {
            is_here |= self.share.guest_copied(copied, &mut *self.pc, now);
        }
        let gets_focus = has_focus && !self.has_focus;
        if !has_focus && self.has_focus {
            // What it hasn't read by now isn't for later.
            self.take_back();
            self.share.leaves();
        }
        let is_new_helper = heard.helper != self.helper;
        (self.helper, self.has_focus) = (heard.helper, has_focus);
        if gets_focus {
            self.shared_copy = Some(self.pc.sequence());
        }
        if has_focus && self.share.shares() && (gets_focus || is_new_helper && self.may_greet(now)) {
            self.offer();
        }
        is_here
    }

    /// Whether a helper that has just said hello is given this PC's text for it: the one that was shared already,
    /// and not again and again.
    fn may_greet(&mut self, now: Instant) -> bool {
        let is_soon = self.greeted_at.is_some_and(|at| now.duration_since(at) < BETWEEN_HELPERS);
        if is_soon || self.shared_copy != Some(self.pc.sequence()) {
            return false;
        }
        self.greeted_at = Some(now);
        true
    }

    /// What the guest hasn't been told of yet, it isn't told. It gets that anew when it's to have it.
    fn take_back(&mut self) {
        if self.guest.withdraw() {
            self.share.was_not_given();
        }
    }

    /// The person pressed keys that copy or paste in the guest. How long the last of them has to wait, if the
    /// guest was given something for it.
    pub(crate) fn pressed(&mut self, chord: Chord, now: Instant) -> Option<Duration> {
        match chord {
            Chord::Copy => {
                self.share.copies(now);
                None
            }
            Chord::Paste => {
                let length = self.offer()?;
                Some(PASTE_PAUSE + Duration::from_millis((length / PER_MILLISECOND) as u64))
            }
        }
    }

    /// The person turned sharing on or off.
    pub(crate) fn set_shares(&mut self, shares: bool) {
        self.share.set_shares(shares);
        if shares {
            self.shared_copy = Some(self.pc.sequence());
            self.offer();
        } else {
            self.take_back();
        }
    }

    /// Gives the guest this PC's text if it's a new one for it, and says how long that is.
    fn offer(&mut self) -> Option<usize> {
        // Nobody would hear it. It isn't even read then.
        let helper = self.guest.helper()?;
        let text = self.share.for_guest(helper, &mut *self.pc)?;
        if !self.guest.give(helper, &text) {
            // Another one has come meanwhile.
            self.share.was_not_given();
            return None;
        }
        Some(text.len())
    }
}

/// Whether the person shares the clipboard with the machine `name`, kept in `folder` as `viewer-NAME.clipboard`.
/// The file says which `machine` it's about by its ID, so it's no other's of the same name. Without an ID it's off.
pub(crate) fn read_shared(folder: &Path, name: &str, machine: Option<u128>) -> bool {
    let said = std::fs::read_to_string(folder.join(setting_file(name)));
    machine.is_some_and(|machine| said.is_ok_and(|said| said == shared_with(machine)))
}

pub(crate) fn write_shared(folder: &Path, name: &str, machine: Option<u128>, shares: bool) -> io::Result<()> {
    std::fs::create_dir_all(folder)?;
    let said = machine.filter(|_| shares).map_or_else(|| "off\n".into(), shared_with);
    std::fs::write(folder.join(setting_file(name)), said)
}

fn shared_with(machine: u128) -> String {
    format!("shared with {machine:032x}\n")
}

fn setting_file(name: &str) -> String {
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { '_' }).collect();
    format!("viewer-{safe}.clipboard")
}

#[cfg(test)]
mod tests;
