//! What became of a program's addresses on the card. If its work goes to one where nothing is, the log says what was
//! there, and not only that something failed.

use std::collections::VecDeque;
use std::fmt::{self, Write};
use std::time::Instant;

use guesthouse_messages::address::PAGE_SIZE;

use super::Session;
use crate::driver::PageFault;
use crate::objects::{Device, Objects};

/// So many of the last events are kept, whatever a program does.
const MOST: usize = 8192;

/// Something that happened to addresses, or to the memory that they lead to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Happened {
    /// They lead to this allocation from now on. Zero is none, and nobody says which it is where they were copied from
    /// others.
    Mapped {
        at: u64,
        bytes: u64,
        allocation: Option<u32>,
    },
    /// They lead nowhere from now on, and what did that.
    Unmapped {
        at: u64,
        bytes: u64,
        by: &'static str,
    },
    /// With what the guest said of it.
    Destroyed {
        allocation: u32,
        flags: u32,
    },
    /// Windows is done with it once this paging queue has got to the value, or was at once.
    Resident {
        allocation: u32,
        after: Option<(u32, u64)>,
    },
    Evicted {
        allocation: u32,
    },
    /// The guest wants to know that a device is through, and why.
    Flushed {
        reason: u32,
    },
}

impl Happened {
    fn is_at(&self, address: u64) -> bool {
        match *self {
            Self::Mapped { at, bytes, .. } | Self::Unmapped { at, bytes, .. } => {
                address >= at && address - at < bytes
            }
            _ => false,
        }
    }

    fn destroys(&self, one: u32) -> bool {
        matches!(*self, Self::Destroyed { allocation, .. } if allocation == one)
    }

    fn moves(&self, one: u32) -> bool {
        matches!(*self, Self::Resident { allocation, .. } | Self::Evicted { allocation } if allocation == one)
    }
}

#[derive(Default)]
pub struct Trail {
    events: VecDeque<(Instant, Happened)>,
    /// There were more than are kept.
    has_lost: bool,
}

impl Trail {
    pub fn add(&mut self, event: Happened) {
        if self.events.len() == MOST {
            self.events.pop_front();
            self.has_lost = true;
        }
        self.events.push_back((Instant::now(), event));
    }

    fn last(&self, before: usize, is_it: impl Fn(&Happened) -> bool) -> Option<(usize, u128, Happened)> {
        let mut events = self.events.iter().enumerate().take(before);
        let (index, (when, event)) = events.rfind(|(_, (_, event))| is_it(event))?;
        Some((index, when.elapsed().as_millis(), *event))
    }

    /// What became of the memory that was mapped by the event with this index.
    fn say_memory(
        &self,
        objects: &Objects,
        mapped: usize,
        allocation: Option<u32>,
        text: &mut String,
    ) -> fmt::Result {
        let allocation = match allocation {
            None => return write!(text, " as a copy of others"),
            Some(0) => return write!(text, ", with no memory"),
            Some(allocation) => allocation,
        };
        // Windows gives a number again, so it's only this one's until it's destroyed.
        let after = self.events.iter().enumerate().skip(mapped);
        let gone = after.into_iter().find(|(_, (_, event))| event.destroys(allocation));
        let end = gone.map_or(self.events.len(), |(index, _)| index);
        let begin = self.last(mapped, |event| event.destroys(allocation)).map_or(0, |(index, ..)| index);
        match gone {
            Some((_, (when, Happened::Destroyed { flags, .. }))) => {
                let ago = when.elapsed().as_millis();
                write!(text, ". Its memory was destroyed {ago} ms ago, with the guest's flags {flags:#x}")?;
            }
            _ if objects.allocations.contains_key(&allocation) => write!(text, ". Its memory is there")?,
            _ => write!(text, ". Its memory went with its device")?,
        }
        match self.last(end, |event| event.moves(allocation)).filter(|(index, ..)| *index >= begin) {
            Some((_, ago, Happened::Resident { after, .. })) => {
                let queue =
                    after.and_then(|(queue, value)| Some((objects.paging_queues.get(&queue)?, value)));
                let how = match (after, queue) {
                    (None, _) => "at once",
                    (_, Some((queue, value))) if queue.has_reached(value) => "later, which is done",
                    (_, Some(_)) => "later, which ISN'T DONE",
                    (_, None) => "later",
                };
                write!(text, ", made resident {ago} ms ago, {how}")
            }
            Some((_, ago, _)) => write!(text, ", EVICTED {ago} ms ago"),
            None if self.has_lost => write!(text, ", not made resident or evicted lately"),
            None => write!(text, ", NEVER made resident"),
        }
    }

    /// What is or was at an address, without the address itself.
    pub fn at(&self, objects: &Objects, address: u64) -> String {
        let mut text = String::new();
        // Writing to a string doesn't fail.
        let _ = self.say_place(objects, address, &mut text);
        text
    }

    fn say_place(&self, objects: &Objects, address: u64, text: &mut String) -> fmt::Result {
        let is_in = |(&at, &bytes): (&u64, &u64)| address >= at && address - at < bytes;
        if objects.nowhere.iter().any(|(at, (bytes, _))| is_in((at, bytes))) {
            return write!(text, "where the card reads zeros in place of a surface in the guest's own pages");
        }
        let Some((index, ago, event)) = self.last(self.events.len(), |event| event.is_at(address)) else {
            if let Some((into, bytes, has_memory)) = objects.runs.at(address) {
                let memory = if has_memory { "is there" } else { "is gone" };
                return write!(
                    text,
                    "{into:#x} into {bytes:#x} bytes mapped long ago, whose memory {memory}"
                );
            }
            write!(text, "nothing was {}mapped there", if self.has_lost { "lately " } else { "ever " })?;
            if objects.reserved.iter().any(|(at, (bytes, _))| is_in((at, bytes))) {
                write!(text, ", it's only set aside")?;
            }
            if let Some(past) = objects.runs.end_before(address) {
                write!(text, ". It's {past:#x} past the end of what is mapped before it")?;
            }
            return Ok(());
        };
        self.say_event(objects, address, (index, ago, event), text)
    }

    /// What was at an address before the last thing that was mapped there, if anything was. Work from back then may come
    /// late.
    fn before(&self, objects: &Objects, address: u64) -> Option<String> {
        let is_mapped = |event: &Happened| event.is_at(address) && matches!(event, Happened::Mapped { .. });
        let (last, ..) = self.last(self.events.len(), is_mapped)?;
        let found = self.last(last, |event| event.is_at(address))?;
        let mut text = String::new();
        // Writing to a string doesn't fail.
        let _ = self.say_event(objects, address, found, &mut text);
        Some(text)
    }

    fn say_event(
        &self,
        objects: &Objects,
        address: u64,
        (index, ago, event): (usize, u128, Happened),
        text: &mut String,
    ) -> fmt::Result {
        match event {
            Happened::Unmapped { by, .. } => {
                write!(text, "it was UNMAPPED {ago} ms ago by {by}")?;
                let Some((index, ago, Happened::Mapped { at, bytes, allocation })) = self
                    .last(index, |event| event.is_at(address) && matches!(event, Happened::Mapped { .. }))
                else {
                    return Ok(());
                };
                write!(text, ". Before, {:#x} into {bytes:#x} bytes mapped {ago} ms ago", address - at)?;
                self.say_memory(objects, index, allocation, text)
            }
            Happened::Mapped { at, bytes, allocation } => {
                write!(text, "{:#x} into {bytes:#x} bytes mapped {ago} ms ago", address - at)?;
                let is_last = self.last(self.events.len(), |event| event.is_at(address));
                if is_last.is_some_and(|(last, ..)| last == index) && objects.runs.is_awaited(address) {
                    write!(text, ", which isn't seen done")?;
                }
                self.say_memory(objects, index, allocation, text)
            }
            _ => Ok(()),
        }
    }
}

impl Session {
    /// What is known of the fault that stopped a device's work, in lines of the log's length.
    pub(super) fn fault_in_words(&self, objects: &Objects, device: &Device) -> Vec<String> {
        let mut lines = Vec::new();
        let bits = if self.is_32_bit { 32 } else { 64 };
        match self.driver.page_fault(device.handle) {
            Err(why) => lines.push(format!("the fault: Windows says {:#x} and no more", why.0)),
            Ok(fault) => {
                let PageFault { address, draw, stage, binding, error, .. } = fault;
                let what = if fault.is_write() { "a write" } else { "a read, or it isn't known" };
                let by = if fault.is_by_the_pc() {
                    "the PC's part for the card's memory accesses"
                } else {
                    "the card"
                };
                lines.push(format!(
                    "the fault: {what}, found by {by}, flags {:#x}, error {error:#x}, stage {stage}, binding \
                     {binding:#x}, draw {draw:#x}. The program has {bits} bits",
                    fault.flags
                ));
                lines.push(if address == 0 {
                    "where the fault was: Windows doesn't know the address".into()
                } else {
                    let low = if address >> 32 == 0 { "below 4 GiB" } else { "above 4 GiB" };
                    let in_page = address % PAGE_SIZE;
                    format!(
                        "where the fault was, {low}, {in_page:#x} into its page: {}",
                        objects.trail.at(objects, address)
                    )
                });
                if let Some(before) = objects.trail.before(objects, address) {
                    lines.push(format!("at the same place before that: {before}"));
                }
            }
        }
        lines.extend(self.paging_in_words(objects, device.handle));
        let [own, pcs] = [0, 1].map(|group| {
            let memory = self.driver.memory_use(self.card.adapter, group);
            memory.map_or("unknown".into(), |memory| format!("{:#x} of {:#x}", memory.used, memory.budget))
        });
        let trail = &objects.trail;
        let is_flush = |event: &Happened| matches!(event, Happened::Flushed { .. });
        let flushed = match trail.last(trail.events.len(), is_flush) {
            Some((_, ago, Happened::Flushed { reason })) => {
                format!("The guest last asked for a flush {ago} ms ago, reason {reason}")
            }
            _ => "The guest asked for no flush lately".into(),
        };
        lines.push(format!("its memory now: {own} bytes on the card, {pcs} of the PC's. {flushed}"));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_so_many_events_are_kept() {
        let (mut trail, objects) = (Trail::default(), Objects::default());
        trail.add(Happened::Mapped { at: 0x1000, bytes: 0x1000, allocation: Some(0) });
        assert!(trail.at(&objects, 0x1fff).starts_with("0xfff into 0x1000 bytes mapped "));
        assert_eq!(trail.at(&objects, 0x2000), "nothing was ever mapped there");
        (0..MOST).for_each(|_| trail.add(Happened::Flushed { reason: 4 }));
        assert_eq!(trail.events.len(), MOST);
        assert_eq!(trail.at(&objects, 0x1fff), "nothing was lately mapped there");
    }
}
