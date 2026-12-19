//! One detached guesthouse-task per opt-in policy and VM. QMP identifies the
//! vCPUs, including in a PID namespace. Never write to the rest of QEMU.
use crate::context::{Context, SLOT_VARIABLE};
use crate::daemon::detached;
use crate::log::write_log;
use crate::machine::{Machine, load};
use crate::monitor::Command as Qmp;
use crate::processes::running_machine;
use crate::slots;
use crate::tasks::TASK_PROGRAM;
use crate::vcpu_pin::{host_threads, vcpu_threads};
use guesthouse_jail::launch::start_time;
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(crate) trait Policy: Default {
    type Value: Clone + Eq;
    const NAME: &'static str;
    fn enabled(machine: &Machine) -> bool;
    fn read(task: &Path) -> Option<Self::Value>;
    fn write(tid: u64, value: &Self::Value) -> bool;
    /// What a thread goes back to at the end, from QEMU's process and what the thread has now. A
    /// killed worker leaves its own values behind, so a policy that can tell otherwise says here.
    fn original(_process: &Path, current: &Self::Value) -> Option<Self::Value> {
        Some(current.clone())
    }
    /// Return the target for each original thread and a short explanation for Hardware.
    fn targets(
        &mut self,
        context: &Context,
        machine: &Machine,
        threads: &[Thread<Self::Value>],
        elapsed: Duration,
    ) -> Result<(Vec<Self::Value>, String), String>;
}

pub(crate) struct Thread<V> {
    pub path: PathBuf,
    tid: u64,
    start: u64,
    pub original: V,
    applied: V,
}

fn stamp(path: &Path) -> Option<u64> {
    start_time(&fs::read_to_string(path.join("stat")).ok()?)
}

pub(crate) fn identify<P: Policy>(context: &Context, pid: u32) -> Option<Vec<Thread<P::Value>>> {
    let process = context.processes.join(pid.to_string());
    let tasks = process.join("task");
    let answer = context.ask_monitor(None, &Qmp::bare("query-cpus-fast"))?;
    let count = answer["return"].as_array()?.len();
    let mut ids = vcpu_threads(&answer, &host_threads(&tasks));
    ids.sort_unstable();
    if count == 0 || ids.len() != count {
        return None;
    }
    let mut seen = BTreeSet::new();
    ids.into_iter()
        .enumerate()
        .map(|(i, (idx, tid))| {
            if i != idx || !seen.insert(tid) || tid == u64::from(pid) {
                return None;
            }
            let path = tasks.join(tid.to_string());
            let start = stamp(&path)?;
            let current = P::read(&path)?;
            let original = P::original(&process, &current)?;
            Some(Thread { path, tid, start, applied: current, original })
        })
        .collect()
}

/// Recheck ownership before every write, including rollback. If another
/// controller changed a thread, leave that thread alone.
fn set<P: Policy>(thread: &mut Thread<P::Value>, value: &P::Value) -> bool {
    if stamp(&thread.path) != Some(thread.start) || P::read(&thread.path).as_ref() != Some(&thread.applied) {
        return false;
    }
    if thread.applied == *value {
        return true;
    }
    if !P::write(thread.tid, value) {
        return false;
    }
    thread.applied = value.clone();
    stamp(&thread.path) == Some(thread.start) && P::read(&thread.path).as_ref() == Some(value)
}

fn restore<P: Policy>(threads: &mut [Thread<P::Value>]) -> Vec<u64> {
    let mut failed = Vec::new();
    for t in threads.iter_mut().rev() {
        if t.applied != t.original && t.path.exists() && !set::<P>(t, &t.original.clone()) {
            failed.push(t.tid);
        }
    }
    failed
}

fn apply<P: Policy>(threads: &mut [Thread<P::Value>], values: &[P::Value]) -> Result<(), String> {
    if threads.len() != values.len() {
        return Err("The vCPU count changed".into());
    }
    for (thread, value) in threads.iter_mut().zip(values) {
        if !set::<P>(thread, value) {
            return Err(format!("Could not verify vCPU thread {}", thread.tid));
        }
    }
    Ok(())
}

fn paths<P: Policy>(context: &Context, slot: u8, pid: u32) -> (PathBuf, PathBuf) {
    let dir = context.notes_folder(Some(slots::number(slot)));
    let name = format!("{}-{pid}", P::NAME);
    (dir.join(format!("{name}.lock")), dir.join(format!("{name}.status")))
}

pub(crate) fn status<P: Policy>(context: &Context, machine: &Machine) -> Option<String> {
    let (slot, qemu) = running_machine(context, machine)?;
    let (lock, file) = paths::<P>(context, slot, qemu.seen.pid);
    let owner = File::open(lock).ok()?;
    if !matches!(owner.try_lock(), Err(fs::TryLockError::WouldBlock)) {
        return None;
    }
    fs::read_to_string(file).ok()
}

pub(crate) fn start<P: Policy>(context: &Context, machine: &Machine) {
    if !P::enabled(machine) {
        return;
    }
    let Some((slot, qemu)) = running_machine(context, machine) else { return };
    let pid = qemu.seen.pid;
    let Some(start) = stamp(&context.processes.join(pid.to_string())) else { return };
    let result = detached(Command::new(context.paths.binary(TASK_PROGRAM)).args([
        P::NAME,
        &machine.id,
        &pid.to_string(),
        &start.to_string(),
    ]))
    .env(SLOT_VARIABLE, slot.to_string())
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn();
    if let Err(e) = result {
        let _ = write_log(context, &format!("{} could not start: {e}", P::NAME));
    }
}

pub(crate) fn watch<P: Policy>(context: &Context, id: &str, args: &[String]) -> Result<(), String> {
    let [pid, born] = args else { return Err("Missing VM identity".into()) };
    let pid = pid.parse::<u32>().map_err(|_| "Invalid VM pid")?;
    let born = born.parse::<u64>().map_err(|_| "Invalid VM start time")?;
    let machine = load(context, id).map_err(|e| e.0)?;
    let (slot, qemu) = running_machine(context, &machine).ok_or("VM stopped")?;
    let root = context.processes.join(pid.to_string());
    if slot != context.slot.number() || pid != qemu.seen.pid || stamp(&root) != Some(born) {
        return Err("VM changed before startup".into());
    }
    let (lock, file) = paths::<P>(context, slot, pid);
    let owner =
        File::options().create(true).truncate(false).write(true).open(&lock).map_err(|e| e.to_string())?;
    match owner.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(()),
        Err(e) => return Err(e.to_string()),
    }
    let _ = fs::remove_file(&file);
    let result = control::<P>(context, &machine, &qemu.seen, &file);
    let _ = fs::remove_file(file);
    let _ = fs::remove_file(lock);
    result
}

fn control<P: Policy>(
    context: &Context,
    machine: &Machine,
    vm: &crate::process_stat::Seen,
    file: &Path,
) -> Result<(), String> {
    let mut policy = P::default();
    let mut attempts = 0;
    let mut threads = loop {
        if !vm.is_alive(context) || !P::enabled(machine) {
            return Ok(());
        }
        if let Some(threads) = identify::<P>(context, vm.pid) {
            break threads;
        }
        attempts += 1;
        if attempts >= 5 {
            return Err("Could not verify every vCPU thread".into());
        }
        context.clock.sleep(Duration::from_secs(1));
    };
    let mut last = Instant::now();
    let mut previous = String::new();
    let result = loop {
        if !vm.is_alive(context) {
            break Ok(());
        }
        let Ok(current) = load(context, &machine.id) else {
            break Err("Machine settings unavailable".into());
        };
        if !P::enabled(&current) {
            break Ok(());
        }
        let now = Instant::now();
        let (values, reason) = match policy.targets(context, &current, &threads, now.duration_since(last)) {
            Ok(next) => next,
            Err(error) => break Err(error),
        };
        last = now;
        if let Err(error) = apply::<P>(&mut threads, &values) {
            break Err(error);
        }
        if previous != reason {
            let _ = write_log(context, &format!("{}: {reason}", P::NAME));
            let _ = fs::write(file, &reason);
            previous = reason;
        }
        context.clock.sleep(Duration::from_secs(1));
    };
    let failed = restore::<P>(&mut threads);
    if !failed.is_empty() {
        return Err(format!("Could not restore vCPU threads {failed:?}"));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    thread_local! { static VALUE: Cell<u32> = const { Cell::new(0) }; }
    #[derive(Default)]
    struct Mock;
    impl Policy for Mock {
        type Value = u32;
        const NAME: &'static str = "test";
        fn enabled(_: &Machine) -> bool {
            true
        }
        fn read(_: &Path) -> Option<u32> {
            Some(VALUE.get())
        }
        fn write(_: u64, value: &u32) -> bool {
            VALUE.set(*value);
            true
        }
        fn targets(
            &mut self,
            _: &Context,
            _: &Machine,
            _: &[Thread<u32>],
            _: Duration,
        ) -> Result<(Vec<u32>, String), String> {
            unreachable!()
        }
    }
    fn original() -> Thread<u32> {
        let path = PathBuf::from("/proc/self");
        Thread { start: stamp(&path).unwrap(), path, tid: 1, original: 0, applied: 0 }
    }
    #[test]
    fn a_changed_thread_identity_stops_a_batch_and_allows_rollback() {
        VALUE.set(0);
        let mut threads = [original(), original()];
        threads[1].start += 1;
        assert!(apply::<Mock>(&mut threads, &[3, 3]).is_err());
        assert_eq!(VALUE.get(), 3);
        assert!(restore::<Mock>(&mut threads).is_empty());
        assert_eq!(VALUE.get(), 0);
    }
    #[test]
    fn rollback_preserves_an_external_change() {
        VALUE.set(0);
        let mut threads = [original()];
        apply::<Mock>(&mut threads, &[3]).unwrap();
        VALUE.set(7);
        assert_eq!(restore::<Mock>(&mut threads), vec![1]);
        assert_eq!(VALUE.get(), 7);
    }
}
