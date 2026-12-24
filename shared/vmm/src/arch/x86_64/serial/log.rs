// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What COM1 writes to the console log. Some of a guest's lines can be left out of it, by a text that they
//! have: those that are for whoever is on the port at that moment, and for nobody later.

use super::*;
use std::io::{LineWriter, Write};

/// The log takes each byte as it comes. A text that could be the start of the one to leave out is held back
/// until that is known, so no more is held than that is long.
pub(super) struct ConsoleLog {
    file: LineWriter<CappedLog>,
    /// Empty if nothing is left out. It's all on one line.
    leave_out: Vec<u8>,
    /// How much of that text came last, which isn't in the file yet.
    held: usize,
    /// The text came, so the rest of the line goes nowhere, however long it is.
    leaving_out: bool,
    /// The file has the start of the line that the guest is on.
    begun: bool,
}

impl ConsoleLog {
    pub(super) fn new(log: CappedLog) -> Self {
        let file = LineWriter::new(log);
        Self { file, leave_out: Vec::new(), held: 0, leaving_out: false, begun: false }
    }

    pub(super) fn leave_out(&mut self, text: &[u8]) {
        self.leave_out = text.to_vec();
        self.held = 0;
    }

    pub(super) fn put(&mut self, byte: u8) -> io::Result<()> {
        if self.leaving_out {
            return if byte == b'\n' { self.end_left_out() } else { Ok(()) };
        }
        if self.leave_out.get(self.held) == Some(&byte) {
            self.held += 1;
            if self.held == self.leave_out.len() {
                (self.held, self.leaving_out) = (0, true);
            }
            return Ok(());
        }
        self.begun = byte != b'\n';
        if self.held == 0 {
            return self.file.write_all(&[byte]);
        }
        // It wasn't the text, but the text may have begun later in what was held.
        let mut held = self.leave_out[..self.held].to_vec();
        held.push(byte);
        let goes = (1..held.len()).find(|&from| self.leave_out.starts_with(&held[from..]));
        let goes = goes.unwrap_or(held.len());
        self.held = held.len() - goes;
        self.file.write_all(&held[..goes])
    }

    /// The guest that wrote is gone, wherever it was on its line. The next one begins its own.
    pub(super) fn guest_reset(&mut self) -> io::Result<()> {
        self.held = 0;
        if self.leaving_out { self.end_left_out() } else { Ok(()) }
    }

    /// A line that is left out whole leaves no empty one.
    fn end_left_out(&mut self) -> io::Result<()> {
        self.leaving_out = false;
        if std::mem::take(&mut self.begun) { self.file.write_all(b"\n") } else { Ok(()) }
    }

    pub(super) fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
