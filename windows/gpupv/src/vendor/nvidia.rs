//! NVIDIA's driver. Doesn't work yet.
//!
//! - Work goes to hardware queues.
//! - A queue's private data names an allocation by its handle of Windows'. A guest gets the same handles for its
//!   allocations, on either vendor's card.
//! - Its private data is held to a size.
//! - Its private escapes aren't passed on.

use super::{Escape, Odd, Rules, Told, Why, within_limits};

pub struct Nvidia;

impl Rules for Nvidia {
    fn tell_of_virtual_machine(&self, _answer: &mut [u8]) -> Told {
        Told::NoPlace
    }

    fn allocation(&self, private: &[u8], _odd: Odd<'_>) -> Result<Option<u64>, Why> {
        within_limits(private).map(|()| None)
    }

    fn context(&self, private: &[u8], _odd: Odd<'_>) -> Result<(), Why> {
        within_limits(private)
    }

    /// It says what kind of memory it is, as far as the Linux host has found out
    /// (`linux/backend-nvidia/src/page_kind.rs`). That it does the same here is not yet tested.
    fn driver_protection(&self, _word: u64, _odd: Odd<'_>) {}

    fn submission(&self, private: &[u8], _commands: u64, _odd: Odd<'_>) -> Result<(), Why> {
        within_limits(private)
    }

    /// Windows looks a handle up in our process alone, which stands for this one guest program, so another
    /// program's can't be reached.
    fn hardware_queue(&self, private: &[u8], _owned: &dyn Fn(u32) -> bool) -> Result<(), Why> {
        within_limits(private)
    }

    fn queue_submission(&self, private: &[u8]) -> Result<(), Why> {
        within_limits(private)
    }

    /// None is passed on.
    fn escape(&self, _data: &mut [u8]) -> Escape {
        Escape::Refused("NVIDIA's private escapes aren't passed on (not yet tested)".into())
    }
}
