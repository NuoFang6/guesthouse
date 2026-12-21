//! Keep the first allocation separate from the capacity available to this VM.
//! Work in bytes until rounding down to the whole GiB accepted by the launcher.

const GIB: u64 = 1 << 30;
/// Only the automatic starting grant is capped. A live backend sets its own address limit.
const MAX_START_GIB: u32 = 16;

/// No figure reserves pages. A later grant needs fresh host and guest checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub initial_gib: u32,
    pub capacity_gib: u32,
    /// The backend may allow an independent sparse range beyond startup capacity.
    pub ceiling_gib: u32,
}

/// Capacity already excludes other machines and the host's share. Current pressure
/// can lower today's start without permanently limiting the guest to that size.
pub fn choose_gib(
    total: u64,
    capacity: u64,
    available: u64,
    keep_free: u64,
    minimum_gib: u32,
) -> Option<Budget> {
    if available > total || minimum_gib == 0 {
        return None;
    }
    let ceiling_gib = u32::try_from(capacity.min(total) / GIB).ok()?.min(MAX_START_GIB);
    let free = available.saturating_sub(keep_free) / GIB;
    let wanted = (total / 2 / GIB).max(u64::from(minimum_gib));
    let initial_gib = wanted.min(free).min(u64::from(ceiling_gib)) as u32;
    (initial_gib >= minimum_gib).then_some(Budget { initial_gib, capacity_gib: ceiling_gib, ceiling_gib })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn larger_hosts_keep_the_16_gib_start_target_even_just_above_32_gib() {
        for (host, start) in
            [(31, 15), (32, 16), (33, 16), (34, 16), (48, 16), (63, 16), (64, 16), (96, 16), (1024, 16)]
        {
            let plan = choose_gib(host * GIB, host * GIB, host * GIB, 4 * GIB, 4).unwrap();
            assert_eq!(plan.initial_gib, start);
            assert_eq!(plan.capacity_gib, 16);
        }
        let pc = 1024 * GIB;
        assert_eq!(choose_gib(pc, pc, 24 * GIB, 18 * GIB, 4).unwrap().initial_gib, 6);
        assert!(choose_gib(pc, pc, pc, 0, 17).is_none());
    }

    #[test]
    fn half_is_an_initial_target_and_the_ceiling_is_independent_of_current_pressure() {
        let choose = |total, cap, free| choose_gib(total, cap, free, 2 * GIB, 4);
        let plan =
            |initial_gib, ceiling_gib| Some(Budget { initial_gib, capacity_gib: ceiling_gib, ceiling_gib });
        assert_eq!(choose(16 * GIB, 8 * GIB, 12 * GIB), plan(8, 8));
        assert_eq!(choose(24 * GIB, 16 * GIB, 21 * GIB), plan(12, 16));
        assert_eq!(choose(32 * GIB, 22 * GIB, 28 * GIB), plan(16, 16));
        assert_eq!(choose(32 * GIB, 22 * GIB, 9 * GIB - 1), plan(6, 16));
        assert_eq!(choose(32 * GIB, 5 * GIB, 26 * GIB), plan(5, 5));
        assert_eq!(choose(16 * GIB, 4 * GIB - 1, 16 * GIB), None);
        assert_eq!(choose(16 * GIB, 8 * GIB, 0), None);
        assert_eq!(choose(16 * GIB, 8 * GIB, 17 * GIB), None);
    }
}
