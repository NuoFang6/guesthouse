//! A guest's list of changes to its addresses. Each is checked, and written anew from what was read of it.

use std::ops::Range;

use guesthouse_messages::address::{UpdateOperation, UpdateRequest};
use guesthouse_messages::wire::{u32_at, u64_at};
use guesthouse_messages::{HEADER_SIZE, Malformed};

use super::addresses::{check_part, check_run};
use super::{Failure, Handled, INVALID, NOT_SUPPORTED, Session};
use crate::objects::Objects;

const SIZE: usize = UpdateRequest::OPERATION_SIZE;

/// What an operation of each kind has, by its places: the kind itself, then addresses, sizes and a handle, and last
/// the protection. The rest is whatever the guest's driver had there, and means nothing.
type Fields = &'static [Range<usize>];
const OF_A_MAP: Fields = &[0..4, 8..0x1C, 0x20..0x30];
const OF_A_PROTECTED_MAP: Fields = &[0..4, 8..0x1C, 0x20..0x40];
const OF_THE_OTHERS: Fields = &[0..4, 8..0x20];

/// Only a protected map has this.
pub(super) fn protection_of(operation: &[u8; SIZE]) -> Result<u64, Malformed> {
    u64_at(operation, 0x30)
}

fn only(fields: Fields, operation: &[u8; SIZE]) -> [u8; SIZE] {
    let mut only = [0; SIZE];
    for field in fields {
        only[field.clone()].copy_from_slice(&operation[field.clone()]);
    }
    only
}

impl Session {
    /// The operations as Windows may have them, if all are right. `m` is the whole message.
    pub(super) fn checked_updates(
        &self,
        objects: &Objects,
        device: u32,
        ask: &UpdateRequest<'_>,
        m: &[u8],
    ) -> Result<Vec<u8>, Failure> {
        const FLAGS: usize = HEADER_SIZE + 0x18;
        /// Not to wait, which [`UpdateRequest`] reads.
        const KNOWN_FLAGS: u32 = 1;
        let flags = u32_at(m, FLAGS)? & !KNOWN_FLAGS;
        if flags != 0 {
            self.say_once(format!(
                "flags {flags:#x} of a change of addresses aren't known and were left out"
            ));
        }
        let mut checked = Vec::with_capacity(ask.raw_operations().len());
        for operation in ask.raw_operations().as_chunks::<SIZE>().0 {
            let only = only(self.check_update(objects, device, operation)?, operation);
            if only != *operation {
                let kind = u32_at(operation, 0)?;
                self.say_once(format!("a change of addresses of kind {kind} has more than that kind has"));
            }
            checked.extend_from_slice(&only);
        }
        Ok(checked)
    }

    /// Gives what an operation of this kind has.
    fn check_update(
        &self,
        objects: &Objects,
        device: u32,
        operation: &[u8; SIZE],
    ) -> Result<Fields, Failure> {
        /// How much of the allocation the addresses go around in, for more addresses than memory.
        const PART: usize = 0x28;
        match UpdateOperation::parse(operation)? {
            UpdateOperation::Map { address, size, allocation, offset, driver_protection } => {
                check_run(address, size)?;
                let whole = objects.host_allocation(allocation, device)?.0.reach;
                let part = u64_at(operation, PART)?;
                check_part(offset, if part == 0 { size } else { part }, whole)?;
                let Some(word) = driver_protection else { return Ok(OF_A_MAP) };
                self.check_protection(protection_of(operation)?)?;
                self.rules.driver_protection(word, &|what| self.passed_on(what));
                Ok(OF_A_PROTECTED_MAP)
            }
            UpdateOperation::Unmap { address, size, protection } => {
                check_run(address, size)?;
                self.check_protection(protection)?;
                Ok(OF_THE_OTHERS)
            }
            UpdateOperation::Copy { source, size, destination } => {
                check_run(source, size)?;
                check_run(destination, size)?;
                Ok(OF_THE_OTHERS)
            }
            UpdateOperation::Unknown(kind) => {
                self.say(format_args!("a change of addresses of kind {kind} was refused"));
                Err(NOT_SUPPORTED)
            }
        }
    }

    pub(super) fn check_protection(&self, protection: u64) -> Handled {
        /// Writing, running, zeroes and no access. The next one is for the kernel alone, and Windows keeps the rest
        /// for itself.
        const KNOWN: u64 = 0b1111;
        if protection & !KNOWN == 0 {
            return Ok(());
        }
        self.say(format_args!("addresses with protection {protection:#x} were refused"));
        Err(INVALID)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What isn't of its kind is left out, the padding after a handle too.
    #[test]
    fn only_the_fields_of_its_kind_are_left_of_an_operation() {
        let places = |fields| {
            let only = only(fields, &[1; SIZE]);
            only.chunks(4).map(|word| u8::from(word == [1; 4])).collect::<Vec<_>>()
        };
        assert_eq!(places(OF_A_MAP), [1, 0, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 0, 0, 0, 0]);
        assert_eq!(places(OF_A_PROTECTED_MAP), [1, 0, 1, 1, 1, 1, 1, 0, 1, 1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(places(OF_THE_OTHERS), [1, 0, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    }
}
