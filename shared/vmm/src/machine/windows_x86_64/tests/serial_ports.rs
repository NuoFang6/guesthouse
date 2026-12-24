// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::*;
use crate::os::pipe_tests::{Client, new_name};
use crate::pci::PciBdf;
use crate::virtio::serial::SerialPortSpec;

#[test]
fn a_machine_has_the_serial_ports_that_it_is_given() {
    if WhpPartition::available().is_err() {
        eprintln!("skipped: no hypervisor");
        return;
    }
    let _turn = one_at_a_time();
    let folder = tempfile::tempdir().unwrap();
    let (code, vars) = (folder.path().join("code.fd"), folder.path().join("vars.fd"));
    std::fs::write(&code, [0xf4; 4096]).unwrap();
    std::fs::write(&vars, [0xff; 4096]).unwrap();
    let mut cfg = MachineConfig {
        memory_mb: 64,
        no_net: true,
        code_path: code,
        vars_path: vars,
        ..MachineConfig::default()
    };
    let place = PciBdf::new(0, 0x1d, 0);
    let found = |machine: &WindowsMachine| machine.board.pci_bus.config_read(place, 0, 4);
    assert_eq!(found(&WindowsMachine::new(&cfg).unwrap()), 0xffff_ffff);

    let name = new_name();
    cfg.virtio_serial.ports = vec![SerialPortSpec { name: "a".into(), socket: name.clone().into() }];
    let machine = WindowsMachine::new(&cfg).unwrap();
    assert_eq!(found(&machine), 0x1043_1af4);
    let mut client = Client::connect(&name);
    drop(machine);
    assert_eq!(client.hear(1), None, "the port ends with the machine");
}
