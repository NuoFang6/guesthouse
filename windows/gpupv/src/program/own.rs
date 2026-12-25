//! What stands in for things of the guest's program that private data names by a number.
//!
//! Such a number only means something in the program itself. So the driver gets one of ours, and the guest gets its
//! own back in the answer.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use crate::vendor::{Named, Names};

/// As many as a context is known to name.
const EVENTS: usize = 3;

/// The same for all of a program's contexts, and there to its end, as the driver may use them for as long.
#[derive(Default)]
pub(super) struct Own {
    events: OnceLock<[OwnedHandle; EVENTS]>,
}

impl Own {
    /// Puts ours into the data.
    pub fn put(&self, data: &mut [u8], named: &[Named]) -> io::Result<()> {
        for Named { at, what } in named {
            match what {
                Names::Program => data[*at..][..4].copy_from_slice(&std::process::id().to_le_bytes()),
                Names::Event(which) => {
                    let place = &mut data[*at..][..8];
                    // The program has none here, so the driver has nothing to signal.
                    if place.iter().any(|&byte| byte != 0) {
                        let event = self.events()?[*which].as_raw_handle();
                        place.copy_from_slice(&(event.expose_provenance() as u64).to_le_bytes());
                    }
                }
            }
        }
        Ok(())
    }

    fn events(&self) -> io::Result<&[OwnedHandle; EVENTS]> {
        if let Some(events) = self.events.get() {
            return Ok(events);
        }
        let made = [event()?, event()?, event()?];
        Ok(self.events.get_or_init(|| made))
    }

    /// Which of the events the driver has signaled since the last time. The guest isn't told of it.
    pub fn signaled(&self) -> Vec<usize> {
        let events = self.events.get().map_or(&[][..], |events| events);
        let is_set = |event: &OwnedHandle| {
            // SAFETY: the event is there as long as this is, and nothing is waited for.
            unsafe { WaitForSingleObject(event.as_raw_handle(), 0) == WAIT_OBJECT_0 }
        };
        (0..events.len()).filter(|&which| is_set(&events[which])).collect()
    }
}

/// Puts the guest's own numbers back into what the driver has made of ours, and says whether the driver had changed one.
pub(super) fn put_back(data: &mut [u8], ours: &[u8], guests: &[u8], named: &[Named]) -> bool {
    let mut is_changed = false;
    for Named { at, what } in named {
        let place = *at..*at + if matches!(what, Names::Program) { 4 } else { 8 };
        is_changed |= data[place.clone()] != ours[place.clone()];
        data[place.clone()].copy_from_slice(&guests[place]);
    }
    is_changed
}

/// Without a name, and only for this process. A look at it resets it.
fn event() -> io::Result<OwnedHandle> {
    // SAFETY: no attributes and no name.
    let event = unsafe { CreateEventW(null(), 0, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: it's new, and nobody else has it.
    Ok(unsafe { OwnedHandle::from_raw_handle(event) })
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Threading::SetEvent;

    use super::*;

    const NAMED: [Named; 3] = [
        Named { at: 4, what: Names::Program },
        Named { at: 8, what: Names::Event(0) },
        Named { at: 16, what: Names::Event(2) },
    ];

    #[test]
    fn ours_go_in_and_the_guests_come_back() {
        let own = Own::default();
        let guests: Vec<u8> = (1..=28).collect();
        let mut data = guests.clone();
        own.put(&mut data, &NAMED).unwrap();
        let number = |event: &OwnedHandle| (event.as_raw_handle().expose_provenance() as u64).to_le_bytes();
        let [first, _, last] = own.events().unwrap().each_ref().map(number);
        let id = std::process::id().to_le_bytes();
        assert_eq!(data, [&guests[..4], &id, &first, &last, &guests[24..]].concat());
        // What the driver writes elsewhere stays.
        data[0] = 99;
        let ours = data.clone();
        assert!(!put_back(&mut data, &ours, &guests, &NAMED));
        assert_eq!((data[0], &data[1..]), (99, &guests[1..]));
        assert!(put_back(&mut data, &ours, &guests, &NAMED), "the driver has changed them");
    }

    #[test]
    fn no_event_stays_none() {
        let own = Own::default();
        let mut data = vec![0; 28];
        own.put(&mut data, &NAMED[1..]).unwrap();
        assert_eq!(data, [0; 28]);
        assert!(own.events.get().is_none() && own.signaled().is_empty());
    }

    #[test]
    fn a_signal_is_seen_once() {
        let own = Own::default();
        assert_eq!(own.events().unwrap().len(), EVENTS);
        assert!(own.signaled().is_empty());
        // SAFETY: the event is there.
        assert_ne!(unsafe { SetEvent(own.events().unwrap()[1].as_raw_handle()) }, 0);
        assert_eq!(own.signaled(), [1]);
        assert!(own.signaled().is_empty());
    }
}
