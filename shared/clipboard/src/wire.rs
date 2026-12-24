// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The port's words of version 2: kinds besides text, and raw bytes after a header line.
//!
//! Version 1 is `{"hello":1}` and `{"text":"..."}`. A helper of version 2 says
//! `{"hello":2,"kinds":["text","image/png"]}`; the host answers a hello of 2 or more with its own
//! hello and kinds, and neither end says a word of version 2 before it saw the other's hello. An
//! old end ignores every line without `text`, so each pairing of old and new ends passes text as
//! version 1 did. A Windows helper opening the port sets `start` to true only on its initial
//! hello, so the host can distinguish a new process on the same socket from an idle probe.
//!
//! | word | from | meaning |
//! |---|---|---|
//! | `{"data":{"id":I,"kind":K,"bytes":N,"sha256":H}}` and N raw bytes | either | what was copied (host → guest), or the answer to `want` (guest → host) |
//! | `{"drop":{"id":I}}` | host | settle the drop target for data I before packing begins |
//! | `{"drop":{"id":I,"folder":F}}` | guest | reservation I settled on folder F |
//! | `{"drop":{"id":I,"cancel":true}}` | host | free reservation I after cancellation, timeout or failed packing |
//! | `{"offer":{"id":I,"kind":K}}` | guest | its clipboard holds kind K; no bytes |
//! | `{"want":{"id":I,"kind":K}}` | either | send offer I's bytes now |
//! | `{"took":I}` | guest | data I is on its clipboard |
//! | `{"refuse":{"id":I,"why":W}}` | either | data I or want I is not served |
//! | `{"gone":I}` | guest | offer I is no longer on its clipboard |
//!
//! With "drop-target" the guest settles the folder of a drop at {"drop":{"id":I}}, before the files
//! come, and answers {"drop":{"id":I,"folder":F}} or refuses it.
//! With "mac-offer" the host can send {"offer":{"id":I,"kinds":[...]}} without contents.
//! The guest chooses one advertised kind with want. The reply uses the same ID in a data
//! header or {"text":"...","reply":I}. An expired offer has no reply.
//!
//! `bytes` is checked against `MOST_DATA` before a byte of the body is read, and the body against
//! `sha256` (lowercase hex) when it is all there.
//!
//! A helper that names "took" among the kinds of its hello, of either version, says when a text is
//! on its clipboard: the host then sends {"text":"...","id":I}, and gets `took` or `refuse`. Neither
//! end does anything new with one that doesn't say so.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The version this end speaks.
pub const VERSION: u64 = 2;
/// The kind of a PNG image, the one image kind that crosses: the guest's programs want it.
pub const PNG: &str = "image/png";
/// Optional kinds negotiated by the Windows session helper. RTF carries its plain fallback.
pub const RICH: &str = "text/rtf+plain";
pub const FILES: &str = "files";
pub const DROP: &str = "drop";
pub const DRAG: &str = "drag";
pub const MAC_OFFER: &str = "mac-offer";
/// Said by a helper that settles a drop's folder when it is told of the drop, and answers with it.
pub const DROP_TARGET: &str = "drop-target";
pub const EXTRA: [&str; 4] = [RICH, FILES, DROP, DRAG];

pub fn extended_hello() -> String {
    line(&json!({"hello": VERSION, "kinds": ["text", PNG, RICH, FILES, DROP, DRAG, MAC_OFFER, DROP_TARGET]}))
}

/// The kinds this end knows, as its hello names them.
pub const KINDS: [&str; 2] = ["text", PNG];
/// The most bytes one transfer carries, either way.
pub const MOST_DATA: u64 = 64 << 20;
/// Named by a guest that says when a text is on its clipboard.
pub const TOOK: &str = "took";

/// A rich item contains UTF-8 text, one separator byte and the RTF payload.
pub fn body_limit(kind: &str) -> u64 {
    if kind == RICH { crate::MOST_CLIPBOARD_TEXT as u64 + 1 + (4 << 20) } else { MOST_DATA }
}

/// What a line says.
#[derive(Debug, PartialEq, Eq)]
pub enum Word {
    /// The other end's hello, with its version (1 when it named none) and kinds.
    Hello {
        version: u64,
        kinds: Vec<String>,
        start: bool,
    },
    /// Copied text, as in version 1.
    Text(String),
    /// A header: `bytes` raw bytes follow it.
    Data {
        id: u64,
        kind: String,
        bytes: u64,
        sha256: [u8; 32],
    },
    Offer {
        id: u64,
        kind: String,
    },
    Want {
        id: u64,
        kind: String,
    },
    Took(u64),
    Refuse {
        id: u64,
        why: String,
    },
    DropSettled {
        id: u64,
        folder: String,
    },
    Gone(u64),
    /// A data header whose length is known but whose rest is not right: its body follows and is
    /// read past, unless the length is above `MOST_DATA` too.
    BadData {
        id: u64,
        bytes: u64,
    },
    /// A line of no meaning here, or one that is not JSON: ignored, as version 1 does.
    Other,
}

fn id_of(value: &Value) -> Option<u64> {
    value.get("id")?.as_u64()
}

fn kind_of(value: &Value) -> Option<String> {
    value.get("kind")?.as_str().map(str::to_string)
}

// Only small control messages may become a JSON tree. A long line can only be text.
// Reject other keys before deserializing their values, including arrays of arbitrary size.
const MOST_CONTROL: usize = 4096;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TextLine {
    text: String,
    #[serde(rename = "reply")]
    _reply: Option<u64>,
}

/// What `line` says. Never fails: what is not understood is `Other`.
pub fn word(line: &str) -> Word {
    if line.len() > crate::MOST_LINE || !line.trim_start().starts_with('{') {
        return Word::Other;
    }
    if line.len() > MOST_CONTROL {
        return match serde_json::from_str::<TextLine>(line) {
            Ok(item) if crate::passes(&item.text) => Word::Text(item.text),
            _ => Word::Other,
        };
    }
    let Ok(message) = serde_json::from_str::<Value>(line) else { return Word::Other };
    if !message.is_object() {
        return Word::Other;
    }
    if let Some(hello) = message.get("hello") {
        let version = hello.as_u64().unwrap_or(1).max(1);
        let kinds = message
            .get("kinds")
            .and_then(Value::as_array)
            .map(|kinds| kinds.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_else(|| vec!["text".to_string()]);
        let start = version >= 2 && message.get("start").and_then(Value::as_bool) == Some(true);
        return Word::Hello { version, kinds, start };
    }
    if let Some(text) = message.get("text") {
        return text.as_str().map_or(Word::Other, |text| Word::Text(text.to_string()));
    }
    if let Some(data) = message.get("data") {
        let Some(bytes) = data.get("bytes").and_then(Value::as_u64) else { return Word::Other };
        let id = id_of(data).unwrap_or(0);
        let sum = data.get("sha256").and_then(Value::as_str).and_then(sum_from_hex);
        return match (id_of(data), kind_of(data), sum) {
            (Some(id), Some(kind), Some(sha256)) => Word::Data { id, kind, bytes, sha256 },
            _ => Word::BadData { id, bytes },
        };
    }
    if let Some(offer) = message.get("offer") {
        return match (id_of(offer), kind_of(offer)) {
            (Some(id), Some(kind)) => Word::Offer { id, kind },
            _ => Word::Other,
        };
    }
    if let Some(want) = message.get("want") {
        return match (id_of(want), kind_of(want)) {
            (Some(id), Some(kind)) => Word::Want { id, kind },
            _ => Word::Other,
        };
    }
    if let Some(id) = message.get("took").and_then(Value::as_u64) {
        return Word::Took(id);
    }
    if let Some(refuse) = message.get("refuse") {
        let why = refuse.get("why").and_then(Value::as_str).unwrap_or("").chars().take(200).collect();
        return id_of(refuse).map_or(Word::Other, |id| Word::Refuse { id, why });
    }
    if let Some(drop) = message.get("drop") {
        if let (Some(id), Some(folder)) = (id_of(drop), drop.get("folder").and_then(Value::as_str))
            && !folder.is_empty()
        {
            return Word::DropSettled { id, folder: folder.chars().take(512).collect() };
        }
        return Word::Other;
    }
    if let Some(id) = message.get("gone").and_then(Value::as_u64) {
        return Word::Gone(id);
    }
    Word::Other
}

fn line(value: &Value) -> String {
    format!("{}\n", guesthouse_basics::json_text::compact(value))
}

/// This end's hello of version 2.
pub fn hello_line() -> String {
    line(&json!({ "hello": VERSION, "kinds": KINDS }))
}

/// The header that goes before `bytes` raw bytes of `kind`.
pub fn data_line(id: u64, kind: &str, bytes: u64, sha256: &[u8; 32]) -> String {
    line(&json!({ "data": { "id": id, "kind": kind, "bytes": bytes, "sha256": hex(sha256) } }))
}

/// Settles the guest's drop target for outbound transfer `id` before packing begins.
/// Older helpers ignore unknown keys and never answer it.
pub fn drop_line(id: u64) -> String {
    line(&json!({ "drop": { "id": id } }))
}

/// Frees a pending drop target reservation when the drop is cancelled, times out, or fails to pack.
pub fn cancel_drop_line(id: u64) -> String {
    line(&json!({ "drop": { "id": id, "cancel": true } }))
}

pub fn want_line(id: u64, kind: &str) -> String {
    line(&json!({ "want": { "id": id, "kind": kind } }))
}

pub fn refuse_line(id: u64, why: &str) -> String {
    line(&json!({ "refuse": { "id": id, "why": why } }))
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn hex(sum: &[u8; 32]) -> String {
    sum.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sum_from_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return None;
    }
    let mut sum = [0u8; 32];
    for (at, byte) in sum.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()?;
    }
    Some(sum)
}

/// Whether `bytes` start as a PNG file does. Nothing more of the image is looked at: it is handed
/// on, not decoded.
pub fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// Why an image is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageRefused {
    /// Sharing is off for the machine.
    Off,
    /// Not a PNG file.
    NotPng,
    /// Above `MOST_DATA`.
    TooLarge,
}

/// Whether an image of these bytes may be sent at all.
pub fn image_passes(png: &[u8]) -> Result<(), ImageRefused> {
    if png.len() as u64 > MOST_DATA {
        Err(ImageRefused::TooLarge)
    } else if !is_png(png) {
        Err(ImageRefused::NotPng)
    } else {
        Ok(())
    }
}
