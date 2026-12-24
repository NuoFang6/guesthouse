//! vmsif.dll, which comes with Hyper-V and puts a card on a port of its virtual switch that a program reads
//! and writes as a file. So a machine on Guesthouse's own VMM gets to a network that HCN has bridged.
//!
//! Microsoft documents none of it. What the calls take is as in OpenVMM, Microsoft's own VMM, which is open and
//! under the MIT licence (`vm/devices/net/vmswitch`). Only an administrator or the system may make a port.
//! **It hasn't been tried yet**: that makes a switch, which cuts the PC's own connection for a moment.

use crate::error::{Error, Result, check_win32};
use crate::network::GUID;
use crate::text::{guid_text, wide};
use std::ffi::c_void;
use std::os::windows::io::{AsHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, WIN32_ERROR};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::{PCSTR, PCWSTR, s, w};

/// A card that isn't a driver's in a guest, but a program's here.
const EMULATED: u32 = 4;
/// Who looks after the port: whoever made it, and none of Windows' services.
const NO_SERVICE: u32 = 0x1173;
/// The version of the switch's interface that OpenVMM asks for.
const VERSION: u32 = 0x100;
/// How long Windows may take to plug the card in, in milliseconds.
const PATIENCE: u32 = 10_000;

type NicCreateEmulated = unsafe extern "system" fn(*mut HANDLE, PCWSTR) -> WIN32_ERROR;
/// The card's name, the one to show, its device, the machine's name and ID, the address and whether that stays, the
/// machine's partition, and the version.
type NicMorphToEmulated = unsafe extern "system" fn(
    HANDLE,
    PCWSTR,
    PCWSTR,
    PCWSTR,
    PCWSTR,
    PCWSTR,
    *const u8,
    u8,
    u64,
    u32,
) -> WIN32_ERROR;
/// The switch, the port's name and the one to show, its kind, whether it has a state to go on from and outlives its
/// handle, and who looks after it.
type PortCreate =
    unsafe extern "system" fn(*mut HANDLE, PCWSTR, PCWSTR, PCWSTR, u32, u32, u32, u32) -> WIN32_ERROR;
/// The switch, the port, the card, and how long that may take.
type NicConnect = unsafe extern "system" fn(HANDLE, PCWSTR, PCWSTR, PCWSTR, u32) -> WIN32_ERROR;

struct Calls {
    nic_create: NicCreateEmulated,
    nic_morph: NicMorphToEmulated,
    port_create: PortCreate,
    nic_connect: NicConnect,
}

impl Calls {
    fn load() -> Result<Self> {
        // SAFETY: the name ends in a zero, and only System32 is searched. The DLL is never let go, so what is
        // found in it stays good.
        let library = unsafe { LoadLibraryExW(w!("vmsif.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if library.is_null() {
            return Err(Error::last("Loading Hyper-V's vmsif.dll"));
        }
        let find = |name: PCSTR| {
            // SAFETY: the library is loaded, and each name below ends in a zero.
            let found = unsafe { GetProcAddress(library, name) };
            found
                .map(|call| call as *const c_void)
                .ok_or_else(|| Error::last("Finding a call in Hyper-V's vmsif.dll"))
        };
        // SAFETY: the signatures are those that OpenVMM calls the same names with.
        unsafe {
            Ok(Self {
                nic_create: std::mem::transmute::<*const c_void, NicCreateEmulated>(find(s!(
                    "VmsIfNicCreateEmulated"
                ))?),
                nic_morph: std::mem::transmute::<*const c_void, NicMorphToEmulated>(find(s!(
                    "VmsIfNicMorphToEmulatedNic"
                ))?),
                port_create: std::mem::transmute::<*const c_void, PortCreate>(find(s!(
                    "VmsIfPortCreateWithHandle"
                ))?),
                nic_connect: std::mem::transmute::<*const c_void, NicConnect>(find(s!("VmsIfNicConnect"))?),
            })
        }
    }
}

/// A card on a port of a switch. Both go with this.
#[derive(Debug)]
pub struct SwitchPort {
    // The card goes first, as it's plugged into the port.
    card: OwnedHandle,
    _port: OwnedHandle,
}

impl SwitchPort {
    /// Plugs a card with the address `mac` into the switch of the HCN network `network`, which has its ID. `machine`
    /// is the machine's own, and nobody else's card may be under it.
    pub fn plug(network: &GUID, machine: &GUID, mac: [u8; 6]) -> Result<Self> {
        let calls = Calls::load()?;
        let names = Names::new(machine, &crate::host::new_guid()?, &crate::host::new_guid()?);
        let switch = wide(guid_text(network));

        let mut port: HANDLE = null_mut();
        // SAFETY: the names end in a zero and outlive the call, the one to show may be missing, and `port` is a
        // place for a handle.
        let made = unsafe {
            let (switch, name) = (switch.as_ptr(), names.port.as_ptr());
            (calls.port_create)(&mut port, switch, name, null(), EMULATED, 0, 0, NO_SERVICE)
        };
        let port = made_handle(made, port, "Making a port on the network's switch")?;

        let mut card: HANDLE = null_mut();
        // SAFETY: the path ends in a zero and outlives the call, and `card` is a place for a handle.
        let made = unsafe { (calls.nic_create)(&mut card, names.path.as_ptr()) };
        let card = made_handle(made, card, "Making a card for the network's switch")?;
        let handle = std::os::windows::io::AsRawHandle::as_raw_handle(&card).cast();
        // SAFETY: the card is open, the names end in a zero, and the address has its six bytes. All of them outlive
        // the call.
        let made = unsafe {
            (calls.nic_morph)(
                handle,
                names.card.as_ptr(),
                names.shown.as_ptr(),
                names.device.as_ptr(),
                names.machine.as_ptr(),
                names.machine.as_ptr(),
                mac.as_ptr(),
                1,
                0,
                VERSION,
            )
        };
        check_win32(made, "Giving the network's card its address")?;
        // SAFETY: the card is open, and the names end in a zero and outlive the call.
        let connected = unsafe {
            let (switch, port) = (switch.as_ptr(), names.port.as_ptr());
            (calls.nic_connect)(handle, switch, port, names.card.as_ptr(), PATIENCE)
        };
        check_win32(connected, "Plugging the machine's card into the network")?;
        Ok(Self { card, _port: port })
    }

    /// The card, to read and write frames with. It's open for overlapped use.
    pub fn card(&self) -> BorrowedHandle<'_> {
        self.card.as_handle()
    }
}

fn made_handle(error: WIN32_ERROR, handle: HANDLE, doing: &str) -> Result<OwnedHandle> {
    check_win32(error, doing)?;
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(Error::new(doing, -1, None));
    }
    // SAFETY: the call that made it says that it's good, and nothing else owns it.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.cast()) })
}

/// What Windows knows the card and its port by, all of it ending in a zero.
struct Names {
    machine: Vec<u16>,
    card: Vec<u16>,
    /// What the network's tools show.
    shown: Vec<u16>,
    path: Vec<u16>,
    device: Vec<u16>,
    port: Vec<u16>,
}

impl Names {
    fn new(machine: &GUID, device: &GUID, port: &GUID) -> Self {
        let machine = guid_text(machine);
        let card = format!("{machine}--guesthouse");
        Self {
            path: wide(format!(r"\\.\VmSwitch\{card}")),
            card: wide(card),
            shown: wide("Guesthouse"),
            device: wide(guid_text(device)),
            port: wide(guid_text(port)),
            machine: wide(machine),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::from_wide;

    /// Either answer is right, by the PC it's asked on. It loads the DLL and calls nothing in it.
    #[test]
    fn a_pc_with_hyper_v_has_all_the_calls() {
        match Calls::load() {
            Ok(_) => println!("this PC has them"),
            Err(why) => assert!(why.to_string().contains("vmsif.dll"), "{why}"),
        }
    }

    #[test]
    fn a_card_is_named_after_its_machine() {
        let [machine, device, port] = [1, 2, 3].map(GUID::from_u128);
        let names = Names::new(&machine, &device, &port);
        let id = "00000000-0000-0000-0000-000000000001";
        assert_eq!(from_wide(&names.machine), id);
        assert_eq!(from_wide(&names.card), format!("{id}--guesthouse"));
        assert_eq!(from_wide(&names.path), format!(r"\\.\VmSwitch\{id}--guesthouse"));
        assert_eq!(from_wide(&names.port), "00000000-0000-0000-0000-000000000003");
    }
}
