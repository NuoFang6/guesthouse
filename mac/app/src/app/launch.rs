// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Pending command-line launch actions and handoff from a second app launch.

use super::{App, Op, Tool, actions};
use crate::args::SecondLaunchAsk;

impl App {
    pub(super) fn run_pending_launch_actions(&mut self) {
        if let Some(target) = self.pending_start.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.selected = Some(id.clone());
            self.start_machine(&id);
        }
        if let Some(target) = self.pending_shut_down.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.shutdown_machine(&id);
        }
        if let Some(target) = self.pending_force_off.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.force_off_machine(&id);
        }
        if let Some((machine, program)) = self.pending_osmose.take() {
            actions::apps::shortcuts::launch(self, machine, program);
        }
        if let Some(target) = self.pending_screen.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            self.selected = Some(id.clone());
            self.open_screen(&id);
        }
        if let Some(target) = self.pending_share.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            let rmhost = self.resolved_tool(Tool::Rmhost);
            self.agent.send(Op::Share {
                machine: id,
                on: true,
                pairing: false,
                pairing_seconds: None,
                rmhost,
            });
        }
        if let Some(target) = self.pending_pair.take()
            && let Some(m) = self.entry(&target)
        {
            let id = m.machine.id.clone();
            let rmhost = self.resolved_tool(Tool::Rmhost);
            self.agent.send(Op::Share {
                machine: id,
                on: true,
                pairing: true,
                pairing_seconds: None,
                rmhost,
            });
        }
        if let Some(target) = self.pending_accept.take()
            && let Some(m) = self.entry(&target)
        {
            self.agent.send(Op::PairAccept { machine: m.machine.id.clone() });
        }
        if let Some(target) = self.pending_decline.take()
            && let Some(m) = self.entry(&target)
        {
            self.agent.send(Op::PairDecline { machine: m.machine.id.clone() });
        }
        if let Some(path) = self.pending_import.take() {
            actions::new_machine::chosen_path(self, actions::new_machine::PathFor::ImportBundle, vec![path]);
        }
    }

    pub(super) fn handle_second_launch(&mut self, ask: SecondLaunchAsk) {
        self.shell.activate_app();
        match ask {
            SecondLaunchAsk::Focus => {}
            SecondLaunchAsk::Start(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.selected = Some(id.clone());
                    self.start_machine(&id);
                }
            }
            SecondLaunchAsk::ShutDown(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.shutdown_machine(&id);
                }
            }
            SecondLaunchAsk::ForceOff(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.force_off_machine(&id);
                }
            }
            SecondLaunchAsk::Osmose(machine, program) => {
                actions::apps::shortcuts::launch(self, machine, program)
            }
            SecondLaunchAsk::Screen(name) => {
                if let Some(m) = self.entry(&name) {
                    let id = m.machine.id.clone();
                    self.selected = Some(id.clone());
                    self.open_screen(&id);
                }
            }
            SecondLaunchAsk::Import(path) => {
                self.pending_import = Some(path);
                self.run_pending_launch_actions();
            }
        }
    }
}
