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

use guest::{Given, Guest};
use pc::PcClipboard;
use share::Share;
pub(crate) use share::{Chord, chord};

/// How long the key that pastes waits at most for the guest's helper to say that the text before it is on the
/// guest's clipboard.
const ANSWER_PATIENCE: Duration = Duration::from_secs(2);
/// How long it waits once the helper has, as the guest's programs have to hear of it too. That's as long as
/// the answer took, within these.
const AFTER_ANSWER: (Duration, Duration) = (Duration::from_millis(50), Duration::from_millis(500));
/// How long it waits at least, and for an older helper, which doesn't say so.
const PASTE_PAUSE: Duration = Duration::from_millis(250);
/// As much text takes a millisecond more.
const PER_MILLISECOND: usize = 4096;
/// How often a helper that says hello while the window has the keyboard is given a text at most.
const BETWEEN_HELPERS: Duration = Duration::from_secs(1);

/// What the key that pastes has to wait for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    pub(crate) length: Duration,
    /// The number of the answer that ends it ([`Clipboard::take_answer`]).
    pub(crate) answer: Option<u64>,
}

/// The last text that the guest was given.
struct Last {
    /// Until the helper has said something of it. An older one never does.
    number: Option<u64>,
    given_at: Instant,
    /// When a key may paste it, as far as is known by now.
    ready_at: Instant,
    /// Whether a key waits for it. Those behind that one needn't.
    is_waited_for: bool,
}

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
    last: Option<Last>,
    answer: Option<(u64, Instant)>,
}

impl Clipboard {
    /// `shares` is the machine's setting ([`read_shared`]).
    pub(crate) fn new(port: SerialPort, pc: Box<dyn PcClipboard>, shares: bool) -> io::Result<Self> {
        Ok(Self {
            guest: Guest::start(port, 0)?,
            share: Share::new(shares),
            pc,
            helper: 0,
            has_focus: false,
            shared_copy: None,
            greeted_at: None,
            last: None,
            answer: None,
        })
    }

    /// Set when the guest has said something; [`Clipboard::look`] then takes it.
    pub(crate) fn arrived(&self) -> HANDLE {
        self.guest.arrived()
    }

    /// Whether the guest's helper can't be reached any more. This is of no use then until it goes on with another VMM.
    pub(crate) fn is_over(&self) -> bool {
        self.guest.is_over()
    }

    /// Lets go of the way to the guest, so that it's over.
    pub(crate) fn leave(&mut self) {
        self.guest.leave();
        (self.last, self.answer) = (None, None);
    }

    /// Goes on with the way to the guest that the machine's next VMM has. For the guest it's as if its helper had
    /// started again: it may get what was shared already, and nothing that was copied on this PC since.
    pub(crate) fn go_on(&mut self, port: SerialPort) -> io::Result<()> {
        self.leave();
        self.guest = Guest::start(port, self.guest.helpers())?;
        self.helper = 0;
        Ok(())
    }

    /// Whether the person shares the clipboard with the guest.
    pub(crate) fn shares(&self) -> bool {
        self.share.shares()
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
        if let Some(answer) = heard.answer {
            // Of a text before the last one, it's not known when that was given.
            let mut ready_at = now + PASTE_PAUSE;
            if let Some(last) = self.last.as_mut().filter(|last| last.number == Some(answer.number)) {
                let took = now.saturating_duration_since(last.given_at);
                last.number = None;
                last.ready_at = last.ready_at.max(now + took.clamp(AFTER_ANSWER.0, AFTER_ANSWER.1));
                ready_at = last.ready_at;
                if !answer.is_there {
                    ready_at = now;
                    self.last = None;
                    self.share.was_refused();
                }
            }
            self.answer = Some((answer.number, ready_at));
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
            self.offer(now);
        }
        is_here
    }

    /// The guest's helper has said that it's done with the text of this number, and with any earlier one. When a
    /// key may paste it.
    pub(crate) fn take_answer(&mut self) -> Option<(u64, Instant)> {
        self.answer.take()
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
            self.last = None;
        }
    }

    /// The person pressed keys that copy or paste in the guest. What the last of them has to wait for, if the
    /// guest was given something that it may not have yet.
    pub(crate) fn pressed(&mut self, chord: Chord, now: Instant) -> Option<Wait> {
        match chord {
            Chord::Copy => {
                self.share.copies(now);
                None
            }
            Chord::Paste => {
                self.offer(now);
                // It may also have been given before, as with a window that has just got the keyboard.
                let last = self.last.as_mut().filter(|last| !last.is_waited_for)?;
                last.is_waited_for = true;
                let answered_by = last.number.map(|_| last.given_at + ANSWER_PATIENCE);
                let until = answered_by.map_or(last.ready_at, |by| by.max(last.ready_at));
                let length = until.saturating_duration_since(now);
                (!length.is_zero()).then_some(Wait { length, answer: last.number })
            }
        }
    }

    /// The person turned sharing on or off.
    pub(crate) fn set_shares(&mut self, shares: bool) {
        self.share.set_shares(shares);
        if shares {
            self.shared_copy = Some(self.pc.sequence());
            self.offer(Instant::now());
        } else {
            self.take_back();
        }
    }

    /// Gives the guest this PC's text if it's a new one for it.
    fn offer(&mut self, now: Instant) {
        // Nobody would hear it. It isn't even read then.
        let Some(helper) = self.guest.helper() else { return };
        let Some(text) = self.share.for_guest(helper, &mut *self.pc) else { return };
        let number = match self.guest.give(helper, &text) {
            Given::Answered(number) => Some(number),
            Given::Unanswered => None,
            Given::Not => {
                // Another one has come meanwhile.
                self.share.was_not_given();
                self.last = None;
                return;
            }
        };
        let ready_at = now + PASTE_PAUSE + Duration::from_millis((text.len() / PER_MILLISECOND) as u64);
        self.last = Some(Last { number, given_at: now, ready_at, is_waited_for: false });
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
