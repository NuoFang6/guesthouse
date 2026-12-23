// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The end of a process with a thread that hangs in code that isn't ours, such as a graphics driver.

use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

static LEFT_BEHIND: AtomicBool = AtomicBool::new(false);

/// A thread of this process hangs, and nobody waits for it any longer.
pub fn leave_thread_behind() {
    LEFT_BEHIND.store(true, Ordering::Release);
}

/// End the process with this status if a thread was left behind. The usual end has each DLL tidy up first, and
/// a driver's may then wait for what that thread holds. All that is to be saved must be saved before this.
pub fn end_if_thread_was_left_behind(status: u8) {
    if LEFT_BEHIND.load(Ordering::Acquire) {
        // SAFETY: the pseudo handle of this process, and no memory is passed.
        unsafe { TerminateProcess(GetCurrentProcess(), status.into()) };
    }
}
