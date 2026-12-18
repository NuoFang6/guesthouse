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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Normal {
    #[default]
    Startup,
    Shared,
    Physical,
}

impl Normal {
    pub const ALL: [Self; 3] = [Self::Startup, Self::Shared, Self::Physical];
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Placement {
    pub smt: bool,
    pub normal: Normal,
    pub prefer_cache: bool,
}
impl Placement {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Facts {
    pub threads: usize,
    pub cores: usize,
    pub pairs: usize,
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
        pairs: groups.iter().filter(|group| group.len() == 2).count(),
        cache: if larger < allowed.len() { larger } else { 0 },
        effective: None,
    }
}

pub fn facts(context: &Context, machine: &Machine) -> Facts {
    let mut f = capacities(&context.cpus, &available(context));
    if Controller::enabled(machine) {
        f.effective = vcpu_control::status::<Controller>(context, machine)
    }
    f
}

/// The saved count stays in cores. Expanding it into vCPUs is a boot option only.
pub(crate) fn problem(context: &Context, machine: &Machine) -> Option<String> {
    let choice = machine.cpu_placement;
    if machine.android() || machine.vcache_pin || (!choice.smt && choice.normal != Normal::Physical) {
        return None;
    }
    let f = capacities(&context.cpus, &available(context));
    let cores = machine.cores as usize;
    if choice.smt && (cores > f.pairs || machine.cores.checked_mul(2).is_none()) {
        return Some(format!(
            "Only {} cores have two available threads. Reduce Cores or turn off guest SMT.",
            f.pairs
        ));
    }
    if choice.normal == Normal::Physical && (choice.smt || cores > f.cores) {
        return Some("One thread per core needs enough separate cores and guest SMT off.".into());
    }
    None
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
        let seconds = elapsed.as_secs_f64();
        let Some(ns) = used.filter(|_| capacity > 0 && (0.5..=3.).contains(&seconds)) else {
            *self = Self { previous: runtime, ..Default::default() };
            return false;
        };
        let fraction = ns as f64 / 1e9 / seconds / capacity as f64;
        self.quiet = if fraction < 0.8 { self.quiet.saturating_add(1) } else { 0 };
        self.busy = if fraction > 0.9 { self.busy.saturating_add(1) } else { 0 };
        if self.quiet >= 8 {
            self.narrow = true
        }
        if self.busy >= 2 {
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
    physical: Vec<u32>,
    mode: Normal,
    refresh: u8,
}

impl Policy for Controller {
    type Value = Vec<u32>;
    const NAME: &'static str = WATCH;
    fn enabled(machine: &Machine) -> bool {
        let choice = machine.cpu_placement;
        !machine.android() && !machine.vcache_pin && (choice.normal != Normal::Startup || choice.prefer_cache)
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
        if self.refresh == 0 || self.mode != choice.normal || elapsed > Duration::from_secs(3) {
            let mut eligible = available(context);
            eligible.retain(|cpu| first.contains(cpu));
            if eligible.is_empty() {
                return Err("No eligible host CPUs".into());
            }
            if eligible != self.eligible || self.mode != choice.normal {
                self.demand = Demand::default();
                self.mode = choice.normal;
                self.eligible = eligible;
                self.physical = cores_of(&context.cpus, &self.eligible)
                    .into_iter()
                    .filter_map(|g| g.first().copied())
                    .collect();
                self.physical.sort_unstable();
                let cache = vcache_cpus(&context.cpus);
                self.cache = cache.into_iter().filter(|cpu| self.normal().contains(cpu)).collect();
                if self.cache.len() == self.normal().len() {
                    self.cache.clear()
                }
            }
            self.refresh = 5;
        }
        self.refresh -= 1;
        if choice.normal == Normal::Physical && threads.len() > self.physical.len() {
            return Err("Not enough separate host cores for these vCPUs".into());
        }
        let runtime = if choice.prefer_cache && !self.cache.is_empty() {
            threads.iter().try_fold(0u64, |sum, t| {
                let line = fs::read_to_string(t.path.join("schedstat")).ok()?;
                sum.checked_add(line.split_whitespace().next()?.parse().ok()?)
            })
        } else {
            None
        };
        let narrow = self.demand.sample(runtime, elapsed, self.cache.len());
        let mask = if narrow {
            &self.cache
        } else if choice.normal == Normal::Startup {
            first
        } else {
            self.normal()
        };
        let why = if narrow {
            "Larger L3 active"
        } else if choice.prefer_cache && self.cache.is_empty() {
            "No distinct larger L3"
        } else if choice.prefer_cache && runtime.is_none() {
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
impl Controller {
    fn normal(&self) -> &Vec<u32> {
        if self.mode == Normal::Physical { &self.physical } else { &self.eligible }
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
            for _ in 0..8 {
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
        let f = capacities(&ctx.cpus, &[0, 1, 2, 5]);
        assert_eq!((f.threads, f.cores, f.pairs), (4, 3, 1));
        let f = capacities(&ctx.cpus, &[0, 1, 2, 4, 5]);
        assert_eq!((f.threads, f.cores, f.pairs), (5, 3, 2));
    }
}
