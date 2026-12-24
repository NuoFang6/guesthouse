// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! All processors of a VM together, a thread for each: starting, pausing, resetting and ending them.
//!
//! There is less to it than on KVM. A processor belongs to no thread here, so all of them are made before
//! the first thread is. A cancel that comes while a processor is out of the guest isn't lost, it ends the
//! next run at once. And Windows resets the whole partition in one call.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::clock::WhpClock;
use super::irq::WhpIrqChip;
use super::partition::WhpPartition;
use super::vcpu::{WhpExit, WhpVcpu, WhpVcpuCanceller};
use crate::devices::vmbus::VmbusExitHandler;
use crate::error::VmmError;
use crate::hypervisor::VmClock;
use crate::mem::GuestMemory;
use crate::mmio::MmioRouter;
use crate::os::apply_vcpu_thread_qos;
use crate::pio::PioRouter;
use crate::psci::ExitReason;
use crate::storage::last_saves::LastSaves;
use crate::traits::VmStatus;
use crate::vcpu::DEFAULT_STOP_TIMEOUT;

#[cfg(test)]
mod tests;

/// Why a VM is reset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WhpResetCause {
    /// Chipset reset register, `0xCF9` or the keyboard controller's.
    GuestPort,
    /// The processor's shutdown cycle, which a PC chipset turns into a reset.
    TripleFault(String),
    /// Asked for on this side.
    Host,
}

impl fmt::Display for WhpResetCause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GuestPort => f.write_str("guest reset, chipset reset port"),
            Self::TripleFault(detail) => write!(f, "guest reset, {detail}"),
            Self::Host => f.write_str("host reset request"),
        }
    }
}

/// Gives a processor its registers where they differ from a PC's after a reset. Called for each one when
/// it is made and after every reset, while none of them runs. It must not call the manager, which holds its
/// lock meanwhile.
pub type WhpVcpuSetup = Box<dyn Fn(u32, &WhpPartition) -> Result<(), VmmError> + Send + Sync>;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Place {
    Barrier,
    /// In the guest, or in a device on its behalf.
    Guest,
    /// Its thread is over.
    Gone,
}

struct State {
    places: Vec<Place>,
    /// Nobody has called [`WhpVcpuManager::start`] yet.
    held: bool,
    paused: bool,
    /// The guest's time stands still.
    frozen: bool,
    reset: Option<WhpResetCause>,
    end: Option<ExitReason>,
}

impl State {
    fn barrier_stands(&self) -> bool {
        self.held || self.paused || self.reset.is_some()
    }

    fn still_out(&self) -> Vec<usize> {
        (0..self.places.len()).filter(|&i| self.places[i] == Place::Guest).collect()
    }
}

struct Shared {
    partition: Arc<WhpPartition>,
    clock: WhpClock,
    setup: WhpVcpuSetup,
    cancellers: Vec<WhpVcpuCanceller>,
    state: Mutex<State>,
    changed: Condvar,
    /// Whether a processor has to look at the state before it goes on. Changed under its lock only.
    look: AtomicBool,
    last_saves: OnceLock<Arc<LastSaves>>,
    resumed: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(state).unwrap_or_else(|e| e.into_inner())
    }

    /// To be called after every change to what the barrier depends on.
    fn update(&self, state: &State) {
        let look = state.barrier_stands() || state.end.is_some();
        self.look.store(look, Ordering::Release);
        if look {
            for (canceller, _) in
                self.cancellers.iter().zip(&state.places).filter(|(_, p)| **p == Place::Guest)
            {
                if let Err(err) = canceller.cancel() {
                    eprintln!("guesthouse-vmm: a processor could not be called out of the guest: {err}");
                }
            }
        }
        self.changed.notify_all();
    }

    /// Wait until every processor is at the barrier or gone. Fails when `wanted` no longer holds.
    fn gather<'a>(
        &self,
        mut state: MutexGuard<'a, State>,
        timeout: Duration,
        what: &str,
        wanted: impl Fn(&State) -> bool,
    ) -> (MutexGuard<'a, State>, Result<(), VmmError>) {
        let deadline = Instant::now() + timeout;
        loop {
            if state.end.is_some() || !wanted(&state) {
                return (state, Err(VmmError::Busy));
            }
            let out = state.still_out();
            if out.is_empty() {
                return (state, Ok(()));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let err =
                    format!("processors {out:?} did not stop for a {what} within {} ms", timeout.as_millis());
                return (state, Err(VmmError::hypervisor(err)));
            }
            state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    /// Stay at the barrier for as long as it stands. `false` when the VM has ended.
    fn pass_barrier(&self, index: usize) -> bool {
        let mut state = self.lock();
        state.places[index] = Place::Barrier;
        self.changed.notify_all();
        while state.end.is_none() && state.barrier_stands() {
            state = self.wait(state);
        }
        if state.end.is_some() {
            return false;
        }
        state.places[index] = Place::Guest;
        true
    }

    fn request_reset(&self, cause: WhpResetCause) {
        let mut state = self.lock();
        if state.reset.is_none() && state.end.is_none() {
            state.reset = Some(cause);
            self.update(&state);
        }
    }

    fn end(&self, reason: ExitReason) {
        if let Some(saves) = self.last_saves.get() {
            saves.end_is_asked();
        }
        let mut state = self.lock();
        if state.end.is_none() {
            state.end = Some(reason);
            // It is neither paused nor about to start over from here on, whoever asks.
            (state.paused, state.reset) = (false, None);
            self.update(&state);
        }
    }

    /// One processor's thread, until the VM ends.
    fn run(&self, index: usize, vcpu: &mut WhpVcpu) {
        let _gone = OnTheWayOut { shared: self, index };
        apply_vcpu_thread_qos();
        // The VM may have been started before this thread was, and `look` says nothing then.
        let mut look = true;
        loop {
            if look && !self.pass_barrier(index) {
                return;
            }
            // Each exit is a whole instruction, so any of them is a place to stop at.
            match vcpu.run() {
                WhpExit::Handled | WhpExit::Cancelled => {}
                WhpExit::TripleFault(detail) => self.request_reset(WhpResetCause::TripleFault(detail)),
                WhpExit::Halted => {
                    return self.end(ExitReason::Fatal(format!("processor {index} halted outside its APIC")));
                }
                WhpExit::Fatal(detail) => return self.end(ExitReason::Fatal(detail)),
            }
            look = self.look.load(Ordering::Acquire);
        }
    }
}

/// Marks a processor gone however its thread ends, before the processor itself is deleted.
struct OnTheWayOut<'a> {
    shared: &'a Shared,
    index: usize,
}

impl Drop for OnTheWayOut<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.shared.end(ExitReason::Fatal(format!("the thread of processor {} panicked", self.index)));
        }
        self.shared.lock().places[self.index] = Place::Gone;
        self.shared.changed.notify_all();
    }
}

/// Asks for a reset or the end, for a device. It doesn't keep the processors alive, as they keep it.
#[derive(Clone)]
pub struct WhpVcpuRemote(Weak<Shared>);

impl WhpVcpuRemote {
    /// See [`WhpVcpuManager::request_reset`].
    pub fn request_reset(&self, cause: WhpResetCause) {
        if let Some(shared) = self.0.upgrade() {
            shared.request_reset(cause);
        }
    }

    /// See [`WhpVcpuManager::request_shutdown`].
    pub fn request_shutdown(&self, reason: ExitReason) {
        if let Some(shared) = self.0.upgrade() {
            shared.end(reason);
        }
    }

    pub fn is_paused(&self) -> bool {
        self.0.upgrade().is_some_and(|shared| shared.lock().paused)
    }
}

/// A VM's processors. Dropping it ends the VM and waits for their threads.
pub struct WhpVcpuManager {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl WhpVcpuManager {
    #[cfg(test)]
    pub(crate) fn crashes_told(&self) -> (u64, [u64; 5]) {
        self.shared.partition.crash.told()
    }

    /// Make every processor of the partition. They wait for [`Self::start`]. Without a `vmbus` the guest isn't
    /// told that it may post messages, and a call that does so all the same is one that nobody knows.
    pub fn new(
        partition: Arc<WhpPartition>,
        irq: Arc<WhpIrqChip>,
        mem: Arc<GuestMemory>,
        pio: Arc<PioRouter>,
        mmio: Arc<MmioRouter>,
        vmbus: Option<Arc<dyn VmbusExitHandler>>,
        setup: WhpVcpuSetup,
    ) -> Result<Self, VmmError> {
        let mut vcpus = Vec::with_capacity(partition.num_vcpus() as usize);
        for index in 0..partition.num_vcpus() {
            let (irq, mem) = (Arc::clone(&irq), Arc::clone(&mem));
            let (pio, mmio) = (Arc::clone(&pio), Arc::clone(&mmio));
            let mut vcpu = WhpVcpu::new(Arc::clone(&partition), index, irq, mem, pio, mmio)?;
            if let Some(vmbus) = &vmbus {
                vcpu.set_vmbus(Arc::clone(vmbus));
            }
            vcpus.push(vcpu);
            setup(index, &partition)?;
        }
        partition.describe_processors(vmbus.is_some())?;
        let shared = Arc::new(Shared {
            clock: WhpClock::new(Arc::clone(&partition)),
            partition,
            setup,
            cancellers: vcpus.iter().map(WhpVcpu::canceller).collect(),
            state: Mutex::new(State {
                places: vec![Place::Barrier; vcpus.len()],
                held: true,
                paused: false,
                frozen: false,
                reset: None,
                end: None,
            }),
            changed: Condvar::new(),
            look: AtomicBool::new(true),
            last_saves: OnceLock::new(),
            resumed: OnceLock::new(),
        });
        // From here on dropping it ends the threads there are.
        let manager = Self { shared, threads: Mutex::new(Vec::with_capacity(vcpus.len())) };
        for (index, mut vcpu) in vcpus.into_iter().enumerate() {
            let shared = Arc::clone(&manager.shared);
            let thread = thread::Builder::new()
                .name(format!("vcpu-{index}"))
                .spawn(move || shared.run(index, &mut vcpu))
                .map_err(|err| VmmError::hypervisor(format!("no thread for processor {index}: {err}")));
            match thread {
                Ok(thread) => manager.threads.lock().unwrap_or_else(|e| e.into_inner()).push(thread),
                Err(err) => {
                    // Those without a thread have nobody else to say that they are gone.
                    manager.shared.lock().places[index..].fill(Place::Gone);
                    return Err(err);
                }
            }
        }
        Ok(manager)
    }

    /// Let the guest begin.
    pub fn start(&self) {
        let mut state = self.shared.lock();
        state.held = false;
        self.shared.update(&state);
    }

    /// Pause all processors, and the guest's time with them.
    pub fn stop(&self) -> Result<(), VmmError> {
        self.stop_within(DEFAULT_STOP_TIMEOUT)
    }

    fn stop_within(&self, timeout: Duration) -> Result<(), VmmError> {
        let mut state = self.shared.lock();
        if state.end.is_some() {
            return Err(VmmError::Busy);
        }
        state.paused = true;
        self.shared.update(&state);
        let (mut state, mut result) = self.shared.gather(state, timeout, "pause", |state| state.paused);
        if result.is_ok() && !state.frozen {
            result = self.shared.clock.pause_clock().map(drop);
            state.frozen = result.is_ok();
        }
        if result.is_err() && state.paused {
            // A VM that can't be paused goes on.
            state.paused = false;
            self.shared.update(&state);
        }
        result
    }

    /// Go on after [`Self::stop`], with no time gone by for the guest.
    pub fn cont(&self) -> Result<(), VmmError> {
        if self.go_on()?
            && let Some(resumed) = self.shared.resumed.get()
        {
            resumed();
        }
        Ok(())
    }

    /// [`Self::cont`] without telling anybody, as after the PC slept. Says whether the VM was paused.
    pub(crate) fn go_on(&self) -> Result<bool, VmmError> {
        let mut state = self.shared.lock();
        if state.end.is_some() {
            return Ok(false);
        }
        if state.frozen {
            self.shared.clock.resume_clock(0)?;
            state.frozen = false;
        }
        let was_paused = std::mem::take(&mut state.paused);
        self.shared.update(&state);
        Ok(was_paused)
    }

    /// Have `then` called whenever the VM goes on after a pause.
    pub fn when_resumed(&self, then: Box<dyn Fn() + Send + Sync>) {
        let _ = self.shared.resumed.set(then);
    }

    /// Hold every processor for a reset, and return at once. The thread in [`Self::wait_for_reset`] carries
    /// it out, so a device may call this for the processor that is using it.
    pub fn request_reset(&self, cause: WhpResetCause) {
        self.shared.request_reset(cause);
    }

    pub fn remote(&self) -> WhpVcpuRemote {
        WhpVcpuRemote(Arc::downgrade(&self.shared))
    }

    /// Wait for a reset to be asked for. `None` when the VM ends instead.
    pub fn wait_for_reset(&self) -> Option<WhpResetCause> {
        let mut state = self.shared.lock();
        loop {
            if state.end.is_some() || state.places.iter().all(|&place| place == Place::Gone) {
                return None;
            }
            if let Some(cause) = &state.reset {
                return Some(cause.clone());
            }
            state = self.shared.wait(state);
        }
    }

    /// Carry out the reset that was asked for: `devices` runs while no processor does, then all of them
    /// start over. It has to reset the I/O APIC along with the other devices in memory. A paused VM stays
    /// paused. After an error the processors are held, and the VM has to be ended. That it has ended
    /// meanwhile is [`VmmError::Busy`].
    ///
    /// `timeout` is for a processor that is still busy in a device.
    pub fn perform_reset(
        &self,
        timeout: Duration,
        devices: impl FnOnce() -> Result<(), VmmError>,
    ) -> Result<(), VmmError> {
        let wanted = |state: &State| state.reset.is_some();
        let (state, result) = self.shared.gather(self.shared.lock(), timeout, "reset", wanted);
        drop(state);
        result?;
        // Without the lock, as a device may ask for a reset or wait for someone who pauses the VM.
        devices()?;
        let mut state = self.shared.lock();
        if state.end.is_some() {
            // The threads are deleting the processors.
            return Err(VmmError::Busy);
        }
        self.shared.partition.reset()?;
        for index in 0..self.shared.partition.num_vcpus() {
            (self.shared.setup)(index, &self.shared.partition)?;
        }
        if state.frozen {
            // The new time started with the reset.
            self.shared.clock.pause_clock()?;
        }
        state.reset = None;
        self.shared.update(&state);
        Ok(())
    }

    /// Whoever ends the VM from now on starts the clock of `saves` with it.
    pub(crate) fn limit_the_end(&self, saves: Arc<LastSaves>) {
        let _ = self.shared.last_saves.set(saves);
    }

    /// End the VM. The first reason given is the one that counts.
    pub fn request_shutdown(&self, reason: ExitReason) {
        self.shared.end(reason);
    }

    /// Wait for the VM to end. A processor's panic is the reason then, whatever was asked for before it.
    pub fn wait(&self) -> ExitReason {
        // Held until the last one is over, for others who wait too.
        let mut threads = self.threads.lock().unwrap_or_else(|e| e.into_inner());
        let mut panicked = None;
        for (index, thread) in threads.drain(..).enumerate() {
            if let Err(payload) = thread.join() {
                let text = payload.downcast_ref::<&str>().copied();
                let text = text.or_else(|| payload.downcast_ref::<String>().map(String::as_str));
                let text = text.unwrap_or("no reason given");
                panicked.get_or_insert(format!("the thread of processor {index} panicked: {text}"));
            }
        }
        let mut state = self.shared.lock();
        if let Some(panicked) = panicked {
            state.end = Some(ExitReason::Fatal(panicked));
        }
        let ended = state.end.clone();
        ended.unwrap_or_else(|| ExitReason::Fatal("the processors' threads ended without a reason".into()))
    }

    #[cfg(test)]
    pub(crate) fn partition(&self) -> &WhpPartition {
        &self.shared.partition
    }

    pub fn status(&self) -> VmStatus {
        let state = self.shared.lock();
        VmStatus {
            running: !state.held && !state.paused && state.end.is_none(),
            paused: state.paused,
            online_vcpus: state.places.iter().filter(|&&place| place != Place::Gone).count() as u32,
            total_vcpus: state.places.len() as u32,
            exit_reason: state.end.as_ref().map(ExitReason::as_label),
        }
    }

    pub fn clock(&self) -> &impl VmClock {
        &self.shared.clock
    }
}

impl Drop for WhpVcpuManager {
    fn drop(&mut self) {
        self.request_shutdown(ExitReason::Quit);
        self.wait();
    }
}
