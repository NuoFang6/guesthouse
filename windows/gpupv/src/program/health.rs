//! Whether the card still does a program's work.
//!
//! The VMM counts how often the card had to be reset for a guest's work, and takes the card from the guest if
//! that's too often. So it has to hear of each time, also if the guest never asks.

use std::sync::atomic::Ordering;
use std::sync::{Arc, TryLockError, Weak};
use std::time::{Duration, Instant};

use guesthouse_messages::wire::u32_at;
use guesthouse_messages::{HEADER_SIZE, Status};
use windows_sys::Wdk::Graphics::Direct3D as d3d;

use super::sizes::reaches;
use super::trail::Happened;
use super::{Answered, Handled, Program, Session};
use crate::objects::{Device, Engine, Objects, lock};

/// How long a device that is given up may take to get through its work. Windows resets a card that has hung for two
/// seconds.
const LAST_WORK: Duration = Duration::from_secs(3);

/// How long a call that destroys memory may take. It waits for nothing, so one that takes longer isn't coming back.
const LAST_DESTROY: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

const TRY_AGAIN: Duration = Duration::from_millis(5);

/// Looks after a program's devices, from any thread.
pub struct Health(Weak<Session>);

impl Health {
    /// Tells the VMM of each device whose work has failed since the last time, and if the program can't go on. False
    /// once it's over.
    pub fn look(&self) -> bool {
        let Some(session) = self.0.upgrade() else { return false };
        // The objects are locked during such a call, so nobody waits for them here without a look at that.
        let objects = loop {
            if session.driver.is_stuck(LAST_DESTROY) {
                session.link.stuck("Windows doesn't get to the end of destroying memory");
                return false;
            }
            match session.objects.try_lock() {
                Ok(objects) => break objects,
                Err(TryLockError::Poisoned(objects)) => break objects.into_inner(),
                Err(TryLockError::WouldBlock) => std::thread::sleep(TRY_AGAIN),
            }
        };
        session.look_at_devices(&objects);
        session.look_at_paging(&objects);
        session.look_at_events();
        true
    }
}

impl Program {
    pub fn health(&self) -> Health {
        Health(std::sync::Arc::downgrade(&self.session))
    }
}

impl Session {
    /// What Windows says of a device's work.
    pub(super) fn execution_state(&self, device: u32) -> i32 {
        const STATE: usize = 8;
        let (_, block) = self.driver.device_state(device, d3d::D3DKMT_DEVICESTATE_EXECUTION);
        u32_at(&block, STATE).map_or(0, |state| state as i32)
    }

    pub(super) fn look_at_devices(&self, objects: &Objects) {
        objects.devices.values().chain(&objects.own_device).for_each(|device| self.look_at(objects, device));
    }

    /// The guest's kernel wants to know that the card is through with a device. It hears so at once, as Windows waits for
    /// the card by itself before it takes memory back. Whether the card was through is only told, the first few times.
    pub(super) fn flush_device(&self, objects: &mut Objects, m: &[u8], out: &mut Answered) -> Handled {
        const MOST_LOOKS: u32 = 16;
        const MOMENT: Duration = Duration::from_millis(2);
        let device = u32_at(m, HEADER_SIZE).ok().and_then(|device| objects.devices.get(&device)).cloned();
        if let (Some(device), Ok(reason)) = (device, u32_at(m, HEADER_SIZE + 4)) {
            objects.trail.add(Happened::Flushed { reason });
            if !self.limits.hold_work && self.flushes.fetch_add(1, Ordering::Relaxed) < MOST_LOOKS {
                let is_through = self.gets_through(objects, &device, MOMENT);
                let how = if is_through { "has nothing left to do for it" } else { "may still work for it" };
                self.say_once(format!("a device is to be flushed, reason {reason}, and the card {how}"));
            }
        }
        out.set_status(Status::SUCCESS)
    }

    /// Waits until the card has done all that it got for a device, and says whether it has.
    pub(super) fn is_through(&self, objects: &mut Objects, device: &Arc<Device>) -> bool {
        // Nobody can ask how far a context is that isn't there any more. So its work gets all the time there is.
        if let Some(gone) = *lock(&device.worked_until) {
            std::thread::sleep((gone + LAST_WORK).saturating_duration_since(Instant::now()));
        }
        self.gets_through(objects, device, LAST_WORK)
    }

    /// The same for the contexts and queues that it still has, within so long.
    fn gets_through(&self, objects: &mut Objects, device: &Arc<Device>, within: Duration) -> bool {
        let until = Instant::now() + within;
        let contexts = objects.contexts.values().filter(|context| context.has_worked.load(Ordering::Relaxed));
        let queues = objects.queues.values().filter(|queue| queue.has_worked.load(Ordering::Relaxed));
        let engines: Vec<Engine> =
            contexts.cloned().map(Engine::Context).chain(queues.cloned().map(Engine::Queue)).collect();
        let of_device = engines.iter().filter(|engine| Arc::ptr_eq(engine.device(), device));
        let points: Result<Vec<_>, _> = of_device.map(|engine| self.next_point(objects, engine)).collect();
        points.is_ok_and(|points| {
            points.iter().all(|point| {
                let left = until.saturating_duration_since(Instant::now());
                reaches(&self.driver, device.handle, (point.fence, point.value), left)
            })
        })
    }

    /// Each device is told of once. One that only lost its work to the reset isn't to blame.
    pub(super) fn look_at(&self, objects: &Objects, device: &Device) {
        if device.failed.load(Ordering::Relaxed) {
            return;
        }
        let state = self.execution_state(device.handle);
        let what = match state {
            d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAFAULT if device.given_up.load(Ordering::Relaxed) => return,
            d3d::D3DKMT_DEVICEEXECUTION_HUNG => "hung the card",
            d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAFAULT | d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAPAGEFAULT => {
                "used memory that isn't there"
            }
            _ => return,
        };
        if !device.failed.swap(true, Ordering::Relaxed) {
            self.say(format_args!("its work {what}, and Windows stopped it"));
            if state == d3d::D3DKMT_DEVICEEXECUTION_ERROR_DMAPAGEFAULT {
                self.fault_in_words(objects, device).iter().for_each(|line| self.say(format_args!("{line}")));
            }
            self.link.work_failed();
        }
    }
}
