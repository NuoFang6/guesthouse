//! What a context's private data names by numbers that Windows gives each program for itself.
//!
//! The two forms are what Direct3D 11 and 12 make with driver 621.47.

use std::ops::Range;

use guesthouse_messages::wire::u32_at;

use super::{MARK, OWN_LENGTH, VERSION};
use crate::vendor::{Named, Names, Why};

/// The version and length of the data for contexts that draw, compute or copy.
const USUAL: (u32, usize) = (0x10000, 3204);
const NAMED_IN_USUAL: [Named; 4] = [
    Named { at: 0xC40, what: Names::Program },
    Named { at: 0xC48, what: Names::Event(0) },
    Named { at: 0xC50, what: Names::Event(1) },
    Named { at: 0xC58, what: Names::Event(2) },
];

/// Direct3D 12 makes one context with this, on an engine of its own.
const OTHER: (u32, usize) = (0x10004, 3573);
/// All ones in what Direct3D 12 makes. Whether anything else may be here isn't known.
const EMPTY_IN_OTHER: Range<usize> = 0xDC4..0xDD8;

/// Where the data names something. Data of a form that isn't known gets a no, as nobody could say what it names.
pub fn names(private: &[u8]) -> Result<&'static [Named], Why> {
    // A context that only waits and signals has none.
    if private.is_empty() {
        return Ok(&[]);
    }
    let (Ok(version), Ok(own)) = (u32_at(private, VERSION), u32_at(private, OWN_LENGTH)) else {
        return Err("its private data is too short".into());
    };
    if !private.starts_with(MARK) {
        return Err("its private data doesn't begin as NVIDIA's does".into());
    }
    if own as usize != private.len() {
        return Err(format!("its private data says that it's {own} bytes long").into());
    }
    match (version, private.len()) {
        USUAL => Ok(&NAMED_IN_USUAL),
        OTHER if private[EMPTY_IN_OTHER].iter().all(|&byte| byte == 0xFF) => Ok(&[]),
        OTHER => Err("its private data has something where it's known to be empty".into()),
        _ => Err(format!("its private data has a form that isn't known, version {version:#x}").into()),
    }
}
