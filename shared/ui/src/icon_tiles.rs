//! The machines' icons as pictures GPUI draws, made once each and kept: the machine bar asks for them
//! at every frame it draws.

use crate::icons::{rgb_of, svg};
use crate::model::{MachineGlyph, MachineIcon, glyph_svg};
use gpui::{Image, Rgba};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

/// A tile's corner radius of 32, and a round one's.
const SQUARE: f32 = 9.0;
const ROUND: f32 = 16.0;

/// An icon, its size and its corners.
type TileKey = (MachineIcon, u32, u32);

thread_local! {
    static TILES: RefCell<HashMap<TileKey, Arc<Image>>> = RefCell::new(HashMap::new());
    static GLYPHS: RefCell<HashMap<(MachineGlyph, u32), Arc<Image>>> = RefCell::new(HashMap::new());
}

fn drawn(icon: MachineIcon, size: f32, corner: f32) -> Arc<Image> {
    let key = (icon, size.to_bits(), corner.to_bits());
    TILES.with(|tiles| {
        Arc::clone(tiles.borrow_mut().entry(key).or_insert_with(|| svg(icon.tile_svg(size, corner))))
    })
}

/// The machine's tile, `size` points wide: its colour with its glyph on it.
pub fn tile(icon: MachineIcon, size: f32) -> Arc<Image> {
    drawn(icon, size, SQUARE)
}

/// The same as a round one, for the machine bar and menus.
pub fn round(icon: MachineIcon, size: f32) -> Arc<Image> {
    drawn(icon, size, ROUND)
}

/// The glyph alone, in a colour of the theme's.
pub fn glyph(glyph: MachineGlyph, color: Rgba) -> Arc<Image> {
    let rgb = rgb_of(color);
    GLYPHS.with(|glyphs| {
        Arc::clone(glyphs.borrow_mut().entry((glyph, rgb)).or_insert_with(|| svg(glyph_svg(glyph, rgb))))
    })
}
