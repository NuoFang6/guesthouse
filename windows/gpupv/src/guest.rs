//! The guest's memory, as the process of its kernel knows it: a section that all of it is a view of, and which
//! part of that is at which of the guest's addresses. Nothing here reads it.

use std::os::windows::io::{AsHandle, BorrowedHandle, OwnedHandle};

/// A run of the guest's memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// The guest's address.
    pub guest: u64,
    /// Where in the section.
    pub offset: u64,
    pub bytes: u64,
}

pub struct GuestMemory {
    section: OwnedHandle,
    spans: Vec<Span>,
}

impl GuestMemory {
    pub fn new(section: OwnedHandle, spans: Vec<Span>) -> Self {
        Self { section, spans }
    }

    pub fn section(&self) -> BorrowedHandle<'_> {
        self.section.as_handle()
    }

    /// How much memory the guest has.
    pub fn bytes(&self) -> u64 {
        self.spans.iter().map(|span| span.bytes).sum()
    }

    /// Where in the section `bytes` from this address are, if all of them are memory and in one piece.
    pub fn offset(&self, address: u64, bytes: u64) -> Option<u64> {
        self.spans.iter().find_map(|span| {
            let into = address.checked_sub(span.guest)?;
            (into.checked_add(bytes)? <= span.bytes).then(|| span.offset + into)
        })
    }
}
