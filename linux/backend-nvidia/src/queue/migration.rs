//! Coordinate a guest ring change with the queue's doorbells and GPU fence.
use super::*;

impl<R: Rm> NvidiaBackend<R> {
    /// A shared put must not be overwritten until the move retires. With
    /// separate puts the next ring can accept work before that doorbell,
    /// even if that work has to run before the move fence can retire.
    pub(super) fn settle_move(
        &mut self,
        host: &dyn HostServices,
        queue_id: u32,
        now: Instant,
    ) -> Result<(), WorkStart> {
        let Some(queue) = self.queues.get_mut(&queue_id) else { return Ok(()) };
        let Some(pending) = queue.pending_move else { return Ok(()) };
        // A wait in the core may hold the move. The guest can still prepare work on
        // the destination. Its doorbells are ordered behind the move on this queue.
        if queue.channel.channel().is_some_and(Channel::has_separate_destination) {
            return Ok(());
        }
        let fail = |queue: &mut LiveQueue, why: String| {
            log::warn!("queue {queue_id:#x} gives up its move to ring {:#x}: {why}", pending.ring_address);
            queue.pending_move = None;
            Err(WorkStart::QueueFailed)
        };
        let seen = match host.fence_value(pending.fence) {
            Ok(seen) => seen,
            Err(error) => return fail(queue, format!("its fence can't be read: {error}")),
        };
        if seen < pending.reached {
            if now.saturating_duration_since(pending.registered) > MOVE_TIMEOUT {
                return fail(queue, format!("its fence is at {seen:#x} and not {:#x}", pending.reached));
            }
            if matches!(&queue.channel, QueueChannel::Ring { ring_address, .. } if *ring_address == pending.ring_address)
            {
                return Ok(());
            }
            return Err(WorkStart::Busy);
        }
        queue.pending_move = None;
        let QueueChannel::Ring { channel, ring_address } = &mut queue.channel else { return Ok(()) };
        channel.follow_ring(&mut self.device, pending.ring_entries);
        // An independent destination may already have received later work.
        if *ring_address != pending.ring_address {
            *ring_address = pending.ring_address;
            queue.position = Some(FIRST_POSITION_ON_NEW_RING);
        }
        log::info!(
            "a channel moved to ring {:#x} of {:#x} entries",
            pending.ring_address,
            pending.ring_entries
        );
        Ok(())
    }

    /// The submission that names a new ring. The guest's driver asked for the ring and got a handle,
    /// which this submission carries, and put a method naming the handle at the end of its commands.
    /// The entries are still on the old ring, so they run as usual, and the GPU makes the move when
    /// it reaches the method. The new ring's first entry holds the commands that followed it.
    pub(super) fn begin_ring_move(
        &mut self,
        host: &mut dyn HostServices,
        work: &Work<'_>,
        old_ring: u64,
        ring_address: u64,
        entries: u32,
        end: u32,
    ) -> Result<(), WorkStart> {
        let stop = |why: &str| {
            log::warn!("queue {:#x} moved to ring {ring_address:#x} and stops: {why}", work.queue);
            WorkStart::QueueFailed
        };
        let named = word(work.private, MOVE_HANDLE);
        let RingMove { handle, entries: ring_entries } =
            (self.ring_moves.take(work.space, ring_address, named))
                .ok_or_else(|| stop("no ring was asked for there under that handle"))?;
        let queue = self.queues.get_mut(&work.queue).ok_or(WorkStart::Finished)?;
        let QueueChannel::Ring { channel, .. } = &mut queue.channel else {
            return Err(WorkStart::Finished);
        };
        if let Err(error) = channel.register_move(&mut self.device, handle, ring_address, ring_entries) {
            return Err(stop(&format!("the move can't be registered: {error}")));
        }
        queue.pending_move = Some(PendingMove {
            ring_address,
            ring_entries,
            fence: work.fence,
            reached: work.fence_value,
            registered: Instant::now(),
        });
        // Only a shared put can make the old ring appear to wrap when the
        // new ring starts at one. Keep the original guard on those channels.
        // With independent slots the old tail is never submitted again.
        // Scrubbing it could overwrite work the GPU has yet to read.
        if !channel.has_separate_destination() {
            let old_entries = channel.ring_entries();
            let stale = Self::stale_entries(old_entries, entries);
            Self::clear_entries(host, work.space, old_ring, old_entries, end, stale);
        }
        log::info!(
            "queue {:#x} moves to ring {ring_address:#x} of {ring_entries:#x} entries after {entries} entries ending at {end:#x}",
            work.queue
        );
        Ok(())
    }

    /// Keep the submission and the unfinished work allowance on a shared ring.
    pub(super) fn stale_entries(ring_entries: u32, entries: u32) -> u32 {
        ring_entries.saturating_sub(entries).saturating_sub(UNFINISHED_ENTRIES_LIMIT as u32)
    }

    /// Zeroes `count` entries of a ring from `from`, which makes them do nothing.
    pub(super) fn clear_entries(
        host: &mut dyn HostServices,
        space: SpaceId,
        ring: u64,
        size: u32,
        from: u32,
        count: u32,
    ) {
        let Some(span) = host.shared_span(space, ring) else { return };
        for index in 0..count {
            let at = span.guest_address + u64::from(from.wrapping_add(index) % size) * ENTRY_SIZE as u64;
            if let Err(error) = host.write_u64(at, 0) {
                log::warn!("a stale ring entry can't be cleared: {error}");
                return;
            }
        }
    }
}
