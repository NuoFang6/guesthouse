//! Which host CPU each of a pinned machine's vCPUs runs on, and where QEMU's own threads go.
//!
//! [`crate::pin_cores`] says which set of cores a pinned machine keeps to. Left at that, the kernel
//! moves the vCPUs about within the set, two of them can share one core while another core idles,
//! and QEMU's disk, network and display threads run on the same cores as the guest. Here each vCPU
//! gets one host CPU of its own:
//!
//! - a machine with no more vCPUs than the set has free cores gets a whole core for each, and the
//!   guest is told its cores have one thread, which is then true;
//! - one with more, and an even number, gets both threads of as many cores as it needs, and the
//!   guest is told its cores have two threads, in the order they are pinned, so Windows knows which
//!   two share a core;
//! - anything else is left as it was, on the whole set.
//!
//! QEMU's own threads go where the guest isn't: the set's cores with no vCPU on them, else the
//! PC's CPUs outside the set, else the second threads of the guest's cores.
//!
//! A CPU that a vCPU of another running machine is pinned to is not given out again
//! ([`taken_cpus`]), so machines pinned side by side keep apart.

use crate::context::Context;
use crate::host::cpu_numbers;
use crate::pin_cores::parse_list;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// Where a pinned machine's threads run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// The host CPU of each vCPU, in the guest's order.
    pub vcpus: Vec<u32>,
    /// The guest's cores have two threads each, vCPUs `2n` and `2n + 1` being one core.
    pub pairs: bool,
    /// Where QEMU's own threads run. Never empty.
    pub rest: Vec<u32>,
}

/// The CPUs of `set` by core: each core's threads, in order, cores in the order of their first CPU.
pub(crate) fn cores_of(root: &Path, set: &[u32]) -> Vec<Vec<u32>> {
    let mut cores: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for &cpu in set {
        let file = root.join(format!("cpu{cpu}/topology/core_cpus_list"));
        let threads = parse_list(&fs::read_to_string(file).unwrap_or_default());
        // A kernel that doesn't say has each CPU as a core of its own.
        let first = threads.first().copied().unwrap_or(cpu);
        cores.entry(first).or_default().push(cpu);
    }
    cores.into_values().collect()
}

/// The layout for a machine of `vcpus` vCPUs on `set`, with `taken` the CPUs other machines' vCPUs
/// have. `pairs_allowed` is whether the guest can be told of cores with two threads. `None` leaves
/// the machine on the whole set, as it was before any of this.
pub fn layout(
    root: &Path,
    set: &[u32],
    vcpus: u32,
    taken: &BTreeSet<u32>,
    pairs_allowed: bool,
) -> Option<Layout> {
    // Whole cores where there are enough, and pairs only past that.
    let pairs = vcpus as usize > free_cores(root, set, taken).len();
    if pairs && !pairs_allowed {
        return None;
    }
    layout_in_shape(root, set, vcpus, taken, pairs)
}

/// The cores of `set` none of whose threads is taken: a core any thread of which is taken is not
/// shared with the machine that has it.
fn free_cores(root: &Path, set: &[u32], taken: &BTreeSet<u32>) -> Vec<Vec<u32>> {
    cores_of(root, set).into_iter().filter(|core| core.iter().all(|cpu| !taken.contains(cpu))).collect()
}

/// The same, in the shape given: a whole core for each vCPU, or both threads of a core for each two
/// with `pairs`. A running machine's guest was told its shape when it started, and keeps it when its
/// vCPUs move ([`crate::vcpu_move`]). `None` where that shape doesn't fit on `set`.
pub fn layout_in_shape(
    root: &Path,
    set: &[u32],
    vcpus: u32,
    taken: &BTreeSet<u32>,
    pairs: bool,
) -> Option<Layout> {
    let wanted = vcpus as usize;
    let free = free_cores(root, set, taken);
    if wanted == 0 {
        return None;
    }
    let guest: Vec<u32> = if !pairs && wanted <= free.len() {
        free.iter().take(wanted).map(|core| core[0]).collect()
    } else if pairs
        && wanted.is_multiple_of(2)
        && wanted / 2 <= free.len()
        && free.iter().take(wanted / 2).all(|core| core.len() == 2)
    {
        free.iter().take(wanted / 2).flatten().copied().collect()
    } else {
        return None;
    };
    let used: BTreeSet<u32> = guest.iter().copied().collect();
    let unused_cores: Vec<u32> =
        free.iter().filter(|core| core.iter().all(|cpu| !used.contains(cpu))).flatten().copied().collect();
    let mut outside: Vec<u32> =
        cpu_numbers(root).into_iter().filter(|cpu| !set.contains(cpu) && !taken.contains(cpu)).collect();
    // The folder's names come in the order of their letters, cpu12 before cpu4.
    outside.sort_unstable();
    let second_threads: Vec<u32> = free.iter().flatten().copied().filter(|cpu| !used.contains(cpu)).collect();
    let rest =
        [unused_cores, outside, second_threads, guest.clone()].into_iter().find(|cpus| !cpus.is_empty())?;
    Some(Layout { vcpus: guest, pairs, rest })
}

/// The CPUs that vCPUs of the machines in the other slots are pinned to: every thread of another
/// running QEMU that may run on one CPU only. QEMU's own threads may run on several, so they don't
/// count, and neither does a machine pinned to a whole set.
pub fn taken_cpus(context: &Context) -> BTreeSet<u32> {
    let mut taken = BTreeSet::new();
    for (slot, qemu) in crate::processes::running_vms(context) {
        if slot == context.slot.number() {
            continue;
        }
        let tasks = context.processes.join(qemu.seen.pid.to_string()).join("task");
        for thread in crate::machine::sorted_names(&tasks) {
            let status = fs::read_to_string(tasks.join(thread).join("status")).unwrap_or_default();
            if let [cpu] = allowed(&status).as_slice() {
                taken.insert(*cpu);
            }
        }
    }
    taken
}

/// Whether this PC's CPU has AMD's `topoext`, which a guest needs to be told of threads; `processes`
/// is `/proc`.
pub fn has_topoext(processes: &Path) -> bool {
    let info = fs::read_to_string(processes.join("cpuinfo")).unwrap_or_default();
    info.lines()
        .find(|line| line.starts_with("flags"))
        .is_some_and(|flags| flags.split_whitespace().any(|flag| flag == "topoext"))
}

/// The CPUs a thread may run on, from its `status`.
fn allowed(status: &str) -> Vec<u32> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .map(parse_list)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Scratch;
    use std::path::PathBuf;

    /// Eight cores of two threads, CPU `n` and `n + 8` being one core, as AMD numbers them.
    fn amd(scratch: &Scratch) -> PathBuf {
        for cpu in 0..16u32 {
            let core = cpu % 8;
            scratch.write(&format!("cpu/cpu{cpu}/topology/core_cpus_list"), format!("{core},{}\n", core + 8));
        }
        scratch.path("cpu")
    }

    const HALF: [u32; 8] = [0, 1, 2, 3, 8, 9, 10, 11];

    #[test]
    fn a_machine_that_fits_gets_a_core_for_each_vcpu_and_qemu_the_cores_left() {
        let scratch = Scratch::new();
        let found = layout(&amd(&scratch), &HALF, 3, &BTreeSet::new(), true).unwrap();
        assert_eq!(found, Layout { vcpus: vec![0, 1, 2], pairs: false, rest: vec![3, 11] });
    }

    #[test]
    fn a_machine_of_every_core_leaves_qemu_the_cpus_outside_the_set() {
        let scratch = Scratch::new();
        let found = layout(&amd(&scratch), &HALF, 4, &BTreeSet::new(), true).unwrap();
        assert_eq!(found.vcpus, [0, 1, 2, 3]);
        assert_eq!(found.rest, [4, 5, 6, 7, 12, 13, 14, 15]);
        // With the whole CPU as the set there is no outside, and the second threads are what is left.
        let all: Vec<u32> = (0..16).collect();
        let found = layout(&amd(&scratch), &all, 8, &BTreeSet::new(), true).unwrap();
        assert_eq!(found.rest, [8, 9, 10, 11, 12, 13, 14, 15]);
    }

    #[test]
    fn more_vcpus_than_cores_take_both_threads_of_each_in_the_guest_s_order() {
        let scratch = Scratch::new();
        let root = amd(&scratch);
        let found = layout(&root, &HALF, 6, &BTreeSet::new(), true).unwrap();
        assert_eq!(found, Layout { vcpus: vec![0, 8, 1, 9, 2, 10], pairs: true, rest: vec![3, 11] });
        assert_eq!(layout(&root, &HALF, 5, &BTreeSet::new(), true), None, "an odd number has no pairs");
        assert_eq!(layout(&root, &HALF, 6, &BTreeSet::new(), false), None, "a guest that can't be told");
        assert_eq!(layout(&root, &HALF, 10, &BTreeSet::new(), true), None, "more than the set runs");
        assert_eq!(layout(&root, &HALF, 0, &BTreeSet::new(), true), None);
    }

    #[test]
    fn a_shape_given_is_kept_or_nothing_fits() {
        let scratch = Scratch::new();
        let root = amd(&scratch);
        let none = BTreeSet::new();
        let pairs = layout_in_shape(&root, &HALF, 2, &none, true).unwrap();
        assert_eq!(pairs, Layout { vcpus: vec![0, 8], pairs: true, rest: vec![1, 9, 2, 10, 3, 11] });
        let whole = layout_in_shape(&root, &HALF, 2, &none, false).unwrap();
        assert_eq!(whole, Layout { vcpus: vec![0, 1], pairs: false, rest: vec![2, 10, 3, 11] });
        assert_eq!(layout_in_shape(&root, &HALF, 6, &none, false), None, "six cores on four");
        assert_eq!(layout_in_shape(&root, &HALF, 3, &none, true), None, "an odd number has no pairs");
    }

    #[test]
    fn a_core_another_machine_has_is_not_given_out_again() {
        let scratch = Scratch::new();
        let taken = BTreeSet::from([0, 1]);
        let found = layout(&amd(&scratch), &HALF, 2, &taken, true).unwrap();
        assert_eq!(found.vcpus, [2, 3]);
        assert_eq!(found.rest, [4, 5, 6, 7, 12, 13, 14, 15]);
        assert_eq!(layout(&amd(&scratch), &HALF, 6, &taken, true), None, "two cores are left, three needed");
    }

    #[test]
    fn a_kernel_that_says_nothing_of_threads_has_each_cpu_as_a_core() {
        let scratch = Scratch::new();
        let root = scratch.path("bare");
        assert_eq!(layout(&root, &[4, 5], 2, &BTreeSet::new(), true).unwrap().vcpus, [4, 5]);
    }

    #[test]
    fn topoext_is_read_from_the_cpu_s_flags() {
        let scratch = Scratch::new();
        scratch.write("amd/cpuinfo", "model name\t: Ryzen\nflags\t\t: fpu topoext vme\n");
        scratch.write("intel/cpuinfo", "flags\t\t: fpu vme ht\n");
        assert!(has_topoext(&scratch.path("amd")));
        assert!(!has_topoext(&scratch.path("intel")));
        assert!(!has_topoext(&scratch.path("none")));
    }

    #[test]
    fn a_thread_held_to_one_cpu_is_read_from_its_status() {
        assert_eq!(allowed("Name:\tqemu\nCpus_allowed_list:\t5\n"), [5]);
        assert_eq!(allowed("Cpus_allowed_list:\t0-7,16-23\n").len(), 16);
        assert_eq!(allowed("Name:\tqemu\n"), [] as [u32; 0]);
    }
}
