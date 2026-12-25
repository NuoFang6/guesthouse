//! What goes back for a message that failed.
//!
//! Most answers start with a status, and that alone is enough. Some start with a new handle or a size and have
//! the status later or not at all. A bare status there would be taken for the handle.

use guesthouse_messages::address::two_values_and_status;
use guesthouse_messages::allocation::{OpenResource, UpdateAllocationProperty};
use guesthouse_messages::queue::{CreateContext, CreateHardwareQueue, DriverEscape};
use guesthouse_messages::sync::open_answer;
use guesthouse_messages::wire::{align_up, clamped, pad_to, put_u32, put_u64, set_u32};
use guesthouse_messages::{Command, HEADER_SIZE, Status};

use super::{ESCAPE_ALIGN, GET_DEVICE_STATE};
use crate::driver::DEVICE_STATE_SIZE;

/// The answer to `message`, which failed with this status.
pub fn answer(command: Command, message: &[u8], status: Status) -> Vec<u8> {
    let mut out = Vec::new();
    match command {
        // A handle, or a size, that is nothing.
        Command::CreateDevice => put_u32(&mut out, 0),
        Command::CreateSyncObject => out.resize(32, 0),
        Command::CreatePagingQueue => out.resize(24, 0),
        Command::CreateSharedObject | Command::Evict => out.resize(8, 0),
        Command::ReserveGpuAddresses => out.resize(16, 0),
        Command::QueryVideoMemory => out.resize(32, 0),
        Command::CreateContext => match CreateContext::parse(message) {
            Ok(ask) => ask.answer(message, 0, &mut out),
            Err(_) => out.resize(CreateContext::PRIVATE, 0),
        },
        // The status after something else.
        Command::OpenSyncObject => open_answer(0, status, 0, 0, &mut out),
        Command::MakeResident | Command::MapGpuAddresses => two_values_and_status(0, 0, status, &mut out),
        Command::UpdateAllocationProperty => UpdateAllocationProperty::answer(status, &mut out),
        Command::ReclaimAllocations => {
            put_u64(&mut out, 0);
            put_u32(&mut out, status.0);
            put_u32(&mut out, 0);
        }
        Command::OpenResource => match OpenResource::parse(message) {
            Ok(ask) => ask.refuse(&mut out),
            Err(_) => {
                put_u32(&mut out, 0);
                put_u32(&mut out, status.0);
            }
        },
        Command::CreateHardwareQueue => {
            match CreateHardwareQueue::parse(message) {
                Ok(ask) => ask.begin_answer(message, &mut out),
                Err(_) => out.resize(CreateHardwareQueue::PRIVATE, 0),
            }
            set_u32(&mut out, HEADER_SIZE, status.0);
        }
        Command::SetQueuedLimit => {
            const ECHOED: usize = 16;
            out.extend_from_slice(clamped(message, HEADER_SIZE, ECHOED));
            out.resize(ECHOED, 0);
            put_u32(&mut out, status.0);
        }
        GET_DEVICE_STATE => {
            out.extend_from_slice(clamped(message, HEADER_SIZE, DEVICE_STATE_SIZE));
            out.resize(DEVICE_STATE_SIZE, 0);
            put_u64(&mut out, u64::from(status.0));
        }
        // It has no place for a status. The data goes back as it came, as from a driver that did nothing.
        Command::DriverEscape => {
            if let Ok(escape) = DriverEscape::parse(message) {
                out.extend_from_slice(escape.data);
                pad_to(&mut out, align_up(escape.data.len() as u64, ESCAPE_ALIGN) as usize);
            }
        }
        _ => put_u32(&mut out, status.0),
    }
    out
}
