//! Private data as the guest's user-mode driver would send it, for the tests here and in the hosts' crates.

use super::*;
use crate::amd::bytes::{put_dword, put_qword};

/// Builds a buffer the way the guest's driver lays one out.
pub struct Builder {
    pub surfaces: Vec<Surface>,
    pub second_block: bool,
    pub size: u64,
    pub wide_size: bool,
    pub checksum: bool,
    pub heap_types: Vec<u8>,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            surfaces: Vec::new(),
            second_block: false,
            size: 0x10000,
            wide_size: false,
            checksum: false,
            heap_types: vec![1],
        }
    }
}

/// A surface of this size, with rows as long as it is wide.
pub fn surface(width: u32, height: u32, swizzle_mode: u32) -> Surface {
    Surface { flags: 0, swizzle_mode, tile_swizzle: 0, dimensions: 2, format: 1, width, height, pitch: width }
}

/// The buffer as the RDNA1 and RDNA2 driver sends it, behind its wrapper.
pub fn wrapped(header: &[u8]) -> Vec<u8> {
    let mut data = vec![0u8; WRAPPER_SIZE];
    put_dword(&mut data, WRAPPED_SIZE, header.len() as u32);
    data.extend_from_slice(header);
    data
}

impl Builder {
    pub fn build(&self) -> Vec<u8> {
        let length = if self.second_block {
            FIRST_SURFACE + self.surfaces.len() * SURFACE_SIZE + SECOND_BLOCK_SIZE
        } else {
            FIRST_SURFACE + self.surfaces.len().max(1) * SURFACE_SIZE
        };
        let mut data = vec![0u8; length];
        put_dword(&mut data, CLAIMED_SIZE, length as u32);
        put_dword(&mut data, BUFFER_DESCRIPTOR, BUFFER_DESCRIPTOR_SIZE);
        put_dword(&mut data, ALIGNMENT, 0x1000);
        put_dword(&mut data, HINTS, self.heap_types.len() as u32);
        data[HEAP_TYPES..HEAP_TYPES + self.heap_types.len()].copy_from_slice(&self.heap_types);
        if self.wide_size {
            put_dword(&mut data, FLAGS, FLAG_64_BIT_SIZE);
            put_qword(&mut data, SIZE_64, self.size);
        } else {
            put_dword(&mut data, SIZE_32, self.size as u32);
        }
        put_dword(&mut data, SURFACE_COUNT, self.surfaces.len() as u32);
        for (index, surface) in self.surfaces.iter().enumerate() {
            let start = FIRST_SURFACE + index * SURFACE_SIZE;
            put_dword(&mut data, start + SURFACE_OWN_SIZE, SURFACE_SIZE as u32);
            put_dword(&mut data, start + SURFACE_FLAGS, surface.flags);
            put_dword(&mut data, start + SURFACE_SWIZZLE_MODE, surface.swizzle_mode);
            put_dword(&mut data, start + SURFACE_TILE_SWIZZLE, u32::from(surface.tile_swizzle));
            put_dword(&mut data, start + SURFACE_DIMENSIONS, surface.dimensions);
            put_dword(&mut data, start + SURFACE_FORMAT, surface.format);
            put_dword(&mut data, start + SURFACE_WIDTH, surface.width);
            put_dword(&mut data, start + SURFACE_HEIGHT, surface.height);
            put_dword(&mut data, start + SURFACE_PITCH, surface.pitch);
        }
        if self.second_block {
            let at = FIRST_SURFACE + self.surfaces.len() * SURFACE_SIZE;
            put_dword(&mut data, SECOND_BLOCK_OFFSET, at as u32);
            put_dword(&mut data, at + SECOND_BLOCK_OWN_SIZE, SECOND_BLOCK_SIZE as u32);
        }
        if self.checksum {
            let sum = index_xor_sum(&data, length / 4, CHECKSUM);
            put_dword(&mut data, CHECKSUM, sum);
        }
        data
    }
}
