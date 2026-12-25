//! NVIDIA's driver. An RTX 5080 with driver 621.47 is all that was tried so far.
//!
//! - Work goes to hardware queues.
//! - A queue's private data names the allocation that its ring is in, by a number of the guest's Windows. The driver
//!   gets the host's number of the allocation that is at the ring's address.
//! - Its private data is held to a size, and the log says which forms there were.
//! - A context's private data names things of its program's. The driver gets ours in their place.
//! - Its private escapes aren't passed on. Each gets a no in the driver's own form, and the log says which ones the
//!   guest's driver asked for.

mod context;
mod escape;

use guesthouse_messages::standard::StandardRecord;
use guesthouse_messages::wire::{u32_at, u64_at};

use super::{Escape, Named, Odd, Ring, Rules, Told, Why, within_limits};

pub struct Nvidia;

/// What the driver's data mostly begins with.
const MARK: &[u8; 4] = b"ADVN";
const VERSION: usize = 4;
const OWN_LENGTH: usize = 8;

/// The data for a hardware queue as Direct3D 11 and 12 make it with driver 621.47: where its ring is on the card, how
/// many bytes that has, and in which allocation it is.
const QUEUE_LENGTH: usize = 180;
const QUEUE_VERSION: u32 = 0x10000;
const RING_ADDRESS: usize = 0x18;
const RING_BYTES: usize = 0x20;
const RINGS_ALLOCATION: usize = 0x24;

/// Notes what kind of data this is, and how long. The log has each kind once.
fn note_form(what: &str, private: &[u8], length: &str, odd: Odd<'_>) {
    if private.is_empty() {
        return;
    }
    let word = |at| u32_at(private, at).ok();
    let form = match (private.starts_with(MARK), word(VERSION), word(OWN_LENGTH)) {
        (true, Some(version), Some(own)) => format!("version {version:#x}, {own} bytes by its own word"),
        _ => "without the usual mark".into(),
    };
    odd(format!("private data of {what}, {length}, {form}"));
}

fn check(what: &str, private: &[u8], odd: Odd<'_>) -> Result<(), Why> {
    within_limits(private)?;
    note_form(what, private, &format!("{} bytes", private.len()), odd);
    Ok(())
}

/// Work comes in many lengths, and the log has room for only so many lines.
fn check_work(what: &str, private: &[u8], odd: Odd<'_>) -> Result<(), Why> {
    within_limits(private)?;
    note_form(what, private, &format!("up to {} bytes", private.len().next_power_of_two()), odd);
    Ok(())
}

/// Where there are numbers that look like addresses of a 64-bit program, for the log.
fn places_of_addresses(private: &[u8]) -> Vec<String> {
    let could_be = |at: &usize| {
        u64_at(private, *at)
            .is_ok_and(|value| (1 << 32..1 << 47).contains(&value) && value.is_multiple_of(16))
    };
    (0..private.len()).step_by(4).filter(could_be).map(|at| format!("{at:#x}")).collect()
}

impl Rules for Nvidia {
    /// The flags are for engines whose work the card schedules itself, and the capabilities that the guest gets promise
    /// neither that nor any memory without the card's page tables. A Linux host says the same.
    fn engine(&self, description: &mut [u8]) {
        const FLAGS: usize = 68;
        const PAGE_TABLES: std::ops::Range<usize> = 72..74;
        if let Some(flags) = description.get_mut(FLAGS..FLAGS + 4) {
            flags.fill(0);
        }
        if let Some(tables) = description.get_mut(PAGE_TABLES) {
            tables.copy_from_slice(&[1, 0]);
        }
    }

    fn tell_of_virtual_machine(&self, _answer: &mut [u8]) -> Told {
        Told::NoPlace
    }

    fn allocation(&self, private: &[u8], odd: Odd<'_>) -> Result<Option<u64>, Why> {
        if StandardRecord::parse(private).is_some() {
            return Err("it has our own description, which NVIDIA's driver doesn't know".into());
        }
        check("an allocation", private, odd).map(|()| None)
    }

    fn context(&self, private: &[u8], odd: Odd<'_>) -> Result<&'static [Named], Why> {
        check("a context", private, odd)?;
        context::names(private)
    }

    /// The guest's kernel makes a context without data for its screen, and the screen stays off without it. A program can
    /// have one from the driver only if it is just for signals and waits, as Direct3D 12 makes some. The guest's kernel
    /// needs no more of it, as the copies of its screen are ours. One that is said to be for a screen isn't made
    /// even so.
    fn flags_without_data(&self) -> u32 {
        const ONLY_SYNCS: u32 = 0x8;
        ONLY_SYNCS
    }

    /// On the Linux host it says what kind of memory it is (`linux/backend-nvidia/src/page_kind.rs`). That it does the same here is not yet tested.
    fn driver_protection(&self, word: u64, odd: Odd<'_>) {
        if word != 0 {
            odd(format!("the driver's own word on addresses, with the bits {word:#x}"));
        }
    }

    fn submission(&self, private: &[u8], _commands: u64, odd: Odd<'_>) -> Result<(), Why> {
        check_work("a context's work", private, odd)
    }

    /// Only data in this one form is taken, as its places are known.
    fn hardware_queue(&self, private: &[u8], odd: Odd<'_>) -> Result<Ring, Why> {
        check("a hardware queue", private, odd)?;
        let places = places_of_addresses(private);
        if !places.is_empty() {
            let places = places.join(", ");
            odd(format!("what may be addresses in the private data of a hardware queue, at {places}"));
        }
        if private.len() != QUEUE_LENGTH {
            return Err(
                format!("where data of {} bytes names an allocation isn't known", private.len()).into()
            );
        }
        let word = |at| u32_at(private, at).map_err(|_| "its private data is too short");
        let has_form = private.starts_with(MARK)
            && word(VERSION)? == QUEUE_VERSION
            && word(OWN_LENGTH)? as usize == QUEUE_LENGTH;
        if !has_form {
            return Err("its private data has a form that isn't known".into());
        }
        let address = u64_at(private, RING_ADDRESS).map_err(|_| "its private data is too short")?;
        let bytes = u64::from(word(RING_BYTES)?);
        if word(RINGS_ALLOCATION)? == 0 || address == 0 || bytes == 0 {
            return Err("it doesn't say where its ring is".into());
        }
        Ok(Ring { named_at: RINGS_ALLOCATION, address, bytes })
    }

    fn queue_submission(&self, private: &[u8], odd: Odd<'_>) -> Result<(), Why> {
        check_work("a queue's work", private, odd)
    }

    fn escape(&self, data: &mut [u8]) -> Escape {
        escape::answer(data)
    }
}
