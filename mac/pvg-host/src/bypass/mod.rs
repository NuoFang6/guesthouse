// SPDX-License-Identifier: GPL-2.0-or-later
//! Kosmodrom, the guest's way to the Mac's GPU: the guest's drivers write their records into
//! memory this process reads in place (Mesa's `src/kosmickrisp/bridge/remote/PROTOCOL.md`; the
//! bytes are its `kosm_protocol.h`). The guest shows its frames through Kosmodrom too, which reach
//! the frame export (`crate::export`), and makes it all of its display: every frame, the cursor,
//! and the mode list ([`Taken`], [`Bypass::modes`]).
//!
//! This process loads `libkosm_host.dylib` (built from Mesa's `bridge/remote/host/` by
//! `mac/build-kosm-host.sh`) from beside this program, as in an app's `Contents/Helpers/`, and
//! checks it speaks this process's interface (`dylib::check`) before READY. The guest's kernel
//! driver takes it when the dylib's answer in the device page has its own protocol major version
//! (`kosm_protocol.h`).
//!
//! `GUESTHOUSE_KOSM_HOST=/path/libkosm_host.dylib` names another dylib for a try, and set but empty
//! turns Kosmodrom off. `GUESTHOUSE_KOSM=stub` takes the stub consumer (`stub`), which plays the
//! helper's side of the rings without Metal, for the transport's own tests.
//!
//! The consumer gets three things from here: the device page and the kernel block as guest memory
//! ([`memory::Window`]), the doorbell's file, and a way to raise vector 2 ([`Raise`]).
//!
//! - `transport`: Kosmodrom's messages on QEMU's socket (READY's bit, DOORBELL, SETUP, CLOCK).
//! - `memory`: guest physical addresses as places here.
//! - `stub`: the stub consumer.
//! - `dylib`: the helper's real side, `libkosm_host`.

mod dylib;
pub mod memory;
mod stub;
pub mod transport;

use crate::display::Mode;
use crate::export::Shown;
use crate::guest_memory::GuestMemory;
use crate::wire::MESSAGE_BYTES;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

/// Raises Kosmodrom's MSI vector in the guest (through QEMU's socket).
pub type Raise = Arc<dyn Fn() + Send + Sync>;

/// Whether the guest has made Kosmodrom all of its display (protocol 1.8, `K_DISPLAY`): its mode
/// list is then the kernel block's and the device's display is handed none. The guest's kernel
/// says so on the dylib's ring thread; the device's thread, which hands out mode lists, hears of a
/// change through a socket it polls.
pub struct Taken {
    taken: AtomicBool,
    /// Written when `taken` changed, and read by the device's thread. None if the pair could not
    /// be made: the display is then not offered whole, as nobody would hear of it.
    words: Option<(UnixStream, UnixStream)>,
}

impl Taken {
    fn new() -> Self {
        let words = UnixStream::pair().ok().filter(|(changed, heard)| {
            changed.set_nonblocking(true).is_ok() && heard.set_nonblocking(true).is_ok()
        });
        Self { taken: AtomicBool::new(false), words }
    }

    /// Whether the device's thread can hear of a change.
    pub fn heard(&self) -> bool {
        self.words.is_some()
    }

    /// The guest's word, or `false` for a guest that set up anew or was reset.
    pub fn set(&self, taken: bool) {
        if self.taken.swap(taken, Ordering::AcqRel) != taken
            && let Some((changed, _)) = &self.words
        {
            // A full socket has a word waiting already.
            let _ = (&*changed).write(&[1]);
        }
    }

    pub fn get(&self) -> bool {
        self.taken.load(Ordering::Acquire)
    }
}

/// What takes the guest's side of Kosmodrom in this process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taker {
    /// `libkosm_host` at this path, loaded and of this helper's interface.
    Dylib(OsString),
    /// The stub consumer (`GUESTHOUSE_KOSM=stub`).
    Stub,
}

/// Whether this process offers Kosmodrom, and with what: the stub if the environment asks for it,
/// else a `libkosm_host` that loads and speaks this helper's interface. Asked once, before READY.
pub fn offered() -> Option<Taker> {
    if guesthouse_helper_mac::environment::text("GUESTHOUSE_KOSM").is_some_and(|value| value == "stub") {
        return Some(Taker::Stub);
    }
    let path = dylib::wanted()?;
    match dylib::check(&path) {
        Ok(()) => Some(Taker::Dylib(path)),
        Err(why) => {
            eprintln!("pvg-host: kosm: not offered: {why}");
            None
        }
    }
}

/// The consumer that runs: dropped, it stops.
enum Consumer {
    Stub(#[allow(dead_code)] stub::Running),
    Dylib(dylib::Running),
}

/// Kosmodrom's state in this process: what QEMU handed over, and the consumer while one runs.
pub struct Bypass {
    taker: Taker,
    memory: GuestMemory,
    raise: Raise,
    doorbell: Option<OwnedFd>,
    counter_offset: u64,
    running: Option<Consumer>,
    /// The frame export's thread, if the process publishes frames: it is what shows a surface for
    /// Kosmodrom's display (protocol 1.7), so without it the display is not offered.
    export: Option<Sender<Shown>>,
    /// +1 at each start of a consumer, for the device page's helper_epoch (the dylib's).
    epoch: u32,
    /// Whether the guest took the whole display.
    taken: Arc<Taken>,
}

/// The control socket's GPU reading is scoped to the guest's active Kosmodrom instance.
pub fn gpu_busy_reply(kosm: Option<&Bypass>) -> String {
    if let Some(Consumer::Dylib(running)) = kosm.and_then(|kosm| kosm.running.as_ref())
        && let Some(percent) = running.gpu_busy_percent()
    {
        return format!("gpu_busy_percent {percent:.2}");
    }
    "unavailable".to_owned()
}

impl Bypass {
    pub fn new(taker: Taker, memory: GuestMemory, raise: Raise, export: Option<Sender<Shown>>) -> Self {
        let taken = Arc::new(Taken::new());
        Self {
            taken,
            taker,
            memory,
            raise,
            doorbell: None,
            counter_offset: 0,
            running: None,
            export,
            epoch: 0,
        }
    }

    /// The doorbell's read end, from QEMU's DOORBELL.
    pub fn doorbell(&mut self, file: OwnedFd) {
        self.doorbell = Some(file);
    }

    /// A message the device's loop doesn't know: `true` if it was Kosmodrom's. None is answered.
    pub fn message(&mut self, message: &[u8; MESSAGE_BYTES]) -> bool {
        if let Some(offset) = transport::clock(message) {
            self.counter_offset = offset;
            if let Some(Consumer::Stub(running)) = &self.running {
                running.clock(offset);
            }
            return true;
        }
        let Some(setup) = transport::setup(message) else { return false };
        // A second SETUP is a guest that started again: what ran goes first, and it has taken
        // nothing.
        self.running = None;
        self.taken.set(false);
        let doorbell = self.doorbell.as_ref().and_then(|file| file.try_clone().ok());
        let raise = Arc::clone(&self.raise);
        self.epoch = self.epoch.wrapping_add(1).max(1);
        let started = match &self.taker {
            Taker::Dylib(path) => dylib::start(
                path,
                &self.memory,
                setup,
                doorbell,
                raise,
                self.counter_offset,
                self.epoch,
                self.export.clone(),
                Arc::clone(&self.taken),
            )
            .map(Consumer::Dylib),
            Taker::Stub => {
                stub::start(&self.memory, setup, doorbell, raise, self.counter_offset).map(Consumer::Stub)
            }
        };
        match started {
            Ok(running) => {
                let kind = if matches!(running, Consumer::Dylib(_)) { "libkosm_host" } else { "stub" };
                eprintln!(
                    "pvg-host: kosm {kind}: kernel block at {:#x} ({:#x} bytes), device page at {:#x}",
                    setup.kernel_block, setup.kernel_block_bytes, setup.device_page
                );
                self.running = Some(running);
            }
            Err(why) => eprintln!("pvg-host: kosm: no consumer: {why}"),
        }
        true
    }

    /// A SETUP the process before this one was sent (`keep`), which this one takes the place of:
    /// the guest's kernel block is in the state that process left it in, so nothing is read of
    /// it. The guest's kernel is told that its helper has gone, as QEMU tells it when the
    /// connection closes: helper_state GONE in the device page and Kosmodrom's vector. A kernel
    /// driver that can sets its pages up anew and writes SETUP again, which starts the consumer
    /// with the epoch after the one found here; one that cannot stays without Kosmodrom, as it
    /// would have. `false` for another message.
    pub fn left(&mut self, message: &[u8; MESSAGE_BYTES]) -> bool {
        // kosm_device_page: helper_epoch and helper_state, its third and fourth words.
        const EPOCH: usize = 8;
        const STATE: usize = 12;
        const HELPER_GONE: u32 = 2;
        let Some(setup) = transport::setup(message) else { return false };
        let Some(page) = memory::Window::new(&self.memory, setup.device_page, 16) else {
            eprintln!("pvg-host: kosm: the device page the guest named is not its memory: nothing is told");
            return true;
        };
        if let (Some(epoch), Some(state)) = (page.word(EPOCH), page.word(STATE)) {
            self.epoch = epoch.load(Ordering::Acquire);
            state.store(HELPER_GONE, Ordering::Release);
        }
        eprintln!(
            "pvg-host: kosm: the helper of epoch {} has gone: the guest's kernel is told, and sets up anew if it can",
            self.epoch
        );
        (self.raise)();
        true
    }

    /// The guest was reset: its pages are no longer Kosmodrom's.
    pub fn reset(&mut self) {
        self.running = None;
        self.taken.set(false);
    }

    /// The descriptor that is readable when the guest took the whole display or gave it back, for
    /// the device's thread to poll; -1 if there is none.
    pub fn display_fd(&self) -> RawFd {
        self.taken.words.as_ref().map_or(-1, |(_, heard)| heard.as_raw_fd())
    }

    /// Takes the words that waited on [`Bypass::display_fd`] and says whether the guest has the
    /// whole display on Kosmodrom now.
    pub fn display_taken(&self) -> bool {
        if let Some((_, heard)) = &self.taken.words {
            let mut words = [0u8; 64];
            while matches!((&*heard).read(&mut words), Ok(count) if count > 0) {}
        }
        self.taken.get()
    }

    /// Hands a guest that took the whole display its mode list, through the kernel block. `false`
    /// if the guest has not, or nothing runs that could: the list is then the device's to hand.
    pub fn modes(&self, list: &[Mode]) -> bool {
        match &self.running {
            Some(Consumer::Dylib(running)) if self.taken.get() => running.modes(list),
            _ => false,
        }
    }
}
