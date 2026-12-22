//! The VM's virtio-serial controller, which the app gives every Windows machine and which the agent's
//! own port is on (serial-controller.cs in Rust). Whether it is there tells the VM from a PC, as when
//! the same Windows starts from its drive without the VM: there's no such device then. The service
//! runs the agent and keeps the sessions' pipes only while it is there, and the helper in each session
//! ends at once without it.
//!
//! It goes by the controller and not by the port, as a controller whose driver isn't in yet has no
//! port. A controller someone disabled counts as gone. A look is a few calls into cfgmgr32, which any
//! account may make.

use crate::agent::is_serial_controller;
pub use windows_sys::Win32::Devices::DeviceAndDriverInstallation::CM_GETIDLIST_FILTER_CLASS as CLASS;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GETIDLIST_FILTER_ENUMERATOR, CM_GETIDLIST_FILTER_PRESENT, CM_Get_DevNode_Status,
    CM_Get_Device_ID_List_SizeW, CM_Get_Device_ID_ListW, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW,
    CM_PROB_DISABLED, CR_BUFFER_SMALL, CR_SUCCESS, DN_HAS_PROBLEM,
};

/// Whether the controller is there and not disabled; None when Windows didn't say.
pub fn here() -> Option<bool> {
    Some(pci_devices()?.iter().any(|id| is_serial_controller(id) && enabled(id)))
}

/// The PCI devices that are present, by their instance IDs; None when Windows didn't say.
pub fn pci_devices() -> Option<Vec<String>> {
    present("PCI", CM_GETIDLIST_FILTER_ENUMERATOR)
}

/// The devices that are present, of what `by` says the filter is; None when Windows didn't say.
pub fn present(filter: &str, by: u32) -> Option<Vec<String>> {
    let filter: Vec<u16> = filter.encode_utf16().chain(Some(0)).collect();
    let flags = by | CM_GETIDLIST_FILTER_PRESENT;
    for _ in 0..2 {
        let mut size = 0u32;
        // SAFETY: the filter ends with a nul, and size is written by the call.
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut size, filter.as_ptr(), flags) } != CR_SUCCESS {
            return None;
        }
        let mut buffer = vec![0u16; size as usize + 1];
        // SAFETY: the buffer holds as many characters as its length says.
        let listed = unsafe {
            CM_Get_Device_ID_ListW(filter.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32, flags)
        };
        // A device that came between the two calls: again.
        if listed == CR_BUFFER_SMALL {
            continue;
        }
        if listed != CR_SUCCESS {
            return None;
        }
        return Some(
            String::from_utf16_lossy(&buffer)
                .split('\0')
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .collect(),
        );
    }
    None
}

/// False only for a device someone disabled, or one Windows can't find by its ID.
fn enabled(id: &str) -> bool {
    node(id).is_some_and(|node| problem(node) != Some(CM_PROB_DISABLED))
}

/// The device with that instance ID, if Windows finds it.
pub fn node(id: &str) -> Option<u32> {
    let wide: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    let mut node = 0u32;
    // SAFETY: the ID ends with a nul, and node is written by the call.
    let found = unsafe { CM_Locate_DevNodeW(&mut node, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) };
    (found == CR_SUCCESS).then_some(node)
}

/// Why the device doesn't work, by Windows' number for it, and 0 for one that does; None when Windows
/// didn't say.
pub fn problem(node: u32) -> Option<u32> {
    let (mut status, mut problem) = (0u32, 0u32);
    // SAFETY: both are written by the call, for the node just found.
    let said = unsafe { CM_Get_DevNode_Status(&mut status, &mut problem, node, 0) };
    (said == CR_SUCCESS).then_some(if status & DN_HAS_PROBLEM == 0 { 0 } else { problem })
}
