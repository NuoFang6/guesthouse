// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The rules of sharing copied text between a host's clipboard and a guest's, whichever host and
//! guest they are. What may pass (some text, not too much, no NUL from the guest), the wire format
//! (one JSON object a line: `{"text":"..."}` and `{"hello":1}`), the state that keeps a text from
//! going round twice, and the conversion between Linux and Windows line ends. Version 2 negotiates PNG,
//! rich text, file copies and drag transfers. Binary bodies follow a JSON header.
//! `Session` tracks both versions for a single port.
//!
//! Reaching the guest (a socket, an agent), the threads and the clock, and the setting that turns
//! sharing on stay with each host, as they call the system.

pub mod image;
mod line_ends;
pub mod policy;
pub mod rtf;
mod session;
#[cfg(test)]
mod tests;
mod texts;
pub mod wire;

pub use line_ends::{to_linux_line_ends, to_windows_line_ends};
pub use session::{Arrival, FetchError, GuestOffer, Out, Session};
pub use texts::Texts;
pub use wire::ImageRefused;

use guesthouse_basics::capped_line::read_capped_line;
use std::io::{self, BufRead};

/// The most text the clipboard passes either way.
pub const MOST_CLIPBOARD_TEXT: usize = 1 << 20;
/// The longest line read from the guest: JSON writes some characters as six.
pub const MOST_LINE: usize = 6 * MOST_CLIPBOARD_TEXT + 64;

/// Whether `text` is something the clipboard passes: some text, and not too much of it.
pub fn passes(text: &str) -> bool {
    !text.is_empty() && text.len() <= MOST_CLIPBOARD_TEXT
}

/// The line that tells the other end `text` was copied.
pub fn text_line(text: &str) -> String {
    format!("{}\n", guesthouse_basics::json_text::compact(&serde_json::json!({ "text": text })))
}

/// The line that does so for a guest which then says under `id` when the text is on its clipboard, or that it
/// can't be ([`wire::TOOK`]).
pub fn numbered_text_line(text: &str, id: u64) -> String {
    format!("{}\n", guesthouse_basics::json_text::compact(&serde_json::json!({ "text": text, "id": id })))
}

/// Reads the next line the guest sent. `Ok(None)` is the end of the stream. A line longer than
/// `MOST_LINE`, or one that is not UTF-8, is an error with nothing more than the cap held: the
/// caller drops the connection, and the next one starts clean.
pub fn read_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    read_capped_line(reader, MOST_LINE)
}
