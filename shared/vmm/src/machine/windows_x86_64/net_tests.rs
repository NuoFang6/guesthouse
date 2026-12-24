// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The network of a real Linux guest: its first program asks for an address, takes the one it is given, and
//! moves a disk's contents to and from this test on `127.0.0.1` and `::1`. Nothing leaves this PC.

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::windows::io::IntoRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kosm_bus_host::NetHostFwd;
use kosm_bus_host::net::{NetHelperSetup, StartedNetHelper, start_net_helper};

use super::tests::{
    DISK, GREETING, POWER_OFF, Place, Program, RESTART, all_of, disk_contents, in_a_folder, run_with,
};
use super::{WindowsMachine, net_card};
use crate::hypervisor::whp::WhpResetCause;
use crate::machine::{HypervMode, MachineConfig, NetCard};
use crate::virtio::HelperNetCard;

const PATIENCE: Duration = Duration::from_secs(80);
/// Where the guest listens.
pub(super) const PORT: u16 = 5201;
pub(super) const LISTENS: &str = "guesthouse: the guest listens\n";
const MIB: usize = 1 << 20;
/// How much of the disk goes over IPv6, and over the connection that a restart cuts off.
pub(super) const PART: usize = MIB;

const READ: u32 = 0;
const WRITE: u32 = 1;
const OPEN: u32 = 2;
const CLOSE: u32 = 3;
const SEEK: u32 = 8;
const IOCTL: u32 = 16;
const READV: u32 = 19;
const NANOSLEEP: u32 = 35;
const SENDFILE: u32 = 40;
const SOCKET: u32 = 41;
const CONNECT: u32 = 42;
const ACCEPT: u32 = 43;
const RECVFROM: u32 = 45;
const SENDMSG: u32 = 46;
const SHUTDOWN: u32 = 48;
const BIND: u32 = 49;
const LISTEN: u32 = 50;
const SETSOCKOPT: u32 = 54;
const FSYNC: u32 = 74;
const MOUNT: u32 = 165;
const REBOOT: u32 = 169;

const INET: u64 = 2;
const INET6: u64 = 10;
const STREAM: u64 = 1;
const DATAGRAM: u64 = 2;
const NONBLOCKING: u64 = 0x800;
const WAIT_FOR_ALL: u64 = 0x100;

// 0 to 2 are the console, and a new file has the lowest number that is free.
const FROM: u64 = 3;
const TO: u64 = 4;
const FIRST: u64 = 5;
const SECOND: u64 = 6;

fn ipv4(port: u16, address: Ipv4Addr) -> [u8; 16] {
    let mut raw = [0u8; 16];
    raw[0] = INET as u8;
    raw[2..4].copy_from_slice(&port.to_be_bytes());
    raw[4..8].copy_from_slice(&address.octets());
    raw
}

/// The program of a guest, in steps.
#[derive(Default)]
pub(super) struct Guest(Program);

impl Guest {
    /// With both disks open and an address from the network.
    pub(super) fn new() -> Self {
        let mut guest = Self::default();
        let program = &mut guest.0;
        let (devices, folder) = (program.text("devtmpfs"), program.text("/dev"));
        let (from, to) = (program.text("/dev/vda"), program.text("/dev/nvme0n1"));
        program.call(MOUNT, &[devices, folder, devices, 0, 0]);
        program.call(OPEN, &[from, 0]);
        program.call(OPEN, &[to, 2]);
        guest.ask_for_an_address();
        guest
    }

    /// A list of pieces of memory, as the calls that take several want it.
    fn pieces(&mut self, pieces: &[(u64, usize)]) -> u64 {
        let raw: Vec<u8> =
            pieces.iter().flat_map(|&(at, len)| [at, len as u64]).flat_map(u64::to_le_bytes).collect();
        self.0.bytes(&raw)
    }

    /// DHCP. The address goes from the server's answer to the card and to the request without this program
    /// knowing it, and there is none if no answer comes.
    fn ask_for_an_address(&mut self) {
        const SET_FLAGS: u64 = 0x8914;
        const SET_ADDRESS: u64 = 0x8916;
        const SET_MASK: u64 = 0x891c;
        const ADD_ROUTE: u64 = 0x890b;
        /// Broadcast, and to this card only.
        const OPTIONS: [u64; 2] = [6, 25];
        let gateway = Ipv4Addr::new(10, 0, 2, 2);

        let card = |rest: &[u8]| {
            let mut raw = [0u8; 40];
            raw[..4].copy_from_slice(b"eth0");
            raw[16..16 + rest.len()].copy_from_slice(rest);
            raw
        };
        let up = self.0.bytes(&card(&[0x41, 0]));
        let address = self.0.bytes(&card(&ipv4(0, Ipv4Addr::UNSPECIFIED)));
        let given = address + 20;
        let mask = self.0.bytes(&card(&ipv4(0, Ipv4Addr::new(255, 255, 255, 0))));
        let mut route = [0u8; 120];
        for (at, address) in [(8, Ipv4Addr::UNSPECIFIED), (24, gateway), (40, Ipv4Addr::UNSPECIFIED)] {
            route[at..at + 16].copy_from_slice(&ipv4(0, address));
        }
        route[56] = 3; // It is up, and goes by a gateway.
        let route = self.0.bytes(&route);

        let on = self.0.bytes(&1u32.to_le_bytes());
        let name = self.0.text("eth0");
        let client = self.0.bytes(&ipv4(68, Ipv4Addr::UNSPECIFIED));
        let everyone = self.0.bytes(&ipv4(67, Ipv4Addr::BROADCAST));
        self.0.call(SOCKET, &[INET, DATAGRAM, 0]);
        self.0.call(IOCTL, &[FIRST, SET_FLAGS, up]);
        self.0.call(SETSOCKOPT, &[FIRST, 1, OPTIONS[0], on, 4]);
        self.0.call(SETSOCKOPT, &[FIRST, 1, OPTIONS[1], name, 5]);
        self.0.call(BIND, &[FIRST, client, 16]);
        self.sleep(Duration::from_millis(100));

        let mut question = [0u8; 240];
        question[..8].copy_from_slice(&[1, 1, 6, 0, 0x67, 0x68, 0x76, 0x6d]);
        question[10] = 0x80; // The answer is to go to everyone, as this guest has no address yet.
        question[28..34].copy_from_slice(&MachineConfig::default().mac);
        question[236..].copy_from_slice(&[0x63, 0x82, 0x53, 0x63]);
        let question = (self.0.bytes(&question), 240);
        let discover = (self.0.bytes(&[53, 1, 1, 255]), 4);
        let request = (self.0.bytes(&[53, 1, 3, 54, 4, 10, 0, 2, 2, 50, 4]), 11);
        let end = (self.0.bytes(&[255]), 1);
        // The answer has the address behind its first 16 bytes.
        let answer = self.pieces(&[(Program::ROOM, 16), (given, 4), (Program::ROOM + 16, 1500)]);
        for (pieces, count) in
            [(self.pieces(&[question, discover]), 2), (self.pieces(&[question, request, (given, 4), end]), 4)]
        {
            let message: Vec<u8> =
                [everyone, 16, pieces, count, 0, 0, 0].iter().flat_map(|n: &u64| n.to_le_bytes()).collect();
            let message = self.0.bytes(&message);
            self.0.call(SENDMSG, &[FIRST, message, 0]);
            self.0.call(READV, &[FIRST, answer, 3]);
        }
        self.0.call(IOCTL, &[FIRST, SET_ADDRESS, address]);
        self.0.call(IOCTL, &[FIRST, SET_MASK, mask]);
        self.0.call(IOCTL, &[FIRST, ADD_ROUTE, route]);
        self.0.call(CLOSE, &[FIRST]);
    }

    fn sleep(&mut self, time: Duration) {
        let raw: Vec<u8> = [time.as_secs(), time.subsec_nanos().into()].map(u64::to_le_bytes).concat();
        let time = self.0.bytes(&raw);
        self.0.call(NANOSLEEP, &[time, 0]);
    }

    fn say(&mut self, text: &str) {
        let at = self.0.text(text);
        self.0.call(WRITE, &[1, at, text.len() as u64]);
    }

    /// Sends the first disk to a server, and writes what comes back to the second one.
    fn send_the_disk_and_take_it_back(&mut self, port: u16) {
        let server = self.0.bytes(&ipv4(port, Ipv4Addr::new(10, 0, 2, 2)));
        self.0.call(SOCKET, &[INET, STREAM, 0]);
        self.0.call(CONNECT, &[FIRST, server, 16]);
        self.0.call(SENDFILE, &[FIRST, FROM, 0, DISK as u64]);
        self.0.call(SHUTDOWN, &[FIRST, 1]);
        self.0.call(RECVFROM, &[FIRST, Program::ROOM, DISK as u64, WAIT_FOR_ALL, 0]);
        self.0.call(CLOSE, &[FIRST]);
        self.0.call(WRITE, &[TO, Program::ROOM, DISK as u64]);
        self.0.call(FSYNC, &[TO]);
    }

    /// Sends the first [`PART`] of the disk over IPv6, from an address the guest made itself.
    fn send_a_part_over_ipv6(&mut self, port: u16) {
        let mut server = [0u8; 28];
        server[0] = INET6 as u8;
        server[2..4].copy_from_slice(&port.to_be_bytes());
        server[8..24].copy_from_slice(&Ipv6Addr::new(0xfd00, 0x10, 0, 2, 0, 0, 0, 2).octets());
        let server = self.0.bytes(&server);
        // It asks around first whether somebody has that address already.
        self.sleep(Duration::from_secs(4));
        self.0.call(SOCKET, &[INET6, STREAM, 0]);
        self.0.call(CONNECT, &[FIRST, server, 28]);
        self.0.call(SEEK, &[FROM, 0, 0]);
        self.0.call(SENDFILE, &[FIRST, FROM, 0, PART as u64]);
        self.0.call(CLOSE, &[FIRST]);
    }

    /// Copies the first disk to the second.
    pub(super) fn copy_the_disk(&mut self) {
        self.0.call(SENDFILE, &[TO, FROM, 0, DISK as u64]);
        self.0.call(FSYNC, &[TO]);
    }

    /// Listens on [`PORT`] with [`FIRST`].
    pub(super) fn listen(&mut self) {
        let here = self.0.bytes(&ipv4(PORT, Ipv4Addr::UNSPECIFIED));
        self.0.call(SOCKET, &[INET, STREAM, 0]);
        self.0.call(BIND, &[FIRST, here, 16]);
        self.0.call(LISTEN, &[FIRST, 1]);
        self.say(LISTENS);
    }

    /// Takes a connection, all of `size` from it, and sends that back.
    pub(super) fn answer(&mut self, size: usize) {
        self.0.call(ACCEPT, &[FIRST, 0, 0]);
        self.0.call(RECVFROM, &[SECOND, Program::ROOM, size as u64, WAIT_FOR_ALL, 0]);
        self.0.call(WRITE, &[SECOND, Program::ROOM, size as u64]);
    }

    /// Takes a connection, and sends the first disk on it again and again. It never ends by itself.
    pub(super) fn sends_for_ever(mut self) -> Vec<u8> {
        self.0.call(ACCEPT, &[FIRST, 0, 0]);
        let again = self.0.here();
        self.0.call(SEEK, &[FROM, 0, 0]);
        self.0.call(SENDFILE, &[SECOND, FROM, 0, DISK as u64]);
        self.0.jump(again);
        self.0.elf()
    }

    /// Lets the other side close the connection first.
    pub(super) fn hang_up(&mut self) {
        self.0.call(READ, &[SECOND, Program::ROOM, 1]);
        self.0.call(CLOSE, &[SECOND]);
    }

    pub(super) fn end(mut self, how: u64) -> Vec<u8> {
        self.say(GREETING);
        self.0.call(REBOOT, &[0xfee1_dead, 672_274_793, how]);
        self.0.elf()
    }
}

/// Time for the guest to get somewhere. It begins anew with each word on the console, as a guest on a busy PC is slow
/// and not silent.
struct Waiting<'a> {
    machine: &'a WindowsMachine,
    console: &'a File,
    said: u64,
    since: Instant,
}

impl<'a> Waiting<'a> {
    fn for_the(machine: &'a WindowsMachine, console: &'a File) -> Self {
        Self { machine, console, said: 0, since: Instant::now() }
    }

    fn goes_on(&mut self) -> bool {
        let said = self.console.metadata().unwrap().len();
        if said != self.said {
            (self.said, self.since) = (said, Instant::now());
        }
        self.since.elapsed() < PATIENCE && self.machine.vcpus.status().exit_reason.is_none()
    }
}

/// Waits until the guest has said `text` as many times as `count`.
fn hear(machine: &WindowsMachine, console: &File, text: &str, count: usize) {
    let mut waiting = Waiting::for_the(machine, console);
    loop {
        let log = all_of(console);
        let log = String::from_utf8_lossy(&log);
        if log.matches(text.trim_end()).count() >= count {
            return;
        }
        assert!(waiting.goes_on(), "never heard {text:?}\n{log}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn listener(address: SocketAddr) -> (TcpListener, u16) {
    let listener = TcpListener::bind(address).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

fn accept(listener: &TcpListener, machine: &WindowsMachine, console: &File) -> (TcpStream, SocketAddr) {
    listener.set_nonblocking(true).unwrap();
    let mut waiting = Waiting::for_the(machine, console);
    loop {
        match listener.accept() {
            Ok((stream, from)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(PATIENCE)).unwrap();
                stream.set_write_timeout(Some(PATIENCE)).unwrap();
                return (stream, from);
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock && waiting.goes_on() => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => panic!("the guest never came: {err}"),
        }
    }
}

/// What was read from a connection to one of the test's listeners. A failure says who was at the other end, as
/// that needn't have been the guest, and what the guest has said.
fn came<T>(read: io::Result<T>, from: SocketAddr, console: &File) -> T {
    read.unwrap_or_else(|err| {
        panic!("reading from {from}: {err:?}\n{}", String::from_utf8_lossy(&all_of(console)))
    })
}

pub(super) fn connect(port: u16) -> TcpStream {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    stream.set_write_timeout(Some(PATIENCE)).unwrap();
    stream
}

fn mbit(bytes: usize, time: Duration) -> f64 {
    bytes as f64 * 8.0 / time.as_secs_f64() / 1e6
}

fn forward_and(card: NetCard, host_loopback: bool) -> impl FnOnce(&mut MachineConfig) {
    move |cfg| {
        cfg.net_card = card;
        if card == NetCard::HyperV {
            cfg.hyperv = HypervMode::On;
        }
        cfg.hostfwds = vec![NetHostFwd { host_port: 0, guest_port: PORT, udp: false }];
        cfg.net_host_loopback = host_loopback;
    }
}

fn forwarded_port(machine: &WindowsMachine) -> u16 {
    machine.net_card.as_ref().unwrap().bound_ports()[0].0
}

/// Sends `data` and reads as much again, on two threads. Says how long each way took.
pub(super) fn there_and_back(stream: &TcpStream, data: &[u8]) -> (Duration, Duration) {
    let mut back = vec![0u8; data.len()];
    let started = Instant::now();
    let there = thread::scope(|scope| {
        scope.spawn(|| (&*stream).write_all(data).unwrap());
        // The guest sends nothing before it has everything.
        (&*stream).read_exact(&mut back[..1]).unwrap();
        let there = started.elapsed();
        (&*stream).read_exact(&mut back[1..]).unwrap();
        there
    });
    assert!(back == data, "it came back changed");
    (there, started.elapsed() - there)
}

#[test]
fn linux_gets_an_address_and_moves_a_disk_both_ways_through_a_pause_and_a_restart() {
    in_a_folder(|place| a_disk_goes_both_ways(place, NetCard::Virtio));
}

/// With the driver that the kernel has for Hyper-V's card, on our VMBus.
#[test]
fn linux_does_the_same_with_hyper_v_s_card() {
    in_a_folder(|place| a_disk_goes_both_ways(place, NetCard::HyperV));
}

fn a_disk_goes_both_ways(place: Place, card: NetCard) {
    let data = disk_contents();
    let (server, port) = listener((Ipv4Addr::LOCALHOST, 0).into());
    let (server_v6, port_v6) = listener((Ipv6Addr::LOCALHOST, 0).into());

    let mut first = Guest::new();
    first.send_the_disk_and_take_it_back(port);
    first.send_a_part_over_ipv6(port_v6);
    first.listen();
    first.answer(PART);
    // It restarts once the test has what it sent.
    first.0.call(READ, &[SECOND, Program::ROOM, 1]);
    let mut second = Guest::new();
    second.listen();
    for _ in 0..2 {
        second.answer(DISK);
        second.hang_up();
    }

    let mut left = None;
    let programs = [first.end(RESTART), second.end(POWER_OFF)];
    run_with(place, forward_and(card, true), &programs, |machine, console| {
        if let Some(net_card::NetCard::HyperV(card)) = &machine.net_card {
            left = Some(Arc::downgrade(card));
        }
        let (mut stream, from) = accept(&server, machine, console);
        let mut got = vec![0u8; DISK];
        came(stream.read_exact(&mut got[..1]), from, console);
        let started = Instant::now();
        came(stream.read_exact(&mut got[1..]), from, console);
        let took = started.elapsed();
        assert_eq!(came(stream.read(&mut [0]), from, console), 0, "the guest has sent all it had");
        assert!(got == data, "the disk came changed");
        stream.write_all(&got).unwrap();
        drop(stream);
        eprintln!("{card:?}, guest to a server on 127.0.0.1: {:.0} Mbit/s", mbit(DISK, took));

        let mut over_v6 = Vec::new();
        let (mut stream, from) = accept(&server_v6, machine, console);
        came(stream.read_to_end(&mut over_v6), from, console);
        assert!(over_v6 == data[..PART], "{} bytes came over IPv6", over_v6.len());

        // The guest restarts with this connection open.
        hear(machine, console, LISTENS, 1);
        let mut cut_off = connect(forwarded_port(machine));
        there_and_back(&cut_off, &data[..PART]);
        cut_off.write_all(&[1]).unwrap();
        let end = cut_off.read(&mut [0]);
        let gone =
            matches!(&end, Ok(0)) || end.as_ref().is_err_and(|e| e.kind() == ErrorKind::ConnectionReset);
        assert!(gone, "{end:?}");

        hear(machine, console, LISTENS, 2);
        let whole = connect(forwarded_port(machine));
        let (there, back) = there_and_back(&whole, &data);
        let (there, back) = (mbit(DISK, there), mbit(DISK, back));
        eprintln!(
            "{card:?}, through a forwarded port: {there:.0} Mbit/s to the guest, {back:.0} Mbit/s back"
        );
        whole.shutdown(Shutdown::Write).unwrap();

        pause_midway(machine, &connect(forwarded_port(machine)), &data);
    });
    assert!(left.is_none_or(|card| card.upgrade().is_none()), "the card is still there without its machine");
}

/// The guest's kernel cuts these up for its card, and the ones for it come cut up too.
#[test]
fn linux_sends_and_gets_datagrams_that_are_longer_than_its_card_takes() {
    for card in [NetCard::Virtio, NetCard::HyperV] {
        in_a_folder(|place| long_datagrams(place, card));
    }
}

fn long_datagrams(place: Place, card: NetCard) {
    const LEN: usize = 8000;
    let data = disk_contents();
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    server.set_read_timeout(Some(PATIENCE)).unwrap();
    let mut guest = Guest::new();
    guest.copy_the_disk();
    let address = guest.0.bytes(&ipv4(server.local_addr().unwrap().port(), Ipv4Addr::new(10, 0, 2, 2)));
    let back = Program::ROOM + PART as u64;
    guest.0.call(SEEK, &[FROM, 0, 0]);
    guest.0.call(READ, &[FROM, Program::ROOM, LEN as u64]);
    guest.0.call(SOCKET, &[INET, DATAGRAM, 0]);
    guest.0.call(CONNECT, &[FIRST, address, 16]);
    guest.0.call(WRITE, &[FIRST, Program::ROOM, LEN as u64]);
    // What the guest got is what it sends the second time.
    guest.0.call(READ, &[FIRST, back, LEN as u64]);
    guest.0.call(WRITE, &[FIRST, back, LEN as u64]);
    // Before the machine is switched off, this has to be out of the card.
    guest.sleep(Duration::from_millis(500));
    run_with(place, forward_and(card, true), &[guest.end(POWER_OFF)], |_, _| {
        for again in [false, true] {
            let mut got = vec![0u8; 2 * LEN];
            let (len, from) = server.recv_from(&mut got).expect("a datagram");
            assert!(got[..len] == data[..LEN], "{len} bytes came changed, again {again}");
            server.send_to(&got[..len], from).unwrap();
        }
    });
}

/// The host resets the machine while frames come in, and the guest had no chance to close anything. None of them
/// may be written into the RAM of the next guest.
#[test]
fn a_reset_in_the_middle_of_the_traffic_leaves_the_next_guest_alone() {
    for card in [NetCard::Virtio, NetCard::HyperV] {
        in_a_folder(|place| reset_midway(place, card));
    }
}

fn reset_midway(place: Place, card: NetCard) {
    // Many times what arrives before the reset.
    const READS: usize = 40;
    let data = disk_contents();
    let mut first = Guest::new();
    first.say(GREETING);
    first.listen();
    first.0.call(ACCEPT, &[FIRST, 0, 0]);
    for _ in 0..READS {
        first.0.call(RECVFROM, &[SECOND, Program::ROOM, DISK as u64, WAIT_FOR_ALL, 0]);
    }
    let mut second = Guest::new();
    second.0.call(SENDFILE, &[TO, FROM, 0, DISK as u64]);
    second.0.call(FSYNC, &[TO]);
    second.listen();
    second.answer(DISK);
    second.hang_up();
    let programs = [first.0.elf(), second.end(POWER_OFF)];
    run_with(place, forward_and(card, false), &programs, |machine, console| {
        hear(machine, console, LISTENS, 1);
        let stream = connect(forwarded_port(machine));
        let sent = AtomicUsize::new(0);
        thread::scope(|scope| {
            scope.spawn(|| {
                while (&stream).write_all(&data).is_ok() {
                    sent.fetch_add(1, Ordering::Relaxed);
                }
            });
            let end = Instant::now() + PATIENCE;
            while sent.load(Ordering::Relaxed) < 4 {
                assert!(Instant::now() < end, "the guest takes nothing");
                thread::sleep(Duration::from_millis(1));
            }
            machine.vcpus.request_reset(WhpResetCause::Host);
        });
        assert!(sent.into_inner() < READS, "the guest was through before the reset");
        hear(machine, console, LISTENS, 2);
        there_and_back(&connect(forwarded_port(machine)), &data);
    });
}

/// Stops the machine for a second on the way there and once more on the way back. Nothing may be lost, and
/// nothing more may arrive once what was on its way has.
fn pause_midway(machine: &WindowsMachine, stream: &TcpStream, data: &[u8]) {
    let pause = |at: usize| {
        machine.vcpus.stop().unwrap_or_else(|err| panic!("no pause at {at}: {err}"));
        thread::sleep(Duration::from_secs(1));
        machine.vcpus.cont().unwrap();
    };
    let half = data.len() / 2;
    let mut back = vec![0u8; data.len()];
    thread::scope(|scope| {
        scope.spawn(|| {
            (&*stream).write_all(&data[..half]).unwrap();
            pause(half);
            (&*stream).write_all(&data[half..]).unwrap();
        });
        (&*stream).read_exact(&mut back[..half]).unwrap();
        pause(half);
        (&*stream).read_exact(&mut back[half..]).unwrap();
    });
    assert!(back == data, "it came back changed");
}

/// The gateway's address stands for this PC, whose own services are none of the guest's business.
#[test]
fn a_guest_does_not_reach_the_host_s_loopback_unless_that_is_allowed() {
    for card in [NetCard::Virtio, NetCard::HyperV] {
        only_forwards_work(forward_and(card, false));
    }
}

/// What `--net-host-loopback` allows is closed again.
#[test]
fn a_guest_that_is_restricted_reaches_nothing_and_answers_forwards() {
    for card in [NetCard::Virtio, NetCard::HyperV] {
        only_forwards_work(|cfg| {
            forward_and(card, true)(cfg);
            cfg.net_restrict = true;
        });
    }
}

/// As the service has it, whose VMM runs in a container and can't start a helper. This test has both ends.
#[test]
fn a_guest_works_with_a_net_helper_that_was_started_for_its_vmm_in_a_container() {
    in_a_folder(over_a_started_helper);
}

fn over_a_started_helper(place: Place) {
    let MachineConfig { mac, mtu, .. } = MachineConfig::default();
    let host_fwds = vec![NetHostFwd { host_port: 0, guest_port: PORT, udp: false }];
    let setup = NetHelperSetup { mac, mtu: mtu.into(), host_loopback: false, host_only: false, host_fwds };
    let program = HelperNetCard::this_program().unwrap();
    let StartedNetHelper { helper, ports, for_vmm, .. } =
        start_net_helper(&program, &setup, u128::from_be_bytes(*b"gh_vmm_test_net1")).unwrap();
    let (handles, option) = for_vmm.into_parts();
    let given = |cfg: &mut MachineConfig| {
        // They are the machine's from here on.
        handles.into_iter().for_each(|handle| _ = handle.into_raw_handle());
        cfg.net_helper_handles = Some(option);
    };
    if !only_forwards_work_at(place, given, |_| ports[0].0) {
        return;
    }
    let gone = (0..500).any(|_| {
        thread::sleep(Duration::from_millis(10));
        helper.try_wait().unwrap().is_some()
    });
    assert!(gone, "the helper stays without its machine");
}

fn only_forwards_work(change: impl FnOnce(&mut MachineConfig)) {
    in_a_folder(|place| _ = only_forwards_work_at(place, change, forwarded_port));
}

/// Says whether there was a hypervisor and a kernel to try it with.
fn only_forwards_work_at(
    place: Place,
    change: impl FnOnce(&mut MachineConfig),
    port_to_guest: impl FnOnce(&WindowsMachine) -> u16,
) -> bool {
    let data = disk_contents();
    let (server, port) = listener((Ipv4Addr::LOCALHOST, 0).into());
    server.set_nonblocking(true).unwrap();
    let mut guest = Guest::new();
    let address = guest.0.bytes(&ipv4(port, Ipv4Addr::new(10, 0, 2, 2)));
    // Nobody answers, so it doesn't wait for that.
    guest.0.call(SOCKET, &[INET, STREAM | NONBLOCKING, 0]);
    guest.0.call(CONNECT, &[FIRST, address, 16]);
    guest.sleep(Duration::from_millis(500));
    guest.0.call(CLOSE, &[FIRST]);
    guest.copy_the_disk();
    // The network itself works.
    guest.listen();
    guest.answer(PART);
    guest.hang_up();
    run_with(place, change, &[guest.end(POWER_OFF)], |machine, console| {
        hear(machine, console, LISTENS, 1);
        there_and_back(&connect(port_to_guest(machine)), &data[..PART]);
        assert_eq!(server.accept().unwrap_err().kind(), ErrorKind::WouldBlock, "the guest came through");
    })
    .is_some()
}
