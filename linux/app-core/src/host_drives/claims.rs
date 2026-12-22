//! Checks whether a host drive or partition is mounted, inaccessible, or used by another VM.

use super::system_drive::started_by;
use super::{HostDrive, HostPartition, can_open, cannot_open, is_a_partition, missing, node, not_a_drive};
use crate::context::Context;
use crate::machine::{Drive, Machine, load_all};
use crate::processes::running_machine;
use std::fs;

const STARTS_FROM_IT: &str = "This machine starts from it.";

#[derive(Debug, Clone, Default)]
pub struct OtherMachines {
    pub all: Vec<Machine>,
    pub running: Vec<Machine>,
}

impl OtherMachines {
    pub fn read(context: &Context, current: &Machine) -> Self {
        let (all_machines, _) = load_all(context);
        let all: Vec<Machine> = all_machines.into_iter().filter(|m| m.id != current.id).collect();
        let running = all.iter().filter(|m| running_machine(context, m).is_some()).cloned().collect();
        Self { all, running }
    }

    pub fn from_running(running: &[Machine]) -> Self {
        Self { all: running.to_vec(), running: running.to_vec() }
    }
}

fn capitalize_in_use(reason: &str) -> String {
    let mut chars = reason.chars();
    match chars.next() {
        Some(first) => format!("{}{}.", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

pub fn drive_note(
    _context: &Context,
    drive: &Drive,
    listed: &[HostDrive],
    others: &OtherMachines,
) -> Option<String> {
    let host = listed.iter().find(|h| h.id == drive.id)?;
    if let Some(reason) = host.in_use.as_deref() {
        return Some(capitalize_in_use(reason));
    }
    if let Some(other) = others.running.iter().find(|m| overlaps(drive, &m.drives) || starts_from(m, drive)) {
        return Some(format!("In use by {}, which is running.", other.name));
    }
    starter_note(&drive.id, others)
}

/// Whether the machine starts from this drive, whatever of it is asked about.
fn starts_from(machine: &Machine, drive: &Drive) -> bool {
    machine.system_drive.as_ref().is_some_and(|own| own.id == drive.id)
}

/// The machine that starts from the drive `id`, running or not. It can be in no other.
fn starter_note(id: &str, others: &OtherMachines) -> Option<String> {
    let starts = |machine: &&Machine| machine.system_drive.as_ref().is_some_and(|own| own.id == id);
    others.all.iter().find(starts).map(|other| format!("{} starts from it.", other.name))
}

pub fn why_not_offered(host: &HostDrive, current: &Machine, others: &OtherMachines) -> Option<String> {
    if current.drives.iter().any(|d| d.id == host.id) {
        return Some("This machine has it already.".to_owned());
    }
    if current.system_drive.as_ref().is_some_and(|own| own.id == host.id) {
        return Some(STARTS_FROM_IT.to_owned());
    }
    if let Some(busy) = &host.in_use {
        return Some(capitalize_in_use(busy));
    }
    if let Some(other) = others.running.iter().find(|m| m.drives.iter().any(|d| d.id == host.id)) {
        return Some(format!("In use by {}, which is running.", other.name));
    }
    starter_note(&host.id, others)
}

pub fn why_partition_not_offered(
    host: &HostDrive,
    part: &HostPartition,
    current: &Machine,
    others: &OtherMachines,
) -> Option<String> {
    if current
        .drives
        .iter()
        .any(|d| d.id == host.id && (d.partitions.is_empty() || d.partitions.iter().any(|p| p == &part.uuid)))
    {
        return Some("This machine has it already.".to_owned());
    }
    if current.system_drive.as_ref().is_some_and(|own| own.id == host.id) {
        return Some(STARTS_FROM_IT.to_owned());
    }
    if let Some(busy) = &part.in_use {
        return Some(capitalize_in_use(busy));
    }
    for other in &others.running {
        for attached in &other.drives {
            if attached.id == host.id
                && (attached.partitions.is_empty() || attached.partitions.iter().any(|p| p == &part.uuid))
            {
                return Some(format!("In use by {}, which is running.", other.name));
            }
        }
    }
    starter_note(&host.id, others)
}

pub fn drive_problems(context: &Context, machine: &Machine, others: &OtherMachines) -> Vec<String> {
    let mut problems = Vec::new();
    let listed = super::host_drives(context);
    for drive in &machine.drives {
        if let Some(other) = others.running.iter().find(|m| overlaps(drive, &m.drives)) {
            problems.push(format!("{} is in use by {}, which is running.", drive.title(), other.name));
            continue;
        }
        if let Some(other) = started_by(context, &drive.id, &others.all) {
            problems.push(format!(
                "{} starts from the drive {}. Only one machine can have it.",
                other.name, drive.id
            ));
            continue;
        }
        let path = node(context, drive);
        if !drive.has_valid_id() {
            problems.push(not_a_drive(&drive.id));
            continue;
        }
        let Ok(real) = fs::canonicalize(&path) else {
            problems.push(missing(&drive.id));
            continue;
        };
        if let Some(name) = real.file_name().and_then(|n| n.to_str())
            && context.block_devices.join(name).join("partition").exists()
        {
            problems.push(is_a_partition(&drive.id));
            continue;
        }
        let Some(host) = listed.iter().find(|h| h.id == drive.id) else {
            problems.push(not_a_drive(&drive.id));
            continue;
        };
        if !drive.partitions.is_empty() {
            for uuid in &drive.partitions {
                if let Some(p) = host.partitions.iter().find(|p| &p.uuid == uuid)
                    && let Some(reason) = p.in_use.as_deref()
                {
                    problems.push(format!(
                        "The partition {uuid} of the drive {} is {reason}. Unmount it first.",
                        drive.id
                    ));
                }
            }
        } else if let Some(reason) = host.in_use.as_deref() {
            problems.push(format!("The drive {} is {reason}. Unmount it first.", drive.id));
        }
        if !can_open(context, drive) {
            problems.push(cannot_open(&drive.id));
        }
    }
    problems
}

fn overlaps(drive: &Drive, others: &[Drive]) -> bool {
    others.iter().any(|other| {
        if other.id != drive.id {
            return false;
        }
        if drive.partitions.is_empty() || other.partitions.is_empty() {
            return true;
        }
        drive.partitions.iter().any(|p| other.partitions.contains(p))
    })
}
