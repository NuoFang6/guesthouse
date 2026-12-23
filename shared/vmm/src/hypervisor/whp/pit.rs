// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The timer chip's interrupt. KVM has the whole chip in the kernel, Windows has none of it.
//!
//! A guest that knows Hyper-V needs it for nothing. One that doesn't may start with it, or live on it. The
//! thread here sleeps for as long as the guest has set it to nothing, or has its pin masked, or is paused.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HANDLE, WAIT_FAILED};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, GetCurrentThread, INFINITE,
    SetThreadPriority, SetWaitableTimer, THREAD_PRIORITY_HIGHEST, TIMER_ALL_ACCESS, WaitForMultipleObjects,
};

use super::clock::WhpClock;
use super::irq::WhpIrqChip;
use super::partition::WhpPartition;
use crate::arch::x86_64::{PitInterrupt, PitSpeakerPort};
use crate::hypervisor::IrqChip;
use crate::os::{WakePipe, apply_vcpu_thread_qos};

#[cfg(test)]
mod tests;

/// The line of the timer on a PC.
const TIMER_IRQ: u32 = 0;

/// Something to sleep on that ends to the half millisecond. Windows rounds an ordinary wait up to its own
/// tick, which is up to 16 ms, and a guest's may be 1 ms.
struct Alarm {
    wake: WakePipe,
    timer: OwnedHandle,
    ended: AtomicBool,
    /// Held from the moment a tick is found due until it is sent.
    sending: Mutex<()>,
}

impl Alarm {
    fn new() -> io::Result<Self> {
        // SAFETY: no attributes and no name.
        let timer = unsafe {
            CreateWaitableTimerExW(
                std::ptr::null(),
                std::ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if timer.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new handle that nothing else owns.
        let timer = unsafe { OwnedHandle::from_raw_handle(timer.cast()) };
        Ok(Self { wake: WakePipe::new()?, timer, ended: AtomicBool::new(false), sending: Mutex::new(()) })
    }

    fn sending(&self) -> MutexGuard<'_, ()> {
        self.sending.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sleep for that long, or until somebody calls [`WakePipe::wake`].
    fn wait(&self, time: Option<Duration>) -> io::Result<()> {
        let handles = [self.wake.read_raw() as HANDLE, self.timer.as_raw_handle() as HANDLE];
        let mut count = 1;
        if let Some(time) = time {
            count = 2;
            // Negative is from now on, in units of 100 ns.
            let due = -i64::try_from(time.as_nanos().div_ceil(100)).unwrap_or(i64::MAX);
            // SAFETY: our own live timer, and `due` lives through the call. There is no routine to call.
            if unsafe { SetWaitableTimer(handles[1], &raw const due, 0, None, std::ptr::null(), 0) } == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        // SAFETY: both handles are there for `count` of them, and `self` keeps them open.
        if unsafe { WaitForMultipleObjects(count, handles.as_ptr(), 0, INFINITE) } == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        // Before anybody looks at what has changed, so a change after that ends the next wait.
        self.wake.drain();
        Ok(())
    }
}

/// The chip and the thread that interrupts for it. Dropping it ends the thread.
pub struct WhpPit {
    ports: Arc<PitSpeakerPort>,
    alarm: Arc<Alarm>,
    thread: Option<JoinHandle<()>>,
}

impl WhpPit {
    /// The one timer chip of a VM. It has to be made before the guest runs.
    pub fn new(partition: &Arc<WhpPartition>, irq: &Arc<WhpIrqChip>) -> io::Result<Self> {
        let alarm = Arc::new(Alarm::new()?);
        let changed = Arc::clone(&alarm);
        let clock = Arc::new(WhpClock::new(Arc::clone(partition)));
        let ports = Arc::new(PitSpeakerPort::with_interrupt(clock, Box::new(move || changed.wake.wake())));
        let (masked, stopped) = (ports.interrupt(), ports.interrupt());
        irq.tell_timer(Box::new(move |on| masked.set_masked(on)));
        let last = Arc::clone(&alarm);
        let _ = partition.time_stopped.set(Box::new(move |on| {
            stopped.set_stopped(on);
            // One from before a pause is sent before it, and one from before a reset doesn't reach the next
            // guest: the chip is reset by now, and no processor runs yet.
            drop(last.sending());
        }));
        let (sleeper, interrupt, irq) = (Arc::clone(&alarm), ports.interrupt(), Arc::clone(irq));
        let thread =
            thread::Builder::new().name("pit".into()).spawn(move || run(&sleeper, &interrupt, &irq))?;
        Ok(Self { ports, alarm, thread: Some(thread) })
    }

    /// The chip's ports, for the port router.
    pub fn ports(&self) -> Arc<PitSpeakerPort> {
        Arc::clone(&self.ports)
    }
}

impl Drop for WhpPit {
    fn drop(&mut self) {
        self.alarm.ended.store(true, Ordering::Release);
        self.alarm.wake.force_wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(alarm: &Alarm, interrupt: &PitInterrupt, irq: &WhpIrqChip) {
    apply_vcpu_thread_qos();
    // It has next to nothing to do, but a guest that waits for it at its start gives up when it is late.
    // SAFETY: the pseudo handle of this thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let mut complained = false;
    while !alarm.ended.load(Ordering::Acquire) {
        let sending = alarm.sending();
        let tick = interrupt.poll();
        if tick.interrupt
            && let Err(err) = irq.pulse_irq_line(TIMER_IRQ)
            && !std::mem::replace(&mut complained, true)
        {
            eprintln!("guesthouse-vmm: the timer's interrupt could not be sent: {err}");
        }
        drop(sending);
        if let Err(err) = alarm.wait(tick.wait) {
            eprintln!("guesthouse-vmm: the timer has stopped: {err}");
            return;
        }
    }
}
