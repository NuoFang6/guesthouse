// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A screen of the guest's own in the place of the firmware's framebuffer, for a guest that has a driver for one:
//! its picture is in other memory than the guest's RAM, has the size that the guest likes, and has a pointer
//! beside it. The sink gets it as it gets the framebuffer, and a viewer sees only that the size changes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{ActiveRamFb, RamFb, RamFbConfig, RamFbState, ValidatedRamFb, validate_config};
use crate::mem::GuestMemory;

/// A guest that tells of changes draws on for this long after one, so its picture is looked at as often as any.
/// That is long enough for a new size too, which a sink may put off.
const LIVELY: Duration = Duration::from_millis(500);
/// After that it is only looked at now and then, in case that something was drawn without a word.
const REST: Duration = Duration::from_secs(1);

/// The picture of the guest's pointer: blue, green, red and alpha, which nothing is multiplied by. The rows from
/// the top down, without gaps.
#[derive(Debug, PartialEq, Eq)]
pub struct PointerShape {
    pub width: u32,
    pub height: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    pub pixels: Vec<u8>,
}

/// The guest's pointer, where a guest leaves it to its screen to draw one.
#[derive(Clone, Debug)]
pub struct Pointer {
    pub shape: Option<Arc<PointerShape>>,
    /// Where the shape's upper left corner is.
    pub x: i32,
    pub y: i32,
    pub visible: bool,
}

impl Default for Pointer {
    fn default() -> Self {
        Self { shape: None, x: 0, y: 0, visible: true }
    }
}

pub(super) struct Screen {
    mem: Arc<GuestMemory>,
    /// `None` while it is off. The firmware's old picture isn't shown then either.
    fb: Option<ActiveRamFb>,
    /// When the guest last told of a change, if it is one that does.
    changed: Option<Instant>,
    /// The publisher looks only now and then.
    rests: bool,
}

/// The size that a viewer would like last, and who hears of it.
#[derive(Default)]
pub(super) struct WantedSize {
    last: Option<(u32, u32)>,
    hears: Option<Box<dyn Fn(u32, u32) + Send>>,
}

/// The sizes that several viewers at the same sink would like. The last one to say something new counts, as with one
/// viewer after the other, and it still does once that has gone.
#[cfg(any(windows, test))]
#[derive(Default)]
pub(super) struct Wishes {
    each: Vec<Option<(u32, u32)>>,
    last: Option<(u32, u32)>,
}

#[cfg(any(windows, test))]
impl Wishes {
    /// The size that counts, now that each would like `each`, which has them in the same order every time.
    pub(super) fn now(&mut self, each: Vec<Option<(u32, u32)>>) -> Option<(u32, u32)> {
        let is_new = |(at, wish): &(usize, &Option<(u32, u32)>)| self.each.get(*at) != Some(*wish);
        let new = each.iter().enumerate().filter(is_new).filter_map(|(_, wish)| *wish).next_back();
        self.last = new.or(self.last);
        self.each = each;
        self.last
    }
}

impl RamFbState {
    /// What there is to see, and the memory that it's in: `ram` for the framebuffer.
    pub(super) fn shown(&self, ram: &Arc<GuestMemory>) -> Option<(Arc<GuestMemory>, ActiveRamFb)> {
        match &self.screen {
            Some(screen) => screen.fb.map(|fb| (Arc::clone(&screen.mem), fb)),
            None => self.active.map(|fb| (Arc::clone(ram), fb)),
        }
    }

    pub(super) fn is_active(&self) -> bool {
        self.screen.as_ref().map_or(self.active, |screen| screen.fb).is_some()
    }

    /// Have the publisher look at once.
    fn look_now(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if let Some(pipe) = &self.wake_pipe {
            pipe.wake();
        }
    }
}

impl RamFb {
    pub(super) fn shown(&self) -> Option<(Arc<GuestMemory>, ActiveRamFb)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).shown(&self.mem)
    }

    /// Show the picture in `mem` that `cfg` describes, or nothing at all, in the place of the firmware's
    /// framebuffer. That one is still kept track of, for [`Self::show_firmware`]. No address in `mem` may be one
    /// of the guest's RAM too. After an error everything is as it was.
    pub fn show(&self, mem: &Arc<GuestMemory>, cfg: Option<&RamFbConfig>) -> Result<(), &'static str> {
        let fb = match cfg.map(|cfg| validate_config(cfg, mem)).transpose()? {
            Some(ValidatedRamFb::Active { addr, fourcc, width, height, stride, byte_len }) => {
                Some(ActiveRamFb { addr, fourcc, width, height, stride, byte_len })
            }
            Some(ValidatedRamFb::Disabled) | None => None,
        };
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.screen.as_ref().is_some_and(|screen| Arc::ptr_eq(&screen.mem, mem) && screen.fb == fb) {
            return Ok(());
        }
        // The picture is another one now, which counts as a change.
        let tells = st.screen.as_ref().is_some_and(|screen| screen.changed.is_some());
        let changed = tells.then(Instant::now);
        st.screen = Some(Screen { mem: Arc::clone(mem), fb, changed, rests: false });
        st.look_now();
        Ok(())
    }

    /// Show the firmware's framebuffer again, if there is one.
    pub fn show_firmware(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.screen.take().is_some() {
            st.look_now();
        }
    }

    /// The guest says that it has drawn. From a screen's first word of this on its picture is only looked at now
    /// and then when there is none.
    pub fn changed(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(screen) = &mut st.screen else { return };
        screen.changed = Some(Instant::now());
        if std::mem::take(&mut screen.rests) {
            st.look_now();
        }
    }

    /// The guest's pointer has another shape or place, or has gone. Never waits for the sink.
    pub fn set_pointer(&self, pointer: &Pointer) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pointer = Some(pointer.clone());
        let mut rested = false;
        if let Some(screen) = &mut st.screen {
            // The sink tells a viewer of it in turn with the pictures, so there have to be looks for a while.
            screen.changed = screen.changed.map(|_| Instant::now());
            rested = std::mem::take(&mut screen.rests);
        }
        if rested {
            st.look_now();
        } else if let Some(pipe) = &st.wake_pipe {
            pipe.wake();
        }
    }

    /// Tell `hears` of each size that a viewer would like the screen to have, on the publisher's thread.
    pub fn when_a_size_is_wanted(&self, hears: impl Fn(u32, u32) + Send + 'static) {
        self.wanted.lock().unwrap_or_else(|e| e.into_inner()).hears = Some(Box::new(hears));
    }

    pub(super) fn ask_for_size(&self) {
        let size = self.sink.wanted_size();
        let mut wanted = self.wanted.lock().unwrap_or_else(|e| e.into_inner());
        // The last one counts for as long as there is no other, also once its viewer has gone.
        if let Some((width, height)) = size
            && wanted.last != size
        {
            wanted.last = size;
            if let Some(hears) = &wanted.hears {
                hears(width, height);
            }
        }
    }

    pub(super) fn new_pointer(&self) -> Option<Pointer> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).pointer.take()
    }

    /// How long the publisher waits after a look, if nobody wakes it.
    pub(super) fn next_look(&self, period: Duration) -> Duration {
        // Asked before the state is locked, as a sink takes its time.
        if self.sink.lacks_a_picture() {
            return period;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(screen) = &mut st.screen else { return period };
        screen.rests = screen.changed.is_some_and(|at| at.elapsed() >= LIVELY);
        if screen.rests { REST } else { period }
    }
}

#[cfg(test)]
mod tests;
