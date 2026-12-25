//! Whose card it is, and all that differs by that.

pub mod amd;
pub mod nvidia;

use std::borrow::Cow;

/// Who made the card. The guest has that vendor's own driver, so what it sends has that vendor's form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Amd,
    /// Only tried on one card so far.
    Nvidia,
}

impl Vendor {
    /// By the number the card has on the PCI bus.
    pub fn from_pci(vendor: u16) -> Option<Self> {
        [Self::Amd, Self::Nvidia].into_iter().find(|one| one.pci() == vendor)
    }

    pub fn pci(self) -> u16 {
        match self {
            Self::Amd => 0x1002,
            Self::Nvidia => 0x10DE,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Amd => "AMD graphics",
            Self::Nvidia => "NVIDIA graphics",
        }
    }

    /// What to add wherever the card is named to the user, for one that has hardly been tried.
    pub fn caution(self) -> &'static str {
        match self {
            Self::Amd => "",
            Self::Nvidia => " (only tried on one card so far)",
        }
    }

    /// For one program. `family` is which generation an AMD card is of, by AMD's own number, or zero.
    pub fn rules(self, family: u32) -> Box<dyn Rules> {
        match self {
            Self::Amd => Box::new(amd::Amd::new(family)),
            Self::Nvidia => Box::new(nvidia::Nvidia),
        }
    }
}

/// Why something of the guest's is refused, for the log.
pub type Why = Cow<'static, str>;

/// Takes a line for the log on private data that has more than the usual fields. The log has it once for each
/// program.
pub type Odd<'a> = &'a dyn Fn(String);

/// What private data names by a number that Windows gives each program for itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Names {
    /// The program itself, by its number of 32 bits.
    Program,
    /// An event, by its handle of 64 bits. Which of those that a context names.
    Event(usize),
}

/// Where it does that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Named {
    pub at: usize,
    pub what: Names,
}

/// Whether the guest's driver hears that it is in a virtual machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Told {
    Yes,
    /// The answer has no place for it, as with a question about the sizes alone.
    NoPlace,
    /// The answer has a form that isn't known here, so the guest doesn't get it.
    UnknownForm,
}

/// What became of a driver escape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Escape {
    /// The answer is in the data. It may say that the escape failed.
    Answered,
    /// The answer is in the data, and says no in the driver's own form. This is what was asked for, for the log.
    Declined(Why),
    Refused(Why),
}

/// The ring of a new hardware queue. The private data also names its allocation, by the number that the guest's Windows
/// has for that, and the host's has another. So the driver gets ours, of the allocation that the addresses lead to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ring {
    /// Where the data names the allocation, by 32 bits.
    pub named_at: usize,
    pub address: u64,
    pub bytes: u64,
}

/// What a vendor's private data must look like before the vendor's driver on the host sees it, and the answers
/// that don't come from there.
pub trait Rules: Send + Sync {
    /// Has the adapter's private answer say that it goes to a virtual machine.
    fn tell_of_virtual_machine(&self, answer: &mut [u8]) -> Told;

    /// A setting that the guest's driver looks up through the card, where it needs another than this PC's own.
    fn setting(&self, _name: &str, _value_type: u32) -> Option<Vec<u8>> {
        None
    }

    /// What the guest's kernel hears of an engine as it starts the card, if that isn't for it as Windows has it here.
    fn engine(&self, _description: &mut [u8]) {}

    /// Checks an allocation's private data. Gives its size if that is in there.
    fn allocation(&self, private: &[u8], odd: Odd<'_>) -> Result<Option<u64>, Why>;

    /// Checks the driver data that a resource has of its own, beside that of its allocations. It's held to a
    /// size, and noted in the log.
    fn resource(&self, private: &[u8], odd: Odd<'_>) -> Result<(), Why> {
        let bytes = private.len();
        if bytes > MOST_RESOURCE_DATA {
            return Err(
                format!("it has {bytes} bytes of driver data, of {MOST_RESOURCE_DATA} at most").into()
            );
        }
        if bytes > 0 {
            odd(format!("{bytes} bytes of a resource's own driver data"));
        }
        Ok(())
    }

    /// Checks a new context's private data, and says where it names something of its program's. The driver gets ours in
    /// place of that.
    fn context(&self, private: &[u8], odd: Odd<'_>) -> Result<&'static [Named], Why>;

    /// Flags that a context gets besides the guest's where its program has no data for the driver. With these it's also not
    /// said for which kind of program it is.
    fn flags_without_data(&self) -> u32 {
        0
    }

    /// Looks at the driver's own word on addresses, which comes with a mapping or a reservation. It is only about
    /// addresses of this one program, which Windows keeps apart from others'.
    fn driver_protection(&self, word: u64, odd: Odd<'_>);

    /// Checks work for a context. `commands` is the address the message names, or zero.
    fn submission(&self, private: &[u8], commands: u64, odd: Odd<'_>) -> Result<(), Why>;

    /// The runs of commands that such work's private data names, each by its address and length. For the record
    /// of work that is held back.
    fn commands(&self, _private: &[u8]) -> Vec<(u64, u32)> {
        Vec::new()
    }

    /// Checks a new hardware queue's private data, and says where its ring is.
    fn hardware_queue(&self, private: &[u8], odd: Odd<'_>) -> Result<Ring, Why>;

    fn queue_submission(&self, private: &[u8], odd: Odd<'_>) -> Result<(), Why>;

    /// Answers a driver's private escape. None is passed on.
    fn escape(&self, data: &mut [u8]) -> Escape;
}

/// The most private data that any one thing may have.
const MOST_PRIVATE_DATA: usize = 0x20000;
/// And how much of that a resource may have of its own. It's an estimate with a lot of room, as a program that is
/// refused here doesn't work.
const MOST_RESOURCE_DATA: usize = 0x1_0000;

fn within_limits(private: &[u8]) -> Result<(), Why> {
    if private.len() <= MOST_PRIVATE_DATA { Ok(()) } else { Err("it has too much private data".into()) }
}

#[cfg(test)]
mod tests;
