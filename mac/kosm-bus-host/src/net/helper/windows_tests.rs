// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The net helper as a process of its own: this test program started again, with one test to run.

use super::*;
use crate::net::dhcp_dns::{DHCP_CLIENT_PORT, DHCP_SERVER_PORT, GUEST_IPV4, build_ipv4_udp_frame};
use crate::net::{FramePush, NetHelperFrameBridge};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::process::Command;
use std::time::{Duration, Instant};

const CHILD: &str = "GUESTHOUSE_NET_HELPER_TEST";
const PATIENCE_MS: u32 = 20_000;
const MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x67, 0x68, 0x02];

/// Not a test by itself, but what the others start as the helper.
#[test]
fn the_helper_itself() {
    match std::env::var(CHILD).as_deref() {
        Ok("helper") => {
            // The harness has begun a line, and would complain at its end that nobody reads any more.
            println!();
            std::process::exit(run_net_helper().is_err().into())
        }
        Ok("silent") => std::process::exit(3),
        _ => {}
    }
}

fn command(what: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    let test = "net::helper::tests::the_helper_itself";
    // With more threads, the harness says so after a minute, and ends as nobody reads that.
    command.args(["--exact", test, "--nocapture", "--test-threads=1"]).env(CHILD, what);
    command
}

fn setup() -> NetHelperSetup {
    NetHelperSetup { mac: MAC, mtu: 1500, host_loopback: false, host_only: false, host_fwds: Vec::new() }
}

fn forward(host_port: u16, guest_port: u16, udp: bool) -> NetHostFwd {
    NetHostFwd { host_port, guest_port, udp }
}

fn ready_within(fd: crate::fd::RawFd, patience_ms: u32) -> bool {
    // SAFETY: no memory is passed, and Windows checks the handle.
    unsafe { WaitForSingleObject(fd.handle(), patience_ms) == WAIT_OBJECT_0 }
}

/// The next frame that `wanted` takes, waiting as the card does.
fn next_frame(bridge: &NetHelperFrameBridge, wanted: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let end = Instant::now() + Duration::from_millis(PATIENCE_MS.into());
    let mut frame = Vec::new();
    loop {
        while bridge.recv_frame(&mut frame) {
            if wanted(&frame) {
                return frame;
            }
        }
        assert!(Instant::now() < end, "the frame never came");
        bridge.arm_rx_irq();
        if !bridge.has_rx_frames() {
            assert!(ready_within(bridge.wake_fd().unwrap(), PATIENCE_MS), "the helper never woke anyone");
            assert!(bridge.take_wakes(), "the helper has gone");
        }
    }
}

/// Asks for an address, and gives the options of the offer.
fn ask_for_an_address(bridge: &NetHelperFrameBridge) -> Vec<u8> {
    let mut discover = vec![0u8; 240];
    (discover[0], discover[1], discover[2]) = (1, 1, 6);
    discover[4..8].copy_from_slice(&[9, 8, 7, 6]);
    discover[28..34].copy_from_slice(&MAC);
    discover[236..240].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
    discover.extend([53, 1, 1, 255]);
    let (client, server) = (DHCP_CLIENT_PORT, DHCP_SERVER_PORT);
    let (from, to) = (Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST);
    let everyone = EthernetAddress([0xff; 6]);
    let frame = build_ipv4_udp_frame(EthernetAddress(MAC), everyone, from, to, client, server, 1, &discover);
    assert_eq!(bridge.push_frame(&frame.unwrap()), FramePush::Sent);
    let offer = next_frame(bridge, |frame| frame.len() > 42 + 240 && frame[23] == 17);
    assert_eq!(offer[42 + 4..42 + 8], [9, 8, 7, 6]);
    assert_eq!(offer[42 + 16..42 + 20], GUEST_IPV4.octets());
    offer[42 + 240..].to_vec()
}

#[test]
fn a_setup_and_an_answer_arrive_as_they_were_sent() {
    let handles = SharedHandles { section: 4, wake: 8, tx_doorbell: 12, rx_doorbell: 16, reset: 1 << 40 };
    let setup = NetHelperSetup {
        host_loopback: true,
        host_only: true,
        host_fwds: vec![forward(8080, 80, false), forward(0, 53, true)],
        ..setup()
    };
    let mut bytes = Vec::new();
    write_setup(&mut bytes, &setup, handles).unwrap();
    assert_eq!(read_setup(&mut bytes.as_slice()).unwrap(), (setup, handles));
    assert!(read_setup(&mut &bytes[..bytes.len() - 1]).is_err());
    let read = |text: &str| {
        let bytes = [&(text.len() as u32).to_le_bytes(), text.as_bytes()].concat();
        read_setup(&mut bytes.as_slice()).unwrap_err().to_string()
    };
    assert!(read("mtu=1500 nonsense=1").contains("nonsense=1"));
    assert!(read("tcp=80").contains("tcp=80"));
    assert!(read("mtu=1500").contains("no handles"));
    assert!(read_setup(&mut u32::MAX.to_le_bytes().as_slice()).unwrap_err().to_string().contains("too long"));

    let through = |result| {
        let line = answer_of(&result);
        read_answer(line.strip_prefix(ANSWER).unwrap().strip_suffix('\n').unwrap())
    };
    assert_eq!(through(Ok(vec![(8080, false), (53, true)])).unwrap(), [(8080, false), (53, true)]);
    assert_eq!(through(Ok(Vec::new())).unwrap(), []);
    assert_eq!(through(Err(io::Error::other("two\nlines"))).unwrap_err().to_string(), "two lines");
    assert!(read_answer("ready 80").is_err() && read_answer("hello").is_err());
}

#[test]
fn a_helper_gives_an_address_and_does_so_again_after_a_reset() {
    let bridge = NetHelperFrameBridge::spawn(&mut command("helper"), &setup()).unwrap();
    // The router (3) and the name server (6).
    let options = ask_for_an_address(&bridge);
    for option in [[3, 4, 10, 0, 2, 2], [6, 4, 10, 0, 2, 3]] {
        assert!(options.windows(6).any(|part| part == option), "{options:?}");
    }
    for _ in 0..3 {
        let started = Instant::now();
        bridge.reset();
        assert!(started.elapsed() < Duration::from_secs(5), "the helper answered the reset");
        ask_for_an_address(&bridge);
    }
}

#[test]
fn a_guest_that_only_its_host_may_reach_is_told_of_no_way_out() {
    let setup = NetHelperSetup { host_only: true, ..setup() };
    let bridge = NetHelperFrameBridge::spawn(&mut command("helper"), &setup).unwrap();
    let options = ask_for_an_address(&bridge);
    let mut at = 0;
    while options[at] != 255 {
        assert!(![3, 6].contains(&options[at]), "{options:?}");
        at += 2 + usize::from(options[at + 1]);
    }
}

#[test]
fn a_forward_brings_a_port_of_this_pc_to_the_guest_and_a_taken_one_is_named() {
    let host_fwds = vec![forward(0, 80, false), forward(0, 53, true)];
    let bridge =
        NetHelperFrameBridge::spawn(&mut command("helper"), &NetHelperSetup { host_fwds, ..setup() });
    let bridge = bridge.unwrap();
    let ports = bridge.bound_ports();
    let [(tcp, false), (udp, true)] = ports[..] else { panic!("{ports:?}") };
    assert!(tcp != 0 && udp != 0);

    let _client = TcpStream::connect(("127.0.0.1", tcp)).unwrap();
    let to_port = |frame: &[u8], protocol: u8, port: u16| {
        frame.len() > 40 && frame[23] == protocol && frame[36..38] == port.to_be_bytes()
    };
    let syn = next_frame(&bridge, |frame| to_port(frame, 6, 80));
    assert_eq!((syn[47], &syn[30..34]), (2, &GUEST_IPV4.octets()[..]));
    let sender = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    sender.send_to(b"question", ("127.0.0.1", udp)).unwrap();
    assert_eq!(next_frame(&bridge, |frame| to_port(frame, 17, 53))[42..], *b"question");

    let taken = TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let _holder = TcpListener::bind(("127.0.0.1", taken)).unwrap();
    let setup =
        NetHelperSetup { host_fwds: vec![forward(0, 80, false), forward(taken, 81, false)], ..setup() };
    let refused = NetHelperFrameBridge::spawn(&mut command("helper"), &setup).err().unwrap().to_string();
    assert!(refused.contains(&format!("TCP port {taken}")), "{refused}");
}

#[test]
fn neither_side_outlives_the_other_unnoticed() {
    let bridge = NetHelperFrameBridge::spawn(&mut command("helper"), &setup()).unwrap();
    // A handle of its own, as the bridge's goes with it.
    let process = crate::net::helper_client::tests::copy_of(bridge.helper_process().unwrap());
    assert!(bridge.take_wakes() && !ready_within(process.as_raw_fd(), 0));
    drop(bridge);
    assert!(ready_within(process.as_raw_fd(), 0), "the helper ends with the bridge");

    let bridge = NetHelperFrameBridge::spawn(&mut command("helper"), &setup()).unwrap();
    let process = bridge.helper_process().unwrap();
    crate::net::helper_client::tests::end(process);
    assert!(ready_within(process, PATIENCE_MS));
    assert!(!bridge.take_wakes());
    // It has nobody to wait for.
    let started = Instant::now();
    bridge.reset();
    assert!(started.elapsed() < Duration::from_secs(1));

    let silent = NetHelperFrameBridge::spawn(&mut command("silent"), &setup()).err().unwrap();
    assert!(silent.to_string().contains("without a word"), "{silent}");
    let missing = NetHelperFrameBridge::spawn(&mut Command::new("no-such-program-here"), &setup());
    assert!(missing.err().unwrap().to_string().contains("starting the net helper"));
}
