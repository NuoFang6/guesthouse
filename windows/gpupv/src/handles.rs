//! Handles on their way between this process and another one.

use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::{NtQueryObject, ObjectTypeInformation};
use windows_sys::Win32::Foundation::{
    CompareObjectHandles, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE,
    STATUS_SUCCESS,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::System::WindowsProgramming::PUBLIC_OBJECT_TYPE_INFORMATION;

use crate::pipe::Kernel;

/// # Safety
/// It has to be a handle of this process that nothing else owns.
pub unsafe fn own(handle: u64) -> OwnedHandle {
    // SAFETY: as the caller says.
    unsafe { OwnedHandle::from_raw_handle(std::ptr::with_exposed_provenance_mut(handle as usize)) }
}

/// This process, by the name that it has for itself.
pub fn this_process() -> BorrowedHandle<'static> {
    // SAFETY: the name is always good and needs no closing.
    unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) }
}

/// Another handle of this process to the same thing, that's good for these rights and no more.
pub fn with_rights(handle: BorrowedHandle<'_>, rights: u32) -> io::Result<OwnedHandle> {
    let less = given_to(this_process(), handle, Some(rights))?;
    // SAFETY: a new handle of this process, that nothing else owns.
    Ok(unsafe { own(less) })
}

/// A handle of ours to what the process has by this number. It keeps its own.
pub fn copied_from(process: BorrowedHandle<'_>, handle: u64) -> io::Result<OwnedHandle> {
    from(process, handle, DUPLICATE_SAME_ACCESS)
}

/// The same, and the process has it no more.
pub fn moved_from(process: BorrowedHandle<'_>, handle: u64) -> io::Result<OwnedHandle> {
    from(process, handle, DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE)
}

fn from(process: BorrowedHandle<'_>, handle: u64, options: u32) -> io::Result<OwnedHandle> {
    // Windows' handles are multiples of four that fit in 32 bits. The rest are names for things that are no handle,
    // as -1 is for the process itself.
    if handle == 0 || !handle.is_multiple_of(4) || u32::try_from(handle).is_err() {
        return Err(io::Error::other(format!("{handle:#x} is no handle")));
    }
    let handle = std::ptr::without_provenance_mut(handle as usize);
    let mut ours: HANDLE = null_mut();
    // SAFETY: Windows checks the handle in that process, and `ours` is a place for the new one.
    let ok = unsafe {
        DuplicateHandle(process.as_raw_handle(), handle, GetCurrentProcess(), &raw mut ours, 0, 0, options)
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new handle that nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(ours) })
}

/// Puts a handle to the same thing in the process, to own, and says its number there. `rights` are all that it's
/// good for, or `None` for as much as ours.
pub fn given_to(
    process: BorrowedHandle<'_>,
    ours: BorrowedHandle<'_>,
    rights: Option<u32>,
) -> io::Result<u64> {
    let mut there: HANDLE = null_mut();
    let options = if rights.is_some() { 0 } else { DUPLICATE_SAME_ACCESS };
    // SAFETY: Windows checks both handles, and `there` is a place for the new one's number.
    let ok = unsafe {
        let (us, to) = (GetCurrentProcess(), process.as_raw_handle());
        DuplicateHandle(us, ours.as_raw_handle(), to, &raw mut there, rights.unwrap_or(0), 0, options)
    };
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(there.expose_provenance() as u64) }
}

/// What Windows calls the kind of thing that the handle is for.
pub fn type_of(handle: BorrowedHandle<'_>) -> io::Result<String> {
    // Such a name has some twenty letters.
    let mut answer = [0u64; 64];
    let bytes = size_of_val(&answer) as u32;
    // SAFETY: the handle is open, and the buffer is as long as said and aligned for the answer.
    let status = unsafe {
        let handle = handle.as_raw_handle();
        NtQueryObject(handle, ObjectTypeInformation, answer.as_mut_ptr().cast(), bytes, null_mut())
    };
    if status != STATUS_SUCCESS {
        return Err(io::Error::other(format!("Windows doesn't say what a handle is for: {status:#x}")));
    }
    // SAFETY: Windows has put one there, and the name it points to behind it.
    unsafe {
        let name = (*answer.as_ptr().cast::<PUBLIC_OBJECT_TYPE_INFORMATION>()).TypeName;
        Ok(String::from_utf16_lossy(std::slice::from_raw_parts(name.Buffer, usize::from(name.Length) / 2)))
    }
}

/// Whether the handle is for something of the card's that programs can share. Nothing else is taken for that. Gives
/// its type.
pub fn check_shared(handle: BorrowedHandle<'_>, kernel: Kernel) -> io::Result<&'static str> {
    let known: &[&'static str] = match kernel {
        Kernel::Windows => &["DxgkSharedResource", "DxgkSharedSyncObject"],
        Kernel::StandIn => &["Section"],
    };
    let name = type_of(handle)?;
    let one = known.iter().find(|&&one| one == name);
    one.copied().ok_or_else(|| io::Error::other(format!("a {name} is nothing of the card's")))
}

/// Whether the process still has the same thing by the number that [`given_to`] said.
pub fn still_has(process: BorrowedHandle<'_>, handle: u64, ours: BorrowedHandle<'_>) -> bool {
    // SAFETY: both handles are open.
    let is_same =
        |its: OwnedHandle| unsafe { CompareObjectHandles(its.as_raw_handle(), ours.as_raw_handle()) != 0 };
    copied_from(process, handle).is_ok_and(is_same)
}

/// Closes one that [`given_to`] put there, if the process wasn't told of it. Else something of its own may have the
/// number by now.
pub fn take_back(process: BorrowedHandle<'_>, handle: u64) {
    // It fails for a process that has ended, which has none.
    drop(moved_from(process, handle));
}

/// Handles on their way to a process that hasn't heard of them yet. Unless they stay, it has none of them.
pub struct GivenTo<'a> {
    process: BorrowedHandle<'a>,
    there: Vec<u64>,
}

impl<'a> GivenTo<'a> {
    pub fn new(process: BorrowedHandle<'a>) -> Self {
        Self { process, there: Vec::new() }
    }

    pub fn give(&mut self, ours: BorrowedHandle<'_>, rights: Option<u32>) -> io::Result<u64> {
        let handle = given_to(self.process, ours, rights)?;
        self.there.push(handle);
        Ok(handle)
    }

    pub fn stay(mut self) {
        self.there.clear();
    }
}

impl Drop for GivenTo<'_> {
    fn drop(&mut self) {
        for &handle in &self.there {
            // Taken back only to be closed.
            drop(moved_from(self.process, handle));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{PipeReader, Read};
    use std::os::windows::io::AsHandle;

    use windows::Win32::Foundation::GENERIC_ALL;
    use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4,
    };
    use windows::core::Interface;

    use super::*;

    fn is_closed(mut from: PipeReader) -> bool {
        matches!(from.read(&mut [0]), Ok(0))
    }

    #[test]
    fn a_name_for_something_else_is_no_handle() {
        for wrong in [0, 1, 2, u64::MAX, u64::MAX - 1, u64::from(u32::MAX) + 5, 0x7FFF_FFFC] {
            assert!(copied_from(this_process(), wrong).is_err(), "{wrong:#x}");
        }
    }

    #[test]
    fn a_handle_is_copied_or_moved() {
        let (from, to) = io::pipe().unwrap();
        let there = given_to(this_process(), to.as_handle(), None).unwrap();
        drop(copied_from(this_process(), there).unwrap());
        drop(moved_from(this_process(), there).unwrap());
        assert!(copied_from(this_process(), there).is_err(), "it was moved");
        drop(to);
        assert!(is_closed(from));
    }

    #[test]
    fn handles_that_do_not_stay_are_closed_there() {
        let (from, to) = io::pipe().unwrap();
        let mut there = GivenTo::new(this_process());
        there.give(to.as_handle(), None).unwrap();
        drop((there, to));
        assert!(is_closed(from));
    }

    #[test]
    fn a_process_still_has_what_it_was_given_until_it_closes_that() {
        let [one, two] = [(); 2].map(|()| io::pipe().unwrap().0);
        let there = given_to(this_process(), one.as_handle(), None).unwrap();
        assert!(still_has(this_process(), there, one.as_handle()));
        assert!(!still_has(this_process(), there, two.as_handle()), "it's something else");
        take_back(this_process(), there);
        assert!(!still_has(this_process(), there, one.as_handle()));
    }

    /// On Windows' own renderer, which shares things as a card does.
    #[test]
    fn only_what_a_card_shares_is_taken_for_that() {
        // SAFETY: Windows makes each of these and counts who uses it, and the new handles are nobody else's.
        let shared = unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory1().unwrap();
            let adapter: IDXGIAdapter1 = factory.EnumWarpAdapter().unwrap();
            assert_ne!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
            let mut device: Option<ID3D12Device> = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device).unwrap();
            let device = device.unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_SHARED).unwrap();
            let heap = D3D12_HEAP_DESC {
                SizeInBytes: 1 << 20,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Flags: D3D12_HEAP_FLAG_SHARED,
                ..Default::default()
            };
            let mut memory: Option<ID3D12Heap> = None;
            device.CreateHeap(&heap, &mut memory).unwrap();
            [fence.cast::<ID3D12DeviceChild>().unwrap(), memory.unwrap().cast().unwrap()].map(|one| {
                let handle = device.CreateSharedHandle(&one, None, GENERIC_ALL.0, None).unwrap();
                OwnedHandle::from_raw_handle(handle.0)
            })
        };
        let names = shared.each_ref().map(|one| type_of(one.as_handle()).unwrap());
        assert_eq!(names, ["DxgkSharedSyncObject", "DxgkSharedResource"]);
        for one in &shared {
            check_shared(one.as_handle(), Kernel::Windows).unwrap();
            assert!(check_shared(one.as_handle(), Kernel::StandIn).is_err());
        }

        let (reader, writer) = io::pipe().unwrap();
        let event = crate::waits::Event::new().unwrap();
        for none in [reader.as_handle(), writer.as_handle(), event.as_handle()] {
            for kernel in [Kernel::Windows, Kernel::StandIn] {
                assert!(check_shared(none, kernel).is_err());
            }
        }
    }
}
