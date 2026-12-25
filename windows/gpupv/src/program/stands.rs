//! How a context stands that a copy waits for in vain, for the log.

use std::sync::{TryLockError, Weak};
use std::time::{Duration, Instant};

use super::Session;
use crate::objects::{Objects, SyncObject, lock};
use crate::picture::Stand;

/// How long a call of the program's may hold this up.
const PATIENCE: Duration = Duration::from_millis(100);
const TRY_AGAIN: Duration = Duration::from_millis(5);

/// A shared fence that a context or a hardware queue was to wait for.
pub(super) struct Awaited {
    fence: Weak<SyncObject>,
    number: u32,
    value: u64,
    since: Instant,
}

impl Awaited {
    /// `None` for a fence that isn't shared.
    pub fn of(objects: &Objects, fence: u32, value: u64) -> Option<Self> {
        let fence = objects.sync_objects.get(&fence)?;
        let number = fence.shared_as()?;
        Some(Self { fence: std::sync::Arc::downgrade(fence), number, value, since: Instant::now() })
    }

    fn in_words(&self) -> String {
        let now = match self.fence.upgrade() {
            Some(fence) => format!("is at {} now", fence.reached()),
            None => "is closed here by now".into(),
        };
        let Self { number, value, since, .. } = self;
        let ago = since.elapsed().as_millis();
        format!(
            "The last shared fence that it was to wait for is {number:#x}, until {value}. That was {ago} ms ago, \
             and it {now}"
        )
    }
}

impl Session {
    pub(super) fn stand(&self, queue: u32) -> Option<Stand> {
        let until = Instant::now() + PATIENCE;
        let objects = loop {
            match self.objects.try_lock() {
                Ok(objects) => break objects,
                Err(TryLockError::Poisoned(objects)) => break objects.into_inner(),
                Err(TryLockError::WouldBlock) if Instant::now() < until => std::thread::sleep(TRY_AGAIN),
                Err(TryLockError::WouldBlock) => {
                    let text =
                        "nobody can say how far its context is, as a call of the program's doesn't end";
                    return Some(Stand { text: text.into(), fence: None });
                }
            }
        };
        let engine = objects.engine(queue).ok()?;
        let points = lock(engine.points()).as_ref().map_or((0, 0), |points| (points.reached(), points.last));
        let state = self.execution_state(engine.device().handle);
        let order = lock(engine.order());
        let awaited = order.awaited.as_ref();
        let waits = awaited.map_or_else(|| "It was to wait for no shared fence".into(), Awaited::in_words);
        let (reached, last) = points;
        let text = format!(
            "its context is at point {reached} of {last}, and its device in state {state}, where 1 is fine. {waits}"
        );
        Some(Stand { text, fence: awaited.map(|awaited| awaited.number) })
    }
}
