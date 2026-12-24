// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! A helper in a jail, started by one process for another one.

use super::*;
use crate::net::dhcp_dns::GW_MAC;
use crate::net::egress::discover_upstream_dns;
use crate::net::switch_port::stand_in::stand_in;
use crate::net::{
    ForOthers, NetHelperHandles, StartedNetHelper, can_listen, start_bridged_helper, start_net_helper,
    start_net_helper_for_others,
};
use guesthouse_jail::windows::{Handles, Jail, Jailed};
use std::ffi::{OsStr, OsString};
use std::os::windows::io::{AsHandle, IntoRawHandle};
use std::ptr::null_mut;
use windows_sys::Win32::System::Console::{
    STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};

const MACHINE: u128 = u128::from_be_bytes(*b"gh_net_test_helm");
/// Where the VMM's side finds its option.
const OPTION: &str = "GH_NET_TEST_HANDLES";
/// What the servers stand behind.
const SERVERS: &str = "servers: ";
/// What the program without a console says before how its starts went.
const STARTED: &str = "started: ";
const PATIENCE: Duration = Duration::from_millis(PATIENCE_MS as u64);

/// The handles as numbers, which is all that is left of them here.
fn numbers(handles: NetHelperHandles) -> String {
    let (handles, option) = handles.into_parts();
    handles.into_iter().for_each(|handle| _ = handle.into_raw_handle());
    option
}

/// The VMM's side in this same process.
fn adopted(handles: NetHelperHandles) -> NetHelperFrameBridge {
    // SAFETY: nothing else has the handles any more.
    let handles = unsafe { NetHelperHandles::from_option(&numbers(handles)) }.unwrap();
    NetHelperFrameBridge::adopt(handles, MAC, 1500).unwrap()
}

/// The process that takes a helper over. It asks for an address twice, and goes as if it had crashed.
pub(super) fn the_vmm_itself() -> ! {
    // SAFETY: the test that started this process gave it the handles for this.
    let handles = unsafe { NetHelperHandles::from_option(&std::env::var(OPTION).unwrap()) }.unwrap();
    let bridge = NetHelperFrameBridge::adopt(handles, MAC, 1500).unwrap();
    ask_for_an_address(&bridge);
    assert!(bridge.reset(|| true));
    ask_for_an_address(&bridge);
    std::process::exit(7)
}

/// A process that says which name servers it finds.
pub(super) fn the_asker_itself() -> ! {
    print!("\n{SERVERS}");
    discover_upstream_dns().iter().for_each(|server| print!("{server} "));
    io::stdout().flush().unwrap();
    std::process::exit(0)
}

/// A process without a console, as the service is, that starts a helper in each way. Its output is only there to say
/// what went wrong.
pub(super) fn the_service_itself() -> ! {
    let mut output = std::fs::File::from(io::stdout().as_handle().try_clone_to_owned().unwrap());
    for standard in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: no memory is passed. What was there stays open.
        assert_ne!(unsafe { SetStdHandle(standard, null_mut()) }, 0);
    }
    let bridge = NetHelperFrameBridge::spawn(&program("helper"), &setup()).map(drop);
    let jailed = start_net_helper(&program("helper"), &setup(), MACHINE + 6).map(drop);
    write!(output, "\n{STARTED}{bridge:?} {jailed:?}").unwrap();
    std::process::exit(0)
}

fn ends_by_itself(helper: &Jailed) -> bool {
    let end = Instant::now() + PATIENCE;
    while helper.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            return false;
        }
        thread::sleep(Duration::from_millis(5));
    }
    true
}

fn to_port(frame: &[u8], protocol: u8, port: u16) -> bool {
    frame.len() > 40 && frame[23] == protocol && frame[36..38] == port.to_be_bytes()
}

/// A datagram of the guest's.
fn datagram(to: Ipv4Addr, from_port: u16, to_port: u16, data: &[u8]) -> Vec<u8> {
    let guest = EthernetAddress(MAC);
    build_ipv4_udp_frame(guest, GW_MAC, GUEST_IPV4, to, from_port, to_port, 1, data).unwrap()
}

#[test]
fn a_helper_in_a_container_serves_who_takes_it_over_and_brings_its_forwards() {
    let host_fwds = vec![forward(0, 53, true), forward(0, 80, false)];
    let setup = NetHelperSetup { host_fwds, ..setup() };
    let StartedNetHelper { helper, ports, for_vmm, .. } =
        start_net_helper(&program("helper"), &setup, MACHINE).unwrap();
    let [(udp, true), (tcp, false)] = ports[..] else { panic!("{ports:?}") };
    assert!(udp != 0 && tcp != 0);
    let bridge = adopted(for_vmm);
    ask_for_an_address(&bridge);

    let _client = TcpStream::connect(("127.0.0.1", tcp)).unwrap();
    next_frame(&bridge, |frame| to_port(frame, 6, 80));
    let sender = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    sender.set_read_timeout(Some(PATIENCE)).unwrap();
    sender.send_to(b"question", ("127.0.0.1", udp)).unwrap();
    let question = next_frame(&bridge, |frame| to_port(frame, 17, 53));
    assert_eq!(question[42..], *b"question");
    let from = Ipv4Addr::new(question[26], question[27], question[28], question[29]);
    let answer = datagram(from, 53, u16::from_be_bytes([question[34], question[35]]), b"answer");
    assert_eq!(bridge.push_frame(&answer), FramePush::Sent);
    let mut heard = [0; 16];
    let (len, _) = sender.recv_from(&mut heard).unwrap();
    assert_eq!(heard[..len], *b"answer");

    assert!(bridge.reset(|| true));
    ask_for_an_address(&bridge);
    assert!(helper.try_wait().unwrap().is_none());
    drop(bridge);
    assert!(ends_by_itself(&helper), "the helper stays without its VMM");
}

/// `127.0.0.2` stands for the addresses that others reach this PC by, as Windows asks the user about its firewall
/// for a test that listens on one of those.
#[test]
fn only_the_forwards_for_others_are_listened_for_where_others_come_from() {
    let for_others = Ipv4Addr::new(127, 0, 0, 2);
    // Below those that Windows picks for the other tests' sockets, of which one could have the same number.
    let first = 20_000 + (std::process::id() % 10_000) as u16;
    let is_free = |port: &u16| can_listen(for_others, *port) && UdpSocket::bind(("127.0.0.1", *port)).is_ok();
    let mut free = (first..).filter(is_free);
    let (open, closed) = (free.next().unwrap(), free.next().unwrap());
    let host_fwds = vec![forward(closed, 22, false), forward(open, 80, false), forward(open, 53, true)];
    let setup = NetHelperSetup { host_fwds, ..setup() };
    assert!(can_listen(for_others, open));
    let others = ForOthers { at: for_others, ports: vec![open] };
    let started = start_net_helper_for_others(&program("helper"), &setup, &others, MACHINE + 8).unwrap();
    assert_eq!(started.ports, [(closed, false), (open, false), (open, true)]);
    let bridge = adopted(started.for_vmm);
    ask_for_an_address(&bridge);

    assert!(!can_listen(for_others, open), "the port has two owners");
    let _client = TcpStream::connect((for_others, open)).unwrap();
    next_frame(&bridge, |frame| to_port(frame, 6, 80));
    assert!(TcpStream::connect((for_others, closed)).is_err(), "SSH is open to others");
    let _client = TcpStream::connect((Ipv4Addr::LOCALHOST, closed)).unwrap();
    next_frame(&bridge, |frame| to_port(frame, 6, 22));
    assert!(
        can_listen(for_others, 0) && UdpSocket::bind((for_others, open)).is_ok(),
        "UDP is for this PC alone"
    );
}

/// A frame of a computer on the network to the guest, or to everybody.
fn from_the_network(to: [u8; 6], says: &[u8]) -> Vec<u8> {
    let rest = [&[0u8; 32][..], says].concat();
    [&to[..], &[2, 0, 0, 0, 0, 9], &[0x08, 0x00], &rest].concat()
}

/// The guest's own card's address is all that it can speak as, and all else about its frames is its own.
#[test]
fn a_bridged_guest_is_on_the_network_itself_and_speaks_as_its_own_card() {
    let (port, network) = stand_in();
    let started = start_bridged_helper(&program("helper"), MAC, 1500, port.as_handle(), MACHINE + 7).unwrap();
    assert!(started.ports.is_empty() && started.helper.container().unwrap().is_some());
    let bridge = adopted(started.for_vmm);

    let of_the_guest =
        |from: [u8; 6], says: &[u8]| [&[0xff; 6][..], &from, &[0x08, 0x00], &[0u8; 46], says].concat();
    for round in 0..3u8 {
        let mine = of_the_guest(MAC, &[round; 100]);
        assert_eq!(bridge.push_frame(&of_the_guest([2, 0, 0, 0, 0, 1], b"as another")), FramePush::Sent);
        assert_eq!(bridge.push_frame(&mine), FramePush::Sent);
        assert_eq!(network.next(|_| true), mine);

        let (for_it, for_all) = (from_the_network(MAC, &[round; 1400]), from_the_network([0xff; 6], b"all"));
        let for_another = from_the_network([2, 0, 0, 0, 0, 1], b"another");
        network.send(&[&for_another, &for_it, &for_all]);
        assert_eq!(next_frame(&bridge, |_| true), for_it);
        assert_eq!(next_frame(&bridge, |_| true), for_all);
        assert!(bridge.reset(|| true));
    }
    assert!(started.helper.try_wait().unwrap().is_none());
    drop(bridge);
    assert!(ends_by_itself(&started.helper), "the helper stays without its VMM");
}

/// The VMM takes the link away then, as it does when a helper crashes.
#[test]
fn a_helper_ends_when_the_switch_takes_its_port_away() {
    let (port, network) = stand_in();
    let started = start_bridged_helper(&program("helper"), MAC, 1500, port.as_handle(), MACHINE + 6).unwrap();
    let bridge = adopted(started.for_vmm);
    drop(network);
    assert!(ends_by_itself(&started.helper), "the helper stays without a network");
    assert!(!bridge.take_wakes());
}

/// Windows keeps every container from what listens on this PC, so this helper has none.
#[test]
fn a_guest_that_may_reach_this_pc_does_so_with_a_jailed_helper_too() {
    let service = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    service.set_read_timeout(Some(PATIENCE)).unwrap();
    let port = service.local_addr().unwrap().port();
    let setup = NetHelperSetup { host_loopback: true, ..setup() };
    let started = start_net_helper(&program("helper"), &setup, MACHINE + 1).unwrap();
    let bridge = adopted(started.for_vmm);
    let gateway = Ipv4Addr::new(10, 0, 2, 2);
    assert_eq!(bridge.push_frame(&datagram(gateway, 4000, port, b"question")), FramePush::Sent);
    let mut heard = [0; 16];
    let (len, from) = service.recv_from(&mut heard).unwrap();
    assert_eq!(heard[..len], *b"question");
    service.send_to(b"answer", from).unwrap();
    assert_eq!(next_frame(&bridge, |frame| to_port(frame, 17, 4000))[42..], *b"answer");
}

/// As the service does it: neither of the two processes could have started the other.
#[test]
fn a_vmm_in_its_container_takes_a_helper_over_by_the_numbers_of_its_handles() {
    let started = start_net_helper(&program("helper"), &setup(), MACHINE + 2).unwrap();
    let (handles, option) = started.for_vmm.into_parts();
    let vmm = program("vmm");
    let arguments: Vec<&OsStr> = vmm.arguments.iter().map(OsString::as_os_str).collect();
    let (mut said, output) = io::pipe().unwrap();
    let standard = Handles {
        stdin: None,
        stdout: Some(output.try_clone().unwrap().into()),
        stderr: Some(output.into()),
    };
    let vmm = Jail::for_machine(MACHINE + 2, 1 << 30)
        .variable(OPTION, option)
        .spawn_with(&vmm.path, &arguments, standard, handles)
        .unwrap();
    let mut heard = String::new();
    said.read_to_string(&mut heard).unwrap();
    assert_eq!(vmm.wait().unwrap(), 7, "{heard}");
    assert!(ends_by_itself(&started.helper), "the helper stays without its VMM");
}

/// A service has none, and what the standard library gives it as its error output is an empty handle.
#[test]
fn a_starter_without_a_console_starts_a_helper_too() {
    let service = program("service");
    let output = std::process::Command::new(&service.path).args(&service.arguments).output().unwrap();
    let said = String::from_utf8_lossy(&output.stdout);
    let started = said.split_once(STARTED).map(|(_, started)| started);
    assert_eq!(started, Some("Ok(()) Ok(())"), "{said}{}", String::from_utf8_lossy(&output.stderr));
}

/// The helper looks them up again when the PC may be in another network, and has nobody else to ask.
#[test]
fn a_jailed_helper_finds_the_same_name_servers_as_the_user() {
    let asker = program("asker");
    let arguments: Vec<&OsStr> = asker.arguments.iter().map(OsString::as_os_str).collect();
    for (jail, in_container) in
        [(Jail::for_network(MACHINE + 4), true), (Jail::for_network_with_this_pc(MACHINE + 5), false)]
    {
        let (mut said, output) = io::pipe().unwrap();
        let standard = Handles { stdin: None, stdout: Some(output.into()), stderr: None };
        let process = jail.spawn_with(&asker.path, &arguments, standard, Vec::new()).unwrap();
        let mut heard = String::new();
        said.read_to_string(&mut heard).unwrap();
        assert_eq!(process.wait().unwrap(), 0, "{heard}");
        let servers = heard.split_once(SERVERS).expect("an answer").1;
        let known: Vec<_> = discover_upstream_dns().iter().map(ToString::to_string).collect();
        let found: Vec<&str> = servers.split_ascii_whitespace().collect();
        // Without a container Windows doesn't tell of one that a router only announces.
        assert!(found.iter().all(|server| known.iter().any(|one| one == server)), "{found:?}, not {known:?}");
        assert!(!found.is_empty() || !known.iter().any(|one| !one.starts_with('[')), "{known:?}");
        assert!(!in_container || found == known, "{found:?}, not {known:?}");
    }
}

#[test]
fn handles_that_make_no_helper_are_refused_and_so_is_another_card() {
    let started = start_net_helper(&program("helper"), &setup(), MACHINE + 3).unwrap();
    let option = numbers(started.for_vmm);
    let words: Vec<&str> = option.split(',').collect();
    let refused = |option: &str| {
        // SAFETY: none of these is one that takes any handle.
        unsafe { NetHelperHandles::from_option(option) }.unwrap_err().to_string()
    };
    assert!(refused(&words[1..].join(",")).contains("section is missing"));
    assert!(refused(&format!("{option},{}", words[2])).contains("is there twice"));
    assert!(refused(&option.replace("reset=", "again=")).contains("names no handle"));
    assert!(refused(&option.replace(words[0], "section=0")).contains("names no handle"));
    assert!(refused("").contains("names no handle"));

    // SAFETY: the first to take them.
    let handles = unsafe { NetHelperHandles::from_option(&option) }.unwrap();
    let another = NetHelperFrameBridge::adopt(handles, [2, 0, 0, 0, 0, 1], 1500).err().unwrap();
    assert!(another.to_string().contains("another MAC address"), "{another}");
    assert!(ends_by_itself(&started.helper), "nobody has the helper any more");
}

/// What another device's viewer needs, with nothing on this PC that another program could send to.
#[test]
fn datagrams_go_to_the_guest_and_back_with_no_port_of_this_pc() {
    let StartedNetHelper { helper, ports, for_vmm, datagrams } =
        start_net_helper(&program("helper"), &setup(), MACHINE + 6).unwrap();
    assert!(ports.is_empty());
    let bridge = adopted(for_vmm);
    ask_for_an_address(&bridge);

    let (one, two) = (datagrams.open(7791).unwrap(), datagrams.open(7791).unwrap());
    let asked = |flow: &crate::net::GuestFlow, data: &[u8]| {
        flow.send(data).unwrap();
        let frame = next_frame(&bridge, |frame| to_port(frame, 17, 7791));
        assert_eq!((&frame[26..30], &frame[42..]), (&[10, 0, 2, 2][..], data));
        u16::from_be_bytes([frame[34], frame[35]])
    };
    let (port_one, port_two) = (asked(&one, b"one"), asked(&two, &[2; 1472]));
    assert_ne!(port_one, port_two);
    assert_eq!(asked(&one, b"again"), port_one);

    let gateway = Ipv4Addr::new(10, 0, 2, 2);
    let answer = |from: u16, to: u16, data: &[u8]| {
        assert_eq!(bridge.push_frame(&datagram(gateway, from, to, data)), FramePush::Sent);
    };
    // From a port that nobody asked, and to one that stands for nobody.
    answer(7792, port_one, b"not asked");
    answer(7791, port_two + 1, b"nobody");
    answer(7791, port_two, b"for two");
    answer(7791, port_one, b"for one");
    assert_eq!(one.recv(PATIENCE).unwrap(), b"for one");
    assert_eq!(two.recv(PATIENCE).unwrap(), b"for two");

    // Once it's over the guest's answer has nowhere to go. The other's comes after it.
    drop(two);
    asked(&one, b"after");
    answer(7791, port_two, b"late");
    answer(7791, port_one, b"still");
    assert_eq!(one.recv(PATIENCE).unwrap(), b"still");

    // The guest's card starts again, and whoever asks goes on.
    assert!(bridge.reset(|| true));
    ask_for_an_address(&bridge);
    let port = asked(&one, b"reset");
    answer(7791, port, b"back");
    assert_eq!(one.recv(PATIENCE).unwrap(), b"back");

    drop(bridge);
    assert!(ends_by_itself(&helper), "the helper stays without its VMM");
    assert_eq!(one.recv(PATIENCE).unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    assert!(datagrams.open(7791).is_err());
}

/// As many as a screen's video at 100 Mbit/s has in a second go through in bursts, and few are lost.
#[test]
fn bursts_of_datagrams_come_back_whole() {
    let StartedNetHelper { helper: _helper, for_vmm, datagrams, .. } =
        start_net_helper(&program("helper"), &setup(), MACHINE + 7).unwrap();
    let bridge = adopted(for_vmm);
    ask_for_an_address(&bridge);
    let flow = datagrams.open(7791).unwrap();
    flow.send(b"hello").unwrap();
    let hello = next_frame(&bridge, |frame| to_port(frame, 17, 7791));
    let port = u16::from_be_bytes([hello[34], hello[35]]);
    let started = Instant::now();
    let mut heard = 0;
    for burst in 0..75u8 {
        for _ in 0..139 {
            let video = datagram(Ipv4Addr::new(10, 0, 2, 2), 7791, port, &[burst; 1200]);
            while bridge.push_frame(&video) != FramePush::Sent {
                thread::yield_now();
            }
        }
        while heard < (usize::from(burst) + 1) * 139 {
            let data = flow.recv(PATIENCE).unwrap();
            assert_eq!(data, [burst; 1200]);
            heard += 1;
        }
    }
    println!("{heard} datagrams in {:?}", started.elapsed());
}
