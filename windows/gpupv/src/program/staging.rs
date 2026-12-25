//! The surface that the guest's kernel reads the screen from, where the card's driver has no part in it.
//!
//! With a card in the guest the kernel makes it like any other memory of the card's, and not in the guest's pages. Its
//! description is what we gave the kernel before. Where that is our own record, as with NVIDIA,
//! no driver could make anything of it. But only processors ever reach this surface: ours writes the finished
//! picture, and the guest's reads it. So it's plain memory of this process, and Windows' graphics don't hear of it.

use std::os::windows::io::AsHandle;
use std::sync::{Arc, Mutex};

use guesthouse_messages::Status;
use guesthouse_messages::address::PAGE_SIZE;
use guesthouse_messages::allocation::{AllocationEntry, CACHED_FOR_CPU, CreateAllocationAnswer};
use guesthouse_messages::standard::StandardRecord;

use super::{Answered, Handled, INVALID, NOT_SUPPORTED, Session};
use crate::goods::Goods;
use crate::objects::{Allocation, Backed, Device, Objects, Plain};
use crate::picture::pages::{View, section};
use crate::picture::{Backing, Surface, rows_of_record};

impl Session {
    /// It's in no `resource` of the guest's, and not `shared`, which are the message's flags for that.
    pub(super) fn create_staging(
        &self,
        objects: &mut Objects,
        device: &Device,
        entry: &AllocationEntry<'_>,
        (resource, shared): (u32, u32),
        out: &mut Answered,
    ) -> Handled {
        if entry.flags != 0 || resource != 0 || shared != 0 {
            self.say(format_args!(
                "a surface for the guest's processor was refused: flags {:#x} of its own, and {shared:#x} to share it, in resource {resource:#x}",
                entry.flags
            ));
            return Err(NOT_SUPPORTED);
        }
        let rows = rows_of_record(entry.private).ok_or(INVALID)?;
        let bytes = u64::from(rows.pitch) * u64::from(rows.size.1);
        // The guest is shown whole pages. New memory is all zeroes.
        let whole = bytes.next_multiple_of(PAGE_SIZE);
        let taken =
            vec![self.take(Goods::Allocations, 1)?, self.take(Goods::Descriptions, entry.private.len())?];
        let room = self.purse.take(Goods::Memory, whole).ok_or(Status::NO_MEMORY)?;
        let made = section(whole).and_then(|section| View::of(section.as_handle()));
        let view = made.map_err(|e| {
            self.say(format_args!("no memory for a surface for the guest's processor: {e}"));
            Status::NO_MEMORY
        })?;
        let resource = objects.guest_number().ok_or(Status::NO_MEMORY)?;
        objects.resources.insert(resource, device.handle);
        let Some(handle) = objects.guest_number() else {
            objects.resources.remove(&resource);
            return Err(Status::NO_MEMORY.into());
        };
        let (width, height) = rows.size;
        self.say_once(format!("a surface of {width}x{height} for the guest's processor, which no card sees"));
        CreateAllocationAnswer::begin(1, &mut out.bytes);
        CreateAllocationAnswer::set_resource(resource, &mut out.bytes);
        self.describe_entry(0, handle, entry.private, CACHED_FOR_CPU, bytes, &mut out.bytes);
        CreateAllocationAnswer::finish(&mut out.bytes);
        let surface = Surface {
            private_data: entry.private.into(),
            resource_data: Arc::default(),
            runtime_data: Arc::default(),
            rows: None,
            is_shareable: false,
            bytes,
            primary: false,
            backing: Backing::Plain { allocation: handle },
        };
        let allocation = Allocation {
            device: device.handle,
            resource,
            surface,
            reach: bytes,
            memory: Backed::Plain {
                memory: Arc::new(Plain { shown: Mutex::default(), view, bytes: whole, taken: room }),
            },
            serial: objects.serial(),
            priority: None,
            nowhere: None,
            taken,
            noted: None,
        };
        objects.allocations.insert(handle, allocation);
        Ok(())
    }
}

/// Whether this is the kernel's, described by our own record. What the card is to read or draw on isn't: the card would
/// never see anything there.
pub(super) fn is_staging(entries: &[AllocationEntry<'_>]) -> bool {
    matches!(entries, [entry] if StandardRecord::is_staging(entry.private))
}
