//! What Direct3D is told of a screen's surface that a program's own driver made.
//!
//! The copier can open a surface only by what Direct3D wrote about it as it was made (`crate::copier`). A screen's surface
//! often comes without that, as no Direct3D made it. So the copier has its own Direct3D make memory for such a picture,
//! in the same rows or as the card's driver wants it, and the surface is made here with what that wrote. Nothing of the
//! guest's goes into that data, and the guest isn't told of it.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use guesthouse_messages::allocation::{AllocationEntry, PRIMARY};

use super::Session;
use crate::copier::wire::{Model, NotMade, is_direct3ds};
use crate::picture::{InRows, Said, in_blocks, in_rows, next_number};

/// How long the guest waits for it, which is mostly for the copier's start. The first copy follows at once.
const PATIENCE: Duration = Duration::from_secs(5);
const AGAIN_AFTER: Duration = Duration::from_millis(50);
/// After so many in a row without it nobody asks for more, so that the guest doesn't wait again and again.
const MOST_IN_VAIN: u32 = 3;

/// How often it was asked for in vain, in a row.
#[derive(Default)]
pub(super) struct Models(AtomicU32);

/// What Direct3D wrote, and the rows that it's for, if it's for some.
pub(super) struct ForPicture {
    pub data: Vec<u8>,
    pub pitch: Option<u32>,
}

impl Session {
    /// For a new resource that isn't shared, by what the program asks for. `None` if it's to be made as asked.
    pub(super) fn model_for(
        &self,
        entries: &[AllocationEntry<'_>],
        runtime_data: &[u8],
    ) -> Option<ForPicture> {
        if self.limits.hold_work || !entries.iter().any(|entry| entry.flags & PRIMARY != 0) {
            return None;
        }
        // There will be copies of it, and the process for them takes its time to start.
        let copier = self.link.copier()?;
        copier.prepare();
        let [entry] = entries else { return None };
        let vendor = self.card.vendor;
        let (size @ (width, height), pitch) = match in_rows(vendor, entry.private) {
            Some(InRows { size, pitch }) => (size, Some(pitch)),
            None => (in_blocks(vendor, entry.private)?, None),
        };
        let what = pitch.map_or("a picture in blocks".into(), |pitch| format!("rows of {pitch} bytes"));
        let is_asked = runtime_data.is_empty() && self.models.0.load(Ordering::Relaxed) < MOST_IN_VAIN;
        if !is_asked || !(Model { number: 0, size, pitch }).is_right() {
            return None;
        }
        let begun = Instant::now();
        let why = loop {
            let (says, said) = mpsc::channel();
            let model = Model { number: next_number(), size, pitch };
            copier.model(
                model,
                Box::new(move |how| {
                    // Nobody listens any more if it took too long.
                    let _ = says.send(how);
                }),
            );
            let left = PATIENCE.saturating_sub(begun.elapsed());
            match said.recv_timeout(left) {
                Ok(Said::Model(data)) if is_direct3ds(&data) => {
                    self.models.0.store(0, Ordering::Relaxed);
                    self.say(format_args!(
                        "a screen's surface of {width}x{height} is made with what Direct3D writes about {what}, {} \
                         bytes after {} ms",
                        data.len(),
                        begun.elapsed().as_millis()
                    ));
                    return Some(ForPicture { data, pitch });
                }
                Ok(Said::Not(NotMade::NotYet, _)) if begun.elapsed() + AGAIN_AFTER < PATIENCE => {
                    thread::sleep(AGAIN_AFTER);
                }
                Ok(Said::Not(_, why)) => break why,
                Ok(_) => break "the copier says something else".into(),
                Err(_) => break "it took too long".into(),
            }
        };
        self.models.0.fetch_add(1, Ordering::Relaxed);
        self.say(format_args!(
            "a screen's surface of {width}x{height} is made without what Direct3D writes about {what}, so it \
             can't be copied: {why}"
        ));
        None
    }
}
