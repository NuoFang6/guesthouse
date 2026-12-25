//! The PC's graphics card for a guest on Guesthouse's own VMM on Windows.
//!
//! The guest's graphics kernel sends messages (`guesthouse-messages`), and here each becomes the call to
//! Windows' own graphics kernel that it stands for. Each guest program has a process of its own on the host.
//! Windows gives each process one address space on the card, so the programs of a guest are kept from each
//! other's memory as those of the host are. The VMM has what they share: the channels, the window in the
//! guest's memory where the card's memory shows, and the list of programs.
//!
//! The guest is not trusted. What its messages name is looked up among what the program has before Windows gets
//! it.

// Windows only, as what it calls is. Other systems get an empty crate.
#![cfg(windows)]

pub mod copier;
pub mod counts;
pub mod driver;
pub mod fences;
pub mod goods;
pub mod guest;
pub mod handles;
pub mod jailed;
pub mod kernel;
pub mod late;
pub mod link;
pub mod objects;
pub mod picture;
pub mod pipe;
pub mod process;
pub mod program;
pub mod resets;
pub mod standin;
pub mod starter;
pub mod vendor;
pub mod waits;

use std::ffi::OsStr;
use std::{fmt, io};

use pipe::Kernel;
pub use vendor::Vendor;

/// How a line for the log begins that a program's process writes of a surface which goes from one program to another. The
/// VMM keeps room for these.
pub const SURFACE_NOTE: &str = "guesthouse-gpu-surface: ";

/// Is one of the processes that the VMM starts itself as, if its first argument says so, and `None` if it doesn't. The
/// VMM's own program has to call this before it does anything else.
pub fn run_as(argument: &OsStr) -> Option<io::Result<()>> {
    if argument == starter::GPU_LAUNCHER {
        Some(starter::run_launcher(&[starter::GPU_STARTER.into()]))
    } else if argument == starter::GPU_STARTER {
        let [program, copier] = [process::GPU_PROGRAM, copier::GPU_COPY].map(|role| vec![role.into()]);
        Some(starter::run(starter::Arguments { program, copier }))
    } else if argument == process::GPU_PROGRAM {
        Some(process::run())
    } else if argument == copier::GPU_COPY {
        Some(copier::run())
    } else {
        None
    }
}

/// One of the guest's programs, by the number the host gave it when it started. That's also what each of its
/// messages names it by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProgramId(pub u32);

impl ProgramId {
    /// The guest's graphics kernel itself. It has a process here like any program.
    pub const KERNEL: Self = Self(0);
}

/// Which card a guest gets, and who answers for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Which {
    pub kernel: Kernel,
    pub vendor: Vendor,
    /// Without it, there may be only one of this maker's.
    pub at: Option<Place>,
}

/// Where a card is on the PCI bus. The PC's firmware numbers that at each start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Place {
    pub bus: u32,
    pub device: u32,
    pub function: u32,
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02x}:{:02x}.{:x}", self.bus, self.device, self.function)
    }
}

/// Windows' number for a graphics card, good until the PC restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Luid {
    pub low: u32,
    pub high: i32,
}
