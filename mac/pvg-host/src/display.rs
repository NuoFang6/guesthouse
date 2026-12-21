// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! What the guest's display is made of, as Kosmodrom's library hands it over: its modes, the
//! surfaces it shows, and the cursor's picture.

/// One of a display's modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub width: u16,
    pub height: u16,
    pub hertz: u16,
}

/// A cursor's picture, as a guest handed it over: four bytes a pixel, blue first, rows from the
/// top with no padding, and the place in it that points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glyph {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub pixels: Vec<u8>,
}

/// A guest surface for Kosmodrom's display, as the guest's kernel named it: the library's id for
/// it and what the surface is said to be. All of it is the guest's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShownSurface {
    pub mapping: u32,
    pub width: u32,
    pub height: u32,
    /// Bytes a row.
    pub pitch: u32,
}

/// How a copy of a surface into the export's texture went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Showing {
    /// The copy is on its way; `done` will be called.
    Committed,
    /// There is no such surface, it is not what the guest said, or the texture is not of its
    /// size: nothing was read or written.
    Refused,
    /// Metal gave no command buffer.
    Failed,
}
