// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What the card's thread sleeps on, on a Linux host.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

use kosm_bus_host::net::NetHelperFrameBridge;

use crate::devices::vmbus::synic::new_eventfd;

pub(crate) struct Wake(File);

/// Has the helper forget the guest's connections.
pub(crate) fn reset(bridge: &NetHelperFrameBridge, _wanted: impl Fn() -> bool) {
    bridge.reset();
}

impl Wake {
    pub(crate) fn new(_bridge: &NetHelperFrameBridge) -> io::Result<Self> {
        new_eventfd().map(Self)
    }

    pub(crate) fn kick(&self) {
        // It can only fail with the count full, and then the thread is already due.
        let _ = (&self.0).write(&1u64.to_ne_bytes());
    }

    /// Sleeps until a kick or the helper, if there still is one. `true` when it was the helper.
    pub(crate) fn wait(&self, helper: Option<&NetHelperFrameBridge>) -> bool {
        // poll(2) passes over a negative descriptor.
        let helper = helper.and_then(NetHelperFrameBridge::wake_fd).unwrap_or(-1);
        let entry = |fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        let mut fds = [entry(self.0.as_raw_fd()), entry(helper)];
        // SAFETY: `fds` is an array of two initialized entries, whose descriptors outlive the call.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if fds[0].revents != 0 {
            let _ = (&self.0).read(&mut [0u8; 8]);
        }
        fds[1].revents != 0
    }
}
