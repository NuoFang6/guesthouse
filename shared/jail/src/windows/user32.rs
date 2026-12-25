//! What is needed of `user32.dll`, looked up when it is. A program that has the library among its imports can't
//! start in a jail without win32k calls, and this crate is in some that run there.

use std::ffi::CStr;
use std::io;
use std::mem::transmute;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{HANDLE, HMODULE};
use windows_sys::Win32::Graphics::Gdi::DEVMODEW;
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::StationsAndDesktops::{HDESK, HWINSTA};
use windows_sys::w;

type Function = unsafe extern "system" fn() -> isize;

macro_rules! functions {
    ($($field:ident $name:literal ($($argument:ty),*) -> $result:ty,)*) => {
        /// The functions, each as Windows' SDK has it.
        #[derive(Clone, Copy)]
        pub struct User32 {
            $(pub $field: unsafe extern "system" fn($($argument),*) -> $result,)*
        }

        impl User32 {
            pub fn load() -> io::Result<Self> {
                // SAFETY: the name ends in a zero, and only Windows' own folder is searched. The library is never
                // freed.
                let library =
                    unsafe { LoadLibraryExW(w!("user32.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
                if library.is_null() {
                    return Err(io::Error::last_os_error());
                }
                Ok(Self {
                    // SAFETY: the function of this name has these arguments and this result in Windows' header.
                    $($field: unsafe {
                        transmute::<Function, unsafe extern "system" fn($($argument),*) -> $result>(
                            find(library, $name)?,
                        )
                    },)*
                })
            }
        }
    };
}

functions! {
    process_station c"GetProcessWindowStation" () -> HWINSTA,
    set_process_station c"SetProcessWindowStation" (HWINSTA) -> i32,
    create_station c"CreateWindowStationW" (*const u16, u32, u32, *const SECURITY_ATTRIBUTES) -> HWINSTA,
    close_station c"CloseWindowStation" (HWINSTA) -> i32,
    create_desktop c"CreateDesktopExW" (
        *const u16, *const u16, *const DEVMODEW, u32, u32, *const SECURITY_ATTRIBUTES, u32, *const core::ffi::c_void
    ) -> HDESK,
    close_desktop c"CloseDesktop" (HDESK) -> i32,
    information c"GetUserObjectInformationW" (HANDLE, i32, *mut core::ffi::c_void, u32, *mut u32) -> i32,
    security c"GetUserObjectSecurity" (HANDLE, *const u32, PSECURITY_DESCRIPTOR, u32, *mut u32) -> i32,
}

fn find(library: HMODULE, name: &CStr) -> io::Result<Function> {
    // SAFETY: the library is loaded, and the name ends in a zero.
    let found = unsafe { GetProcAddress(library, name.as_ptr().cast()) };
    found.ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, format!("this Windows has no {name:?}")))
}
