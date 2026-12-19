//! Separate guest topology from host placement. The running VM keeps its vCPU count.
use crate::context::Context;
use crate::host::{cpu_list, vcache_cpus};
use crate::limits::cores_range;
use crate::machine::Machine;
use crate::pin_cores::parse_list;
use crate::pin_layout::{cores_of, taken_cpus};
use crate::vcpu_control::{self, Policy, Thread};
use crate::vcpu_pin::taskset;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::time::Duration;

pub const WATCH: &str = "cpu-placement-watch";

/// The threads of a core that SMT splits in two.
const PAIR: usize = 2;
/// XNU on x86_64 runs at most 64 CPUs (MAX_CPUS in its osfmk/i386/mp.h).
const MACOS_MOST_VCPUS: u32 = 64;
/// Past 255 vCPUs QEMU needs x2APIC with interrupt remapping, which the machine lines don't set up.
const MOST_VCPUS: u32 = 255;
/// A sample is taken this long after the one before. Shorter or longer is stale, as across suspend.
const SHORTEST_SAMPLE: Duration = Duration::from_millis(500);
const LONGEST_SAMPLE: Duration = Duration::from_secs(3);
/// Narrow after this many samples in a row below this share of the larger L3 group's capacity.
const QUIET_SAMPLES: u8 = 8;
const QUIET_BELOW: f64 = 0.8;
/// Widen after this many samples in a row above this share.
const BUSY_SAMPLES: u8 = 2;
const BUSY_ABOVE: f64 = 0.9;
/// Look again for threads other VMs took or freed every this many samples.
const REFRESH_SAMPLES: u8 = 5;
/// Automatic narrows only to a larger L3 group that holds at least 1/N of the full set.
const CACHE_LEAST_DIVISOR: usize = 2;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Placement {
    pub entire_cpu: bool,
    pub automatic: bool,
}

impl Placement {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Machine {
    pub fn entire_cpu(&self) -> bool {
        self.cpu_placement.entire_cpu && !self.android()
    }

    /// Manual settings remain saved while the full CPU override is active.
    pub(crate) fn fixed_pin(&self) -> bool {
        self.vcache_pin && !self.entire_cpu()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Facts {
    pub threads: usize,
    pub cores: usize,
    pub cache: usize,
    /// Why the VM gets fewer vCPUs than there are threads, when it does.
    pub cap: Option<String>,
    pub effective: Option<String>,
}

fn allowed(path: &Path) -> Option<Vec<u32>> {
    let s = fs::read_to_string(path.join("status")).ok()?;
    let ids = parse_list(s.lines().find_map(|s| s.strip_prefix("Cpus_allowed_list:"))?);
    (!ids.is_empty()).then_some(ids)
}

/// Only complete permitted sibling groups can back a two-thread virtual core.
/// Ignore offline CPUs, IDs outside this process's cpuset and reserved threads.
fn available(context: &Context) -> Vec<u32> {
    let mut allowed = allowed(&context.processes.join("self")).unwrap_or_default();
    if let Ok(online) = fs::read_to_string(context.cpus.join("online")) {
        let online = parse_list(&online);
        allowed.retain(|cpu| online.contains(cpu));
    }
    let taken = taken_cpus(context);
    allowed.retain(|cpu| !taken.contains(cpu));
    allowed
}

fn capacities(root: &Path, allowed: &[u32]) -> Facts {
    let groups = cores_of(root, allowed);
    let cache = vcache_cpus(root);
    let larger = allowed.iter().filter(|id| cache.contains(id)).count();
    Facts {
        threads: allowed.len(),
        cores: groups.len(),
        cache: if larger < allowed.len() { larger } else { 0 },
        cap: None,
        effective: None,
    }
}

pub fn facts(context: &Context, machine: &Machine) -> Facts {
    if !Controller::enabled(machine) {
        return Facts::default();
    }
    let allowed = available(context);
    let mut f = capacities(&context.cpus, &allowed);
    f.cap = size(context, machine, &allowed).cap;
    f.effective = vcpu_control::status::<Controller>(context, machine);
    f
}

struct Size {
    vcpus: u32,
    pairs: bool,
    /// The cores of this PC its threads sit on, which the start check holds to this PC's.
    cores: u32,
    cap: Option<String>,
}

/// A mixed or restricted CPU set cannot be represented as uniform SMT pairs. Give it one virtual
/// core per allowed logical CPU. Every thread is a vCPU, up to the most the guest or QEMU runs, and
/// a cap keeps pairs whole.
fn size(context: &Context, machine: &Machine, allowed: &[u32]) -> Size {
    let groups = cores_of(&context.cpus, allowed);
    let pairs = !groups.is_empty() && groups.iter().all(|g| g.len() == PAIR);
    let per_core = if pairs { PAIR as u32 } else { 1 };
    let (most, why) = if machine.macos() {
        (MACOS_MOST_VCPUS, "the most macOS runs")
    } else {
        (MOST_VCPUS, "the most a VM can have")
    };
    let threads = allowed.len() as u32;
    let (vcpus, cap) = if threads <= most {
        (threads, None)
    } else {
        let vcpus = most - most % per_core;
        (vcpus, Some(format!("Capped at {vcpus} vCPUs, {why}")))
    };
    // A pair is one core. A mixed set's threads sit on its core groups, and on no more of them than
    // there are vCPUs.
    let cores = if pairs { vcpus / per_core } else { vcpus.min(groups.len() as u32) };
    Size { vcpus, pairs, cores, cap }
}

/// Recompute on each boot: the vCPUs, and whether they come as pairs of threads.
pub(crate) fn topology(context: &Context, machine: &Machine) -> (u32, bool) {
    if !machine.entire_cpu() {
        return (machine.cores, false);
    }
    let size = size(context, machine, &available(context));
    (size.vcpus, size.pairs)
}

/// The cores of this PC the guest's threads sit on, which are this PC's to check.
pub(crate) fn guest_cores(context: &Context, machine: &Machine) -> u32 {
    if !machine.entire_cpu() {
        return machine.cores;
    }
    size(context, machine, &available(context)).cores
}

pub(crate) fn problem(context: &Context, machine: &Machine) -> Option<String> {
    if !machine.entire_cpu() {
        return None;
    }
    let least = cores_range(context, machine).0;
    (topology(context, machine).0 < least).then(|| {
        format!(
            "At least {least} available threads are required. Free more threads or turn off full CPU use."
        )
    })
}

pub fn start(context: &Context, machine: &Machine) {
    vcpu_control::start::<Controller>(context, machine);
}
pub fn run(context: &Context, id: &str, args: &[String]) -> Result<(), String> {
    vcpu_control::watch::<Controller>(context, id, args)
}

/// A thread's demand from its schedstat, in nanoseconds: its time on a CPU and its time waiting in
/// the run queue for one. A vCPU kept waiting on a narrow set still wants a CPU, so both count.
fn demand(schedstat: &str) -> Option<u64> {
    let mut numbers = schedstat.split_whitespace().map(|number| number.parse::<u64>().ok());
    numbers.next()??.checked_add(numbers.next()??)
}

#[derive(Default)]
struct Demand {
    previous: Option<u64>,
    quiet: u8,
    busy: u8,
    narrow: bool,
}

impl Demand {
    /// Measure only these vCPU threads, by their [`demand`]. Hysteresis is relative to this
    /// machine's eligible cache group. Discard a stale interval, e.g. across suspend.
    fn sample(&mut self, total: Option<u64>, elapsed: Duration, capacity: usize) -> bool {
        let prior = self.previous;
        self.previous = total;
        let used = prior.zip(total).and_then(|(old, new)| new.checked_sub(old));
        let fresh = (SHORTEST_SAMPLE..=LONGEST_SAMPLE).contains(&elapsed);
        let Some(ns) = used.filter(|_| capacity > 0 && fresh) else {
            *self = Self { previous: total, ..Default::default() };
            return false;
        };
        let fraction = ns as f64 / elapsed.as_nanos() as f64 / capacity as f64;
        self.quiet = if fraction < QUIET_BELOW { self.quiet.saturating_add(1) } else { 0 };
        self.busy = if fraction > BUSY_ABOVE { self.busy.saturating_add(1) } else { 0 };
        if self.quiet >= QUIET_SAMPLES {
            self.narrow = true
        }
        if self.busy >= BUSY_SAMPLES {
            self.narrow = false
        }
        self.narrow
    }
}

/// The larger L3 group's threads in the full set, and whether it is left out as too small: under
/// the guest's least cores or half the full set, as when other VMs hold most of it. Empty where
/// there is no distinct group.
fn cache_group(cache: &[u32], eligible: &[u32], least: usize) -> (Vec<u32>, bool) {
    let group: Vec<u32> = cache.iter().copied().filter(|cpu| eligible.contains(cpu)).collect();
    if cache.is_empty() || group.len() == eligible.len() {
        return (Vec::new(), false);
    }
    let enough = least.max(eligible.len().div_ceil(CACHE_LEAST_DIVISOR));
    if group.len() < enough { (Vec::new(), true) } else { (group, false) }
}

#[derive(Default)]
struct Controller {
    demand: Demand,
    eligible: Vec<u32>,
    cache: Vec<u32>,
    cache_short: bool,
    refresh: u8,
}

impl Controller {
    /// Read again the threads this VM may use, the full set, and the larger L3 group in it.
    fn look(&mut self, context: &Context, machine: &Machine, original: &[u32]) -> Result<(), String> {
        let mut eligible = available(context);
        eligible.retain(|cpu| original.contains(cpu));
        if eligible.is_empty() {
            return Err("No eligible host CPUs".into());
        }
        if eligible != self.eligible {
            self.demand = Demand::default();
            let least = cores_range(context, machine).0 as usize;
            (self.cache, self.cache_short) = cache_group(&vcache_cpus(&context.cpus), &eligible, least);
            self.eligible = eligible;
        }
        self.refresh = REFRESH_SAMPLES;
        Ok(())
    }
}

impl Policy for Controller {
    type Value = Vec<u32>;
    const NAME: &'static str = WATCH;
    fn enabled(machine: &Machine) -> bool {
        machine.entire_cpu()
    }
    fn read(path: &Path) -> Option<Self::Value> {
        allowed(path)
    }
    fn write(tid: u64, mask: &Vec<u32>) -> bool {
        !mask.is_empty() && taskset(tid, &cpu_list(mask))
    }
    /// QEMU's own thread keeps the set its vCPUs had before any worker, as none writes to it.
    fn original(process: &Path, _: &Vec<u32>) -> Option<Vec<u32>> {
        allowed(process)
    }
    fn targets(
        &mut self,
        context: &Context,
        machine: &Machine,
        threads: &[Thread<Vec<u32>>],
        elapsed: Duration,
    ) -> Result<(Vec<Vec<u32>>, String), String> {
        let choice = machine.cpu_placement;
        if self.eligible.is_empty() {
            let now: Vec<_> = threads.iter().map(|t| Self::read(&t.path)).collect();
            if now.iter().any(|mask| mask != &now[0]) {
                return Err("Existing per-thread assignments take precedence".into());
            }
        }
        // The full set is QEMU's, not what the vCPUs have now, as a killed worker may have narrowed it.
        if self.refresh == 0 || elapsed > LONGEST_SAMPLE {
            self.look(context, machine, &threads[0].original)?;
        }
        self.refresh -= 1;
        let wanted = if choice.automatic && !self.cache.is_empty() {
            threads.iter().try_fold(0u64, |sum, t| {
                sum.checked_add(demand(&fs::read_to_string(t.path.join("schedstat")).ok()?)?)
            })
        } else {
            None
        };
        let narrow = self.demand.sample(wanted, elapsed, self.cache.len());
        let mask = if narrow { &self.cache } else { &self.eligible };
        let why = if narrow {
            "Larger L3 active"
        } else if choice.automatic && self.cache_short {
            "Too few free larger-L3 threads"
        } else if choice.automatic && self.cache.is_empty() {
            "No distinct larger L3"
        } else if choice.automatic && wanted.is_none() {
            "No load sample"
        } else {
            "Normal placement"
        };
        Ok((
            vec![mask.clone(); threads.len()],
            format!("{} vCPUs · {} eligible threads · {why}", threads.len(), mask.len()),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_thresholds_scale_and_missing_or_stale_data_releases() {
        for capacity in [2, 6, 12, 16, 24] {
            let mut rule = Demand::default();
            let mut time = 0;
            let second = Duration::from_secs(1);
            for _ in 0..QUIET_SAMPLES {
                assert!(!rule.sample(Some(time), second, capacity));
                time += capacity as u64 * 700_000_000;
            }
            assert!(rule.sample(Some(time), second, capacity));
            time += capacity as u64 * 1_000_000_000;
            assert!(rule.sample(Some(time), second, capacity));
            time += capacity as u64 * 1_000_000_000;
            assert!(!rule.sample(Some(time), second, capacity));
            rule.narrow = true;
            assert!(!rule.sample(None, second, capacity));
            rule.narrow = true;
            assert!(!rule.sample(Some(10), Duration::from_secs(20), capacity));
        }
    }
    /// Whether Automatic is narrow after these seconds, each the vCPUs' time on a CPU and waiting.
    fn narrow_after(seconds: &[(u64, u64)], capacity: usize) -> bool {
        let second = Duration::from_secs(1);
        let mut rule = Demand::default();
        let mut narrow = rule.sample(demand("0 0 0"), second, capacity);
        let (mut on_cpu, mut waiting) = (0u64, 0u64);
        for (more_on_cpu, more_waiting) in seconds {
            (on_cpu, waiting) = (on_cpu + more_on_cpu, waiting + more_waiting);
            narrow = rule.sample(demand(&format!("{on_cpu} {waiting} 0\n")), second, capacity);
        }
        narrow
    }

    #[test]
    fn a_vcpu_waiting_for_a_cpu_counts_as_demand() {
        assert_eq!(demand("100 50 7\n"), Some(150));
        assert_eq!(demand("100\n"), None);
        const SECOND: u64 = 1_000_000_000;
        const MOST_OF_FOUR: u64 = 3_400_000_000;
        let quiet = [(SECOND, 0); QUIET_SAMPLES as usize];
        assert!(narrow_after(&quiet, 4));
        let waiting = [(MOST_OF_FOUR, MOST_OF_FOUR); BUSY_SAMPLES as usize];
        assert!(!narrow_after(&[quiet.as_slice(), &waiting].concat(), 4));
        let alone = [(MOST_OF_FOUR, 0); BUSY_SAMPLES as usize];
        assert!(
            narrow_after(&[quiet.as_slice(), &alone].concat(), 4),
            "85% on a CPU is neither quiet nor busy"
        );
    }

    #[test]
    fn counts_only_complete_sibling_pairs() {
        let tmp = crate::testing::Scratch::new();
        let mut ctx = crate::testing::scratch_context(&tmp);
        ctx.cpus = tmp.path("cpus");
        for (id, group) in [(0, "0,4"), (1, "1,5"), (2, "2"), (4, "0,4"), (5, "1,5")] {
            let dir = ctx.cpus.join(format!("cpu{id}/topology"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("core_cpus_list"), group).unwrap();
        }
        let mut machine = Machine::new("win", "Win", "disk", "vars");
        machine.cpu_placement.entire_cpu = true;
        fs::create_dir_all(ctx.processes.join("self")).unwrap();
        let set = |ids: &str| {
            fs::write(ctx.processes.join("self/status"), format!("Cpus_allowed_list: {ids}")).unwrap()
        };
        set("0-1,4-5");
        assert_eq!(topology(&ctx, &machine), (4, true));
        assert_eq!(guest_cores(&ctx, &machine), 2);
        set("0-2,4-5");
        assert_eq!(topology(&ctx, &machine), (5, false));
        assert_eq!((guest_cores(&ctx, &machine), facts(&ctx, &machine).cap), (3, None));
        fs::write(ctx.cpus.join("online"), "0-2,5").unwrap();
        assert_eq!(topology(&ctx, &machine), (4, false));
        assert_eq!(guest_cores(&ctx, &machine), 3);
        set("0");
        assert!(problem(&ctx, &machine).is_some());
        machine.cpu_placement.entire_cpu = false;
        assert_eq!(topology(&ctx, &machine), (machine.cores, false));
    }

    /// `cores` cores of two threads, CPU `n` and `n + cores` being one core, all of them allowed, and
    /// the first `larger` of them with the larger L3.
    fn paired(scratch: &crate::testing::Scratch, cores: u32, larger: u32) -> Context {
        let mut ctx = crate::testing::scratch_context(scratch);
        ctx.cpus = scratch.path("cpus");
        for cpu in 0..cores * PAIR as u32 {
            let core = cpu % cores;
            scratch
                .write(&format!("cpus/cpu{cpu}/topology/core_cpus_list"), format!("{core},{}", core + cores));
            let l3 = if core < larger { "98304K" } else { "32768K" };
            scratch.write(&format!("cpus/cpu{cpu}/cache/index3/size"), l3);
        }
        let last = cores * PAIR as u32 - 1;
        scratch.write("proc/self/status", format!("Cpus_allowed_list: 0-{last}"));
        ctx
    }

    #[test]
    fn a_mac_has_at_most_64_vcpus_and_any_guest_at_most_255_in_whole_pairs() {
        let mut windows = Machine::new("win", "Win", "disk", "vars");
        windows.cpu_placement.entire_cpu = true;
        let mac = Machine { kind: crate::machine::Kind::Plain, opencore: "/oc".into(), ..windows.clone() };
        let scratch = crate::testing::Scratch::new();
        let big = paired(&scratch, 64, 0);
        assert_eq!((topology(&big, &windows), facts(&big, &windows).cap), ((128, true), None));
        assert_eq!(topology(&big, &mac), (64, true));
        assert_eq!(guest_cores(&big, &mac), 32);
        assert_eq!(facts(&big, &mac).cap.as_deref(), Some("Capped at 64 vCPUs, the most macOS runs"));
        let scratch = crate::testing::Scratch::new();
        let huge = paired(&scratch, 256, 0);
        assert_eq!(topology(&huge, &windows), (254, true), "255 would split a pair");
        assert_eq!(guest_cores(&huge, &windows), 127);
        assert_eq!(
            facts(&huge, &windows).cap.as_deref(),
            Some("Capped at 254 vCPUs, the most a VM can have")
        );
        assert_eq!(topology(&huge, &mac), (64, true));
    }

    #[test]
    fn a_hybrid_cpu_gives_every_thread_and_starts() {
        const P_CORES: u32 = 8;
        const E_CORES: u32 = 16;
        let scratch = crate::testing::Scratch::new();
        let mut ctx = crate::testing::scratch_context(&scratch);
        ctx.cpus = scratch.path("cpus");
        // P-cores of two threads, CPU `n` and `n + 8`, then E-cores of one.
        for cpu in 0..P_CORES * PAIR as u32 + E_CORES {
            let (core, siblings) = match cpu {
                cpu if cpu < P_CORES * PAIR as u32 => {
                    (cpu % P_CORES, format!("{},{}", cpu % P_CORES, cpu % P_CORES + P_CORES))
                }
                cpu => (cpu - P_CORES, cpu.to_string()),
            };
            scratch.write(&format!("cpus/cpu{cpu}/topology/core_cpus_list"), siblings);
            scratch.write(&format!("cpus/cpu{cpu}/topology/core_id"), core.to_string());
            scratch.write(&format!("cpus/cpu{cpu}/topology/physical_package_id"), "0");
        }
        scratch.write("proc/self/status", "Cpus_allowed_list: 0-31");
        ctx.meminfo = scratch.write("meminfo", "MemTotal: 100000000 kB\nMemAvailable: 100000000 kB\n");
        let (disk, vars) = (scratch.write("disk", ""), scratch.write("vars", ""));
        let mut machine = Machine::new("vm", "VM", &disk.display().to_string(), &vars.display().to_string());
        machine.kind = crate::machine::Kind::Plain;
        machine.cpu_placement.entire_cpu = true;
        assert_eq!(topology(&ctx, &machine), (32, false));
        assert_eq!((guest_cores(&ctx, &machine), facts(&ctx, &machine).cap), (P_CORES + E_CORES, None));
        assert_eq!(crate::start_checks::start_problems(&ctx, &machine).unwrap(), [""; 0]);
        // The same 32 as a count of its own are more than this PC's cores.
        machine.cpu_placement.entire_cpu = false;
        machine.cores = 32;
        assert_eq!(
            crate::start_checks::start_problems(&ctx, &machine).unwrap(),
            ["This PC has 24 cores, so a machine can have that many at most."]
        );
    }

    const THIS_VM: u32 = 40;

    /// This VM's QEMU with its own thread on `own`, and `vcpus` threads on `on`.
    fn this_vm(ctx: &mut Context, own: &str, vcpus: u32, on: &str) {
        let qmp =
            format!("unix:{}/{},server=on", ctx.run_folder(None).display(), crate::monitor::MAIN_SOCKET);
        let qemu = ctx.paths.qemu.display().to_string();
        crate::processes::stand_in::fake_process(ctx, THIS_VM, &[&qemu, "-qmp", &qmp], &[], "");
        fs::write(ctx.processes.join(format!("{THIS_VM}/status")), format!("Cpus_allowed_list:\t{own}\n"))
            .unwrap();
        let mut answer = Vec::new();
        for index in 0..vcpus {
            let tid = THIS_VM + 1 + index;
            let task = ctx.processes.join(format!("{THIS_VM}/task/{tid}"));
            fs::create_dir_all(&task).unwrap();
            fs::write(task.join("status"), format!("Cpus_allowed_list:\t{on}\n")).unwrap();
            let stat =
                format!("{tid} (CPU {index}/KVM) S 1 {tid} {tid} 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 7 1 2");
            fs::write(task.join("stat"), stat).unwrap();
            answer.push(serde_json::json!({"cpu-index": index, "thread-id": tid}));
        }
        let answer = Some(serde_json::json!({ "return": answer }));
        ctx.monitor = std::sync::Arc::new(crate::monitor::stand_in::RecordingMonitor::answering(answer));
    }

    #[test]
    fn a_worker_after_a_killed_one_starts_from_the_full_set() {
        let scratch = crate::testing::Scratch::new();
        let mut ctx = paired(&scratch, 16, 8);
        let mut machine = Machine::new("win", "Win", "disk", "vars");
        machine.cpu_placement = Placement { entire_cpu: true, automatic: true };
        // The worker before narrowed the vCPUs to the larger L3 and was killed.
        this_vm(&mut ctx, "0-31", 4, "0-7,16-23");
        let threads = vcpu_control::identify::<Controller>(&ctx, THIS_VM).unwrap();
        let all: Vec<u32> = (0..32).collect();
        assert!(threads.iter().all(|thread| thread.original == all), "what goes back at the end");
        let (masks, why) =
            Controller::default().targets(&ctx, &machine, &threads, Duration::from_secs(1)).unwrap();
        assert_eq!((masks, why.as_str()), (vec![all; 4], "4 vCPUs · 32 eligible threads · No load sample"));
    }

    /// Another VM, in the second slot, each of whose threads has one of `cpus` to itself.
    fn other_vm(ctx: &Context, cpus: &[u32]) {
        const PID: u32 = 70;
        let slot = crate::slots::number(1);
        let qmp = format!(
            "unix:{}/{},server=on",
            ctx.paths.run_folder(slot).display(),
            crate::monitor::MAIN_SOCKET
        );
        let qemu = ctx.paths.qemu.display().to_string();
        crate::processes::stand_in::fake_process(ctx, PID, &[&qemu, "-qmp", &qmp], &[], "");
        for (n, cpu) in (1..).zip(cpus) {
            let task = ctx.processes.join(format!("{PID}/task/{}", PID + n));
            fs::create_dir_all(&task).unwrap();
            fs::write(task.join("status"), format!("Cpus_allowed_list:\t{cpu}\n")).unwrap();
        }
    }

    #[test]
    fn the_larger_l3_is_left_out_while_other_vms_hold_most_of_it() {
        let scratch = crate::testing::Scratch::new();
        let ctx = paired(&scratch, 16, 8);
        let mut machine = Machine::new("win", "Win", "disk", "vars");
        machine.cpu_placement = Placement { entire_cpu: true, automatic: true };
        let all: Vec<u32> = (0..32).collect();
        let mut free = Controller::default();
        free.look(&ctx, &machine, &all).unwrap();
        assert_eq!((free.cache.len(), free.cache_short), (16, false));
        // Fourteen of its sixteen threads are pinned VM threads.
        other_vm(&ctx, &[0, 1, 2, 3, 4, 5, 6, 16, 17, 18, 19, 20, 21, 22]);
        let mut squeezed = Controller::default();
        squeezed.look(&ctx, &machine, &all).unwrap();
        assert_eq!(squeezed.eligible.len(), 18);
        assert!(squeezed.cache.is_empty() && squeezed.cache_short);
        let cache: Vec<u32> = (0..8).chain(16..24).collect();
        assert_eq!(cache_group(&cache, &all, 2), (cache.clone(), false));
        assert_eq!(cache_group(&cache, &all, 17), (Vec::new(), true), "the guest's least cores");
        assert_eq!(cache_group(&cache, &cache, 2), (Vec::new(), false), "no distinct group");
        assert_eq!(cache_group(&[], &all, 2), (Vec::new(), false));
    }
}
