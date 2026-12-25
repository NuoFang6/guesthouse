// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! How much memory the PC has left. A VMM that has confined itself can ask this too.

use std::io;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::System::ProcessStatus::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};

#[derive(Default)]
pub struct PcMemory {
    /// There is none.
    #[cfg(test)]
    pub is_short: AtomicBool,
}

impl PcMemory {
    /// How many bytes Windows can still give to all programs, in memory and in the paging file.
    pub fn left(&self) -> io::Result<u64> {
        #[cfg(test)]
        if self.is_short.load(Ordering::Relaxed) {
            return Ok(0);
        }
        let size = size_of::<PERFORMANCE_INFORMATION>() as u32;
        let mut its = PERFORMANCE_INFORMATION { cb: size, ..Default::default() };
        // SAFETY: `its` is of that size, and writable.
        if unsafe { K32GetPerformanceInfo(&raw mut its, size) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((its.CommitLimit.saturating_sub(its.CommitTotal) * its.PageSize) as u64)
    }
}
