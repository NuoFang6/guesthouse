//! Windows guest system facts for the Performance page: Windows product and version from the
//! registry, processor count and physical memory size.

use super::windows_guest_name;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::{ALL_PROCESSOR_GROUPS, GetActiveProcessorCount};

const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const REGISTRY_WIDE_CAP: usize = 256;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Reads a capped UTF-16 string value from `HKLM\...\CurrentVersion`.
fn registry_text(value: &str) -> Option<String> {
    let mut data = [0u16; REGISTRY_WIDE_CAP];
    let mut bytes = (data.len() * size_of::<u16>()) as u32;
    let key = wide(CURRENT_VERSION);
    let name = wide(value);
    // SAFETY: Both key and value names are NUL-terminated; `bytes` carries `data`'s byte capacity
    // and receives the bytes written.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    let len = (bytes as usize / size_of::<u16>()).min(data.len());
    let text = &data[..len];
    let end = text.iter().position(|c| *c == 0).unwrap_or(len);
    (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..end]))
}

pub(super) fn guest_name() -> String {
    windows_guest_name(
        registry_text("ProductName").as_deref(),
        registry_text("DisplayVersion").as_deref(),
        registry_text("CurrentBuild").as_deref(),
    )
}

pub(super) fn processors() -> Option<u32> {
    // SAFETY: Plain Win32 query across all processor groups; returns 0 on error.
    let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) };
    (count > 0).then_some(count)
}

pub(super) fn memory_bytes() -> Option<u64> {
    let mut memory = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: `dwLength` is initialized to the size of `MEMORYSTATUSEX` as required by Win32.
    let ok = unsafe { GlobalMemoryStatusEx(&mut memory) } != 0;
    (ok && memory.ullTotalPhys > 0).then_some(memory.ullTotalPhys)
}
