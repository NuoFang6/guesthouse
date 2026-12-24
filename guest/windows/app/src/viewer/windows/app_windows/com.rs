//! What the shell says of programs, through IDispatch: a shortcut's target (WScript.Shell's
//! CreateShortcut, then TargetPath, as the C# read it) and the packaged programs in the folder of all
//! programs (Shell.Application). Called on a thread of its own, which joins COM's multithreaded
//! apartment as a .NET pool thread is in.

use super::native::wide;
use crate::viewer::com_dispatch::{OwnedDispatch, Variant};
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{SysAllocString, SysFreeString};
use windows_sys::Win32::System::Com::{
    CLSCTX_SERVER, CLSIDFromProgID, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows_sys::core::GUID;

const IID_IDISPATCH: GUID = GUID::from_u128(0x0002_0400_0000_0000_c000_0000_0000_0046);
const IID_NULL: GUID = GUID::from_u128(0);
const LOCALE_USER_DEFAULT: u32 = 0x0400;
const DISPATCH_METHOD: u16 = 1;
const DISPATCH_PROPERTYGET: u16 = 2;
const VT_I4: u16 = 3;
const VT_BSTR: u16 = 8;

#[repr(C)]
struct DispParams {
    args: *mut Variant,
    named: *mut i32,
    count: u32,
    named_count: u32,
}

#[repr(C)]
struct DispatchCalls {
    query_interface: usize,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_type_info_count: usize,
    get_type_info: usize,
    get_ids_of_names:
        unsafe extern "system" fn(*mut c_void, *const GUID, *const *const u16, u32, u32, *mut i32) -> i32,
    invoke: unsafe extern "system" fn(
        *mut c_void,
        i32,
        *const GUID,
        u32,
        u16,
        *mut DispParams,
        *mut Variant,
        *mut c_void,
        *mut u32,
    ) -> i32,
}

#[link(name = "oleaut32")]
unsafe extern "system" {
    fn VariantClear(variant: *mut Variant) -> i32;
}

/// What a member is called with.
enum Arg<'a> {
    Text(&'a str),
    Number(i32),
}

/// An IDispatch, released when dropped.
struct Dispatch(OwnedDispatch);

impl Dispatch {
    fn calls(&self) -> &DispatchCalls {
        // SAFETY: a COM object starts with its table of methods.
        unsafe { &**(self.0.as_ptr() as *mut *const DispatchCalls) }
    }

    /// A new object of the class that goes by this name.
    fn create(class: &str) -> Option<Self> {
        let mut clsid = GUID::from_u128(0);
        let mut object = std::ptr::null_mut();
        // SAFETY: the reference Windows gives is the Dispatch's when both calls succeed.
        unsafe {
            let ok = CLSIDFromProgID(wide(class).as_ptr(), &mut clsid) >= 0
                && CoCreateInstance(&clsid, std::ptr::null_mut(), CLSCTX_SERVER, &IID_IDISPATCH, &mut object)
                    >= 0;
            OwnedDispatch::from_created(ok, object).map(Self)
        }
    }

    /// The object a member gives.
    fn object(&self, name: &str, flags: u16, args: &[Arg]) -> Option<Self> {
        let result = self.call(name, flags, args)?;
        // SAFETY: result is an owned VARIANT from Invoke; VariantClear releases its reference.
        unsafe { OwnedDispatch::from_variant(result, VariantClear) }.map(Self)
    }

    /// The text of a property, "" when it has none.
    fn text(&self, name: &str) -> String {
        let Some(mut result) = self.call(name, DISPATCH_PROPERTYGET, &[]) else { return String::new() };
        let mut text = String::new();
        if result.vt == VT_BSTR && result.value != 0 {
            let start = result.value as *const u16;
            // SAFETY: a BSTR ends in a zero, and lives until the variant is cleared.
            unsafe {
                let mut length = 0;
                while *start.add(length) != 0 {
                    length += 1;
                }
                text = String::from_utf16_lossy(std::slice::from_raw_parts(start, length));
            }
        }
        // SAFETY: the variant is this function's.
        unsafe { VariantClear(&mut result) };
        text
    }

    fn number(&self, name: &str) -> i32 {
        let Some(mut result) = self.call(name, DISPATCH_PROPERTYGET, &[]) else { return 0 };
        let number = if result.vt == VT_I4 { result.value as u32 as i32 } else { 0 };
        // SAFETY: the variant is this function's.
        unsafe { VariantClear(&mut result) };
        number
    }

    /// Calls a member by name; its result, to be cleared by the caller.
    fn call(&self, name: &str, flags: u16, args: &[Arg]) -> Option<Variant> {
        let name = wide(name);
        let names = [name.as_ptr()];
        let mut id = 0i32;
        // SAFETY: the names, arguments and result live through the calls; the strings made are freed here.
        unsafe {
            if (self.calls().get_ids_of_names)(
                self.0.as_ptr(),
                &IID_NULL,
                names.as_ptr(),
                1,
                LOCALE_USER_DEFAULT,
                &mut id,
            ) != 0
            {
                return None;
            }
            // Arguments go in reverse order.
            let mut variants: Vec<Variant> = args
                .iter()
                .rev()
                .map(|arg| {
                    let (vt, value) = match arg {
                        Arg::Text(text) => (VT_BSTR, SysAllocString(wide(text).as_ptr()) as usize),
                        Arg::Number(number) => (VT_I4, *number as u32 as usize),
                    };
                    Variant { vt, reserved: [0; 3], value, extra: 0 }
                })
                .collect();
            let mut params = DispParams {
                args: variants.as_mut_ptr(),
                named: std::ptr::null_mut(),
                count: variants.len() as u32,
                named_count: 0,
            };
            let mut result = Variant { vt: 0, reserved: [0; 3], value: 0, extra: 0 };
            let status = (self.calls().invoke)(
                self.0.as_ptr(),
                id,
                &IID_NULL,
                LOCALE_USER_DEFAULT,
                flags,
                &mut params,
                &mut result,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            for variant in variants.iter().filter(|variant| variant.vt == VT_BSTR) {
                SysFreeString(variant.value as *const u16);
            }
            if status < 0 {
                return None;
            }
            Some(result)
        }
    }
}

/// Runs the work in COM's multithreaded apartment, as a .NET pool thread is in.
pub fn in_apartment<T>(work: impl FnOnce() -> T) -> T {
    // SAFETY: joined and left on this thread.
    let joined = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED as u32) } >= 0;
    let result = work();
    if joined {
        // SAFETY: as above.
        unsafe { CoUninitialize() };
    }
    result
}

/// The shortcut's target path, "" when it cannot be read. Called in an apartment (in_apartment).
pub fn target_of(shortcut: &str) -> String {
    Dispatch::create("WScript.Shell")
        .and_then(|shell| shell.object("CreateShortcut", DISPATCH_METHOD, &[Arg::Text(shortcut)]))
        .map(|shortcut| shortcut.text("TargetPath"))
        .unwrap_or_default()
}

/// Every program Windows has in its list of all programs: its name, and its Application User Model ID
/// or whatever else the shell starts it by. Called in an apartment (in_apartment).
pub fn all_programs() -> Vec<(String, String)> {
    let items = Dispatch::create("Shell.Application")
        .and_then(|shell| shell.object("NameSpace", DISPATCH_METHOD, &[Arg::Text("shell:AppsFolder")]))
        .and_then(|folder| folder.object("Items", DISPATCH_METHOD, &[]));
    let Some(items) = items else { return Vec::new() };
    (0..items.number("Count"))
        .filter_map(|at| items.object("Item", DISPATCH_METHOD, &[Arg::Number(at)]))
        .map(|item| (item.text("Name"), item.text("Path")))
        .collect()
}
