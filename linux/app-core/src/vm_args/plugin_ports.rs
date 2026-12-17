//! The guest ports of the machine's plugins, as QEMU's words: a forward from a loopback port QEMU picks
//! for each TCP port, on the same network as the agent's, and a virtio-serial device of the plugins'
//! own for the serial ports, in a slot of its own after every other device, so nothing the guest has
//! seen moves. Each serial port's socket is in the run folder, where QEMU listens for the plugins'
//! program. `crate::plugins` says which ports a start has, and hands them out.

use super::arguments::words;
use super::{Boot, VmPlan, picked_port_forward};
use crate::context::Context;
use crate::machine::Machine;
use crate::plugins::{PlannedPort, has_serial_ports, planned_ports};
use guesthouse_plugins_core::PortKind;
use std::collections::BTreeSet;

const PLUGIN_SERIAL_DEVICE: &str = "plugin-serial";
/// Beside the agent's port at 0x1d and the private link's card at 0x1e.
const PLUGIN_SERIAL_SLOT: &str = "0x1c";

/// The ports a start in this boot gives the machine's plugins. A setup gives none, as no plugin runs
/// in one, and only a system with a driver for them gets serial ports.
pub(super) fn plugin_ports_for(context: &Context, machine: &Machine, boot: &Boot) -> Vec<PlannedPort> {
    let tcp = !matches!(boot, Boot::Install { .. } | Boot::UbuntuInstall(_));
    let serial = has_serial_ports(machine)
        && matches!(boot, Boot::Gpu | Boot::Plain { .. } | Boot::OwnLinux { .. } | Boot::Ubuntu(_));
    if !tcp {
        return Vec::new();
    }
    let mut ports = planned_ports(context, machine);
    ports.retain(|planned| planned.port.kind == PortKind::Tcp || serial);
    ports
}

impl VmPlan {
    fn plugin_serial_ports(&self) -> impl Iterator<Item = &PlannedPort> {
        self.plugin_ports.iter().filter(|planned| planned.port.kind == PortKind::Serial)
    }

    /// A forward for each TCP port in the guest a plugin has, from a port QEMU picks.
    pub(super) fn plugin_forwards(&self) -> Vec<String> {
        let guest: BTreeSet<u16> =
            self.plugin_ports.iter().filter_map(|planned| planned.port.guest).collect();
        guest.into_iter().map(picked_port_forward).collect()
    }

    /// The serial ports' sockets in the run folder, which a jail's launcher opens for QEMU.
    pub(super) fn plugin_serial_sockets(&self) -> Vec<String> {
        self.plugin_serial_ports().map(PlannedPort::socket_file).collect()
    }

    pub(super) fn plugin_serial_arguments(&self) -> Vec<String> {
        let mut arguments = Vec::new();
        for planned in self.plugin_serial_ports() {
            if arguments.is_empty() {
                arguments.extend(words(&[
                    "-device",
                    &format!(
                        "virtio-serial-pci,id={PLUGIN_SERIAL_DEVICE},bus=pcie.0,addr={PLUGIN_SERIAL_SLOT}"
                    ),
                ]));
            }
            let chardev = planned.chardev();
            arguments.extend(words(&[
                "-chardev",
                &self.listening_socket(&chardev, &planned.socket_file()),
                "-device",
                &format!(
                    "virtserialport,bus={PLUGIN_SERIAL_DEVICE}.0,chardev={chardev},name={}",
                    planned.port.serial_name(&planned.plugin)
                ),
            ]));
        }
        arguments
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Kind;
    use crate::slots;
    use crate::testing::{Scratch, scratch_context};
    use guesthouse_plugins_core::{MachinePlugins, folder_sha256};

    const MANIFEST: &str = "api = 1\nid = \"echo\"\nname = \"Echo\"\nversion = \"1.0.0\"\nrun = \"external\"\n\
        capabilities = [\"guest-port\"]\n\
        [[guest_port]]\nname = \"control\"\nkind = \"serial\"\n\
        [[guest_port]]\nname = \"bulk\"\nkind = \"tcp\"\nguest = 43241\n";

    fn with_plugin(scratch: &Scratch, machine: &Machine) -> Context {
        let context = scratch_context(scratch);
        machine.save(&context).unwrap();
        scratch.write("download/plugin.toml", MANIFEST);
        let entry = crate::plugins::install(&context, &scratch.path("download")).unwrap();
        let mut record = MachinePlugins::read(&machine.folder(&context));
        record.agree(&entry.manifest, &folder_sha256(&entry.folder).unwrap());
        record.write(&machine.folder(&context)).unwrap();
        context
    }

    fn arguments(context: &Context, machine: &Machine, boot: Boot) -> Vec<String> {
        VmPlan::new(context, machine, boot, slots::first(), 0).qemu_arguments()
    }

    fn windows() -> Machine {
        Machine::new("win", "Win", "/m/disk.qcow2", "/m/vars.fd")
    }

    #[test]
    fn a_plugins_ports_are_a_forward_and_a_serial_port_in_a_slot_of_their_own() {
        let scratch = Scratch::new();
        let machine = windows();
        let context = with_plugin(&scratch, &machine);
        let arguments = arguments(&context, &machine, Boot::Gpu);
        let link = arguments.iter().find(|word| word.contains("hostfwd=tcp:127.0.0.1:0-:8765")).unwrap();
        assert!(link.contains("hostfwd=tcp:127.0.0.1:0-:43241"), "{link}");
        let at = arguments.iter().position(|word| word.contains(PLUGIN_SERIAL_SLOT)).unwrap();
        assert_eq!(arguments[at], "virtio-serial-pci,id=plugin-serial,bus=pcie.0,addr=0x1c");
        let port = arguments.last().unwrap();
        assert!(port.starts_with("virtserialport,bus=plugin-serial.0,chardev=plugin-"), "{port}");
        assert!(port.ends_with(",name=com.ruxn.guesthouse.plugin.echo.control"), "{port}");
        let chardev = &arguments[arguments.len() - 3];
        assert!(chardev.contains(",server=on,wait=off") && chardev.contains("/plugin-"), "{chardev}");
    }

    #[test]
    fn a_setup_has_no_ports_and_macos_no_serial_ones() {
        let scratch = Scratch::new();
        let machine = windows();
        let context = with_plugin(&scratch, &machine);
        let install = Boot::Install { iso: "/iso/win.iso".into(), answer: "/m/answer.iso".into() };
        let none = arguments(&context, &machine, install);
        assert!(!none.iter().any(|word| word.contains("43241") || word.contains(PLUGIN_SERIAL_DEVICE)));
        let mac = Machine { kind: Kind::Plain, opencore: "/m/opencore.qcow2".into(), ..windows() };
        let ports = plugin_ports_for(&context, &mac, &Boot::Plain { iso: String::new() });
        assert_eq!(ports.len(), 1);
        assert_eq!(ports[0].port.kind, PortKind::Tcp);
    }

    #[test]
    fn a_jail_opens_the_serial_ports_sockets_and_ubuntu_has_the_ports_too() {
        let scratch = Scratch::new();
        let machine = windows();
        let context = with_plugin(&scratch, &machine);
        let plan = VmPlan::new(&context, &machine, Boot::Gpu, slots::first(), 0);
        let jail = super::super::QemuJail {
            launcher: "/p/guesthouse-jail".into(),
            namespaces: false,
            qemu_sandbox: false,
            sound_socket: None,
            backing_files: Vec::new(),
        };
        let jailed = VmPlan { jail: Some(jail), sound: None, ..plan };
        let socket = jailed.plugin_serial_sockets().remove(0);
        let fd = jailed.socket_fd(&socket).expect("the launcher opens it");
        let chardev = socket.trim_end_matches(".sock");
        let wanted = format!("socket,id={chardev},fd={fd},server=on,wait=off");
        assert!(jailed.qemu_arguments().contains(&wanted), "{wanted}");

        let ubuntu = Machine { kind: Kind::Linux, ..windows() };
        let boot = Boot::Ubuntu(super::super::UbuntuBoot::NoGpu { reason_file: "/m/reason".into() });
        let arguments = arguments(&context, &ubuntu, boot);
        let nic = arguments.iter().find(|word| word.contains("hostfwd=tcp:127.0.0.1:")).unwrap();
        assert!(nic.contains(",hostfwd=tcp:127.0.0.1:0-:43241"), "{nic}");
        assert!(arguments.last().unwrap().ends_with(",name=com.ruxn.guesthouse.plugin.echo.control"));
    }

    #[test]
    fn a_machine_with_no_plugin_starts_with_the_words_it_always_had() {
        let scratch = Scratch::new();
        let context = scratch_context(&scratch);
        let machine = windows();
        machine.save(&context).unwrap();
        let plan = VmPlan::new(&context, &machine, Boot::Gpu, slots::first(), 0);
        assert!(plan.plugin_ports.is_empty());
        assert!(plan.plugin_serial_arguments().is_empty() && plan.plugin_forwards().is_empty());
    }
}
