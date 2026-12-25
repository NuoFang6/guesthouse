//! What Windows itself counts: how often it has had to reset the card, whoever's work it was, and how much memory
//! each process has for the card. Asking opens nothing.

use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use guesthouse_messages::Status;
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use crate::driver::Driver;
use crate::{Luid, Which, process};

/// Windows' counts for one card, and what else a process has on others.
pub struct Counts {
    driver: Driver,
    card: Luid,
    /// The PC's other cards when this one was found.
    others: Vec<Luid>,
}

impl Counts {
    pub fn on(driver: Driver, card: Luid) -> Self {
        Self { driver, card, others: Vec::new() }
    }

    /// Looks for this card, which is open only meanwhile.
    pub fn of(which: Which) -> Result<Self, String> {
        let (driver, card) = process::open(which)?;
        driver.close_adapter(card.adapter);
        let all = driver.adapters().map_err(no)?;
        all.iter().for_each(|one| driver.close_adapter(one.handle));
        let others = all.into_iter().map(|one| one.luid).filter(|&luid| luid != card.luid).collect();
        Ok(Self { others, ..Self::on(driver, card.luid) })
    }

    /// How often it had to be reset.
    pub fn resets(&self) -> Result<u32, String> {
        self.driver.resets(self.card).map_err(no)
    }

    /// How many bytes a process has for the card, of its own memory and of the PC's. Only what is there now counts,
    /// and not what Windows has moved elsewhere to make room. One that has made no device on the card yet is an
    /// error. The handle has to allow such questions.
    ///
    /// What it has on other cards counts too.
    pub fn memory_of(&self, process: BorrowedHandle<'_>) -> Result<u64, String> {
        let on = |card| {
            let [own, shared] =
                [d3d::D3DKMT_MEMORY_SEGMENT_GROUP_LOCAL, d3d::D3DKMT_MEMORY_SEGMENT_GROUP_NON_LOCAL]
                    .map(|group| self.driver.memory_of(card, process, group));
            Ok::<_, Status>(own?.saturating_add(shared?))
        };
        let elsewhere = self.others.iter().map(|&card| on(card).unwrap_or(0)).fold(0, u64::saturating_add);
        match on(self.card) {
            Err(status) if elsewhere == 0 => Err(no(status)),
            here => Ok(here.unwrap_or(0).saturating_add(elsewhere)),
        }
    }
}

/// For how long an error stands before the card is looked for again. Each look at each program's process asks.
const STANDS: Duration = Duration::from_secs(1);

#[derive(Default)]
struct State {
    card: Option<Arc<Counts>>,
    failed: Option<(Instant, String)>,
}

/// What is counted of a card. Windows does that, but for tests that want something else.
pub trait Card: Send + Sync {
    /// How often it had to be reset.
    fn resets(&self) -> Result<u32, String>;
    /// How many bytes a process has for it. It's an error too if that has made no device there yet.
    fn memory_of(&self, process: BorrowedHandle<'_>) -> Result<u64, String>;
}

/// The counts for a card that is looked for when somebody first asks, and again after an error: Windows knows it by
/// another number once its driver was replaced.
pub struct WindowsCounts {
    which: Which,
    state: Mutex<State>,
}

impl WindowsCounts {
    /// Asks nothing yet.
    pub fn new(which: Which) -> Self {
        Self { which, state: Mutex::default() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn card(&self) -> Result<Arc<Counts>, String> {
        let mut state = self.state();
        if let Some(card) = &state.card {
            return Ok(Arc::clone(card));
        }
        if let Some((when, why)) = &state.failed
            && when.elapsed() < STANDS
        {
            return Err(why.clone());
        }
        let found = Counts::of(self.which).map(Arc::new);
        state.card = found.as_ref().ok().cloned();
        state.failed = found.as_ref().err().map(|why| (Instant::now(), why.clone()));
        found
    }
}

impl Card for WindowsCounts {
    fn resets(&self) -> Result<u32, String> {
        self.card()?.resets().inspect_err(|why| {
            *self.state() = State { card: None, failed: Some((Instant::now(), why.clone())) };
        })
    }

    fn memory_of(&self, process: BorrowedHandle<'_>) -> Result<u64, String> {
        self.card()?.memory_of(process)
    }
}

fn no(status: Status) -> String {
    format!("Windows says {:#x}", status.0)
}

impl Driver {
    fn resets(&self, card: Luid) -> Result<u32, Status> {
        let mut block = about(card, d3d::D3DKMT_QUERYSTATISTICS_ADAPTER);
        // SAFETY: a block without pointers. No process is named, as the question is about the card.
        unsafe { self.call(&mut block) }?;
        // SAFETY: the answer to this question, and a number however it's read.
        Ok(unsafe { block.QueryResult.AdapterInformation.TdrDetectedCount })
    }

    fn memory_of(&self, card: Luid, process: BorrowedHandle<'_>, group: i32) -> Result<u64, Status> {
        let mut block = about(card, d3d::D3DKMT_QUERYSTATISTICS_PROCESS_SEGMENT_GROUP);
        block.hProcess = process.as_raw_handle().cast();
        block.Anonymous.QueryProcessSegmentGroup = group;
        // SAFETY: a block without pointers, and the process' handle is open.
        unsafe { self.call(&mut block) }?;
        // SAFETY: the answer to this question, and a number however it's read.
        Ok(unsafe { block.QueryResult.ProcessSegmentGroupInformation.Usage })
    }
}

/// A question about a card. No process is named yet.
fn about(card: Luid, kind: i32) -> d3d::D3DKMT_QUERYSTATISTICS {
    let mut block = d3d::D3DKMT_QUERYSTATISTICS { Type: kind, ..Default::default() };
    block.AdapterLuid.LowPart = card.low;
    block.AdapterLuid.HighPart = card.high;
    block
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vendor;
    use crate::pipe::Kernel;
    use crate::program::Card;
    use crate::standin::Standin;

    const WHICH: Which = Which { kernel: Kernel::StandIn, vendor: Vendor::Amd, at: None };

    #[test]
    fn a_process_has_what_windows_says_in_both_kinds_of_memory() {
        let driver = Driver::new(Arc::new(Standin::new(Vendor::Amd)));
        let card = Card::find(&driver, Vendor::Amd, None).unwrap().luid;
        let counts = Counts::on(driver, card);
        // SAFETY: the name that this process has for itself, which is always good.
        let this =
            unsafe { BorrowedHandle::borrow_raw(windows_sys::Win32::System::Threading::GetCurrentProcess()) };
        assert_eq!(counts.memory_of(this), Ok(crate::standin::USED.iter().sum()));
        // SAFETY: the stand-in only looks whether there is one.
        let none = unsafe { BorrowedHandle::borrow_raw(std::ptr::null_mut()) };
        assert!(counts.memory_of(none).is_err());
    }

    #[test]
    fn what_a_process_has_on_other_cards_counts_too() {
        // SAFETY: the name that this process has for itself, which is always good.
        let this =
            unsafe { BorrowedHandle::borrow_raw(windows_sys::Win32::System::Threading::GetCurrentProcess()) };
        let on_one: u64 = crate::standin::USED.iter().sum();
        let counts = Counts::of(WHICH).unwrap();
        assert_eq!(counts.memory_of(this), Ok(3 * on_one), "the stand-in has three cards");
        // It has made no device on ours.
        let counts = Counts { card: Luid { low: 99, high: 9 }, ..counts };
        assert_eq!(counts.memory_of(this), Ok(2 * on_one));
        let counts = Counts { others: vec![Luid { low: 98, high: 9 }], ..counts };
        assert!(counts.memory_of(this).is_err());
    }

    #[test]
    fn each_reset_of_the_card_counts() {
        let standin = Arc::new(Standin::new(Vendor::Amd));
        let driver = Driver::new(Arc::clone(&standin) as _);
        let card = Card::find(&driver, Vendor::Amd, None).unwrap().luid;
        let counts = Counts::on(driver, card);
        assert_eq!(counts.resets(), Ok(0));
        standin.reset_card();
        standin.reset_card();
        assert_eq!(counts.resets(), Ok(2));
        let nowhere = Counts { card: Luid { low: 99, high: 9 }, ..counts };
        assert!(nowhere.resets().is_err());
    }
}
