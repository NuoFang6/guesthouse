// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What whoever started this process had it inherit, and named by number on its command line.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use kosm_bus_host::net::NetHelperHandles;

/// This process's side of its net helper, by what `--net-helper-handles` says. That works once, as a number
/// may be another handle's when the one it named is closed.
pub fn net_helper_handles(option: &str) -> io::Result<NetHelperHandles> {
    static TAKEN: AtomicBool = AtomicBool::new(false);
    if TAKEN.swap(true, Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "this process has its net helper already"));
    }
    // SAFETY: whoever started this process gave it these handles for this and nothing else, and says so on
    // its command line. They weren't taken before.
    unsafe { NetHelperHandles::from_option(option) }
}
