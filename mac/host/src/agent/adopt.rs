// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Adopting and watching machines whose QEMU process outlived a previous agent.

use super::{Agent, PID_FILE, ending, id_of, kosm_helpers, lock, pause, webdav};
use crate::process::{self, Pid};
use crate::state::{Event, Status};
use std::fs;
use std::path::Path;
use std::thread;

impl Agent {
    /// Finds machines whose VMM process (`QEMU` or `guesthouse-vmm`) outlived the last agent:
    /// `machine.pid` and start time agree, or a standalone `vmm.pid` + responsive `vmm.sock` is live.
    pub(super) fn adopt_running(&self) {
        let Some(run_root) = self.shared.config.machines.parent().map(|dir| dir.join("Run")) else {
            return;
        };
        let Ok(entries) = fs::read_dir(&run_root) else {
            return;
        };
        for entry in entries.flatten() {
            let run_dir = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let file = run_dir.join(PID_FILE);
            let pid = match process::read_file(&file) {
                Some(pid) if process::is_running(&pid) => pid,
                Some(_) => {
                    let _ = fs::remove_file(&file);
                    match crate::vmm::live_native_pid(&run_dir) {
                        Some(native_pid) => native_pid,
                        None => {
                            // A graphics process left without its VMM is of no use to anyone.
                            self.end_leftover_host(&id_of(&run_dir), &run_dir);
                            self.end_leftover_vdec(&id_of(&run_dir), &run_dir);
                            kosm_helpers::stop_leftovers(&run_dir);
                            webdav::stop_leftover(&run_dir);
                            continue;
                        }
                    }
                }
                None => match crate::vmm::live_native_pid(&run_dir) {
                    Some(native_pid) => native_pid,
                    None => {
                        kosm_helpers::stop_leftovers(&run_dir);
                        webdav::stop_leftover(&run_dir);
                        continue;
                    }
                },
            };
            let id = entry.file_name().to_string_lossy().into_owned();
            eprintln!("guesthouse-agent: {id}: found running again, pid {}", pid.pid);
            let found = ending::Found::now(&run_dir);
            let status = pause::found(&id, &crate::vmm::control_socket_for_run_dir(&run_dir));
            let (run, ticket) = {
                let mut slots = lock(&self.shared.slots);
                let slot = slots.entry(id.clone()).or_default();
                slot.run += 1;
                slot.status = Some(status.clone().unwrap_or(Status::Unresponsive));
                slot.pid = Some(pid.clone());
                (slot.run, slot.ticket)
            };
            if status.is_none() {
                self.recheck_adopted(&id, run, ticket);
            }
            self.adopt_host(&id, run, &run_dir);
            self.adopt_vdec(&id, &run_dir);
            self.adopt_share(&id, &run_dir);
            // A machine found running with sharing allowed and no rmhost is shared now.
            if self.share_state(&id).is_none() && self.shared.config.rmhost.is_some() {
                let agent = self.clone();
                let id = id.clone();
                thread::spawn(move || agent.share_when_ready(&id));
            }
            let agent = self.clone();
            thread::spawn(move || agent.watch_found(&id, run, &pid, &file, &found));
        }
    }

    /// Watches a QEMU that is not our child, by looking for it. The exit status of a process
    /// that is not our child is not ours to know; how it ended is judged from what it left
    /// (`ending::Found`), and said as not known when nothing tells.
    fn watch_found(&self, id: &str, run: u64, pid: &Pid, pid_file: &Path, found: &ending::Found) {
        process::wait_for_exit(pid);
        let _ = fs::remove_file(pid_file);
        let ending = pid_file.parent().map(|run_dir| found.ending(run_dir)).unwrap_or_default();
        self.share_stop(id);
        if let Some(run_dir) = pid_file.parent() {
            self.stop_vdec(id, run_dir);
            kosm_helpers::stop_leftovers(run_dir);
            webdav::stop_leftover(run_dir);
        }
        self.stop_host(id);
        if let Some(run_dir) = pid_file.parent() {
            self.stop_tpm(run_dir);
            crate::throwaway::cleanup_after_stop(&self.shared.config.machines, id, run_dir, true);
        }
        self.apply(id, Some(run), Event::Exited(ending));
    }
}
