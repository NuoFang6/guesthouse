// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the two ends hold, and what to say when a text changes at either.

use crate::wire::{self, Word};
use crate::{passes, text_line};

/// What the two ends hold.
#[derive(Default)]
pub struct Texts {
    /// The text both ends have, or will once the guest listens.
    last: Option<String>,
    /// What the guest copied and the host has not taken yet.
    for_host: Option<String>,
    /// Whether the guest's helper said hello on this connection.
    listening: bool,
}

impl Texts {
    /// The host's clipboard holds `text`. Returns the line to send now, if any.
    pub fn offered(&mut self, text: &str) -> Option<String> {
        if !passes(text) || self.last.as_deref() == Some(text) {
            return None;
        }
        self.last = Some(text.to_string());
        // What the guest copied before is older than this.
        self.for_host = None;
        self.listening.then(|| text_line(text))
    }

    /// A line came from the guest. Returns the line to answer with, if any.
    /// With sharing `on` off nothing is kept or answered with, but a hello is still noted, as the
    /// guest says it once: whatever is offered once sharing is on goes to it then.
    pub fn arrived(&mut self, line: &str, on: bool) -> Option<String> {
        match wire::word(line) {
            Word::Hello { .. } => self.hello(on),
            Word::Text(text) => {
                self.copied(text, on);
                None
            }
            _ => None,
        }
    }

    pub(crate) fn hello(&mut self, on: bool) -> Option<String> {
        let first = !self.listening;
        self.listening = true;
        (first && on).then(|| self.last.as_deref().map(text_line)).flatten()
    }

    pub(crate) fn copied(&mut self, text: String, on: bool) -> bool {
        if !on || !passes(&text) || text.contains('\0') || self.last.as_deref() == Some(&text) {
            return false;
        }
        self.last = Some(text.clone());
        self.for_host = Some(text);
        true
    }

    /// The other kind took the clipboard (an image, at either end): no text is shared now, so the
    /// next one goes even if it is the last one again, and what the guest copied before is older.
    pub fn forget(&mut self) {
        self.last = None;
        self.for_host = None;
    }

    /// The connection ended: the guest must say hello again before it is sent anything.
    pub fn hung_up(&mut self) {
        self.listening = false;
    }

    /// What the guest copied since the last call, if anything.
    pub fn take_for_host(&mut self) -> Option<String> {
        self.for_host.take()
    }

    /// The text both ends have, or will once the guest listens. A host's tests wait on it to know
    /// an offer was looked at.
    pub fn last_text(&self) -> Option<&str> {
        self.last.as_deref()
    }

    /// What the guest copied and the host has not taken, without taking it.
    pub fn waiting_for_host(&self) -> Option<&str> {
        self.for_host.as_deref()
    }
}
