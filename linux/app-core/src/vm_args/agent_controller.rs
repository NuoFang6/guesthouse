//! The virtio-serial controller of a Windows machine. The guest's service takes it as the sign that
//! Windows runs in Guesthouse's VM and not on the PC itself, and starts the agent only while it's
//! there (guest/windows/app/src/controller.rs). It has no port here: the agent is reached through
//! QEMU's network, and the service counts a controller whose driver isn't in.

use super::arguments::words;
use super::{Boot, VmPlan};

/// Beside the plugins' controller at 0x1c and the private link's card at 0x1e, so no device the guest
/// has already seen moves.
const AGENT_CONTROLLER: &str = "virtio-serial-pci,id=agent-serial,bus=pcie.0,addr=0x1d";

impl VmPlan {
    pub(super) fn agent_controller_arguments(&self) -> Vec<String> {
        match self.boot {
            Boot::Install { .. } | Boot::Gpu => words(&["-device", AGENT_CONTROLLER]),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::{Kind, Machine};
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};
    use std::path::PathBuf;

    fn controllers(machine: &Machine, boot: Boot) -> usize {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        VmPlan::new(&context, machine, boot, slots::first(), 0)
            .qemu_arguments()
            .iter()
            .filter(|word| *word == AGENT_CONTROLLER)
            .count()
    }

    /// Without it the guest's agent never starts, and an install waits for it until it gives up.
    #[test]
    fn windows_has_the_controller_its_agent_waits_for_from_the_install_on() {
        let windows = Machine::new("win", "Win", "/m/disk.qcow2", "/m/vars.fd");
        let install = Boot::Install { iso: "/w.iso".into(), answer: PathBuf::from("/m/answer.iso") };
        assert_eq!(controllers(&windows, install), 1);
        assert_eq!(controllers(&windows, Boot::Gpu), 1);
    }

    #[test]
    fn a_plain_machine_has_none() {
        let plain = Machine { kind: Kind::Plain, ..Machine::new("p", "P", "/m/disk.qcow2", "/m/vars.fd") };
        assert_eq!(controllers(&plain, Boot::Plain { iso: String::new() }), 0);
    }
}
