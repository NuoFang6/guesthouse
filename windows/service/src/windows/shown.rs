//! Who shows a machine's screen, or is about to: known before its process starts, so that two that come at
//! the same time don't both think they are alone. Guesthouse's own VMM has as many places for viewers as there
//! are kinds of them here ([`VIEWERS`]), so each kind has one, and none takes another's.

use std::collections::HashMap;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use guesthouse_frames_core::memory::VIEWERS;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

#[cfg(test)]
mod tests;

/// How long one that makes way may take to be gone.
const PATIENCE: Duration = Duration::from_secs(5);

const _: () = assert!(By::Preview as usize + 1 == VIEWERS);

/// Where they share a screen, the later ones aren't started beside the earlier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum By {
    Window,
    Mcp,
    Preview,
}

struct One {
    number: u64,
    by: By,
    /// Nothing while it's starting.
    process: Option<Process>,
}

#[derive(Default)]
struct Machines {
    last: u64,
    shown: HashMap<String, Vec<One>>,
}

#[derive(Default)]
pub struct Shown(Mutex<Option<Machines>>);

impl Shown {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    /// Says that `by` is about to show the screen of `machine`, or who does already that it would be in the
    /// way of. `own_vmm` is for a machine on that, which has a place for one of each: a window that is open
    /// there is ended for a new one, which the same person asked for.
    pub fn begin(&self, machine: &str, by: By, own_vmm: bool) -> Result<Begun<'_>, By> {
        let mut machines = self.machines();
        let machines = machines.get_or_insert_default();
        let shown = machines.shown.entry(machine.to_owned()).or_default();
        shown.retain(|one| one.process.as_ref().is_none_or(|process| !process.ended_within(Duration::ZERO)));
        let is_in_the_way = |one: &&One| (one.by < by && !own_vmm) || (one.by == by && by != By::Window);
        if let Some(other) = shown.iter().find(is_in_the_way) {
            return Err(other.by);
        }
        if own_vmm {
            // One that is still starting is ended as it says that it has started.
            shown.retain(|one| {
                if one.by != by {
                    return true;
                }
                if let Some(process) = &one.process {
                    process.end();
                }
                false
            });
        }
        machines.last += 1;
        let number = machines.last;
        shown.push(One { number, by, process: None });
        Ok(Begun { all: self, machine: machine.to_owned(), number })
    }

    fn machines(&self) -> MutexGuard<'_, Option<Machines>> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One that is starting. It counts as gone when this is dropped before it has.
pub struct Begun<'a> {
    all: &'a Shown,
    machine: String,
    number: u64,
}

impl Begun<'_> {
    /// Its process, which hasn't run yet. It may not if another has come that it makes way for.
    pub fn started(&self, process: u32) -> Result<(), String> {
        let process = Process::open(process)?;
        let mut machines = self.all.machines();
        let mut shown = machines.iter_mut().flat_map(|all| all.shown.get_mut(&self.machine)).flatten();
        let one = shown.find(|one| one.number == self.number);
        one.ok_or("another shows the screen now")?.process = Some(process);
        Ok(())
    }
}

impl Drop for Begun<'_> {
    fn drop(&mut self) {
        let mut machines = self.all.machines();
        if let Some(shown) = machines.as_mut().and_then(|all| all.shown.get_mut(&self.machine)) {
            shown.retain(|one| one.number != self.number || one.process.is_some());
        }
    }
}

/// By its handle, as its ID can be another's once it has ended.
struct Process(OwnedHandle);

impl Process {
    fn open(id: u32) -> Result<Self, String> {
        // SAFETY: a plain call. The handle is owned at once if there is one.
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, 0, id) };
        if process.is_null() {
            return Err(format!("the viewer's process: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: just opened, and nothing else owns it.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(process) }))
    }

    fn ended_within(&self, patience: Duration) -> bool {
        // SAFETY: the process is open.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), patience.as_millis() as u32) == WAIT_OBJECT_0 }
    }

    /// Ends it, and waits until it has let the screen go.
    fn end(&self) {
        // SAFETY: as above. It fails if it has just ended by itself.
        unsafe { TerminateProcess(self.0.as_raw_handle(), 1) };
        self.ended_within(PATIENCE);
    }
}
