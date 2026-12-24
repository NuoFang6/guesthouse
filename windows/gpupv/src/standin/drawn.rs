//! A screen's surface that Direct3D knows. The stand-in's own memory is nothing to it, so for a test of the
//! screen's copy the stand-in hands out one that Windows' own renderer has drawn on. That's one of two kinds: a surface
//! that a test asks for by [`drawn`], and one with its rows in order that was made with Direct3D's data of a buffer.

use std::os::windows::io::{AsHandle, OwnedHandle};

use guesthouse_messages::Status;

use super::memory::Resource;
use crate::Vendor;
use crate::copier::wire::is_direct3ds;
use crate::picture::alone::{Drawing, picture, warp};
use crate::picture::describe::{InRows, in_rows};

const MARK: &[u8; 8] = b"drawn by";

/// What a guest gives as Direct3D's data of a new resource, for it to be shared as such a surface. On it is
/// [`picture`] with this number.
pub fn drawn((width, height): (u32, u32), number: u32) -> Vec<u8> {
    let mut data = MARK.to_vec();
    [width, height, number].iter().for_each(|value| data.extend_from_slice(&value.to_le_bytes()));
    data
}

fn read(data: &[u8]) -> Option<((u32, u32), u32)> {
    let (numbers, _) = data.strip_prefix(MARK)?.as_chunks::<4>();
    let &[width, height, number] = numbers else { return None };
    Some(((u32::from_le_bytes(width), u32::from_le_bytes(height)), u32::from_le_bytes(number)))
}

/// Direct3D writes more than this about a buffer. What tests have in its place is shorter.
const LEAST_DATA: usize = 64;

/// A surface that Direct3D would have as a buffer.
fn as_buffer(vendor: Vendor, runtime_data: &[u8], private_data: &[u8]) -> Option<InRows> {
    let is_a_model = runtime_data.len() >= LEAST_DATA && is_direct3ds(runtime_data);
    in_rows(vendor, private_data).filter(|_| is_a_model)
}

impl Resource {
    /// A handle to it, if it's to be one. It's drawn the first time, and stays for as long as the resource. What has its
    /// rows in order has picture 1 on it.
    pub fn share_drawn(
        &mut self,
        vendor: Vendor,
        runtime_data: &[u8],
        private_data: &[u8],
    ) -> Option<Result<OwnedHandle, Status>> {
        let (size, number, pitch) = match read(runtime_data) {
            Some((size, number)) => (size, number, None),
            None => {
                let InRows { size, pitch } = as_buffer(vendor, runtime_data, private_data)?;
                (size, 1, Some(pitch))
            }
        };
        let mut share = || {
            if self.drawing.is_none() {
                let card = warp().map_err(|e| e.to_string())?;
                let mut drawing = match pitch {
                    Some(pitch) => Drawing::in_rows(card, size, pitch)?,
                    None => Drawing::on(card, size)?,
                };
                drawing.draw(&picture(size, number))?;
                self.drawing = Some(drawing);
            }
            let drawing = self.drawing.as_ref().expect("made above");
            drawing.handle.as_handle().try_clone_to_owned().map_err(|e| e.to_string())
        };
        Some(share().map_err(|why: String| {
            eprintln!("the stand-in's surface isn't drawn: {why}");
            Status::NO_MEMORY
        }))
    }
}
