// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The one write a submission queue's own worker hands to the backend without the pool. A flush for the
//! whole controller has to wait for it, as nothing else shows that it is on its way.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Only the queue's worker starts one. Odd while a write is with the backend.
#[derive(Default)]
pub(super) struct DirectWrites(AtomicU64);

impl DirectWrites {
    #[inline]
    pub(super) fn begin(&self) -> DirectWrite<'_> {
        let before = self.0.fetch_add(1, Ordering::SeqCst);
        DirectWrite { epoch: &self.0, done: before.wrapping_add(2) }
    }

    pub(super) fn wait(&self) {
        // Wait only for this write. A busy queue can start another before we look again.
        let current = self.0.load(Ordering::SeqCst);
        if current & 1 != 0 {
            while self.0.load(Ordering::Acquire) == current {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

/// Over once dropped.
pub(super) struct DirectWrite<'a> {
    epoch: &'a AtomicU64,
    done: u64,
}

impl Drop for DirectWrite<'_> {
    fn drop(&mut self) {
        self.epoch.store(self.done, Ordering::Release);
    }
}
