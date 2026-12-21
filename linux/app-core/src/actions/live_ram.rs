//! One controller per successful Windows start in the preview build. The task has already
//! reported completion and released its action lock. It has no authority over a replacement VM.
use super::Task;
use crate::live_ram::DEVICE;
use crate::monitor::{Command, ask_same_vm};
use crate::process_stat::Seen;
use crate::processes::running_machine;
use crate::startup_ram::{growth_room, pressure};
use guesthouse_daemon::handover::Part;
use guesthouse_start_checks_core::dynamic_ram::{Controller, Sample};
use serde_json::json;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

const MIB: u64 = 1 << 20;
const TICK: Duration = Duration::from_secs(1);
const REPORT: &str = r#"
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName Microsoft.VisualBasic
$m = New-Object Microsoft.VisualBasic.Devices.ComputerInfo
$m.TotalPhysicalMemory
$m.AvailablePhysicalMemory
$p = Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory -Property PagesOutputPersec,PercentCommittedBytesInUse
$p.PagesOutputPersec
$p.PercentCommittedBytesInUse
"#;

pub(super) struct Boot {
    seen: Seen,
    initial: u32,
    ceiling: u32,
}

pub(super) fn started(task: &Task) -> Option<Boot> {
    let (slot, qemu) = running_machine(task.context, &task.machine)?;
    if slot != task.context.slot.number()
        || !qemu.words.iter().any(|arg| arg.starts_with(DEVICE.as_bytes()))
        || !qemu.words.iter().any(|arg| arg == b"-no-reboot")
    {
        return None;
    }
    Some(Boot {
        seen: qemu.seen,
        initial: qemu.boot_ram_gib()?.checked_mul(1024)?,
        ceiling: qemu.max_ram_gib()?.checked_mul(1024)?,
    })
}

impl Boot {
    fn room(&self, task: &Task, actual: u32) -> Option<u32> {
        let context = task.context;
        let part = Part::Ram;
        let file =
            context.processes.join(self.seen.pid.to_string()).join("fd").join(part.descriptor().to_string());
        if fs::read_link(&file).ok()? != std::path::Path::new(&part.shown_as(context.slot)) {
            return None;
        }
        let metadata = file.metadata().ok()?;
        if !metadata.is_file() || !self.seen.is_alive(context) {
            return None;
        }
        let backed = metadata.blocks().saturating_mul(512);
        let room = growth_room(context, &task.machine, u64::from(actual) * MIB, backed).ok()?;
        u32::try_from(room / MIB).ok()
    }

    fn actual(&self, task: &Task) -> Option<u32> {
        let answer = ask_same_vm(task.context, self.seen, &Command::bare("query-balloon"))?;
        let bytes = answer["actual"].as_u64()?;
        if !bytes.is_multiple_of(MIB) {
            return None;
        }
        u32::try_from(bytes / MIB).ok()
    }

    fn sample(&self, task: &Task, origin: Duration, starting: bool) -> Option<Sample> {
        let context = task.context;
        let actual = self.actual(task)?;
        let report = ask_same_vm(context, self.seen, &Command::bare("query-hv-balloon-status-report"))?;
        let available = u32::try_from(report["available"].as_u64()? / MIB).ok()?;
        let committed = u32::try_from(report["committed"].as_u64()? / MIB).ok()?;
        let text = windows_report(starting, |seconds| {
            self.seen.is_alive(context).then(|| context.ask_guest(&task.machine, REPORT, seconds, None))
        })?;
        let (os_free, paging) = counters(&text, self.initial, actual)?;
        let room = self.room(task, actual)?;
        Some(Sample {
            seconds: task.now().saturating_sub(origin).as_secs(),
            actual,
            available: available.min(os_free),
            committed,
            growth_room: room,
            paging,
            host_busy: room == 0,
            reclaim: 0,
            // Other VMs and outstanding advances already reduce the allowance.
            peer_waiting: false,
        })
    }

    fn send(&self, task: &Task, sample: Sample, target: u32) -> Option<()> {
        let guard = fs::File::open(&task.context.paths.machines).ok()?;
        guard.try_lock().ok()?;
        if self.actual(task)? != sample.actual
            || target > self.ceiling
            || target.saturating_sub(sample.actual) > self.room(task, sample.actual)?
        {
            return None;
        }
        let command = Command::new("balloon", json!({"value":u64::from(target)*MIB}));
        ask_same_vm(task.context, self.seen, &command)?.is_object().then_some(())
    }
}

// The first PowerShell query may time out while Windows is still loading its counters.
// Only retry an empty initial reply. The first complete sample starts the settling period
// and cannot authorize a resize. Never retry a conflicting report or a changed VM.
fn windows_report(starting: bool, mut query: impl FnMut(u64) -> Option<String>) -> Option<String> {
    let text = query(4)?;
    if starting && text.is_empty() { query(12) } else { Some(text) }
}

// The driver can report success before the OS has installed the pages. Allow a small hardware
// reservation. Missing counters and an unconfirmed guest total cannot authorize a reduction.
fn counters(text: &str, initial: u32, actual: u32) -> Option<(u32, bool)> {
    let mut lines = text.lines().map(str::trim);
    let mut next = || lines.next()?.parse::<u64>().ok();
    let total = next()? / MIB;
    let free = next()? / MIB;
    let output = next()?;
    let commit = next()?;
    if total.abs_diff(u64::from(actual)) > 256 || free > total || commit > 100 || lines.next().is_some() {
        return None;
    }
    let busy = output >= 64 || commit >= if initial <= 8192 { 80 } else { 85 };
    Some((u32::try_from(free).ok()?, busy))
}

// Normal polling only reads the host every second. A fall close to the margin
// brings the next guest counter check forward. A fall with plenty left can wait.
fn urgent(previous: u64, free: u64, margin: u64) -> u32 {
    let drop = previous.saturating_sub(free);
    let deficit = margin.saturating_sub(free);
    let request = if drop >= (margin / 4).min(2048 * MIB) && free < margin + 2048 * MIB {
        deficit.max(drop.min(margin + 2048 * MIB - free))
    } else {
        deficit
    };
    request.div_ceil(MIB).min(2048) as u32
}

pub(super) fn watch(task: &Task, boot: Boot) {
    let origin = task.now();
    let mut controller = Controller::default();
    let mut busy_until = 0;
    let mut previous = 0;
    let mut next = 5;
    let mut starting = true;
    while boot.seen.is_alive(task.context) {
        task.sleep(TICK);
        let Ok((free, margin)) = pressure(task.context) else { break };
        let request = urgent(previous, free, margin);
        previous = free;
        if request == 0 && task.now().saturating_sub(origin).as_secs() < next {
            continue;
        }
        let Some(mut sample) = boot.sample(task, origin, starting) else { break };
        starting = false;
        let Ok((current, margin)) = pressure(task.context) else { break };
        sample.reclaim = urgent(free, current, margin)
            .max(request.saturating_sub((current.saturating_sub(free) / MIB).min(2048) as u32));
        previous = current;
        next = sample.seconds.saturating_add(5);
        if sample.paging {
            busy_until = sample.seconds.saturating_add(30);
        }
        sample.paging = sample.seconds < busy_until;
        if let Some(target) = controller.target(boot.initial, boot.ceiling, sample) {
            if boot.send(task, sample, target).is_none() {
                break;
            }
            controller.sent(target, sample.seconds);
        }
        if controller.stopped() {
            break;
        }
    }
}

#[test]
fn linux_pressure_accounts_for_a_sudden_drop_or_a_sustained_deficit() {
    let request = |old: u64, new: u64| urgent(old * MIB, new * MIB, 4096 * MIB);
    assert_eq!(request(9000, 6500), 0);
    assert_eq!(request(7000, 5000), 1144);
    assert_eq!(request(3700, 3700), 396);
    assert_eq!(request(7300, 1700), 2048);
}

#[test]
fn missing_or_conflicting_windows_counters_never_authorize_a_cut() {
    let report =
        |output: u32, commit: u32| format!("{}\r\n{}\r\n{output}\r\n{commit}\r\n", 8105 * MIB, 3700 * MIB);
    assert_eq!(counters(&report(0, 50), 8192, 8192), Some((3700, false)));
    assert_eq!(counters(&report(64, 50), 8192, 8192), Some((3700, true)));
    assert_eq!(counters(&report(0, 80), 8192, 8192), Some((3700, true)));
    assert_eq!(counters(&report(0, 50), 8192, 10240), None);
    assert_eq!(counters("0\n0", 8192, 8192), None);
}

#[test]
fn only_an_empty_first_windows_reply_gets_one_retry() {
    let mut timeouts = Vec::new();
    let reply = windows_report(true, |seconds| {
        timeouts.push(seconds);
        Some(if timeouts.len() == 1 { String::new() } else { "ready".to_owned() })
    });
    assert_eq!(timeouts, [4, 12]);
    assert_eq!(reply.as_deref(), Some("ready"));
    for (starting, reply) in [(false, Some("")), (true, Some("invalid")), (true, None)] {
        let mut calls = 0;
        assert_eq!(
            windows_report(starting, |_| {
                calls += 1;
                reply.map(String::from)
            })
            .as_deref(),
            reply
        );
        assert_eq!(calls, 1);
    }
    let mut calls = 0;
    let empty = windows_report(true, |_| {
        calls += 1;
        Some(String::new())
    });
    assert_eq!(calls, 2);
    assert_eq!(counters(&empty.unwrap(), 6144, 6144), None);
}
