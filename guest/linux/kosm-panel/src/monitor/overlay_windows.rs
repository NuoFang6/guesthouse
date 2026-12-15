//! Shared session sections. Only the publisher writes the overlay, the driver takes a copy.
use super::{Font, HEARTBEAT, load_font};
use crate::monitor::{feed, win_names::feed_section};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering, fence};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW,
    PAGE_READWRITE, UnmapViewOfFile,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, VK_F10,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY};

const CAPACITY: usize = 32 + 320 * 160 * 4;

pub(super) fn font() -> Option<Font> {
    let dir = std::path::PathBuf::from(std::env::var_os("WINDIR")?).join("Fonts");
    ["segoeui.ttf", "arial.ttf"].into_iter().find_map(|name| load_font(dir.join(name)))
}

struct Section(HANDLE, MEMORY_MAPPED_VIEW_ADDRESS);

impl Section {
    fn open(name: String, size: usize, create: bool) -> Option<Self> {
        let name: Vec<_> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name is terminated. Use the current account's default access policy.
        unsafe {
            let handle = if create {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    null(),
                    PAGE_READWRITE,
                    0,
                    size as u32,
                    name.as_ptr(),
                )
            } else {
                OpenFileMappingW(FILE_MAP_WRITE, 0, name.as_ptr())
            };
            if handle.is_null() {
                return None;
            }
            let view = MapViewOfFile(handle, FILE_MAP_WRITE, 0, 0, size);
            if view.Value.is_null() {
                CloseHandle(handle);
                return None;
            }
            Some(Self(handle, view))
        }
    }
}

impl Drop for Section {
    fn drop(&mut self) {
        // SAFETY: both objects are live until this owner drops.
        unsafe {
            UnmapViewOfFile(self.1);
            CloseHandle(self.0);
        }
    }
}

pub(super) struct Writer {
    feed: Section,
    image: Section,
}

impl Writer {
    pub(super) fn open(pid: u32, api: u32) -> Option<Self> {
        let feed = Section::open(feed_section(pid, api), feed::SIZE, false)?;
        let image = Section::open(format!("Local\\KosmodromOverlay-{pid}-{api}"), CAPACITY, true)?;
        Some(Self { feed, image })
    }

    fn heartbeat(&self, stamp: u32) {
        // SAFETY: the feed view is page aligned and covers the aligned word at byte 140.
        unsafe {
            AtomicU32::from_ptr(self.feed.1.Value.cast::<u8>().add(HEARTBEAT).cast())
                .store(stamp, Ordering::Release);
        }
    }

    pub(super) fn publish(&self, bytes: &[u8]) -> bool {
        if !(super::HEAD..=CAPACITY).contains(&bytes.len()) {
            return false;
        }
        let dst = self.image.1.Value.cast::<u8>();
        // SAFETY: one writer holds the HUD lock. The page-aligned view has CAPACITY bytes.
        // Mark it busy before changing any byte, publish only after the last byte.
        unsafe {
            let sequence = AtomicU32::from_ptr(dst.cast());
            let next = sequence.load(Ordering::Relaxed).wrapping_add(2).max(2) & !1;
            sequence.store(next - 1, Ordering::Relaxed);
            fence(Ordering::Release);
            dst.add(4).copy_from_nonoverlapping(bytes.as_ptr().add(4), bytes.len() - 4);
            sequence.store(next, Ordering::Release);
            self.heartbeat(GetTickCount64() as u32);
        }
        true
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.heartbeat(0);
    }
}

pub(super) fn shortcut() -> impl Fn() -> bool {
    // SAFETY: thread-local hotkey, released when the producer's main thread exits.
    let ok = unsafe { RegisterHotKey(null_mut(), 1, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, VK_F10.into()) };
    move || {
        let mut msg = MSG::default();
        // SAFETY: the buffer receives one message for this thread.
        ok != 0 && unsafe { PeekMessageW(&mut msg, null_mut(), WM_HOTKEY, WM_HOTKEY, PM_REMOVE) } != 0
    }
}
