// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A few viewers at the same time on `--frame-sock`: a window, a program that looks, and a preview. Each has a
//! [`FramePipeRamFbSink`] of its own under the same name, with its own textures or places in memory. So one that
//! is slow or hangs has nothing that another waits for, and costs what one viewer may cost. Windows tells any
//! more that the pipe is busy.

use std::ffi::OsStr;
use std::io;
use std::sync::Mutex;

use guesthouse_frames_core::memory::VIEWERS;

use super::super::cards::Cards;
use super::super::gpu::Direct3D;
use super::super::memory::{FrameMemory, Processor};
use super::super::screen::Wishes;
use super::super::{Pointer, RamFbConfig, RamFbFrameSink};
use super::FramePipeRamFbSink;
use crate::mem::GuestMemory;
use crate::os::{RawObject, serve_unbuffered_pipe};

pub struct FramePipeSeats<C: Cards = Direct3D>(Vec<FramePipeRamFbSink<C>>, Mutex<Wishes>);

impl FramePipeSeats {
    /// Take `name`, the full name of a pipe, `\\.\pipe\...`.
    pub fn bind(name: &OsStr) -> io::Result<Self> {
        Self::with_cards(name, (0..VIEWERS).map(|_| Direct3D).collect())
    }
}

impl FramePipeSeats<Processor> {
    /// The same for a VMM that has no Direct3D, with its pictures in `memory`.
    pub fn bind_in_memory(name: &OsStr, memory: FrameMemory) -> io::Result<Self> {
        Self::with_cards(name, Processor::for_each_viewer(memory)?)
    }
}

impl<C: Cards> FramePipeSeats<C> {
    /// A seat for each of these.
    fn with_cards(name: &OsStr, cards: Vec<C>) -> io::Result<Self> {
        let ends = serve_unbuffered_pipe(name, cards.len())?;
        Ok(Self(
            ends.into_iter()
                .zip(cards)
                .map(|(end, cards)| FramePipeRamFbSink::on(vec![end], cards))
                .collect(),
            Mutex::default(),
        ))
    }
}

impl<C: Cards> RamFbFrameSink for FramePipeSeats<C> {
    /// Never asked for, as [`Self::publish_in_place`] always answers.
    fn publish_frame(&self, _width: u32, _height: u32, _stride: u32, _fourcc: u32, _pixels: &[u8]) {}

    fn publish_in_place(&self, mem: &GuestMemory, cfg: &RamFbConfig) -> Option<bool> {
        // Each has its turn, whatever became of the one before.
        let begun = self.0.iter().filter(|seat| seat.publish_in_place(mem, cfg) == Some(true)).count();
        Some(begun > 0)
    }

    fn poll_interests(&self) -> Vec<(RawObject, bool)> {
        self.0.iter().flat_map(RamFbFrameSink::poll_interests).collect()
    }

    fn has_viewers(&self) -> bool {
        self.0.iter().any(RamFbFrameSink::has_viewers)
    }

    /// One that hangs lacks it for good, and would keep a paused guest's picture being looked at.
    fn lacks_a_picture(&self) -> bool {
        self.0.iter().any(|seat| seat.has_viewers() && seat.lacks_a_picture())
    }

    fn wanted_size(&self) -> Option<(u32, u32)> {
        let each = self.0.iter().map(RamFbFrameSink::wanted_size).collect();
        self.1.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).now(each)
    }

    /// Also to those without a viewer, whose next one is told of it then.
    fn pointer(&self, pointer: Pointer) {
        self.0.iter().for_each(|seat| seat.pointer(pointer.clone()));
    }

    fn service(&self) {
        self.0.iter().for_each(RamFbFrameSink::service);
    }

    fn close(&self) {
        self.0.iter().for_each(RamFbFrameSink::close);
    }
}

#[cfg(test)]
mod tests;
