// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The host's addresses as they are now. Windows says when one has come or gone, so that not every packet
//! of a guest has to ask for all of them. It says so a moment after the address is there.

use super::egress::{HostIpSnapshot, read_host_ips};
use std::ffi::c_void;
use std::io;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, MIB_NOTIFICATION_TYPE, MIB_UNICASTIPADDRESS_ROW, NotifyUnicastIpAddressChange,
};
use windows_sys::Win32::Networking::WinSock::AF_UNSPEC;

/// How many changes this process was told of. One for all watches, as it then outlives each of them.
static CHANGES: AtomicU64 = AtomicU64::new(0);

unsafe extern "system" fn on_change(
    _context: *const c_void,
    _row: *const MIB_UNICASTIPADDRESS_ROW,
    _kind: MIB_NOTIFICATION_TYPE,
) {
    CHANGES.fetch_add(1, Ordering::Release);
}

pub(super) struct AddressWatch {
    notification: isize,
    seen: AtomicU64,
}

impl AddressWatch {
    pub(super) fn open() -> io::Result<Self> {
        let seen = AtomicU64::new(CHANGES.load(Ordering::Acquire));
        let mut notification: HANDLE = null_mut();
        // SAFETY: the callback uses nothing but a static, and `notification` is writable.
        let result = unsafe {
            NotifyUnicastIpAddressChange(AF_UNSPEC, Some(on_change), null(), false, &raw mut notification)
        };
        if result != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(result as i32));
        }
        Ok(Self { notification: notification as isize, seen })
    }

    /// Whether an address may have come or gone since the last time.
    pub(super) fn changed(&self) -> bool {
        let now = CHANGES.load(Ordering::Acquire);
        self.seen.swap(now, Ordering::AcqRel) != now
    }

    pub(super) fn addresses(&self) -> io::Result<HostIpSnapshot> {
        read_host_ips()
    }
}

impl Drop for AddressWatch {
    fn drop(&mut self) {
        // SAFETY: the notification `open` asked for, which nothing else cancels.
        unsafe { CancelMibChangeNotify2(self.notification as HANDLE) };
    }
}

#[cfg(test)]
mod tests {
    use super::super::egress::EgressPolicy;
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::Arc;

    #[test]
    fn a_change_is_seen_once_by_each_watch_and_read_before_anything_is_let_out() {
        let watch = AddressWatch::open().unwrap();
        assert!(watch.addresses().unwrap().v4.contains(&Ipv4Addr::LOCALHOST));
        let other = AddressWatch::open().unwrap();
        // SAFETY: it reads none of its arguments.
        unsafe { on_change(null(), null(), 0) };
        assert!(watch.changed() && other.changed());

        // The snapshot is from before this PC had any address.
        let own = watch.addresses().unwrap().v4.into_iter().find(|ip| !ip.is_loopback());
        let policy = EgressPolicy::from_snapshot(false, HostIpSnapshot::default(), false);
        let mut policy = policy.watching(Arc::new(watch));
        if let Some(own) = own {
            assert!(policy.is_blocked_v4(own), "{own}");
        }
    }
}
