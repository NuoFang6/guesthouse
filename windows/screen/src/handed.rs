//! The guest's sockets as the service hands them over on the viewer's standard input
//! (`guesthouse_hcs::hvsock::handoff`): the first record as the viewer starts, then one for each
//! socket that answers later, read on a thread of its own that wakes the window's thread with an
//! event, as [`crate::link`] does for the guest's packets.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use guesthouse_hcs::hvsock::HvStream;
use guesthouse_hcs::hvsock::handoff::Handoff;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

use crate::link::{Event, Link};

/// Records still to come.
pub struct Later {
    records: Receiver<Result<Handoff, String>>,
    arrived: Arc<Event>,
    over: Arc<AtomicBool>,
}

impl Later {
    /// Reads `input`'s further records on a thread of its own until it closes.
    pub fn read(mut input: impl Read + Send + 'static) -> Result<Self, String> {
        // SAFETY: a new auto-reset event, owned by `Event`.
        let event = unsafe { CreateEventW(None, false, false, None) }.map_err(|error| error.to_string())?;
        let arrived = Arc::new(Event(event));
        let (sender, records) = channel();
        let over = Arc::new(AtomicBool::new(false));
        let (wake, ended) = (Arc::clone(&arrived), Arc::clone(&over));
        std::thread::Builder::new()
            .name("hand-over reader".into())
            .spawn(move || {
                loop {
                    let record = match Handoff::read_record(&mut input) {
                        Ok(Some(record)) => Ok(record),
                        Ok(None) => break,
                        Err(error) => Err(error),
                    };
                    let broken = record.is_err();
                    if sender.send(record).is_err() {
                        break;
                    }
                    // SAFETY: the event lives while `wake` does.
                    let _ = unsafe { SetEvent(wake.0) };
                    if broken {
                        break;
                    }
                }
                ended.store(true, Ordering::SeqCst);
                // SAFETY: as above.
                let _ = unsafe { SetEvent(wake.0) };
            })
            .map_err(|error| error.to_string())?;
        Ok(Self { records, arrived, over })
    }

    /// Whether nothing more will come. What came before may still be there to [`Later::take`], for one who asks this
    /// first.
    pub fn is_over(&self) -> bool {
        self.over.load(Ordering::SeqCst)
    }

    /// Set when a record has come, which [`Later::take`] then has, and when nothing more will.
    pub fn arrived(&self) -> HANDLE {
        self.arrived.0
    }

    pub fn take(&self) -> Vec<Result<Handoff, String>> {
        self.records.try_iter().collect()
    }
}

/// A socket handed over, read as the guest's packets.
pub fn link(shared: &[u8]) -> Result<Link, String> {
    HvStream::from_shared(shared).map_err(|error| error.to_string()).and_then(Link::from_stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_hcs::hvsock::handoff::OwnVmm;
    use std::io::Write;
    use std::time::{Duration, Instant};

    #[test]
    fn a_later_vmm_is_there_to_take_and_the_end_is_known() {
        let (input, mut service) = std::io::pipe().unwrap();
        let later = Later::read(input).unwrap();
        assert!(!later.is_over() && later.take().is_empty());
        let vmm = OwnVmm::Named { process: 7, frames: "frames".into(), input: "input".into() };
        let next = Handoff { vm: 0, name: "win".into(), screen: None, helper: None, own_vmm: Some(vmm) };
        service.write_all(&next.record()).unwrap();
        drop(service);
        let started = Instant::now();
        while !later.is_over() {
            assert!(started.elapsed() < Duration::from_secs(60), "the end is never known");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(later.take(), [Ok(next)]);
    }
}
