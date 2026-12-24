// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Machine power actions share the same launch options for start and restart.

use guesthouse_core::rest::ContinueFor;
use guesthouse_core::{store, vmm};

use super::{App, Op, Prefs, Tool, actions};

/// What a start carries beyond the machine (`App::start_inputs`).
struct StartInputs {
    qemu: Option<String>,
    rmhost: Option<String>,
    pvg_host: Option<String>,
    scale: Option<u32>,
    refresh_hz: Option<u16>,
    share_program: Option<String>,
}

impl App {
    pub fn start_machine(&mut self, machine_id: &str) {
        self.start_machine_with(machine_id, Vec::new(), false);
    }

    pub fn start_machine_for_apps(&mut self, machine_id: &str) {
        self.start_machine_with(machine_id, Vec::new(), true);
    }

    /// Starts once memory and disk are judged (`actions::start`), leaving out the checks in
    /// `passed`, which the person said to start without.
    pub fn start_machine_with(
        &mut self,
        machine_id: &str,
        passed: Vec<actions::start::StartCheck>,
        for_apps: bool,
    ) {
        if self.can_start(machine_id) {
            actions::start::check(self, machine_id, passed, for_apps);
        } else {
            actions::apps::cancel(self, machine_id);
        }
    }

    fn can_start(&mut self, machine_id: &str) -> bool {
        let Some(entry) = self.entry(machine_id).cloned() else {
            return false;
        };
        if self.driver_checks.preparing.as_deref() == Some(&entry.machine.id) {
            self.set_toast("Wait until the driver is ready for the next start", false);
            return false;
        }
        if actions::work::refuse(self, &entry.machine.id) {
            return false;
        }
        if entry.state == "paused" {
            self.set_toast("The machine is paused. Choose Continue to resume it.", false);
            return false;
        }
        !entry.is_busy()
    }

    /// Whether machine `id` is off, by the agent's word and by its process: one that runs on while
    /// the agent is away, or that has only just started, is not told of yet.
    pub fn is_off(&self, id: &str) -> bool {
        self.entry(id).is_some_and(|entry| {
            let run = store::run_folder(&self.machines_dir(), &entry.machine.id);
            entry.is_off() && vmm::live_pid(&run).is_none()
        })
    }

    /// Sends the start, the checks done.
    pub fn start_now(&mut self, machine_id: &str, for_apps: bool) {
        actions::drop_questions(self, machine_id);
        let StartInputs { qemu, rmhost, pvg_host, scale, refresh_hz, share_program } =
            self.start_inputs(machine_id);
        self.push_log(format!("Starting machine '{machine_id}'"));
        self.agent.send(Op::Start {
            machine: machine_id.to_owned(),
            qemu,
            rmhost,
            pvg_host,
            scale,
            refresh_hz,
            share_program,
            for_apps,
        });
    }

    /// What a start of `machine_id` carries: the programs and the screen's scale and rate.
    fn start_inputs(&self, machine_id: &str) -> StartInputs {
        let sp = Prefs::machine_screen(self.shell.as_ref(), self.custom_support_dir, machine_id);
        StartInputs {
            qemu: None,
            rmhost: self.resolved_tool(Tool::Rmhost),
            pvg_host: self.resolved_tool(Tool::PvgHost),
            scale: Some(if sp.sharp { 2 } else { 1 }),
            refresh_hz: Some(sp.fixed_refresh_hz.clamp(30, 240) as u16),
            share_program: self.resolved_tool(Tool::Share),
        }
    }

    pub fn pause_machine(&mut self, machine: String) {
        self.agent.send(Op::Pause { machine });
    }

    pub fn continue_machine(&mut self, machine: String) {
        self.agent.send(Op::Continue { machine, for_apps: None });
    }

    pub fn continue_machine_for_apps(&mut self, machine: String) -> u64 {
        self.agent.send(Op::Continue { machine, for_apps: Some(ContinueFor::OpenApp) })
    }

    pub fn shutdown_machine(&mut self, machine_id: &str) {
        self.push_log(format!("Shutting down machine '{machine_id}'"));
        self.agent.send(Op::Shutdown { machine: machine_id.to_string() });
    }

    /// Asks the guest to power off, and the agent starts the machine again once it has, with what
    /// a start carries now.
    pub fn restart_machine(&mut self, machine_id: &str) {
        if self.driver_checks.preparing.as_deref() == Some(machine_id) {
            self.set_toast("Wait until the driver is ready for the next start", false);
            return;
        }
        let StartInputs { qemu, rmhost, pvg_host, scale, refresh_hz, share_program } =
            self.start_inputs(machine_id);
        self.push_log(format!("Restarting machine '{machine_id}'"));
        self.agent.send(Op::Restart {
            machine: machine_id.to_string(),
            qemu,
            rmhost,
            pvg_host,
            scale,
            refresh_hz,
            share_program,
        });
    }

    /// Resets the machine at once (the guest is not asked).
    pub fn force_restart_machine(&mut self, machine_id: &str) {
        self.push_log(format!("Force restarting machine '{machine_id}'"));
        self.agent.send(Op::Reset { machine: machine_id.to_string() });
    }

    pub fn force_off_machine(&mut self, machine_id: &str) {
        self.push_log(format!("Force stopping machine '{machine_id}'"));
        self.agent.send(Op::ForceOff { machine: machine_id.to_string() });
    }
}
