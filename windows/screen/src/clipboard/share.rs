//! What may pass between the two clipboards, and when.
//!
//! - Nothing passes either way unless the window is in front.
//! - The guest gets this PC's text when the person pastes there, or, once they share the clipboard with the
//!   machine, also as the window gets the keyboard. It never gets what its program marked as secret.
//! - The guest's text gets onto this PC's clipboard right after the person copied there, or, once the clipboard
//!   is shared, whenever the guest copies, though not more often than once a second. Else it's dropped, and not
//!   kept for later.
//! - The last copy counts: what was copied in the guest isn't replaced by something older of this PC's.

use std::time::{Duration, Instant};

use guesthouse_clipboard_core::{passes, to_linux_line_ends, to_windows_line_ends};

use super::pc::{PcClipboard, Read};

/// How long after the person's copy the guest's text may take to come. Its helper may look only twice a second.
const COPY_PATIENCE: Duration = Duration::from_secs(2);
/// The time from one of the guest's texts on this PC's clipboard to the next that no keys were pressed for.
const BETWEEN_TEXTS: Duration = Duration::from_secs(1);

/// Keys that the person pressed for the guest's programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Chord {
    /// Or cut.
    Copy,
    Paste,
}

const CTRLS: [u32; 2] = [29, 97];
const SHIFTS: [u32; 2] = [42, 54];
/// With Alt or a Windows key it's something else.
const OTHERS: [u32; 4] = [56, 100, 125, 126];
const INSERT: u32 = 110;

/// What pressing `key` does with those that are `held`, all by Linux's numbers. `letter` is what the key has on
/// it in this PC's layout.
pub(crate) fn chord(key: u32, held: &[u32], letter: impl Fn(u32) -> Option<char>) -> Option<Chord> {
    let holds = |keys: &[u32]| keys.iter().any(|key| held.contains(key));
    if holds(&OTHERS) {
        return None;
    }
    match (holds(&CTRLS), holds(&SHIFTS)) {
        (true, false) if key == INSERT => Some(Chord::Copy),
        (false, true) if key == INSERT => Some(Chord::Paste),
        // A terminal's have Shift too.
        (true, _) => match letter(key)? {
            'C' | 'X' => Some(Chord::Copy),
            'V' => Some(Chord::Paste),
            _ => None,
        },
        _ => None,
    }
}

/// Text that the guest says was copied there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Copied {
    pub(crate) text: String,
    /// Which of the guest's helpers says so.
    pub(crate) helper: u64,
    /// It came as soon as the helper did, so it may have been there for long.
    pub(crate) is_old: bool,
}

/// The guest's last text, if it came too soon after the one before.
struct Waiting {
    until: Instant,
    /// This PC's last copy as it came. One that is made here meanwhile is later.
    sequence: u32,
    copied: Copied,
}

pub(crate) struct Share {
    shares: bool,
    /// Which of this PC's copies the guest has, or needn't get any more, and which of its helpers that is.
    known: Option<(u32, u64)>,
    /// The last text that the guest was given.
    given: Option<String>,
    /// Whether something was copied there since.
    has_later: bool,
    /// When the person pressed the keys that copy, until a text has come for them.
    copied_at: Option<Instant>,
    /// When a text of the guest's last got here.
    written_at: Option<Instant>,
    waiting: Option<Waiting>,
}

impl Share {
    pub(crate) fn new(shares: bool) -> Self {
        Self {
            shares,
            known: None,
            given: None,
            has_later: false,
            copied_at: None,
            written_at: None,
            waiting: None,
        }
    }

    pub(crate) fn shares(&self) -> bool {
        self.shares
    }

    pub(crate) fn set_shares(&mut self, shares: bool) {
        self.shares = shares;
        self.waiting = None;
    }

    /// The window isn't in front any more, so what waits doesn't get here, and nor does what the person copied
    /// there and hasn't come yet. They may copy something here before they are back.
    pub(crate) fn leaves(&mut self) {
        (self.waiting, self.copied_at) = (None, None);
    }

    /// The guest wasn't told of the last text after all.
    pub(crate) fn was_not_given(&mut self) {
        (self.known, self.given) = (None, None);
    }

    /// The guest couldn't take the last text. It gets that at the next paste, if nothing was copied there
    /// since.
    pub(crate) fn was_refused(&mut self) {
        if !self.has_later {
            self.was_not_given();
        }
    }

    /// When [`Share::look_again`] has something to do.
    pub(crate) fn next_look(&self) -> Option<Instant> {
        self.waiting.as_ref().map(|waiting| waiting.until)
    }

    /// Puts the text that waits onto this PC's clipboard, if it's time and it's still the last copy. Whether it
    /// did.
    pub(crate) fn look_again(&mut self, pc: &mut dyn PcClipboard, now: Instant) -> bool {
        let Some(waiting) = self.waiting.take_if(|waiting| waiting.until <= now) else { return false };
        pc.sequence() == waiting.sequence && self.guest_copied(waiting.copied, pc, now)
    }

    /// The person pressed the keys that copy in the guest.
    pub(crate) fn copies(&mut self, now: Instant) {
        self.copied_at = Some(now);
    }

    /// This PC's text for the guest's `helper`, if it's to get one now. The caller has seen that the person
    /// pasted, or shares the clipboard.
    pub(crate) fn for_guest(&mut self, helper: u64, pc: &mut dyn PcClipboard) -> Option<String> {
        if !pc.in_front() {
            return None;
        }
        // Before the text: if that changes in between, it's read once more the next time.
        let now = (pc.sequence(), helper);
        if self.known == Some(now) {
            return None;
        }
        let text = match pc.read() {
            Read::Text(text) => to_linux_line_ends(&text),
            Read::Nothing | Read::Secret | Read::TooLong => {
                self.known = Some(now);
                return None;
            }
            Read::Busy => return None,
        };
        self.known = Some(now);
        if !passes(&text) || text.contains('\0') {
            return None;
        }
        (self.given, self.has_later) = (Some(text.clone()), false);
        Some(text)
    }

    /// Puts what was copied in the guest onto this PC's clipboard, if it may get there. Whether it did now.
    pub(crate) fn guest_copied(&mut self, copied: Copied, pc: &mut dyn PcClipboard, now: Instant) -> bool {
        let person_copied = self.copied_at.is_some_and(|at| now.duration_since(at) <= COPY_PATIENCE);
        if !pc.in_front() || copied.is_old && !person_copied {
            return false;
        }
        // This one is later.
        self.waiting = None;
        let sequence = pc.sequence();
        let is_known = self.known.is_some_and(|(known, _)| known == sequence);
        // It may say what it was just given. This PC has that, and maybe in more formats than text.
        if is_known && self.given.as_ref() == Some(&copied.text) {
            return false;
        }
        self.has_later = true;
        let helper = copied.helper;
        let next = self.written_at.map(|at| at + BETWEEN_TEXTS).filter(|next| *next > now);
        let mut is_here = false;
        if let Some(until) = next.filter(|_| self.shares && !person_copied) {
            self.waiting = Some(Waiting { until, sequence, copied });
        } else if self.shares || person_copied {
            let text = cleaned(&copied.text);
            if !passes(&text) || !pc.write(&to_windows_line_ends(&text)) {
                return false;
            }
            // One press of the keys is for one text.
            (self.given, self.copied_at, self.written_at) = (None, None, Some(now));
            is_here = true;
        }
        // The guest has a later copy than this PC now, whether or not that one got here.
        self.known = Some((pc.sequence(), helper));
        is_here
    }
}

/// A guest's text without the characters that a program may take for commands, such as a terminal that it's
/// pasted into.
fn cleaned(text: &str) -> String {
    let text = to_linux_line_ends(text).replace('\r', "\n");
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}
