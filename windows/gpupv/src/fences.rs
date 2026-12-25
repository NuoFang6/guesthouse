//! Fences that start a page.
//!
//! The guest is shown the page that a fence is on and reads its first bytes, wherever on it the fence is. So
//! it has to be at the start. Windows gives a fence a page of its own if it's made to be shared, which works
//! for those the guest asks for. A paging queue's and a hardware queue's are made by Windows.

use std::sync::Arc;

use guesthouse_messages::Status;
use guesthouse_messages::sync::KIND_MONITORED_FENCE;

use crate::goods::{Goods, Purse, Taken};
use crate::objects::Device;

pub const PAGE: usize = 4096;
/// How far apart Windows puts a process's plain fences, and how many of them fill a page.
const STEP: usize = 64;
const PLACES: usize = PAGE / STEP;
/// How many pages are filled at most before giving up on this try.
const MOST_PAGES: usize = 32;
const TRIES: u32 = 3;

/// Fences of ours that fill up pages. They stay for as long as what was made after them, or what comes next would
/// get a place in the middle of a page, and no longer, as a program may make and destroy many queues.
pub struct Fillers {
    device: Arc<Device>,
    handles: Vec<(u32, Taken)>,
}

impl Drop for Fillers {
    fn drop(&mut self) {
        self.handles.drain(..).for_each(|filler| destroy(&self.device, filler));
    }
}

fn destroy(device: &Device, (filler, taken): (u32, Taken)) {
    if let Err(why) = device.driver.destroy_sync_object(filler) {
        device.keep("a fence", why, taken);
    }
}

/// Makes something whose fence starts a page, and says where. `make` says what it made and where the fence is, and
/// `undo` takes back one that is elsewhere. The fences that had to be made on the way go back after it.
///
/// Windows gives a fence the first free place. So a whole page is filled first, which leaves no gap in an older
/// one, and the next fence starts another. A hardware queue also wants `gap` places in a row for itself before its
/// fence, and gets them back at the start of the page just filled. The first try should fit. If a driver puts its
/// fences some other way the guest hears that it failed.
pub fn at_page_start<T>(
    device: &Arc<Device>,
    purse: &Arc<Purse>,
    gap: usize,
    mut make: impl FnMut() -> Result<(T, usize), Status>,
    undo: impl Fn(T),
) -> Result<(T, usize, Fillers), Status> {
    let mut fillers = Fillers { device: Arc::clone(device), handles: Vec::new() };
    for _ in 0..TRIES {
        fillers.fill_a_page(purse, gap)?;
        let (made, address) = make()?;
        if address != 0 && address.is_multiple_of(PAGE) {
            return Ok((made, address, fillers));
        }
        undo(made);
        log(format_args!("a fence came at {:#x} of its page", address % PAGE));
    }
    Err(Status::UNSUCCESSFUL)
}

fn log(what: std::fmt::Arguments<'_>) {
    eprintln!("guesthouse-gpu-program: {what}");
}

impl Fillers {
    fn fill_a_page(&mut self, purse: &Arc<Purse>, gap: usize) -> Result<(), Status> {
        let Device { driver, handle: device, .. } = &*self.device;
        // The last fillers that came one after the other.
        let mut row: Vec<(u32, usize)> = Vec::new();
        for _ in 0..MOST_PAGES * PLACES {
            let taken = purse.take(Goods::Fences, 1).ok_or(Status::NO_MEMORY)?;
            let made = driver.create_sync_object(*device, KIND_MONITORED_FENCE, 0, 0)?;
            self.handles.push((made.handle, taken));
            let address = made.fence.ok_or(Status::UNSUCCESSFUL)?.address;
            if row.last().is_some_and(|&(_, last)| address != last + STEP) {
                row.clear();
            }
            row.push((made.handle, address));
            if (address + STEP).is_multiple_of(PAGE) && row.len() >= PLACES {
                break;
            }
        }
        if let Some(first) = row.len().checked_sub(PLACES) {
            for &(handle, _) in &row[first..first + gap] {
                if let Some(at) = self.handles.iter().position(|&(filler, _)| filler == handle) {
                    destroy(&self.device, self.handles.remove(at));
                }
            }
        }
        Ok(())
    }
}
