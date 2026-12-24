// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use std::ffi::{OsStr, OsString};
use std::io::Write;

use super::*;
use crate::os::pipe_tests::{Client, new_name};
use crate::pci::PciDevice;
use crate::virtio::pci::VirtioDevice;
use crate::virtio::serial::control::PORT_OPEN;
use crate::virtio::serial::driver::{Driver, queues};
use crate::virtio::serial::{
    CONTROL_FROM_GUEST, SerialPortSpec, VIRTIO_CONSOLE_F_MULTIPORT, VirtioSerialConfig, VirtioSerialDevice,
};

/// Far more than anything here takes, also on a busy PC.
const LIMIT: Duration = Duration::from_secs(60);
/// The place of the port among a device's.
const AT: usize = 3;

/// A port as the device's thread has it, with what a guest does told by the test.
struct Port {
    socket: PortSocket,
    poller: EventPoller,
    name: OsString,
    is_open: bool,
}

impl Port {
    fn new() -> Self {
        let name = new_name();
        let socket = PortSocket::bind(Path::new(&name)).unwrap();
        let mut port = Self { socket, poller: EventPoller::new().unwrap(), name, is_open: true };
        port.socket.watch(&port.poller, AT, false, false).unwrap();
        port
    }

    /// One look, as the device's thread takes it, after a wait of at most `patience`. How many events there were.
    fn look(&mut self, patience: Duration) -> usize {
        let mut events = [PollEvent::default(); 4];
        let count = self.poller.wait(&mut events, Some(patience)).unwrap();
        for event in &events[..count] {
            self.socket.client_event(event, AT);
        }
        if events[..count].iter().any(|event| self.socket.is_called(event, AT)) {
            self.socket.accept(&self.poller, AT);
        }
        if !self.is_open {
            assert!(self.socket.drop_input(&mut [0; 64]));
        }
        if self.socket.client_is_gone() && (!self.is_open || self.socket.is_overdue()) {
            self.socket.hang_up(&self.poller);
        }
        self.watch(false);
        count
    }

    fn watch(&mut self, writes: bool) {
        self.socket.watch(&self.poller, AT, self.is_open, writes).unwrap();
    }

    fn look_until(&mut self, what: &str, mut is_so: impl FnMut(&mut Self) -> bool) {
        let started = Instant::now();
        while !is_so(self) {
            assert!(started.elapsed() < LIMIT, "{what}");
            self.look(Duration::from_millis(20));
        }
    }

    fn connect(&mut self) -> Client {
        let client = Client::try_connect(&self.name).unwrap();
        self.look_until("the client is taken", |port| port.socket.has_client());
        client
    }

    /// What a guest that has the port open reads until it's `len` bytes.
    fn reads(&mut self, len: usize) -> Vec<u8> {
        let mut heard = Vec::new();
        self.look_until("the guest reads", |port| {
            let mut chunk = [0; 1000];
            while heard.len() < len && port.socket.has_input() {
                let Some(read) = port.socket.read(&mut chunk) else { break };
                assert_ne!(read, 0);
                heard.extend(&chunk[..read]);
            }
            heard.len() >= len
        });
        heard
    }

    /// Reads what is left, if the port is open, until the client has given its place up.
    fn is_left(&mut self) {
        self.look_until("its end is seen", |port| {
            while port.is_open && port.socket.has_input() && port.socket.read(&mut [0; 16]).is_some() {}
            !port.socket.has_client()
        });
    }

    /// Until the client's end is full. How many bytes went.
    fn fills(&mut self) -> usize {
        let mut sent = 0;
        while let Some(taken) = self.socket.write(&[7; 4096]) {
            sent += taken;
            assert!(sent < 16 << 20, "it takes everything");
        }
        sent
    }
}

#[test]
fn both_ways_carry_every_byte_and_wait_for_a_slow_client() {
    let mut port = Port::new();
    assert!(!port.socket.has_client() && !port.socket.listens() && !port.socket.has_input());
    assert_eq!(port.socket.write(b"nobody hears this"), None);
    let mut client = port.connect();
    assert!(port.socket.listens() && port.socket.retry().is_none());

    client.say(&"to the guest ".repeat(1000));
    assert_eq!(port.reads(13_000), "to the guest ".repeat(1000).as_bytes());
    assert_eq!(port.socket.write(b"to the client"), Some(13));
    assert_eq!(client.hear(13).unwrap(), b"to the client");

    let sent = port.fills();
    assert!(port.socket.listens(), "it has only yet to read");
    port.watch(true);
    // Nothing to do until the client reads, and then there is room again.
    assert_eq!(port.poller.wait(&mut [PollEvent::default(); 4], Some(Duration::from_millis(50))).unwrap(), 0);
    assert!(client.hear(sent).unwrap().iter().all(|byte| *byte == 7));
    let started = Instant::now();
    while port.socket.write(b"!") != Some(1) {
        assert!(started.elapsed() < LIMIT, "there is no room again");
        port.watch(true);
        let mut events = [PollEvent::default(); 4];
        let count = port.poller.wait(&mut events, Some(Duration::from_millis(20))).unwrap();
        events[..count].iter().for_each(|event| port.socket.client_event(event, AT));
    }
    assert_eq!(client.hear(1).unwrap(), b"!");
}

#[test]
fn one_client_at_a_time_and_then_the_next() {
    let mut port = Port::new();
    for _ in 0..3 {
        let client = port.connect();
        assert!(Client::try_connect(&port.name).is_err(), "there is one already");
        drop(client);
        // With the port open or not, and nothing left to read.
        port.is_open = !port.is_open;
        port.is_left();
    }
}

#[test]
fn the_last_words_are_read_if_the_guest_reads_and_make_room_if_it_does_not() {
    let mut port = Port::new();
    let mut client = port.connect();
    client.say("goodbye");
    drop(client);
    assert_eq!(port.reads(7), b"goodbye");
    port.is_left();

    let mut client = port.connect();
    client.say("nobody reads this");
    port.look_until("it's seen", |port| port.socket.has_input());
    // What waits for the guest doesn't keep the thread awake.
    assert_eq!(port.look(Duration::from_millis(50)), 0);
    assert!(port.socket.has_client() && port.socket.retry().is_some());
    drop(client);
    port.look_until("it makes room", |port| !port.socket.has_client());
    let mut next = port.connect();
    next.say("next");
    assert_eq!(port.reads(4), b"next", "and nothing of the last one's");
}

#[test]
fn what_is_said_while_the_port_is_closed_is_dropped_as_it_comes() {
    let mut port = Port::new();
    port.is_open = false;
    let mut client = port.connect();
    for _ in 0..3 {
        client.say("to nobody");
        port.look(Duration::from_millis(50));
        assert!(!port.socket.has_input() && port.socket.has_client() && port.socket.retry().is_none());
        assert_eq!(port.look(Duration::from_millis(20)), 0, "it doesn't keep the thread awake");
    }
    port.is_open = true;
    client.say("to somebody");
    assert_eq!(port.reads(11), b"to somebody");

    port.is_open = false;
    client.say("goodbye");
    drop(client);
    port.is_left();
}

/// A program in the guest that has just opened the port says hello, and reads what the client answers.
fn is_answered(driver: &mut Driver, client: &mut Client) {
    driver.write_all(1, b"hello");
    assert_eq!(client.hear(5).unwrap(), b"hello");
    client.say("answer");
    let (to_guest, _) = queues(1);
    driver.offer_buffer(to_guest, 64);
    assert_eq!(driver.received(to_guest), b"answer");
}

/// One program closes the port and another opens it, before the device looks at either.
fn is_opened_by_another(driver: &mut Driver) {
    let shared = driver.device.shared.clone();
    let guest = shared.guest();
    for value in [0u16, 1] {
        let words = [&1u32.to_le_bytes()[..], &PORT_OPEN.to_le_bytes(), &value.to_le_bytes()].concat();
        driver.offer_words(CONTROL_FROM_GUEST, &words);
    }
    drop(guest);
    for _ in 0..2 {
        driver.taken(CONTROL_FROM_GUEST);
    }
}

#[test]
fn a_program_in_the_guest_reads_what_is_said_once_it_has_the_port_open() {
    let mut driver = Driver::started(&["a"]);
    let mut client = driver.connect(1);
    client.say("before the first");
    driver.say(1, PORT_OPEN, 1);
    is_answered(&mut driver, &mut client);

    driver.say(1, PORT_OPEN, 0);
    client.say("between two");
    driver.say(1, PORT_OPEN, 1);
    is_answered(&mut driver, &mut client);

    client.say("to the one before");
    is_opened_by_another(&mut driver);
    is_answered(&mut driver, &mut client);
}

#[test]
fn a_guest_that_starts_again_reads_what_is_said_from_then_on() {
    let mut driver = Driver::started(&["a"]);
    let mut client = driver.connect(1);
    driver.say(1, PORT_OPEN, 1);
    is_answered(&mut driver, &mut client);
    client.say("to the last one");
    driver.pci.reset();
    client.say("to none");
    driver.start(VIRTIO_CONSOLE_F_MULTIPORT);
    driver.set_up();
    assert_eq!(driver.heard(), (1, PORT_OPEN, 1, vec![]), "the client is still there");
    driver.say(1, PORT_OPEN, 1);
    is_answered(&mut driver, &mut client);
}

#[test]
fn the_rest_of_a_long_text_goes_with_the_program_that_it_was_for() {
    let mut driver = Driver::started(&["a"]);
    let mut client = driver.connect(1);
    driver.say(1, PORT_OPEN, 1);
    is_answered(&mut driver, &mut client);
    let mut pipe = client.pipe.try_clone().unwrap();
    // Far more than the pipe keeps, and more than one look drops.
    let writing = std::thread::spawn(move || pipe.write_all(&vec![b'x'; 3 << 20]));
    let (to_guest, _) = queues(1);
    driver.offer_buffer(to_guest, 64);
    assert_eq!(driver.received(to_guest), [b'x'; 64], "it's under way");
    is_opened_by_another(&mut driver);
    writing.join().unwrap().unwrap();
    is_answered(&mut driver, &mut client);
}

#[test]
fn a_client_that_leaves_while_it_is_written_to_is_let_go() {
    let mut port = Port::new();
    let client = port.connect();
    port.fills();
    drop(client);
    port.is_left();
    port.connect();
}

#[test]
fn a_name_that_is_none_or_is_taken_is_refused() {
    let config = |socket: &OsStr| VirtioSerialConfig {
        controller: false,
        ports: vec![SerialPortSpec { name: "a".into(), socket: socket.into() }],
    };
    assert!(VirtioSerialDevice::bind(&config("no-pipe".as_ref())).is_err());
    let name = new_name();
    let device = VirtioSerialDevice::bind(&config(&name)).unwrap();
    assert!(VirtioSerialDevice::bind(&config(&name)).is_err());
    assert_eq!(device.num_queues(), 6);
    device.start_worker().unwrap();
    let mut client = Client::try_connect(&name).unwrap();
    device.shutdown();
    assert_eq!(client.hear(1), None, "it ends with the device");
}
