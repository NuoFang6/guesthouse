// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The graphics card that copies the pictures of one viewer, and which one that is.

use std::io;
use std::mem::ManuallyDrop;
use std::thread;
use std::time::{Duration, Instant};

use super::super::RamFbConfig;
use super::super::cards::{Card, Cards, Progress};
use super::super::view::View;
use super::{Complaints, RING_SLOTS, Shape};
use crate::mem::{GuestMemory, Kept};
use crate::os::RawObject;

/// A copy takes a millisecond. A card that needs this long has hung, and Windows is about to restart it.
const PATIENCE: Duration = Duration::from_secs(2);
/// How long to leave the cards alone after one was lost. Windows stops the whole PC when it had to restart
/// them five times in a minute, so if it was our copy that did it, that is not tried in a row.
const AFTER_A_LOSS: Duration = Duration::from_secs(1);
const AFTER_ANOTHER: Duration = Duration::from_secs(30);
/// Losses that are further apart than this have nothing to do with each other.
const IN_A_ROW: Duration = Duration::from_secs(600);
/// How long until all of the cards are tried again when none could do it.
const AFTER_REFUSALS: Duration = Duration::from_secs(5);

struct Ring<T> {
    generation: u32,
    shape: Shape,
    textures: Vec<T>,
}

/// What the next copy needs.
pub(super) struct Wanted<'a> {
    pub(super) mem: &'a GuestMemory,
    pub(super) cfg: RamFbConfig,
    pub(super) shape: Shape,
    /// The number of a new ring, unless the one that is there will do.
    pub(super) new_ring: Option<u32>,
}

/// A copy that was begun.
#[derive(Clone, Copy)]
pub(super) struct Begun {
    pub(super) slot: usize,
    pub(super) new_ring: Option<u32>,
    pub(super) cfg: RamFbConfig,
    pub(super) shape: Shape,
    pub(super) hash: u64,
    /// Whether the viewer has this picture already, as far as its hash says.
    pub(super) again: bool,
}

struct Parts<C: Card> {
    // Before the view that it was made from.
    picture: Option<C::Picture>,
    view: Option<View>,
    /// Keeps the RAM that the view shows from being given back to the PC.
    kept: Option<Kept>,
    ring: Option<Ring<C::Texture>>,
    card: C,
}

/// A card, with what it has of the guest's picture and of the viewer's textures.
pub(super) struct Painter<C: Card> {
    name: String,
    parts: ManuallyDrop<Parts<C>>,
    copying: Option<(Begun, Instant)>,
}

impl<C: Card> Painter<C> {
    fn new(name: String, card: C) -> Self {
        let parts = ManuallyDrop::new(Parts { picture: None, view: None, kept: None, ring: None, card });
        Self { name, parts, copying: None }
    }

    fn is_busy(&mut self) -> bool {
        self.copying.is_some() && self.parts.card.progress() == Progress::UnderWay
    }

    fn prepare(&mut self, wanted: &Wanted) -> io::Result<()> {
        assert!(self.copying.is_none(), "the card may be reading what this replaces");
        let Wanted { mem, cfg, shape, new_ring } = wanted;
        let parts = &mut *self.parts;
        if parts.view.as_ref().is_none_or(|view| view.cfg() != cfg) {
            parts.picture = None;
            parts.view = None;
            parts.kept = None;
            let size = cfg.stride as usize * cfg.height as usize;
            let kept = mem.keep(cfg.addr, size);
            let offset = mem.checked_offset(cfg.addr, size).filter(|_| kept.is_some());
            let offset = offset.ok_or_else(|| io::Error::other("it isn't in guest RAM"))?;
            // SAFETY: guest RAM's own section, a whole number of MiB long, and the picture was just found to be
            // in it.
            let view = unsafe { View::new(mem.as_raw_object(), offset, cfg) }?;
            // SAFETY: the two stay together, and the view goes last.
            parts.picture = Some(unsafe { parts.card.picture(&view) }?);
            parts.view = Some(view);
            parts.kept = kept;
        }
        if let Some(generation) = *new_ring {
            parts.ring = None;
            let (width, height, fourcc) = *shape;
            let textures = (0..RING_SLOTS).map(|_| parts.card.texture(width, height, fourcc));
            let textures = textures.collect::<io::Result<_>>()?;
            parts.ring = Some(Ring { generation, shape: *shape, textures });
        }
        Ok(())
    }

    fn begin(&mut self, begun: Begun) -> io::Result<()> {
        assert!(self.copying.is_none(), "one after the other");
        let Parts { picture: Some(picture), view: Some(view), ring: Some(ring), card, .. } = &mut *self.parts
        else {
            return Err(io::Error::other("there is nothing to copy"));
        };
        // SAFETY: there is no other copy. While this one is under way `prepare` replaces nothing, and `drop` lets
        // nothing go.
        unsafe { card.copy(view, picture, &ring.textures[begun.slot]) }?;
        self.copying = Some((begun, Instant::now()));
        Ok(())
    }
}

impl<C: Card> Drop for Painter<C> {
    fn drop(&mut self) {
        // What a card may still be reading is better lost than somebody else's by then. The studio puts it aside
        // before it comes to that.
        if !self.is_busy() {
            // SAFETY: nobody uses them after this.
            unsafe { ManuallyDrop::drop(&mut self.parts) };
        }
    }
}

/// What became of the copy under way, or of the card.
pub(super) enum End {
    /// All of it is there.
    Over(Begun),
    Lost,
}

/// The card in use, if a viewer needs one, and those that somebody else's copy is still under way on.
pub(super) struct Studio<C: Cards> {
    cards: C,
    painter: Option<Painter<C::Card>>,
    aside: Vec<(Painter<C::Card>, Instant)>,
    last_loss: Option<Instant>,
    /// No card is tried before this.
    not_before: Option<Instant>,
}

impl<C: Cards> Studio<C> {
    pub(super) fn new(cards: C) -> Self {
        Self { cards, painter: None, aside: Vec::new(), last_loss: None, not_before: None }
    }

    /// Whether a copy has yet to be seen to the end by [`Self::progress`].
    pub(super) fn is_copying(&self) -> bool {
        self.painter.as_ref().is_some_and(|painter| painter.copying.is_some())
    }

    /// The number of the ring that is there for pictures of this shape.
    pub(super) fn ring_for(&self, shape: Shape) -> Option<u32> {
        let ring = self.painter.as_ref()?.parts.ring.as_ref()?;
        (ring.shape == shape).then_some(ring.generation)
    }

    /// Whether the card sees the picture that this describes.
    pub(super) fn sees(&self, cfg: &RamFbConfig) -> bool {
        self.painter
            .as_ref()
            .and_then(|painter| painter.parts.view.as_ref())
            .is_some_and(|it| it.cfg() == cfg)
    }

    /// Have everything there for a copy, on the card in use or else on the first that can do it. A viewer that
    /// has textures on one card can't open those of another, and then `only` that will do. What the picture
    /// hashes to now, or `None` if there is no card for it, at least not yet.
    pub(super) fn prepare(
        &mut self,
        wanted: &Wanted,
        only: Option<&str>,
        complaints: &mut Complaints,
    ) -> Option<u64> {
        let mut refused = Vec::new();
        if let Some(painter) = &mut self.painter {
            let Err(e) = painter.prepare(wanted) else { return self.hash() };
            if painter.parts.card.progress() == Progress::Lost {
                self.lose(complaints);
                return None;
            }
            refused.push(painter.name.clone());
            complaints.say(format!("{} can't show the guest's picture: {e}", painter.name));
            self.painter = None;
        }
        // The last viewer's copy is as good as over, or the card has hung.
        if self.aside.iter().any(|(_, since)| since.elapsed() < PATIENCE)
            || self.not_before.is_some_and(|at| Instant::now() < at)
        {
            return None;
        }
        let cards = self.cards.list().unwrap_or_else(|e| {
            complaints.say(format!("Windows names no graphics card: {e}"));
            Vec::new()
        });
        for (name, adapter) in cards {
            // By name, as the viewer goes by that too: it doesn't look on a second one of the same name.
            if only.is_some_and(|only| only != name)
                || refused.contains(&name)
                || self.aside.iter().any(|(painter, _)| painter.name == name)
            {
                continue;
            }
            let ready = self.cards.open(&adapter).and_then(|card| {
                let mut painter = Painter::new(name.clone(), card);
                painter.prepare(wanted).map(|()| painter)
            });
            match ready {
                Ok(painter) => {
                    self.painter = Some(painter);
                    return self.hash();
                }
                Err(e) => {
                    complaints.say(format!("{name} can't show the guest's picture: {e}"));
                    refused.push(name);
                }
            }
        }
        self.not_before = Some(Instant::now() + AFTER_REFUSALS);
        None
    }

    fn hash(&self) -> Option<u64> {
        Some(self.painter.as_ref()?.parts.view.as_ref()?.hash())
    }

    /// Begin the copy that all was prepared for.
    pub(super) fn begin(&mut self, begun: Begun, complaints: &mut Complaints) -> bool {
        let Some(painter) = &mut self.painter else { return false };
        let Err(e) = painter.begin(begun) else { return true };
        if painter.parts.card.progress() == Progress::Lost {
            self.lose(complaints);
        } else {
            complaints.say(format!("{} can't copy the guest's picture: {e}", painter.name));
            self.painter = None;
            self.not_before = Some(Instant::now() + AFTER_REFUSALS);
        }
        false
    }

    /// The end of the copy under way, once, if that has come. A card may also be lost without one, and with it
    /// all that the viewer has.
    pub(super) fn progress(&mut self, complaints: &mut Complaints) -> Option<End> {
        // It frees what the card is done with, or lost.
        self.aside.retain_mut(|(painter, _)| painter.is_busy());
        let painter = self.painter.as_mut()?;
        match painter.parts.card.progress() {
            Progress::Over => painter.copying.take().map(|(begun, _)| End::Over(begun)),
            Progress::UnderWay => {
                if painter.copying.is_some_and(|(_, since)| since.elapsed() > PATIENCE) {
                    complaints.say(format!("{} doesn't answer", painter.name));
                }
                None
            }
            Progress::Lost => {
                self.lose(complaints);
                Some(End::Lost)
            }
        }
    }

    /// Windows lets nobody in this process have the card again until all that was made with it is gone.
    fn lose(&mut self, complaints: &mut Complaints) {
        let Some(painter) = self.painter.take() else { return };
        complaints.say(format!("{} was reset or taken away", painter.name));
        drop(painter);
        let now = Instant::now();
        let another = self.last_loss.replace(now).is_some_and(|last| now - last < IN_A_ROW);
        self.not_before = Some(now + if another { AFTER_ANOTHER } else { AFTER_A_LOSS });
    }

    /// The name of the card in use, and the ring's textures to give to a viewer.
    pub(super) fn ring(&self) -> Option<(&str, Vec<RawObject>)> {
        let painter = self.painter.as_ref()?;
        let textures = &painter.parts.ring.as_ref()?.textures;
        Some((&painter.name, textures.iter().map(C::Card::handle).collect()))
    }

    /// The viewer that all of this was for has gone.
    pub(super) fn clear(&mut self) {
        self.cards.start_over();
        if let Some(mut painter) = self.painter.take()
            && painter.is_busy()
        {
            self.aside.push((painter, Instant::now()));
        }
    }

    /// Give the cards a moment to come to the end of what was put aside.
    pub(super) fn wait(&mut self) {
        let until = Instant::now() + PATIENCE;
        while !self.aside.is_empty() && Instant::now() < until {
            self.aside.retain_mut(|(painter, _)| painter.is_busy());
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Signaled when [`Self::progress`] has something to say.
    pub(super) fn events(&self) -> impl Iterator<Item = RawObject> {
        let copying = self.painter.iter().filter(|painter| painter.copying.is_some());
        copying.chain(self.aside.iter().map(|(painter, _)| painter)).map(|painter| painter.parts.card.event())
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.painter.is_none() && self.aside.is_empty()
    }
}
