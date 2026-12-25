//! Work that is held back: written down in place of being given to the card. The guest hears that it was taken,
//! and its fences are raised as if it had run, so it goes on for as long as it can without the results.
//!
//! It's for looking into what a job is made of.

use guesthouse_messages::address::PAGE_SIZE;

use super::Session;
use crate::driver::read_shared;
use crate::objects::{Backed, Objects};

/// Of one program.
const MOST_RECORDS: usize = 2000;
/// Of one run of commands.
const MOST_COMMANDS: usize = 1 << 20;
const MOST_MAPPED: usize = 1 << 16;

/// A run of addresses, by where it starts.
#[derive(Debug, Clone, Copy)]
pub struct Mapped {
    allocation: u32,
    offset: u64,
    pub(super) bytes: u64,
}

impl Objects {
    /// Remembers what is at an address, for [`Session::hold_back`].
    pub(super) fn note_mapped(&mut self, address: u64, allocation: u32, offset: u64, bytes: u64) {
        if self.mapped.len() < MOST_MAPPED {
            self.mapped.insert(address, Mapped { allocation, offset, bytes });
        }
    }

    /// What the processor sees at one of the card's addresses.
    fn commands_at(&self, address: u64, length: usize) -> Result<Vec<u8>, &'static str> {
        if length > MOST_COMMANDS {
            return Err("too long");
        }
        let (start, run) = self.mapped.range(..=address).next_back().ok_or("at no known address")?;
        let into = address - start;
        if into.checked_add(length as u64).is_none_or(|end| end > run.bytes) {
            return Err("at no known address");
        }
        let allocation = self.allocations.get(&run.allocation).ok_or("in an allocation that is gone")?;
        let Backed::Host { memory, place } = &allocation.memory else { return Err("in the guest's memory") };
        let locked = memory.each[*place].locked.ok_or("where the processor can't see it")?;
        let from = run.offset.checked_add(into).ok_or("past its allocation")?;
        if from.checked_add(length as u64).is_none_or(|end| end > locked.bytes) {
            return Err("past its allocation");
        }
        let mut commands = vec![0; length];
        // SAFETY: the allocation stays locked at this address while `memory` lives, and this is inside of it.
        unsafe { read_shared(locked.address + from as usize, &mut commands) };
        Ok(commands)
    }
}

impl Session {
    /// Writes work down if it's to be held back, and says so.
    ///
    /// A record is a line of text on the work and its private data, then a line on each run of commands and that.
    pub(super) fn hold_back(
        &self,
        objects: &mut Objects,
        queue: u32,
        (commands, length): (u64, u32),
        private: &[u8],
    ) -> bool {
        if !self.limits.hold_work {
            return false;
        }
        objects.held += 1;
        if objects.held > MOST_RECORDS {
            return true;
        }
        let mut record = format!(
            "work {} of program {:#x} for {queue:#x}, commands at {commands:#x} of {length} bytes, \
             {} bytes of private data\n",
            objects.held,
            self.program.0,
            private.len()
        )
        .into_bytes();
        record.extend_from_slice(private);
        let named = (length != 0).then_some((commands, length));
        for (address, length) in named.into_iter().chain(self.rules.commands(private)) {
            let found = objects.commands_at(address, length as usize);
            let what = match &found {
                Ok(_) => "follow",
                Err(why) => why,
            };
            record.extend_from_slice(
                format!("\ncommands at {address:#x} of {length} bytes: {what}\n").as_bytes(),
            );
            record.extend_from_slice(&found.unwrap_or_default());
        }
        self.link.held(&record);
        true
    }

    pub(super) fn note_mapped(
        &self,
        objects: &mut Objects,
        address: u64,
        allocation: u32,
        first_page: u64,
        bytes: u64,
    ) {
        if self.limits.hold_work && address != 0 && allocation != 0 {
            objects.note_mapped(address, allocation, first_page * PAGE_SIZE, bytes);
        }
    }
}
