// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! What it takes of a graphics card to give a viewer pictures. Direct3D 12 does it, see [`super::gpu`], and in
//! a sandbox the processor, see [`super::memory`]. The tests have a card of their own that fails on demand, as
//! no test may bring a real one down.

use std::io;

use super::view::View;
use crate::os::RawObject;

pub trait Cards: Send + 'static {
    type Adapter;
    type Card: Card;

    /// Whether a texture's handle is one, which has to be put in the viewer's process.
    const GIVES_HANDLES: bool = true;

    /// Each card of this PC with its name, in the order in which to try them.
    fn list(&self) -> io::Result<Vec<(String, Self::Adapter)>>;

    fn open(&self, adapter: &Self::Adapter) -> io::Result<Self::Card>;

    /// The viewer has gone, and with it all that it was given.
    fn start_over(&self) {}
}

/// How far a copy is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Over,
    UnderWay,
    /// The card was reset or taken away. Nothing runs on it any more, so all that was made with it may go, and
    /// has to: until then Windows doesn't let this process have the card again.
    Lost,
}

pub trait Card: Send + 'static {
    /// A guest's picture as the card sees it. It must go before the [`View`] it was made from.
    type Picture: Send;
    /// Something to copy to that other programs can open.
    type Texture: Send;

    /// # Safety
    /// The view must stay as long as the picture.
    unsafe fn picture(&self, view: &View) -> io::Result<Self::Picture>;

    fn texture(&self, width: u32, height: u32, fourcc: u32) -> io::Result<Self::Texture>;

    /// What the viewer finds it by, see [`Cards::GIVES_HANDLES`].
    fn handle(texture: &Self::Texture) -> RawObject;

    /// Have the card copy the picture as it is now, and don't wait for that. After an error there is no copy.
    ///
    /// # Safety
    /// The last copy must be over. Both ends and the view must stay until [`Self::progress`] says that this one
    /// is too, or that the card is lost.
    unsafe fn copy(&mut self, view: &View, from: &Self::Picture, to: &Self::Texture) -> io::Result<()>;

    fn progress(&mut self) -> Progress;

    /// Signaled when there may be other progress than before.
    fn event(&self) -> RawObject;
}
