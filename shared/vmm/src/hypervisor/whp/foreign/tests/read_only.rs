// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Checks that a guest can't write to memory that the process it's from may only read.
//!
//! All of it is the test's own: the sections, the file, and the library, which is a copy that nobody else has open.

use std::ffi::c_void;
use std::fs::File;
use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{DuplicateHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows_sys::Win32::System::Memory::*;
use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

use super::*;

const NUMBER: u32 = 0x600D_F00D;
const GUESTS: u32 = 0xC0DE_0001;
const SIZE: usize = 0x1_0000;
/// Windows picks the memory's place among a PC's processors.
const ANY_NODE: u32 = u32::MAX;

/// Says what is there, writes, and says what is there then.
#[rustfmt::skip]
const WRITES: [u8; 25] = [
    0x66, 0xa1, 0x00, 0x00,             // mov eax, [0]
    0x66, 0xe7, 0x10,                   // out 0x10, eax
    0x66, 0xb8, 0x01, 0x00, 0xde, 0xc0, // mov eax, 0xC0DE0001
    0x66, 0xa3, 0x00, 0x00,             // mov [0], eax
    0x66, 0xa1, 0x00, 0x00,             // mov eax, [0]
    0x66, 0xe7, 0x10,                   // out 0x10, eax
    0xf4,                               // hlt
];

/// Reads eight bytes as a 32-bit program does if they have to be of one moment: with an instruction that writes the
/// same back.
#[rustfmt::skip]
const READS_BY_WRITING: [u8; 31] = [
    0x66, 0xa1, 0x00, 0x00,             // mov eax, [0]
    0x66, 0x8b, 0x16, 0x04, 0x00,       // mov edx, [4]
    0x66, 0x89, 0xc3,                   // mov ebx, eax
    0x66, 0x89, 0xd1,                   // mov ecx, edx
    0xf0, 0x0f, 0xc7, 0x0e, 0x00, 0x00, // lock cmpxchg8b [0]
    0x66, 0xe7, 0x10,                   // out 0x10, eax
    0x66, 0x89, 0xd0,                   // mov eax, edx
    0x66, 0xe7, 0x10,                   // out 0x10, eax
    0xf4,                               // hlt
];

#[track_caller]
pub(super) fn done(ok: bool) {
    assert!(ok, "{}", std::io::Error::last_os_error());
}

/// A process that has the memory. It never runs.
pub(super) struct Process(pub(super) Child);

impl Process {
    pub(super) fn new() -> Self {
        Self(Command::new(std::env::current_exe().unwrap()).creation_flags(CREATE_SUSPENDED).spawn().unwrap())
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle().cast()
    }

    fn read(&self, address: u64) -> u32 {
        let (mut value, mut read) = (0u32, 0);
        // SAFETY: Windows checks the address in the other process, and there is room for the value.
        unsafe {
            let from = std::ptr::with_exposed_provenance(address as usize);
            done(ReadProcessMemory(self.raw(), from, (&raw mut value).cast(), 4, &raw mut read) != 0);
        }
        value
    }

    /// Has the section at that address, or where there is room. `protection` is what the process may do with it.
    pub(super) fn view(&self, section: &OwnedHandle, at: u64, protection: u32) -> u64 {
        let section = section.as_raw_handle().cast();
        let at = std::ptr::with_exposed_provenance(at as usize);
        // SAFETY: a place in the other process, which Windows checks.
        let view = unsafe { MapViewOfFileNuma2(section, self.raw(), 0, at, 0, 0, protection, ANY_NODE) };
        done(!view.Value.is_null());
        view.Value.expose_provenance() as u64
    }

    /// Memory of its own, with the number in it.
    fn own(&self) -> u64 {
        let (number, mut written) = (NUMBER, 0);
        // SAFETY: new memory in the other process, and this one's number.
        unsafe {
            let at = VirtualAllocEx(self.raw(), null(), SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            done(!at.is_null());
            done(WriteProcessMemory(self.raw(), at, (&raw const number).cast(), 4, &raw mut written) != 0);
            at.expose_provenance() as u64
        }
    }

    /// Memory of its own with that in it, at this address or where there is room.
    pub(super) fn fill(&self, at: Option<u64>, bytes: &[u8]) -> u64 {
        let mut written = 0;
        // SAFETY: new memory in the other process, as long as what is written to it.
        unsafe {
            let at = std::ptr::with_exposed_provenance(at.unwrap_or(0) as usize);
            let kind = MEM_COMMIT | MEM_RESERVE;
            let at = VirtualAllocEx(self.raw(), at, bytes.len(), kind, PAGE_READWRITE);
            done(!at.is_null());
            done(
                WriteProcessMemory(self.raw(), at, bytes.as_ptr().cast(), bytes.len(), &raw mut written) != 0,
            );
            at.expose_provenance() as u64
        }
    }

    pub(super) fn unmap(&self, address: u64) {
        let view = std::ptr::with_exposed_provenance_mut(address as usize);
        // SAFETY: a view that `view` made, in a process whose program never runs.
        done(unsafe { UnmapViewOfFile2(self.raw(), MEMORY_MAPPED_VIEW_ADDRESS { Value: view }, 0) } != 0);
    }

    fn protect(&self, address: u64, protection: u32) {
        let mut before = 0;
        // SAFETY: Windows checks the place in the other process, whose program never runs.
        unsafe {
            let at = std::ptr::with_exposed_provenance(address as usize);
            done(VirtualProtectEx(self.raw(), at, PAGE, protection, &raw mut before) != 0);
        }
    }

    pub(super) fn free(&self, address: u64) {
        // SAFETY: what `own` made there, in a process whose program never runs.
        unsafe {
            let at = std::ptr::with_exposed_provenance_mut(address as usize);
            done(VirtualFreeEx(self.raw(), at, 0, MEM_RELEASE) != 0);
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// This process' own view of a section, for as long as this lives.
pub(super) struct View(*mut c_void);

impl View {
    pub(super) fn of(section: &OwnedHandle, access: FILE_MAP) -> Self {
        // SAFETY: Windows picks a free place.
        let view = unsafe { MapViewOfFile(section.as_raw_handle().cast(), access, 0, 0, 0) };
        done(!view.Value.is_null());
        Self(view.Value)
    }

    /// The section has to be as long as that.
    pub(super) fn write(&self, bytes: &[u8]) {
        // SAFETY: the view is as long as the section, and nobody else has that yet.
        unsafe { self.0.cast::<u8>().copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    }

    pub(super) fn read(&self) -> u32 {
        // SAFETY: the view is longer than that and stays, and no reference to it is made.
        unsafe { self.0.cast::<u32>().read_volatile() }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // SAFETY: the view's start, and it's used no more.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.0 }) };
    }
}

pub(super) fn section(file: HANDLE, protection: u32, bytes: usize) -> OwnedHandle {
    // SAFETY: no attributes and no name. Windows checks the file, and nothing else owns the new handle.
    unsafe {
        let made = CreateFileMappingW(file, null(), protection, 0, bytes as u32, null());
        done(!made.is_null());
        OwnedHandle::from_raw_handle(made)
    }
}

/// The same section by a handle that is good for reading alone, as another program would be given it.
fn to_read(section: &OwnedHandle) -> OwnedHandle {
    let mut less: HANDLE = null_mut();
    // SAFETY: the handle is open, and there is a place for the new one, which nothing else owns.
    unsafe {
        let this = GetCurrentProcess();
        done(DuplicateHandle(this, section.as_raw_handle(), this, &raw mut less, FILE_MAP_READ, 0, 0) != 0);
        OwnedHandle::from_raw_handle(less)
    }
}

/// Shows a guest a page of the process and lets it write. What the guest reads before and after that is the answer.
/// `between` happens once it's shown and before the guest runs.
fn shown(process: &Process, address: u64, between: impl FnOnce()) -> Option<[u32; 2]> {
    let mut guest = guest(&WRITES, AT)?;
    let view = WhpForeignMemory::new(std::sync::Arc::clone(&guest.partition)).unwrap();
    view.map(process.0.as_handle(), address, AT, PAGE as u64, true).unwrap();
    between();
    guest.run_until_port_writes(2);
    view.unmap(AT, PAGE as u64).unwrap();
    let seen = guest.ports.seen();
    Some([seen[0].2 as u32, seen[1].2 as u32])
}

/// A card's driver may read a fence like that, and it has to get what is there.
#[test]
fn a_guest_reads_with_an_instruction_that_writes() {
    const FENCE: [u32; 2] = [0x89ab_cdef, 0x0123_4567];
    let process = Process::new();
    let memory = section(INVALID_HANDLE_VALUE, PAGE_READWRITE, SIZE);
    let ours = View::of(&memory, FILE_MAP_WRITE);
    ours.write(&FENCE.map(u32::to_le_bytes).concat());
    let there = process.view(&to_read(&memory), 0, PAGE_READONLY);

    let Some(mut guest) = guest(&READS_BY_WRITING, AT) else { return };
    let missed: std::sync::Arc<Missed> = std::sync::Arc::default();
    let to_tell: std::sync::Weak<Missed> = std::sync::Arc::downgrade(&missed);
    guest.partition.set_lost_memory(to_tell);
    let view = WhpForeignMemory::new(std::sync::Arc::clone(&guest.partition)).unwrap();
    view.map(process.0.as_handle(), there, AT, PAGE as u64, true).unwrap();
    guest.run_until_port_writes(2);
    view.unmap(AT, PAGE as u64).unwrap();
    assert_eq!(guest.ports.seen().iter().map(|seen| seen.2 as u32).collect::<Vec<_>>(), FENCE);
    assert_eq!((ours.read(), process.read(there + 4)), (FENCE[0], FENCE[1]));
}

#[test]
fn a_guest_cannot_write_to_what_its_process_may_only_read() {
    let folder = tempfile::tempdir().unwrap();
    let path = |name| folder.path().join(name);
    let process = Process::new();
    let nothing = || {};

    // What the process may write is the guest's too, or the rest says nothing.
    let own = process.own();
    let Some(seen) = shown(&process, own, nothing) else { return };
    assert_eq!((seen, process.read(own)), ([NUMBER, GUESTS], GUESTS));

    let memory = section(INVALID_HANDLE_VALUE, PAGE_READWRITE, SIZE);
    let ours = View::of(&memory, FILE_MAP_WRITE);
    // SAFETY: the view is longer than that, and nobody else has the section yet.
    unsafe { ours.0.cast::<u32>().write_volatile(NUMBER) };
    let memory = to_read(&memory);

    std::fs::write(path("file"), NUMBER.to_le_bytes().repeat(SIZE / 4)).unwrap();
    let file = File::open(path("file")).unwrap();
    let file = section(file.as_raw_handle(), PAGE_READONLY, 0);

    std::fs::copy(r"C:\Windows\System32\version.dll", path("library.dll")).unwrap();
    let library = File::open(path("library.dll")).unwrap();
    let library = section(library.as_raw_handle(), PAGE_READONLY | SEC_IMAGE, 0);

    for (what, section) in [("memory", &memory), ("a file", &file), ("a library", &library)] {
        let ours = View::of(section, FILE_MAP_READ);
        let before = ours.read();
        let there = process.view(section, 0, PAGE_READONLY);
        assert_eq!(shown(&process, there, nothing), Some([before; 2]), "{what}");
        assert_eq!([ours.read(), process.read(there)], [before; 2], "{what}");

        // The process may ask for a copy of its own as soon as it's written to, and that is what the guest gets.
        process.protect(there, PAGE_WRITECOPY);
        assert_eq!(shown(&process, there, nothing), Some([before, GUESTS]), "{what}, copied");
        assert_eq!([ours.read(), process.read(there)], [before, GUESTS], "{what}, copied");

        // It shows memory of its own, and puts the other in its place.
        let own = process.own();
        let swap = || {
            process.free(own);
            assert_eq!(process.view(section, own, PAGE_READONLY), own);
        };
        assert_eq!(shown(&process, own, swap), Some([before; 2]), "{what}, put there later");
        assert_eq!([ours.read(), process.read(own)], [before; 2], "{what}, put there later");
    }
    assert_eq!(std::fs::read(path("file")).unwrap(), NUMBER.to_le_bytes().repeat(SIZE / 4));
}
