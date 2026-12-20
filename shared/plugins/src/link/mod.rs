//! Link v1 exchanges one JSON object per message. The host transport preserves message boundaries
//! and delivers any resources with the answer that declares them in `fds`.
//!
//! The plugin speaks first, with its id, and Guesthouse answers with its own hello, which carries what
//! the plugin was granted: nothing goes to a peer before it has said who it is. A request
//! carries an `id`, and its answer the same `id`, with `ok` and, when that is false, an `error` in words.
//! Events come only after a `subscribe` that names them.
//!
//! Incompatible changes require a new link version. A type or an event the other side never
//! asked for doesn't come, so new ones come without a new version. Reading is strict about every field
//! a message names, and tolerant of fields it doesn't, as `shared/window-cells` is with its helper.

mod from_guesthouse;
mod from_plugin;

pub use from_guesthouse::{
    Answer, Event, EventKind, GuestMemory, GuesthouseMessage, Hello, HostMemory, Machine, MemoryStatus,
    UsbDevice, parse_delivery, parse_guesthouse_packet, revoked_packet, settings_packet,
};
pub use from_plugin::{
    Level, PluginMessage, Request, parse_plugin_packet, plugin_hello_packet, status_packet,
};

use serde_json::Value;
use std::fmt;

/// The version both hellos carry. Another one is another build's plugin, or another build's Guesthouse.
pub const LINK_VERSION: u64 = 1;
/// No packet is longer than this, either way.
pub const MOST_PACKET_BYTES: usize = 64 * 1024;
/// A plugin's status is shown in its row, cut to this many characters.
pub const STATUS_LONGEST: usize = 200;
/// The longest a word in a request may be: a port's name, a USB device's id, a monitor's name.
pub const WORD_LONGEST: usize = 64;

/// Why a packet was not taken, in words a log can hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkProblem {
    TooLong {
        length: usize,
        most: usize,
    },
    NotJson(String),
    NoType,
    /// A message of this type that lacks a field, or has one of the wrong kind or shape.
    Malformed {
        kind: String,
        why: String,
    },
    /// The other side speaks another version of the link.
    Version(u64),
}

impl fmt::Display for LinkProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong { length, most } => {
                write!(f, "a packet of {length} bytes, where {most} is the most")
            }
            Self::NotJson(why) => write!(f, "a packet that is not JSON: {why}"),
            Self::NoType => f.write_str("a packet with no type"),
            Self::Malformed { kind, why } => {
                let article = if kind.starts_with(['a', 'e', 'i', 'o']) { "an" } else { "a" };
                write!(f, "{article} {kind} message that cannot be read: {why}")
            }
            Self::Version(found) => {
                write!(f, "version {found} of the plugin link, where {LINK_VERSION} is spoken")
            }
        }
    }
}

impl std::error::Error for LinkProblem {}

/// The packet's object and its type, once its size and its JSON are checked.
fn open(packet: &[u8]) -> Result<(String, Value), LinkProblem> {
    if packet.len() > MOST_PACKET_BYTES {
        return Err(LinkProblem::TooLong { length: packet.len(), most: MOST_PACKET_BYTES });
    }
    let value: Value =
        serde_json::from_slice(packet).map_err(|error| LinkProblem::NotJson(error.to_string()))?;
    let kind = value.get("t").and_then(Value::as_str).ok_or(LinkProblem::NoType)?.to_owned();
    Ok((kind, value))
}

fn read<T: serde::de::DeserializeOwned>(kind: &str, value: Value) -> Result<T, LinkProblem> {
    serde_json::from_value(value).map_err(|error| malformed(kind, error.to_string()))
}

fn malformed(kind: &str, why: impl Into<String>) -> LinkProblem {
    LinkProblem::Malformed { kind: kind.to_owned(), why: why.into() }
}

fn check_version(v: u64) -> Result<(), LinkProblem> {
    if v != LINK_VERSION {
        return Err(LinkProblem::Version(v));
    }
    Ok(())
}

/// The bytes of a packet: compact JSON, its keys in order of name.
fn packet(value: &Value) -> Vec<u8> {
    guesthouse_basics::json_text::compact(value).into_bytes()
}
