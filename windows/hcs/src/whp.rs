//! Whether this PC has the Windows Hypervisor Platform, which Guesthouse's own VMM runs a guest on. It
//! is a feature of Windows of its own, so its DLL is only looked for when asked, and in System32 alone.

use std::ffi::c_void;
use std::ptr::null_mut;
use windows_sys::Win32::System::Hypervisor::{
    WHV_CAPABILITY_CODE, WHvCapabilityCodeExtendedVmExits, WHvCapabilityCodeHypervisorPresent,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::{HRESULT, s, w};

type GetCapability = unsafe extern "system" fn(WHV_CAPABILITY_CODE, *mut c_void, u32, *mut u32) -> HRESULT;

const OFF: &str = "Windows' feature \"Windows Hypervisor Platform\" is off, which Guesthouse's own VMM needs. Turn it on \
                   under \"Turn Windows features on or off\", which Start finds, and restart this PC.";
/// What Hyper-V's own devices need to be handed on, in `WHV_EXTENDED_VM_EXITS`: `HypercallExit` and
/// `UnknownSynicConnection`. The VMM refuses to give a guest these devices without either.
const FOR_HYPER_VS_DEVICES: u64 = 1 << 5 | 1 << 10;

/// Nothing if a machine can run on it, or why not, in words for the person.
pub fn available() -> Result<(), String> {
    if capability(WHvCapabilityCodeHypervisorPresent)?.is_none_or(|present| present == 0) {
        return Err(
            "Windows' hypervisor isn't running, as when virtualization is off in the firmware.".into()
        );
    }
    Ok(())
}

/// Whether a guest on it can have Hyper-V's own devices. An older Windows has a platform that can't do that.
pub fn has_hyper_vs_devices() -> bool {
    let offered = capability(WHvCapabilityCodeExtendedVmExits).ok().flatten();
    offered.is_some_and(|offered| offered & FOR_HYPER_VS_DEVICES == FOR_HYPER_VS_DEVICES)
}

/// What the platform says of itself under `code`, for one that is a number, or nothing where it doesn't know the code.
/// It's an error if the platform isn't there.
fn capability(code: WHV_CAPABILITY_CODE) -> Result<Option<u64>, String> {
    // SAFETY: the name ends in a zero, and only System32 is searched. The DLL is never let go, so what
    // is found in it stays good.
    let library =
        unsafe { LoadLibraryExW(w!("WinHvPlatform.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if library.is_null() {
        return Err(OFF.into());
    }
    // SAFETY: the library is loaded, and the name ends in a zero.
    let found = unsafe { GetProcAddress(library, s!("WHvGetCapability")) }.ok_or(OFF)?;
    // SAFETY: the signature is the one in Windows' own header for this name.
    let get = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, GetCapability>(found) };
    let mut value = 0u64;
    // SAFETY: the buffer is as long as said. Windows writes no more than that, and any bits make a number.
    let result = unsafe { get(code, (&raw mut value).cast(), size_of::<u64>() as u32, null_mut()) };
    Ok((result >= 0).then_some(value))
}

#[cfg(test)]
mod tests {
    /// Either answer is right, by the PC it's asked on. The VMM's own check must agree, which the test
    /// that starts it shows.
    #[test]
    fn a_pc_without_it_is_told_why() {
        match super::available() {
            Ok(()) => println!("this PC has it, with Hyper-V's devices: {}", super::has_hyper_vs_devices()),
            Err(why) => assert!(why.starts_with("Windows'"), "{why}"),
        }
    }
}
