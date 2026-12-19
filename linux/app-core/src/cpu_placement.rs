//! Separate guest topology from host placement. The running VM keeps its vCPU count.
use crate::context::Context;
use crate::host::{cpu_list, vcache_cpus};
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
        effective: None,
    }
}

pub fn facts(context: &Context, machine: &Machine) -> Facts {
    if !Controller::enabled(machine) {
        return Facts::default();
    }
    let mut f = capacities(&context.cpus, &available(context));
    f.effective = vcpu_control::status::<Controller>(context, machine);
    f
}

/// Recompute on each boot. A mixed or restricted CPU set cannot be represented
/// as uniform SMT pairs. Give it one virtual core per allowed logical CPU.
pub(crate) fn topology(context: &Context, machine: &Machine) -> (u32, bool) {
    if !machine.entire_cpu() {
        return (machine.cores, false);
    }
    let allowed = available(context);
    let groups = cores_of(&context.cpus, &allowed);
    let pairs = !groups.is_empty() && groups.iter().all(|g| g.len() == PAIR);
    (allowed.len() as u32, pairs)
}

pub(crate) fn problem(context: &Context, machine: &Machine) -> Option<String> {
    if !machine.entire_cpu() {
        return None;
    }
    let least = crate::limits::cores_range(context, machine).0;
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

#[derive(Default)]
struct Demand {
    previous: Option<u64>,
    quiet: u8,
    busy: u8,
    narrow: bool,
}

impl Demand {
    /// Measure only these vCPU threads. Hysteresis is relative to this machine's
    /// eligible cache group. Discard a stale interval, e.g. across suspend.
    fn sample(&mut self, runtime: Option<u64>, elapsed: Duration, capacity: usize) -> bool {
        let prior = self.previous;
        self.previous = runtime;
        let used = prior.zip(runtime).and_then(|(old, new)| new.checked_sub(old));
        let fresh = (SHORTEST_SAMPLE..=LONGEST_SAMPLE).contains(&elapsed);
        let Some(ns) = used.filter(|_| capacity > 0 && fresh) else {
            *self = Self { previous: runtime, ..Default::default() };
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

#[derive(Default)]
struct Controller {
    demand: Demand,
    eligible: Vec<u32>,
    cache: Vec<u32>,
    refresh: u8,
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
    fn targets(
        &mut self,
        context: &Context,
        machine: &Machine,
        threads: &[Thread<Vec<u32>>],
        elapsed: Duration,
    ) -> Result<(Vec<Vec<u32>>, String), String> {
        let choice = machine.cpu_placement;
        let first = &threads[0].original;
        if threads.iter().any(|t| &t.original != first) {
            return Err("Existing per-thread assignments take precedence".into());
        }
        if self.refresh == 0 || elapsed > LONGEST_SAMPLE {
            let mut eligible = available(context);
            eligible.retain(|cpu| first.contains(cpu));
            if eligible.is_empty() {
                return Err("No eligible host CPUs".into());
            }
            if eligible != self.eligible {
                self.demand = Demand::default();
                self.eligible = eligible;
                let cache = vcache_cpus(&context.cpus);
                self.cache = cache.into_iter().filter(|cpu| self.eligible.contains(cpu)).collect();
                if self.cache.len() == self.eligible.len() {
                    self.cache.clear()
                }
            }
            self.refresh = REFRESH_SAMPLES;
        }
        self.refresh -= 1;
        let runtime = if choice.automatic && !self.cache.is_empty() {
            threads.iter().try_fold(0u64, |sum, t| {
                let line = fs::read_to_string(t.path.join("schedstat")).ok()?;
                sum.checked_add(line.split_whitespace().next()?.parse().ok()?)
            })
        } else {
            None
        };
        let narrow = self.demand.sample(runtime, elapsed, self.cache.len());
        let mask = if narrow { &self.cache } else { &self.eligible };
        let why = if narrow {
            "Larger L3 active"
        } else if choice.automatic && self.cache.is_empty() {
            "No distinct larger L3"
        } else if choice.automatic && runtime.is_none() {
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
        set("0-2,4-5");
        assert_eq!(topology(&ctx, &machine), (5, false));
        fs::write(ctx.cpus.join("online"), "0-2,5").unwrap();
        assert_eq!(topology(&ctx, &machine), (4, false));
        set("0");
        assert!(problem(&ctx, &machine).is_some());
        machine.cpu_placement.entire_cpu = false;
        assert_eq!(topology(&ctx, &machine), (machine.cores, false));
    }
}
