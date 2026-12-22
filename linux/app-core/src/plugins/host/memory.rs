// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! One read-only sample for this machine's approved readers. Guest I/O never holds up the link.
//! Only fixed queries go to the guest, and only counts come back to a plugin.

use super::Host;
use crate::agent::read_token;
use crate::context::Context;
use crate::guest_end::GuestEnd;
use crate::guest_shell::{ShellAnswer, ShellRequest};
use crate::host::{GIB, ram_reading};
use crate::machine::{Kind, Machine};
use crate::processes::Qemu;
use crate::startup_ram::in_cgroup;
use crate::vm_args::ssh_port;
use guesthouse_plugins_core::link::{GuestMemory, HostMemory, MemoryStatus};
use std::fs;
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

const QUERY_SECONDS: u64 = 5;
const REFRESH: Duration = Duration::from_secs(10);
const EXPIRES: Duration = Duration::from_secs(20);
const WINDOWS: &str = r#"$os = Get-CimInstance Win32_OperatingSystem -Property TotalVisibleMemorySize,FreePhysicalMemory -ErrorAction Stop
"$($os.TotalVisibleMemorySize) $($os.FreePhysicalMemory)""#;
const UBUNTU: &str = "grep -E '^(MemTotal|MemAvailable):' /proc/meminfo";

fn windows_bytes(answer: &str) -> Option<(u64, u64)> {
    let mut fields = answer.split_whitespace();
    let total = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    let available = fields.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    (fields.next().is_none() && total > 0 && available <= total).then_some((total, available))
}

fn read_guest(context: &Context, machine: &Machine) -> Option<(u64, u64)> {
    match machine.kind {
        Kind::Windows => {
            // Do not attempt token recovery or pass any part of a plugin packet to the agent.
            let token = read_token(context, machine)?;
            let end = GuestEnd::agent(context, machine, None);
            windows_bytes(&context.agent.ask(&end, &token, WINDOWS, QUERY_SECONDS))
        }
        Kind::Linux => {
            let (key, known_hosts) = machine.ssh_files(context);
            if !key.is_file() || !known_hosts.is_file() {
                return None;
            }
            let request = ShellRequest {
                port: ssh_port(context.slot),
                key: &key,
                known_hosts: &known_hosts,
                accept_new_host: false,
                command: UBUNTU,
                input: &[],
                seconds: QUERY_SECONDS,
            };
            match context.shell.run(&request) {
                ShellAnswer::Ran { status: 0, output } => ram_reading(&output),
                _ => None,
            }
        }
        Kind::Plain => None,
    }
}

struct Sample {
    started: Duration,
    total_bytes: u64,
    available_bytes: u64,
}

#[derive(Default)]
pub(super) struct Readings {
    next: Duration,
    pending: Option<JoinHandle<Option<Sample>>>,
    last: Option<Sample>,
}

impl Readings {
    /// Only collect after the worker has finished, so the link never waits for guest I/O.
    pub(super) fn collect_query(&mut self) {
        if let Some(query) = self.pending.take() {
            self.last = query.join().ok().flatten();
        }
    }

    fn guest(&mut self, context: &Context, machine: &Machine, ceiling: u64) -> Option<GuestMemory> {
        if machine.installing || machine.kind == Kind::Plain {
            return None;
        }
        let now = context.clock.now();
        if self.pending.as_ref().is_some_and(JoinHandle::is_finished) {
            self.collect_query();
        }
        if self.pending.is_none() && now >= self.next {
            self.next = now + REFRESH;
            let (context, machine) = (context.clone(), machine.clone());
            self.pending = Builder::new()
                .spawn(move || {
                    let (total_bytes, available_bytes) = read_guest(&context, &machine)?;
                    Some(Sample { started: now, total_bytes, available_bytes })
                })
                .ok();
        }
        let &Sample { started, total_bytes, available_bytes } = self.last.as_ref()?;
        let age = now.saturating_sub(started);
        if age >= EXPIRES || total_bytes > ceiling {
            return None;
        }
        Some(GuestMemory { total_bytes, available_bytes, age_ms: age.as_millis() as u64 })
    }
}

impl Host<'_> {
    pub(super) fn memory_status(&mut self) -> Result<MemoryStatus, String> {
        let context = self.context;
        let qemu = self
            .seen
            .filter(|(slot, _)| *slot == context.slot.number())
            .and_then(|(_, seen)| Qemu::in_slot(context, seen, &self.machine))
            .ok_or("Could not identify this running machine.")?;
        let boot = qemu
            .boot_ram_gib()
            .filter(|gib| *gib > 0)
            .ok_or("Could not read the starting RAM of this running machine.")?;
        let missing = "Could not read this PC's RAM.";
        let text = fs::read_to_string(&context.meminfo).map_err(|_| missing)?;
        let (total, available) = ram_reading(&text).ok_or(missing)?;
        let (total_bytes, available_bytes) = in_cgroup(context, total, available).map_err(|_| missing)?;
        let boot_bytes = u64::from(boot) * GIB;
        let host = HostMemory { total_bytes, available_bytes, boot_bytes };
        let ceiling = u64::from(qemu.max_ram_gib().unwrap_or(boot)) * GIB;
        let guest = self.memory.guest(context, &self.machine, ceiling);
        Ok(MemoryStatus { host, guest })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::guest_shell::stand_in::ScriptedShell;
    use crate::testing::{Scratch, scratch_context};
    use std::sync::Arc;

    #[test]
    fn only_a_pair_of_physical_memory_counts_is_a_windows_reading() {
        assert_eq!(windows_bytes("2048 0\r\n"), Some((2 << 20, 0)));
        for bad in ["", "ERROR: private", "0 0", "123", "12 13", "2 1 extra", "18446744073709551615 1"] {
            assert_eq!(windows_bytes(bad), None);
        }
    }

    #[test]
    fn linux_needs_both_counts_in_kibibytes() {
        for bad in ["", "1 MB", "2049 kB", "18446744073709551615 kB", "1 kB extra"] {
            assert!(ram_reading(&format!("MemTotal: 2048 kB\nMemAvailable: {bad}")).is_none());
        }
    }

    #[test]
    fn ubuntu_uses_a_known_guest_and_only_its_own_meminfo() {
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        let shell = Arc::new(ScriptedShell::answering(vec![
            ShellAnswer::Ran { status: 0, output: "MemTotal: 4096 kB\nMemAvailable: 1024 kB\n".into() },
            ShellAnswer::TimedOut,
        ]));
        context.shell = shell.clone();
        let mut machine = Machine { kind: Kind::Linux, ..Machine::new("vm", "VM", "/d", "/v") };
        let (key, known) = machine.ssh_files(&context);
        fs::create_dir_all(key.parent().unwrap()).unwrap();
        fs::write(key, "key").unwrap();
        assert_eq!(read_guest(&context, &machine), None);
        assert!(shell.asked().is_empty());
        fs::write(known, "host").unwrap();
        assert_eq!(read_guest(&context, &machine), Some((4 << 20, 1 << 20)));
        assert_eq!(read_guest(&context, &machine), None);
        machine.kind = Kind::Plain;
        assert_eq!(read_guest(&context, &machine), None);
        let asked = shell.asked();
        assert_eq!(asked.len(), 2);
        assert!(asked.iter().all(|a| a.command == UBUNTU && a.input.is_empty()));
    }

    #[test]
    fn expired_and_impossible_readings_stay_out_of_answers() {
        let scratch = Scratch::new();
        let mut context = scratch_context(&scratch);
        context.clock = Arc::new(crate::clock::stand_in::Ticking::default());
        let machine = Machine::new("vm", "VM", "/d", "/v");
        let mut readings = Readings {
            last: Some(Sample { started: Duration::ZERO, total_bytes: 8 * GIB, available_bytes: GIB }),
            next: EXPIRES + REFRESH,
            ..Readings::default()
        };
        assert!(readings.guest(&context, &machine, 4 * GIB).is_none());
        assert!(readings.guest(&context, &machine, 8 * GIB).is_some());
        context.clock.sleep(EXPIRES);
        assert!(readings.guest(&context, &machine, 8 * GIB).is_none());
    }
}
