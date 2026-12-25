//! How long an allocation is, asked from Windows itself.
//!
//! Windows is asked for addresses of single pages, and says no to one that the allocation doesn't have.
//!
//! This is for a card whose private data doesn't say the size here, as NVIDIA's. It is right to the page with
//! the renderer that comes with Windows.

use std::os::windows::io::{AsHandle, AsRawHandle};
use std::time::Duration;

use guesthouse_messages::address::PAGE_SIZE;
use guesthouse_messages::{Command, Status};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use super::Session;
use super::addresses::PENDING;
use super::paging::done_at;
use crate::Vendor;
use crate::driver::{Driver, MapAddresses};
use crate::objects::{Device, lock};
use crate::waits::Event;

/// How long one answer may take. The card has next to nothing to do for it.
const LIMIT: Duration = Duration::from_secs(5);
/// How many sizes the log has of a program. All programs share its room.
pub(super) const MOST_SIZES: usize = 4;
/// No allocation has so many pages.
const FAR: u64 = 1 << 36;

/// Waits for a fence, and says whether it got there in time.
pub(super) fn reaches(driver: &Driver, device: u32, fence: (u32, u64), limit: Duration) -> bool {
    let Ok(event) = Event::new() else { return false };
    let wait = driver.wait_on_cpu(device, &[fence.0], &[fence.1], false, event.as_handle());
    let limit = limit.as_millis() as u32;
    // SAFETY: the event is open until the end of this.
    wait.is_ok() && unsafe { WaitForSingleObject(event.as_handle().as_raw_handle(), limit) } == WAIT_OBJECT_0
}

impl Session {
    /// An allocation's size in bytes. `None` if Windows' answers don't make one. AMD's data says it, so if that can't
    /// be read, something is wrong with it, and no card of AMD's is asked for pages that may not be there.
    pub(super) fn ask_size(&self, device: &Device, allocation: u32, guess: u64) -> Option<u64> {
        if self.card.vendor == Vendor::Amd {
            return None;
        }
        let (queue, fence) = self.own_queue(device).ok()?;
        let asking =
            Asking { driver: &self.driver, adapter: self.card.adapter, device: device.handle, queue, fence };
        let size = asking.size(allocation, guess);
        let mut sizes = lock(&self.sizes);
        if sizes.len() < MOST_SIZES && sizes.insert((size, guess)) {
            let size = size.map_or("no size".into(), |size| format!("{size:#x} bytes"));
            self.say(format_args!(
                "an allocation has {size}, asked page by page, and the processor sees {guess:#x} there"
            ));
        }
        size
    }
}

/// What it takes to ask Windows for sizes.
pub(crate) struct Asking<'a> {
    pub driver: &'a Driver,
    pub adapter: u32,
    pub device: u32,
    /// For paging, and the fence of that queue.
    pub queue: u32,
    pub fence: u32,
}

impl Asking<'_> {
    pub fn size(&self, allocation: u32, guess: u64) -> Option<u64> {
        let guess = (guess / PAGE_SIZE).max(1);
        find_end(guess, |page| self.has_page(allocation, page)).map(|pages| pages * PAGE_SIZE)
    }

    pub(crate) fn has_page(&self, allocation: u32, first_page: u64) -> Option<bool> {
        // For reading only, wherever there is room.
        let ask = MapAddresses {
            paging_queue: self.queue,
            base: 0,
            lowest: 0,
            limit: 0,
            allocation,
            first_page,
            pages: 1,
            protection: 0,
            driver_protection: 0,
        };
        match self.driver.map_addresses(&ask) {
            (Status::INVALID_PARAMETER, ..) => Some(false),
            // The page is there, and only the addresses aren't.
            (Status::NO_MEMORY, ..) => Some(true),
            (status @ (Status::SUCCESS | PENDING), at, value) => {
                let is_there = || reaches(self.driver, self.device, (self.fence, value), LIMIT);
                if done_at(Command::MapGpuAddresses, status, value).is_some() && !is_there() {
                    return None;
                }
                self.driver.free_addresses(self.adapter, at, PAGE_SIZE).ok()?;
                Some(true)
            }
            _ => None,
        }
    }
}

/// The first page that isn't there, if all before it are.
fn find_end(guess: u64, mut is_there: impl FnMut(u64) -> Option<bool>) -> Option<u64> {
    // Without the first page the answers mean something else.
    if !is_there(0)? {
        return None;
    }
    let (mut there, mut end) = (0, guess);
    if guess > 1 && is_there(guess - 1)? {
        there = guess - 1;
    } else if guess > 1 {
        end = guess - 1;
    }
    while end > there && is_there(end)? {
        there = end;
        end *= 2;
        if end > FAR {
            return None;
        }
    }
    while end - there > 1 {
        let middle = there + (end - there) / 2;
        if is_there(middle)? {
            there = middle;
        } else {
            end = middle;
        }
    }
    Some(end)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn the_end_is_found_from_any_guess() {
        for pages in [1, 2, 3, 15, 16, 17, 479, 480, 481, 1 << 20] {
            for guess in [1, 2, 3, 16, 480, 5000, 1 << 21, pages] {
                let asked = Cell::new(0);
                let found = find_end(guess, |page| {
                    asked.set(asked.get() + 1);
                    Some(page < pages)
                });
                assert_eq!(found, Some(pages), "from {guess}");
                assert!(guess != pages || asked.get() <= 3, "a good guess costs little");
            }
        }
    }

    #[test]
    fn answers_that_make_no_size_give_none() {
        assert_eq!(find_end(4, |_| Some(true)), None, "it has no end");
        assert_eq!(find_end(4, |_| Some(false)), None, "it has no beginning");
        assert_eq!(find_end(4, |page| (page != 3).then_some(page < 9)), None, "one isn't answered");
    }
}
