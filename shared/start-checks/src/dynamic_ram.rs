//! A guest can ask for more than its initial size. The host must check the room for every
//! increase again under its own lock. A smaller driver budget is never proof of a page return.
//! One controller per boot. Times are monotonic seconds and sizes are MiB throughout.

const BLOCK: u32 = 256;
const PROBE: u32 = 512;
/// Maximum in-flight growth to reserve when a second guest starts.
pub const BURST: u32 = 2048;
const SETTLE: u64 = 60;
const SAMPLE: u64 = 5;
const TIMEOUT: u64 = 25;

/// One fresh sample from both ends. Only supply it when the guest driver, OS and host agree
/// on the current grant and the host has a safe restart path for this mapping.
#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub seconds: u64,
    pub actual: u32,
    pub available: u32,
    pub committed: u32,
    /// The lesser of system and scope headroom, after the host margin, pending grants,
    /// unbacked promises and competing VMs. Recheck under the allocation lock before sending.
    pub growth_room: u32,
    pub paging: bool,
    pub host_busy: bool,
    /// Linux deficit or an abrupt fall close to its reserve, in MiB.
    pub reclaim: u32,
    pub peer_waiting: bool,
}

#[derive(Default)]
pub struct Controller {
    previous: Option<Sample>,
    pending: Option<(u32, u64)>,
    quiet: u32,
    settle_until: u64,
    burst_until: u64,
    reduce_after: u64,
    hold_until: u64,
    probed: bool,
    stopped: bool,
}

impl Controller {
    pub fn stopped(&self) -> bool {
        self.stopped
    }

    /// A mismatch, an unverified sample or loss of ownership must stop this boot's controller.
    pub fn stop(&mut self) {
        self.stopped = true;
    }

    /// A proposal can be ignored. Record it only once the driver has accepted the request.
    pub fn sent(&mut self, target: u32, now: u64) {
        self.pending = Some((target, now.saturating_add(TIMEOUT)));
        self.quiet = 0;
    }

    /// Reclaim excess growth first, then idle boot memory. The ceiling is an address limit,
    /// independent of what the host can lend at this moment.
    pub fn target(&mut self, initial: u32, ceiling: u32, s: Sample) -> Option<u32> {
        let now = s.seconds;
        let actual = s.actual;
        let floor = if initial < ceiling { 4096 } else { initial.saturating_sub(initial / 4).max(4096) };
        if self.stopped
            || initial < 4096
            || initial > ceiling
            || !(floor..=ceiling).contains(&actual)
            || s.available > actual
            || s.committed == 0
        {
            self.stop();
            return None;
        }
        let Some(last) = self.previous else {
            self.previous = Some(s);
            self.settle_until = now.saturating_add(SETTLE);
            return None;
        };
        let elapsed = now.checked_sub(last.seconds)?;
        if elapsed == 0 || (elapsed < SAMPLE && s.reclaim == 0) {
            return None;
        }
        self.previous = Some(s);
        if let Some((expected, deadline)) = self.pending {
            if actual != expected {
                if now >= deadline {
                    self.stop();
                }
                return None;
            }
            self.pending = None;
        } else if actual != last.actual {
            // Someone else changed the budget, or QEMU restarted.
            self.stop();
            return None;
        }
        if elapsed > 2 * SAMPLE + 2 {
            self.quiet = 0;
            return None;
        }
        // Scale down with an idle guest. A reserve based only on the start
        // amount could permanently strand many GiB on larger machines.
        let scale = actual.min(initial);
        let reserve = (scale / 4).min(6144);
        let idle = reserve + reserve / 2;
        let warning = reserve + (scale / 16).min(1024);
        let drop =
            last.available.saturating_sub(s.available).saturating_sub(last.actual.saturating_sub(actual));
        let rising = s.committed.saturating_sub(last.committed) >= PROBE;
        if s.reclaim > 0 {
            // Linux cannot wait for the normal idle grace period. Still protect
            // the guest's working set and never stack two unacknowledged cuts.
            self.hold_until = now.saturating_add(20);
            self.quiet = 0;
            if s.paging || rising || drop >= (scale / 8).min(1536) {
                return None;
            }
            let step = s
                .reclaim
                .min(BURST)
                .next_multiple_of(BLOCK)
                .min(actual - floor)
                .min(s.available.saturating_sub(warning))
                / BLOCK
                * BLOCK;
            return (step > 0).then_some(actual - step);
        }
        if now < self.settle_until || now < self.hold_until {
            return None;
        }
        if rising {
            self.burst_until = now.saturating_add(60);
        }
        let need = s.committed.saturating_add((scale / 2).min(4096));
        let loading = now < self.burst_until && actual < need;
        let short = s.available < warning || drop >= (scale / 8).min(1536);
        let can_grow = !s.host_busy && !s.peer_waiting;
        let room = s.growth_room.min(ceiling - actual) / BLOCK * BLOCK;
        if short || loading || s.paging {
            self.quiet = 0;
            self.reduce_after = now.saturating_add(30);
            if !can_grow || room == 0 {
                return None;
            }
            self.probed = true;
            let step = if s.paging && !loading { BLOCK } else { BURST };
            return Some(actual + room.min(step));
        }
        if !self.probed && actual == initial && can_grow && room >= PROBE && s.available >= idle {
            self.probed = true;
            self.reduce_after = now.saturating_add(20);
            return Some(actual + PROBE);
        }
        // Protect a busy desktop until commit subsides. A stale hint cannot pin the grant.
        if s.available < idle || (s.committed >= scale && !s.host_busy && !s.peer_waiting) {
            self.quiet = 0;
            return None;
        }
        self.quiet = self.quiet.saturating_add(1);
        if actual == floor || self.quiet < 2 || now < self.reduce_after {
            return None;
        }
        if actual <= initial {
            if self.quiet < 3 || s.available - idle < BLOCK {
                return None;
            }
            // Large idle desktops can release more per step. Never count
            // a return until another independent Windows sample confirms it.
            let step = if ceiling == initial { BLOCK } else { (scale / 16).clamp(BLOCK, BURST) };
            let cut = step.min(s.available - idle).min(actual - floor) / BLOCK * BLOCK;
            self.reduce_after = now.saturating_add(20);
            return (cut > 0).then_some(actual - cut);
        }
        let extra = actual.saturating_sub(initial);
        let step = extra.min((initial / 8).clamp(BLOCK, BURST)).min(s.available - idle) / BLOCK * BLOCK;
        (step != 0).then_some(actual - step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const START: u32 = 12288;
    const LIMIT: u32 = 16384;

    fn sample(seconds: u64) -> Sample {
        Sample {
            seconds,
            actual: START,
            available: 7900,
            committed: 4800,
            growth_room: 4096,
            paging: false,
            host_busy: false,
            reclaim: 0,
            peer_waiting: false,
        }
    }
    fn settled() -> Controller {
        let mut c = Controller::default();
        for t in (0..60).step_by(5) {
            assert_eq!(c.target(START, LIMIT, sample(t)), None);
        }
        c
    }

    #[test]
    fn grow_from_the_initial_amount_hold_under_load_and_return_only_after_confirmation() {
        let mut c = settled();
        let work = Sample { available: 2048, committed: 11200, ..sample(60) };
        assert_eq!(c.target(START, LIMIT, work), Some(14336));
        c.sent(14336, 60);
        assert_eq!(c.target(START, LIMIT, Sample { seconds: 65, ..work }), None);
        let more = Sample { seconds: 70, actual: 14336, available: 4250, ..work };
        assert_eq!(c.target(START, LIMIT, more), Some(LIMIT));
        c.sent(LIMIT, 70);
        for t in (75..=100).step_by(5) {
            let idle = Sample { actual: LIMIT, available: 12000, ..sample(t) };
            let target = c.target(START, LIMIT, idle);
            if t < 100 {
                assert!(target.is_none());
            } else {
                assert_eq!(target, Some(14848));
            }
        }
    }

    #[test]
    fn no_duplicate_or_unfunded_grant_and_no_reclaim_while_paging() {
        for (busy, peer, room, answer) in [
            (true, false, 4096, None),
            (false, true, 4096, None),
            (false, false, 255, None),
            (false, false, 770, Some(13056)),
        ] {
            let mut c = settled();
            let s = Sample {
                host_busy: busy,
                peer_waiting: peer,
                growth_room: room,
                committed: 12000,
                ..sample(60)
            };
            assert_eq!(c.target(START, LIMIT, s), answer);
        }
        let mut c = settled();
        assert_eq!(c.target(START, LIMIT, sample(60)), Some(12800));
        c.sent(12800, 60);
        for t in (65..100).step_by(5) {
            let paging = Sample { actual: 12800, paging: true, growth_room: 0, ..sample(t) };
            assert_eq!(c.target(START, LIMIT, paging), None);
        }
    }

    #[test]
    fn a_small_machine_can_lend_idle_pages_and_recover_without_hot_add() {
        let mut c = Controller::default();
        let idle = |t| Sample { actual: 8192, available: 4500, committed: 4500, ..sample(t) };
        for t in (0..70).step_by(5) {
            assert_eq!(c.target(8192, 8192, idle(t)), None);
        }
        assert_eq!(c.target(8192, 8192, idle(70)), Some(7936));
        c.sent(7936, 70);
        assert_eq!(c.target(8192, 8192, Sample { actual: 7936, available: 1500, ..idle(75) }), Some(8192));
    }

    #[test]
    fn linux_can_interrupt_a_loan_in_one_second_and_borrow_below_half() {
        let mut c = Controller::default();
        let idle = |t| Sample { actual: 8192, available: 4800, committed: 4200, ..sample(t) };
        for t in (0..60).step_by(5) {
            assert_eq!(c.target(8192, LIMIT, idle(t)), None);
        }
        let work = Sample { available: 1900, committed: 7200, ..idle(60) };
        assert_eq!(c.target(8192, LIMIT, work), Some(10240));
        c.sent(10240, 60);
        let pressure = Sample { actual: 10240, available: 6500, reclaim: 3000, host_busy: true, ..idle(61) };
        assert_eq!(c.target(8192, LIMIT, pressure), Some(8192));
        c.sent(8192, 61);
        assert_eq!(c.target(8192, LIMIT, Sample { seconds: 62, ..pressure }), None);
        let again = Sample { reclaim: 1000, host_busy: true, ..idle(63) };
        assert_eq!(c.target(8192, LIMIT, again), Some(7168));
        c.sent(7168, 63);
        for t in (68..83).step_by(5) {
            assert_eq!(c.target(8192, LIMIT, Sample { actual: 7168, available: 1800, ..idle(t) }), None);
        }
        assert_eq!(c.target(8192, LIMIT, Sample { actual: 7168, available: 1800, ..idle(83) }), Some(9216));
    }

    #[test]
    fn linux_pressure_does_not_override_windows_paging_or_consume_its_reserve() {
        for (free, paging, committed, answer) in [
            (7900, true, 4800, None),
            (7900, false, 6200, None),
            (3900, false, 4800, None),
            (7900, false, 4800, Some(10240)),
        ] {
            let mut c = settled();
            let s = Sample { paging, committed, available: free, reclaim: 4096, ..sample(56) };
            assert_eq!(c.target(START, LIMIT, s), answer);
        }
    }

    #[test]
    fn an_idle_large_guest_can_keep_lending_and_grow_again_from_a_small_size() {
        for initial in [8192, 12288, 16384, 32768, 49152, 65536] {
            let mut c = Controller::default();
            let mut actual = initial;
            let ceiling = initial * 2;
            let mut last = 0;
            for t in (0..3000).step_by(5) {
                last = t;
                let idle = Sample { actual, available: actual - 2048, committed: 2500, ..sample(t) };
                if let Some(target) = c.target(initial, ceiling, idle) {
                    assert!(target >= 4096 && target.abs_diff(actual) <= BURST);
                    c.sent(target, t);
                    actual = target;
                }
                if actual == 4096 {
                    break;
                }
            }
            assert_eq!(actual, 4096);
            let load = Sample { actual, available: 600, committed: 4900, ..sample(last + 5) };
            assert_eq!(c.target(initial, ceiling, load), Some(6144));
        }
    }

    #[test]
    fn an_unconfirmed_move_or_a_new_boot_disarms_the_old_controller() {
        let mut c = settled();
        c.sent(12800, 60);
        for t in (65..=85).step_by(5) {
            assert_eq!(c.target(START, LIMIT, sample(t)), None);
        }
        assert!(c.stopped);
        let mut c = settled();
        assert_eq!(c.target(START, LIMIT, Sample { actual: 14000, ..sample(60) }), None);
        assert!(c.stopped);
    }
}
