//! Whether this PC has the Windows Hypervisor Platform, which Guesthouse's own VMM runs a guest on. It
//! is a feature of Windows of its own, so its DLL is only looked for when asked, and in System32 alone.

use std::ffi::c_void;
use std::ptr::null_mut;
use windows_sys::Win32::System::Hypervisor::{
    WHV_CAPABILITY_CODE, WHvCapabilityCodeExtendedVmExits, WHvCapabilityCodeHypervisorPresent,
    WHvCapabilityCodeProcessorFeaturesBanks,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::core::{HRESULT, s, w};

type GetCapability = unsafe extern "system" fn(WHV_CAPABILITY_CODE, *mut c_void, u32, *mut u32) -> HRESULT;

const OFF: &str = "Windows' library for running machines, WinHvPlatform.dll, isn't there. It comes with the feature \
                   \"Windows Hypervisor Platform\", which Guesthouse's own VMM needs.";
/// What Hyper-V's own devices need to be handed on, in `WHV_EXTENDED_VM_EXITS`: `HypercallExit` and
/// `UnknownSynicConnection`. The VMM refuses to give a guest these devices without either.
const FOR_HYPER_VS_DEVICES: u64 = 1 << 5 | 1 << 10;
/// `NestedVirtSupport`, in the second bank of `WHV_PROCESSOR_FEATURES_BANKS`.
const NESTED_VIRT_SUPPORT: u64 = 1 << 6;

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

/// Nothing if a guest on it may run virtual machines of its own, or what the platform answers instead. The VMM asks
/// the same before it starts such a guest.
pub fn can_nest() -> Result<(), String> {
    match numbers::<3>(WHvCapabilityCodeProcessorFeaturesBanks)? {
        // How many banks there are, and then the two that are known.
        Some([_, _, second]) if second & NESTED_VIRT_SUPPORT != 0 => Ok(()),
        Some([_, _, second]) => Err(format!("it has no NestedVirtSupport (0x{second:x})")),
        None => Err("it doesn't know NestedVirtSupport".into()),
    }
}

/// What the platform says of itself under `code`, for one that is a number, or nothing where it doesn't know the code.
/// It's an error if the platform isn't there.
fn capability(code: WHV_CAPABILITY_CODE) -> Result<Option<u64>, String> {
    Ok(numbers::<1>(code)?.map(|[number]| number))
}

/// The same for one that is `N` numbers.
fn numbers<const N: usize>(code: WHV_CAPABILITY_CODE) -> Result<Option<[u64; N]>, String> {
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
    let mut value = [0u64; N];
    // SAFETY: the buffer is as long as said. Windows writes no more than that, and any bits make numbers.
    let result = unsafe { get(code, (&raw mut value).cast(), size_of_val(&value) as u32, null_mut()) };
    Ok((result >= 0).then_some(value))
}

#[cfg(test)]
mod tests {
    /// Either answer is right, by the PC it's asked on. The VMM's own check must agree, which the test
    /// that starts it shows.
    #[test]
    fn a_pc_without_it_is_told_why() {
        match super::available() {
            Ok(()) => println!(
                "this PC has it, with Hyper-V's devices: {}, with VMs in a guest: {:?}",
                super::has_hyper_vs_devices(),
                super::can_nest()
            ),
            Err(why) => assert!(why.starts_with("Windows'"), "{why}"),
        }
    }
}
