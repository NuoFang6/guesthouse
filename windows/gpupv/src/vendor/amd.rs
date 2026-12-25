//! AMD's driver. Its private data is checked by the rules that the Linux host has for it.

use guesthouse_messages::registry::{TYPE_BINARY, TYPE_NUMBER, TYPE_STRING};
pub use guesthouse_surface_data_core::amd as private_data;

use private_data::adapter::{
    BLOCK_SIZE, BLOCK_VERSION, CHECKSUM, FAMILY, HEADER_SIZE, MAJOR_VERSION, MINOR_VERSION, SYSTEM_FLAGS,
    SYSTEM_IN_VIRTUAL_MACHINE, wraps_allocations,
};
use private_data::allocation::{self, Form};
use private_data::bytes::{dword, index_xor_sum, put_dword};
use private_data::command_data::Unread;

use super::{Escape, Named, Odd, Ring, Rules, Told, Why, within_limits};

/// The setting by which AMD's OpenGL driver shows a window through DXGI. Without it the guest has each picture
/// copied to a staging surface, which isn't written here. The Linux host answers the same
/// (`linux/backend-amd/src/gl_present.rs`).
const PRESENT_THROUGH_DXGI: &str = "UMD\\EnableTripleBuffering";

/// How many mappings may change along with one piece of work. An estimate.
const MOST_MAPPINGS: u32 = 1024;
/// And how many bytes its records of kind 9 may have together. An estimate too.
const MOST_IN_RECORDS_9: usize = 4096;

/// How long the whole of a card's description is.
pub const DESCRIPTION_SIZE: usize = HEADER_SIZE + BLOCK_SIZE;

#[derive(Default)]
pub struct Amd {
    /// Which generation the card is of ([`family`]). Zero if that isn't known.
    family: u32,
}

impl Amd {
    pub fn new(family: u32) -> Self {
        Self { family }
    }
}

/// Which generation a card is of, out of its driver's description of it, if that has the form known here.
pub fn family(description: &[u8]) -> Option<u32> {
    let block = description.get(HEADER_SIZE..).filter(|block| is_known(block))?;
    dword(block, FAMILY)
}

/// Whether a description's block has the one form that is known here.
fn is_known(block: &[u8]) -> bool {
    let version = (dword(block, MAJOR_VERSION), dword(block, MINOR_VERSION));
    block.len() == BLOCK_SIZE
        && version == (Some(BLOCK_VERSION.0), Some(BLOCK_VERSION.1))
        && dword(block, CHECKSUM) == Some(index_xor_sum(block, BLOCK_SIZE / 4, CHECKSUM))
}

impl Rules for Amd {
    /// Sets the flag for a virtual machine, and puts the block's sum right.
    fn tell_of_virtual_machine(&self, answer: &mut [u8]) -> Told {
        let Some(block) = answer.get_mut(HEADER_SIZE..) else { return Told::NoPlace };
        // Too short for the block's sum, so it's one of the smaller parts, which have no such flag and go back
        // as they are.
        if block.len() < CHECKSUM + 4 {
            return Told::NoPlace;
        }
        let known = is_known(block);
        let Some(flags) = dword(block, SYSTEM_FLAGS).filter(|_| known) else { return Told::UnknownForm };
        put_dword(block, SYSTEM_FLAGS, flags | SYSTEM_IN_VIRTUAL_MACHINE);
        let sum = index_xor_sum(block, BLOCK_SIZE / 4, CHECKSUM);
        put_dword(block, CHECKSUM, sum);
        Told::Yes
    }

    /// The driver keeps its settings as text, and takes a number too.
    fn setting(&self, name: &str, value_type: u32) -> Option<Vec<u8>> {
        if !name.eq_ignore_ascii_case(PRESENT_THROUGH_DXGI) {
            return None;
        }
        match value_type {
            TYPE_STRING | TYPE_BINARY => Some(vec![b'1', 0, 0, 0]),
            TYPE_NUMBER => Some(vec![1, 0, 0, 0]),
            _ => None,
        }
    }

    /// Some generations have a wrapper before the data and others don't. It's read here as the driver for this
    /// card's generation reads it.
    fn allocation(&self, private: &[u8], odd: Odd<'_>) -> Result<Option<u64>, Why> {
        let family = self.family;
        let is_wrapped = allocation::form(private) == Form::Wrapped;
        if family != 0 && !wraps_allocations(family) {
            return match allocation::parse_plain(private) {
                Ok(read) => Ok(Some(read.size)),
                Err(_) if is_wrapped => {
                    Err(format!("it has a wrapper, which cards of family {family} don't use").into())
                }
                Err(refused) => Err(refused.0.into()),
            };
        }
        let read = allocation::parse(private).map_err(|refused| Why::from(refused.0))?;
        let is_as_expected = is_wrapped && family != 0;
        if !is_as_expected && allocation::has_two_headers(private) {
            return Err("it can be read with a wrapper and without".into());
        }
        // Another form of the wrapper is noted in the log.
        if !is_wrapped && family != 0 {
            odd(format!("an allocation has no wrapper, which cards of family {family} use"));
        }
        if is_wrapped {
            if family == 0 {
                odd("an allocation has a wrapper, and it isn't known whether this card uses them".into());
            }
            let more = allocation::set_in_wrapper(private);
            if !more.is_empty() {
                odd(format!("an allocation's wrapper has more than its size, at {more}"));
            }
        }
        Ok(Some(read.size))
    }

    fn context(&self, private: &[u8], odd: Odd<'_>) -> Result<&'static [Named], Why> {
        within_limits(private)?;
        private_data::context::check(private).map_err(|refused| Why::from(refused.0))?;
        // Flags and places beyond the usual ones are noted in the log.
        let unknown = private_data::context::unknown(private);
        if unknown.flags != 0 {
            odd(format!("a context's private flags {:#x}", unknown.flags));
        }
        if unknown.session_flags != 0 {
            odd(format!("a context's private session flags {:#x}", unknown.session_flags));
        }
        if !unknown.places.is_empty() {
            odd(format!("a context's private data at {}, {} bytes long", unknown.places, private.len()));
        }
        Ok(&[])
    }

    fn driver_protection(&self, word: u64, odd: Odd<'_>) {
        if word != 0 {
            odd(format!("the driver's own word on addresses, with the bits {word:#x}"));
        }
    }

    fn commands(&self, private: &[u8]) -> Vec<(u64, u32)> {
        let runs = private_data::command_data::command_buffers(private);
        runs.into_iter().map(|run| (run.address, run.bytes)).collect()
    }

    fn submission(&self, private: &[u8], commands: u64, odd: Odd<'_>) -> Result<(), Why> {
        within_limits(private)?;
        private_data::command_data::check(private, commands).map_err(|refused| Why::from(refused.0))?;
        let Unread { mappings, bytes } = private_data::command_data::unread(private);
        if mappings > MOST_MAPPINGS {
            return Err(
                format!("its records 3 change {mappings} mappings, of {MOST_MAPPINGS} at most").into()
            );
        }
        if bytes > MOST_IN_RECORDS_9 {
            return Err(format!("its records 9 have {bytes} bytes, of {MOST_IN_RECORDS_9} at most").into());
        }
        if mappings != 0 {
            odd("a record 3 with work, which changes mappings".into());
        }
        if bytes != 0 {
            odd("a record 9 with work".into());
        }
        Ok(())
    }

    /// The private data of AMD's hardware queues has addresses of the guest program's own memory in it, which
    /// mean something else in our process.
    fn hardware_queue(&self, _private: &[u8], _odd: Odd<'_>) -> Result<Ring, Why> {
        Err("AMD's hardware queues name memory of the guest program".into())
    }

    fn queue_submission(&self, _private: &[u8], _odd: Odd<'_>) -> Result<(), Why> {
        Err("there are no hardware queues on AMD".into())
    }

    /// The few that the guest's driver can't start without are answered as on a Linux host. No other is passed
    /// on.
    fn escape(&self, data: &mut [u8]) -> Escape {
        match private_data::escape::answer(data) {
            Ok(_) => Escape::Answered,
            Err(refused) => Escape::Refused(refused.0.into()),
        }
    }
}
