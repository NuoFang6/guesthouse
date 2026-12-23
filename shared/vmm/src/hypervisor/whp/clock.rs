// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The guest's time, which Windows stops and starts for the whole partition: the reference time, the
//! TSC and the local APICs' timers.

use std::sync::Arc;

use super::partition::WhpPartition;
use crate::error::VmmError;
use crate::hypervisor::VmClock;
use crate::os::{counter_ticks_to_ns, host_counter_ticks};

/// Stands still between [`VmClock::pause_clock`] and [`VmClock::resume_clock`], as long as no processor
/// runs. Windows starts the time again by itself when one does.
pub struct WhpClock {
    partition: Arc<WhpPartition>,
}

impl WhpClock {
    pub fn new(partition: Arc<WhpPartition>) -> Self {
        Self { partition }
    }
}

impl VmClock for WhpClock {
    fn pause_clock(&self) -> Result<u64, VmmError> {
        self.partition.suspend_time()?;
        self.partition.time_ns()
    }

    /// It goes on from where it stopped, which is what `paused_at` says.
    fn resume_clock(&self, _paused_at: u64) -> Result<(), VmmError> {
        self.partition.resume_time()
    }

    fn clock_offset(&self) -> u64 {
        counter_ticks_to_ns(host_counter_ticks()).saturating_sub(self.guest_time_ns())
    }

    /// Counted from the start of the VM, or its last reset.
    fn guest_time_ns(&self) -> u64 {
        // Windows has no reason to refuse this for a live partition, and the trait has no way to say so.
        self.partition.time_ns().unwrap_or_default()
    }
}
