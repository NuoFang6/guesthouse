// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The program itself as the net helper of its own machines on Windows.
#![cfg(windows)]

use std::io::Write;
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Command, Stdio};

use guesthouse_vmm::virtio::NET_HELPER;
use kosm_bus_host::NetHostFwd;
use kosm_bus_host::net::{NetHelperFrameBridge, NetHelperProgram, NetHelperSetup};

const PROGRAM: &str = env!("CARGO_BIN_EXE_guesthouse-vmm");

#[test]
fn the_program_serves_a_network_when_it_is_told_to() {
    let setup = |host_port| NetHelperSetup {
        mac: [0x52, 0x54, 0, 1, 2, 3],
        mtu: 1500,
        host_loopback: false,
        host_only: false,
        host_fwds: vec![NetHostFwd { host_port, guest_port: 80, udp: false }],
    };
    let program = NetHelperProgram { path: PROGRAM.into(), arguments: vec![NET_HELPER.into()] };
    let network = NetHelperFrameBridge::spawn(&program, &setup(0)).unwrap();
    let port = network.bound_ports()[0].0;
    TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    drop(network);
    // It has gone with its owner, and its port with it.
    drop(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap());

    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let refused = NetHelperFrameBridge::spawn(&program, &setup(port)).err().unwrap().to_string();
    assert!(refused.contains(&format!("TCP port {port} can't be forwarded")), "{refused}");
}

/// Somebody who starts it by hand is told, and no network runs.
#[test]
fn a_setup_that_makes_no_sense_is_refused() {
    let mut command = Command::new(PROGRAM);
    let mut child = command.arg(NET_HELPER).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"\x04\0\0\0what").unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let said = String::from_utf8_lossy(&output.stdout);
    assert!(said.starts_with("guesthouse-net-helper: failed"), "{said}");
}
