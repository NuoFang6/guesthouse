//! Moves the vCPUs of a machine that is running. [`crate::vcpu_pin`] places them once, as the machine
//! starts, and nothing moves them after. This is for whoever wants them elsewhere while the guest
//! runs: on the V-Cache cores while a game plays in it and back once it ends, or on cores a person
//! names to try Core Pinning without turning the machine off.
//!
//! The vCPUs go where [`crate::pin_layout`] would put them on the set asked for, a CPU each, in the
//! shape the guest was told at its start: a whole core for each vCPU, or both threads of a core for
//! each two. On a set they don't fit on in that shape, the vCPUs and QEMU's own threads share the
//! whole set, as at a start. `all` puts everything back: on the cores the machine is pinned to if it
//! is, and on every CPU if not.
//!
//! The machine's settings don't change, so its next start is as it would have been.

use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::host::{cpu_list, cpu_numbers, vcache_cpus};
use crate::log::write_log;
use crate::machine::Machine;
use crate::monitor::Command as Qmp;
use crate::pin_cores::preferred_cpus;
use crate::pin_layout::{layout_in_shape, taken_cpus};
use crate::slots;
use crate::tasks::{State, status};
use crate::vcpu_pin::{NO_THREADS, cpu_list_in_order, host_threads, taskset, vcpu_threads};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Where a running machine's vCPUs are to go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// The cores beside the 3D V-Cache.
    VCache,
    /// Every CPU but those, on a CPU that has them.
    Other,
    /// Back where the machine's start puts them.
    All,
    /// These CPUs, as the kernel numbers them.
    Cpus(Vec<u32>),
}

impl Target {
    /// From the word typed: `vcache`, `other`, `all`, or CPUs as the kernel lists them, `0-7,16-23`.
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "vcache" => Some(Self::VCache),
            "other" => Some(Self::Other),
            "all" => Some(Self::All),
            _ => cpus_typed(word).map(Self::Cpus),
        }
    }
}

/// The highest CPU number a typed list may name: the kernel's own limit (`NR_CPUS` at most 8192). A
/// range past it is refused before it is counted out, so `0-4000000000` does not fill the memory.
const LAST_CPU: u32 = 8191;

/// CPUs as `0-7,16-23`, in rising order with none twice. Unlike the kernel's lists, which are read
/// leniently, a word typed by hand is all CPUs or none.
fn cpus_typed(word: &str) -> Option<Vec<u32>> {
    let mut cpus = BTreeSet::new();
    for part in word.split(',') {
        let (first, last) = part.split_once('-').unwrap_or((part, part));
        let (first, last) = (first.parse::<u32>().ok()?, last.parse::<u32>().ok()?);
        if first > last || last > LAST_CPU {
            return None;
        }
        cpus.extend(first..=last);
    }
    Some(cpus.into_iter().collect())
}

/// Where each of a machine's threads runs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Placement {
    /// The CPU of each vCPU, in the guest's order. Empty where the vCPUs share `rest`.
    vcpus: Vec<u32>,
    /// The guest's cores have two threads each, as it was told at its start.
    pairs: bool,
    /// Where QEMU's own threads run, and the vCPUs too where they have no CPU each. Never empty.
    rest: Vec<u32>,
    /// `rest` is every CPU, with nothing pinned.
    unpinned: bool,
}

/// Every CPU this PC's kernel lists, in rising order.
fn every_cpu(root: &Path) -> std::result::Result<Vec<u32>, String> {
    let mut cpus = cpu_numbers(root);
    // The folder's names come in the order of their letters, cpu12 before cpu4.
    cpus.sort_unstable();
    if cpus.is_empty() {
        return Err("this PC's kernel does not list its CPUs".to_owned());
    }
    Ok(cpus)
}

/// The CPUs of `target`; `None` for every CPU.
fn set_of(root: &Path, machine: &Machine, target: &Target) -> std::result::Result<Option<Vec<u32>>, String> {
    let vcache = || {
        let cpus = vcache_cpus(root);
        if cpus.is_empty() {
            return Err("this PC's CPU has no V-Cache cores".to_owned());
        }
        Ok(cpus)
    };
    Ok(match target {
        Target::VCache => Some(vcache()?),
        Target::Other => {
            let vcache = vcache()?;
            Some(every_cpu(root)?.into_iter().filter(|cpu| !vcache.contains(cpu)).collect())
        }
        Target::Cpus(cpus) => {
            let every = every_cpu(root)?;
            if let Some(cpu) = cpus.iter().find(|cpu| !every.contains(cpu)) {
                return Err(format!("this PC has no CPU {cpu}; its CPUs are {}", cpu_list(&every)));
            }
            Some(cpus.clone())
        }
        // A machine pinned to cores goes back on them, and one that isn't, or whose CPU has no cores
        // to pin to any more, back on every CPU.
        Target::All if machine.vcache_pin => Some(preferred_cpus(root)).filter(|cpus| !cpus.is_empty()),
        Target::All => None,
    })
}

/// Where `vcpus` vCPUs in the shape given go for `target`, with `taken` the CPUs other machines'
/// vCPUs have.
fn placement(
    root: &Path,
    machine: &Machine,
    target: &Target,
    vcpus: u32,
    pairs: bool,
    taken: &BTreeSet<u32>,
) -> std::result::Result<Placement, String> {
    let Some(set) = set_of(root, machine, target)? else {
        return Ok(Placement { vcpus: Vec::new(), pairs, rest: every_cpu(root)?, unpinned: true });
    };
    Ok(match layout_in_shape(root, &set, vcpus, taken, pairs) {
        Some(layout) => {
            let mut rest = layout.rest;
            // In order, to be read: the layout lists them by core, `2,18,3,19`.
            rest.sort_unstable();
            Placement { vcpus: layout.vcpus, pairs: layout.pairs, rest, unpinned: false }
        }
        None => Placement { vcpus: Vec::new(), pairs, rest: set, unpinned: false },
    })
}

/// Whether the guest was told its cores have two threads, by the `-smp` QEMU started with.
fn told_pairs(processes: &Path, qemu: u32) -> bool {
    let data = fs::read(processes.join(qemu.to_string()).join("cmdline")).unwrap_or_default();
    let words: Vec<&[u8]> = data.split(|byte| *byte == 0).collect();
    words
        .windows(2)
        .find(|pair| pair[0] == b"-smp")
        .is_some_and(|pair| String::from_utf8_lossy(pair[1]).split(',').any(|part| part == "threads=2"))
}

/// Why a move did not go through.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NotMoved {
    /// Every thread is where it was.
    Nothing(String),
    /// Some threads moved and could not be put back: the machine is neither as it was nor as asked.
    Partly(String),
}

impl From<String> for NotMoved {
    fn from(why: String) -> Self {
        Self::Nothing(why)
    }
}

impl From<&str> for NotMoved {
    fn from(why: &str) -> Self {
        Self::Nothing(why.to_owned())
    }
}

/// The CPUs a thread may run on now, as its status lists them.
fn cpus_now(tasks: &Path, thread: u64) -> Option<String> {
    let status = fs::read_to_string(tasks.join(thread.to_string()).join("status")).ok()?;
    let list = status.lines().find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?.trim();
    (!list.is_empty()).then(|| list.to_owned())
}

/// Puts the threads moved before a failure back on the CPUs they had, the last first, and says so
/// after `why`. A thread that ended meanwhile needs nothing.
fn undone(
    why: String,
    moved: &[(u64, Option<String>)],
    tasks: &Path,
    mover: &mut dyn FnMut(u64, &str) -> bool,
) -> NotMoved {
    if moved.is_empty() {
        return NotMoved::Nothing(why);
    }
    let mut left = Vec::new();
    for (thread, before) in moved.iter().rev() {
        let back = before.as_deref().is_some_and(|cpus| mover(*thread, cpus));
        if !back && tasks.join(thread.to_string()).exists() {
            left.push(*thread);
        }
    }
    if left.is_empty() {
        return NotMoved::Nothing(format!("{why}; the threads moved before it are back where they were"));
    }
    left.reverse();
    let threads: Vec<String> = left.iter().map(u64::to_string).collect();
    let (them, stays) = if left.len() == 1 {
        ("thread", "it stays where it was")
    } else {
        ("threads", "they stay where they were")
    };
    NotMoved::Partly(format!(
        "{why}, and {them} {}, moved before it, could not be put back, so {stays} moved",
        threads.join(", ")
    ))
}

/// Moves each vCPU thread and each of QEMU's own threads as `placement` has them, by `mover`, which
/// says whether the thread moved. One of QEMU's own threads that ended meanwhile, as its workers do,
/// is not a failure, and nor is it left behind: a thread QEMU starts after takes its starter's CPUs.
/// At the first thread that will not move, the ones moved before it go back to the CPUs they had.
fn place(
    placement: &Placement,
    vcpus: &[(usize, u64)],
    own: &[u64],
    tasks: &Path,
    mover: &mut dyn FnMut(u64, &str) -> bool,
) -> std::result::Result<(), NotMoved> {
    let rest = cpu_list(&placement.rest);
    let mut moved: Vec<(u64, Option<String>)> = Vec::new();
    for (index, thread) in vcpus {
        let cpus = placement.vcpus.get(*index).map_or_else(|| rest.clone(), u32::to_string);
        let before = cpus_now(tasks, *thread);
        if !mover(*thread, &cpus) {
            let why =
                format!("taskset could not move vCPU {index}'s thread {thread} to {}", cpus_said(&cpus));
            return Err(undone(why, &moved, tasks, mover));
        }
        moved.push((*thread, before));
    }
    for thread in own {
        let before = cpus_now(tasks, *thread);
        if mover(*thread, &rest) {
            moved.push((*thread, before));
        } else if tasks.join(thread.to_string()).exists() {
            let why = format!("taskset could not move QEMU's thread {thread} to {}", cpus_said(&rest));
            return Err(undone(why, &moved, tasks, mover));
        }
    }
    Ok(())
}

/// `CPU 3`, or `CPUs 8-15,24-31`.
fn cpus_said(cpus: &str) -> String {
    let many = cpus.contains([',', '-']);
    format!("{} {cpus}", if many { "CPUs" } else { "CPU" })
}

/// What the log and the person who asked are told of a move that went through.
fn said(machine: &Machine, placement: &Placement, count: usize) -> String {
    let name = &machine.name;
    let shape = if placement.pairs { "two to a core" } else { "one to a core" };
    let rest = cpu_list(&placement.rest);
    if !placement.vcpus.is_empty() {
        let cpus = cpu_list_in_order(&placement.vcpus);
        return format!(
            "each of {count} vCPUs of {name} has a CPU of its own ({cpus}), {shape}; QEMU's own threads are on {rest}"
        );
    }
    if placement.unpinned {
        return format!(
            "the {count} vCPUs of {name} and QEMU's own threads may run on every CPU again ({rest})"
        );
    }
    format!(
        "the {count} vCPUs of {name} and QEMU's own threads share CPUs {rest}, as they don't fit {shape} there"
    )
}

/// The move in this slot, whose QEMU is `qemu`.
fn moved(
    context: &Context,
    machine: &Machine,
    target: &Target,
    qemu: u32,
    mover: &mut dyn FnMut(u64, &str) -> bool,
) -> std::result::Result<String, NotMoved> {
    let answer = context.ask_monitor(None, &Qmp::bare("query-cpus-fast")).ok_or(NO_THREADS)?;
    let count = answer["return"].as_array().map_or(0, Vec::len);
    if count == 0 {
        return Err(NO_THREADS.into());
    }
    let tasks = context.processes.join(qemu.to_string()).join("task");
    let threads = host_threads(&tasks);
    let vcpus = vcpu_threads(&answer, &threads);
    if vcpus.len() != count {
        return Err(format!("{} of {count} vCPU threads were found", vcpus.len()).into());
    }
    let pairs = told_pairs(&context.processes, qemu);
    let vcpu_count = u32::try_from(count).map_err(|_| NotMoved::from(NO_THREADS))?;
    let placement = placement(&context.cpus, machine, target, vcpu_count, pairs, &taken_cpus(context))?;
    let theirs: BTreeSet<u64> = vcpus.iter().map(|(_, thread)| *thread).collect();
    let own: Vec<u64> = threads.values().copied().filter(|thread| !theirs.contains(thread)).collect();
    place(&placement, &vcpus, &own, &tasks, mover)?;
    Ok(said(machine, &placement, count))
}

/// Moves the vCPUs of `machine`, which must be running, to `target`, and writes what came of it to
/// the log. What it says is what was done.
pub fn move_vcpus(context: &Context, machine: &Machine, target: &Target) -> Result<String> {
    move_vcpus_with(context, machine, target, &mut taskset)
}

/// The same, with `mover` to move each thread.
pub(crate) fn move_vcpus_with(
    context: &Context,
    machine: &Machine,
    target: &Target,
    mover: &mut dyn FnMut(u64, &str) -> bool,
) -> Result<String> {
    let name = &machine.name;
    if !machine.vcache_pin
        && (machine.cpu_placement.prefer_cache
            || machine.cpu_placement.normal != crate::cpu_placement::Normal::Startup)
    {
        return Err(Failure::new(
            "Release CPU placement and cache preference in Hardware before moving vCPUs.",
        ));
    }
    let found = status(context, machine);
    let (Some(slot), Some(qemu)) = (found.slot, found.qemu) else {
        return Err(Failure(format!("{name} is off, so it has no vCPUs to move.")));
    };
    if found.state != State::Running {
        let text = format!("{name} is {}, so wait for it to be running.", found.state.name().to_lowercase());
        return Err(Failure(text));
    }
    let context = Context { slot: slots::number(slot), ..context.clone() };
    let result = moved(&context, machine, target, qemu.pid, mover);
    let line = match &result {
        Ok(said) => format!("pin: {said}"),
        Err(NotMoved::Nothing(why)) => format!("pin: the vCPUs of {name} were not moved: {why}"),
        Err(NotMoved::Partly(why)) => {
            format!(
                "pin: the vCPUs of {name} are partly moved: {why}; move-vcpus with target all restores placement"
            )
        }
    };
    let _ = write_log(&context, &line);
    result.map_err(|not| match not {
        NotMoved::Nothing(why) => Failure(format!("The vCPUs of {name} were not moved: {why}.")),
        NotMoved::Partly(why) => Failure(format!(
            "The vCPUs of {name} are partly moved: {why}. Use move-vcpus with target all to restore placement."
        )),
    })
}

#[cfg(test)]
mod tests;
