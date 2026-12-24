//! The pictures of Guesthouse's own VMM in its container, where Direct3D doesn't start: it puts them in memory
//! that this process can only read, and says on its pipe which one is where. Each is copied once, into a texture
//! of this side's, or to be encoded. A frame's memory is the VMM's again once the frame is given back.
//!
//! A guest may have taken the VMM over. So what it says of a picture is checked before anything is read, and what
//! is read is only ever pixels, which may change under the reader.

use std::ffi::c_void;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::NonNull;

use guesthouse_frames_core::Descriptor;
use guesthouse_frames_core::memory::{SIZE, bytes_of};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Memory::{
    FILE_MAP_READ, MEM_COMMIT, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
    UnmapViewOfFile, VirtualQuery,
};

use crate::d3d::Device;

/// A view of all of it, for reading.
pub struct FrameMemory(NonNull<c_void>);

// SAFETY: the view is the process's, whichever thread reads or unmaps it.
unsafe impl Send for FrameMemory {}

impl FrameMemory {
    pub fn map(memory: &OwnedHandle) -> Result<Self, String> {
        // SAFETY: a new view of an open handle, which Windows refuses for memory that isn't as large.
        let view = unsafe { MapViewOfFile(HANDLE(memory.as_raw_handle()), FILE_MAP_READ, 0, 0, SIZE) };
        let first = NonNull::new(view.Value);
        first.map(Self).ok_or_else(|| format!("its memory: {}", windows::core::Error::from_thread()))
    }

    /// Where the picture at `place` begins, and how long it is. All of that can be read, for as long as the
    /// view is there: what was put into this memory once is never taken out.
    fn find(&self, place: u64, picture: &Descriptor) -> Result<(*const u8, usize), String> {
        let bytes = bytes_of(place, picture)
            .ok_or_else(|| format!("a picture outside of its memory: {place:#x}, {picture:?}"))?;
        // SAFETY: inside of the view.
        let first = unsafe { self.0.cast::<u8>().add(bytes.start) }.as_ptr().cast_const();
        let mut there = 0;
        while there < bytes.len() {
            let mut region = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: as above, and a place for the answer.
            let known =
                unsafe { VirtualQuery(Some(first.add(there).cast()), &mut region, size_of_val(&region)) };
            if known == 0 || region.State != MEM_COMMIT {
                return Err(format!("nothing is where a picture is said to be: {place:#x}, {picture:?}"));
            }
            // From the page that this address is in.
            let page = first.addr() + there - region.BaseAddress.addr();
            there += region.RegionSize - page;
        }
        Ok((first, bytes.len()))
    }

    /// The picture in a texture of `device`: in `texture`, if there is one of its size already.
    pub fn load(
        &self,
        device: &Device,
        place: u64,
        picture: &Descriptor,
        texture: Option<&ID3D11Texture2D>,
    ) -> Result<ID3D11Texture2D, String> {
        let (first, _) = self.find(place, picture)?;
        let has_its_size = |texture: &&ID3D11Texture2D| {
            let mut description = D3D11_TEXTURE2D_DESC::default();
            // SAFETY: reads the texture's description.
            unsafe { texture.GetDesc(&mut description) };
            (description.Width, description.Height) == (picture.width, picture.height)
        };
        let texture = match texture.filter(has_its_size) {
            Some(texture) => texture.clone(),
            None => new_texture(device, picture.width, picture.height)
                .map_err(|error| format!("a texture for {picture:?}: {error}"))?,
        };
        // SAFETY: as many rows as the texture has, each `stride` bytes after the last, and all of them can be read.
        // They are copied before this returns.
        unsafe { device.context.UpdateSubresource(&texture, 0, None, first.cast(), picture.stride, 0) };
        Ok(texture)
    }

    /// A copy of the picture as it is there, with `stride` bytes for each row.
    pub fn copy(&self, place: u64, picture: &Descriptor) -> Result<Vec<u8>, String> {
        let (first, length) = self.find(place, picture)?;
        let mut copy = Vec::with_capacity(length);
        // SAFETY: that many bytes can be read, and there is room for them. No reference is made to what the VMM
        // may be writing.
        unsafe {
            std::ptr::copy_nonoverlapping(first, copy.as_mut_ptr(), length);
            copy.set_len(length);
        }
        Ok(copy)
    }
}

impl Drop for FrameMemory {
    fn drop(&mut self) {
        // SAFETY: this one's own view, which nothing points into any more.
        let _ = unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.0.as_ptr() }) };
    }
}

/// One to be drawn from. The viewer takes only pictures of this format, the fourth byte of which may be unused.
fn new_texture(device: &Device, width: u32, height: u32) -> windows::core::Result<ID3D11Texture2D> {
    let description = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: a description that lives for the call, and a place for the texture.
    unsafe { device.device.CreateTexture2D(&description, None, Some(&mut texture)) }?;
    Ok(texture.expect("made"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use guesthouse_frames_core::memory::PLACE;
    use guesthouse_frames_core::{Colour, Format};
    use guesthouse_hcs::handles::{Rights, copy, shared_memory};
    use std::os::windows::io::AsHandle;
    use windows::Win32::System::Memory::{FILE_MAP_WRITE, PAGE_READWRITE, VirtualAlloc};

    /// The VMM's side of the memory.
    pub(crate) struct Painter {
        memory: OwnedHandle,
        view: *mut c_void,
    }

    impl Painter {
        pub(crate) fn new() -> Self {
            let memory = shared_memory(SIZE).unwrap();
            // SAFETY: a view of all of it, which stays for as long as the test's process.
            let view = unsafe { MapViewOfFile(HANDLE(memory.as_raw_handle()), FILE_MAP_WRITE, 0, 0, SIZE) };
            assert!(!view.Value.is_null());
            Self { memory, view: view.Value }
        }

        /// As the service gives it to a viewer.
        pub(crate) fn for_viewer(&self) -> OwnedHandle {
            copy(self.memory.as_handle(), Rights::Read).unwrap()
        }

        /// Puts rows of these bytes there.
        pub(crate) fn paint(&self, place: u64, bytes: &[u8]) {
            // SAFETY: inside of the view, and there once it was asked for.
            unsafe {
                let to = self.view.byte_add(place as usize);
                assert!(!VirtualAlloc(Some(to), bytes.len(), MEM_COMMIT, PAGE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), to.cast(), bytes.len());
            }
        }
    }

    pub(crate) fn descriptor(width: u32, height: u32, stride: u32) -> Descriptor {
        let format = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
        Descriptor { width, height, stride, offset: 0, format, colour: Colour::SRGB }
    }

    pub(crate) fn rows(seed: u32, height: u32, stride: u32) -> Vec<u8> {
        (0..height * stride).map(|at| (at.wrapping_mul(31) + seed) as u8).collect()
    }

    fn shown(rows: &[u8], picture: &Descriptor) -> Vec<u8> {
        let row = picture.width as usize * 4;
        rows.chunks(picture.stride as usize).flat_map(|bytes| &bytes[..row]).copied().collect()
    }

    /// On Windows' own renderer, so on no graphics card.
    #[test]
    fn pictures_become_textures_and_one_of_the_same_size_is_used_again() {
        let device = Device::on_no_card().unwrap();
        let painter = Painter::new();
        let memory = FrameMemory::map(&painter.for_viewer()).unwrap();
        let mut texture: Option<ID3D11Texture2D> = None;
        for (seed, place, picture, again) in [
            (1, 0, descriptor(801, 599, 4096), false),
            (2, PLACE as u64, descriptor(801, 599, 4096), true),
            (3, 5 * PLACE as u64, descriptor(1, 1, 4), false),
        ] {
            let rows = rows(seed, picture.height, picture.stride);
            painter.paint(place, &rows);
            let loaded = memory.load(&device, place, &picture, texture.as_ref()).unwrap();
            assert_eq!(texture.as_ref() == Some(&loaded), again);
            // What the VMM draws after that is of the next picture.
            painter.paint(place, &vec![0; rows.len()]);
            let (pixels, width, height) = device.pixels(&loaded).unwrap();
            assert_eq!((width, height), (picture.width, picture.height));
            assert!(pixels == shown(&rows, &picture), "{picture:?} is another picture");
            texture = Some(loaded);
        }
    }

    #[test]
    fn a_picture_that_is_not_there_is_not_read() {
        let painter = Painter::new();
        let memory = FrameMemory::map(&painter.for_viewer()).unwrap();
        let picture = descriptor(64, 64, 256);
        let rows = rows(7, 64, 256);
        painter.paint(0, &rows);
        assert!(memory.copy(0, &picture).unwrap() == rows);
        // One whose end nobody put anything into, one in another place, and one past all of it.
        let longer = descriptor(64, 65, 256);
        for (place, picture) in
            [(0, longer), (PLACE as u64, picture), (SIZE as u64, picture), (u64::MAX, picture)]
        {
            assert!(memory.copy(place, &picture).is_err(), "{place:#x} {picture:?}");
        }
        let small = shared_memory(PLACE).unwrap();
        assert!(FrameMemory::map(&small).is_err());
    }
}
