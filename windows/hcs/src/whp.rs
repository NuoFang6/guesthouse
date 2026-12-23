//! Whether this PC has the Windows Hypervisor Platform, which Guesthouse's own VMM runs a guest on. It
//! is a feature of Windows of its own, so its DLL is only looked for when asked, and in System32 alone.

use std::ffi::c_void;
use std::ptr::null_mut;
use windows_sys::Win32::System::Hypervisor::{WHV_CAPABILITY_CODE, WHvCapabilityCodeHypervisorPresent};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::{HRESULT, s, w};

type GetCapability = unsafe extern "system" fn(WHV_CAPABILITY_CODE, *mut c_void, u32, *mut u32) -> HRESULT;

/// Nothing if a machine can run on it, or why not, in words for the person.
pub fn available() -> Result<(), String> {
    const OFF: &str =
        "Windows' feature \"Windows Hypervisor Platform\" is off, which Guesthouse's own VMM needs.";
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
    let mut present = 0u32;
    // SAFETY: the buffer is as long as said, and this capability is a 32-bit boolean.
    let result = unsafe {
        get(
            WHvCapabilityCodeHypervisorPresent,
            (&raw mut present).cast(),
            size_of::<u32>() as u32,
            null_mut(),
        )
    };
    if result < 0 || present == 0 {
        return Err(
            "Windows' hypervisor isn't running, as when virtualization is off in the firmware.".into()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// Either answer is right, by the PC it's asked on. The VMM's own check must agree, which the test
    /// that starts it shows.
    #[test]
    fn a_pc_without_it_is_told_why() {
        match super::available() {
            Ok(()) => println!("this PC has it"),
            Err(why) => assert!(why.starts_with("Windows'"), "{why}"),
        }
    }
}
