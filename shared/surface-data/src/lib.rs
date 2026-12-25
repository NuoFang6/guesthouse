//! What a graphics vendor's driver in a Windows guest keeps with an allocation, a context, a submission and an
//! escape, read and checked, and what the host answers when the guest's kernel makes a surface itself.
//!
//! The guest's driver is the same whatever the host is, so the Linux and the Windows host both build on this.
//! What each makes of it stays with the host. Every number here comes from the guest, so reading refuses what
//! doesn't fit. Nothing here calls the system or knows about a card.
//!
//! Each vendor has a module of its own.

pub mod amd;
pub mod nvidia;

/// The WDK's D3DKMDT_FREQUENCY_NOTSPECIFIED. The guest's kernel compares a primary's rate with the display
/// mode's: any rate that isn't the mode's fails setting the mode, over and over. Not specified matches any
/// mode, and is what the kernel gives its own primaries.
pub const REFRESH_NOT_SPECIFIED: u32 = 0xFFFF_FFFE;

/// What the guest's kernel is told of a surface in the answer that makes it. It compares this with the display
/// mode when it flips.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Surface {
    pub width: u32,
    pub height: u32,
    /// The guest driver's own number for the format.
    pub format: u32,
    /// How many, and the quality.
    pub samples: (u32, u32),
    /// A fraction.
    pub refresh: (u32, u32),
}

impl Surface {
    /// In the order in which `CreateAllocationAnswer::set_surface` takes them.
    pub fn fields(&self) -> [u32; 7] {
        let (samples, refresh) = (self.samples, self.refresh);
        [self.width, self.height, self.format, samples.0, samples.1, refresh.0, refresh.1]
    }
}
