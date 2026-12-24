//! The relay on loopback: a stand-in for QEMU's forward on one side and devices on the other. These run
//! on Linux and on Windows, and bind nothing but loopback.

use guesthouse_relay::{Config, Relay, Through, Way};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(3);

fn socket() -> UdpSocket {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket
}

/// A relay in front of a stand-in forward, and the forward's socket.
fn relay_with(change: impl FnOnce(&mut Config)) -> (Relay, UdpSocket) {
    let forward = socket();
    let mut config = Config::new("127.0.0.1:0".parse().unwrap(), forward.local_addr().unwrap());
    change(&mut config);
    (Relay::start(config).unwrap(), forward)
}

fn receive(socket: &UdpSocket) -> (Vec<u8>, SocketAddr) {
    let mut buffer = [0u8; 2048];
    let (length, from) = socket.recv_from(&mut buffer).unwrap();
    (buffer[..length].to_vec(), from)
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_datagram_goes_through_and_its_answer_comes_back() {
    let (relay, forward) = relay_with(|_| {});
    let device = socket();
    device.send_to(b"input", relay.local_addr()).unwrap();
    let (got, from) = receive(&forward);
    assert_eq!(got, b"input");
    forward.send_to(b"video", from).unwrap();
    let (back, answered_from) = receive(&device);
    assert_eq!(back, b"video");
    assert_eq!(answered_from, relay.local_addr(), "answers come from the address the device used");
}

#[test]
fn answers_from_a_socket_other_than_the_forwarded_port_still_reach_the_device() {
    // QEMU's forward answers from a socket of its own.
    let (relay, forward) = relay_with(|_| {});
    let device = socket();
    device.send_to(b"input", relay.local_addr()).unwrap();
    let (_, source) = receive(&forward);
    let other = socket();
    other.send_to(b"video", source).unwrap();
    assert_eq!(receive(&device).0, b"video");
}

#[test]
fn checked_answers_from_anywhere_but_the_guests_port_are_dropped_and_counted() {
    // As for a guest with an address of its own, whose device sockets are on every network.
    let (relay, forward) = relay_with(|config| config.only_upstream_answers = true);
    let device = socket();
    device.send_to(b"input", relay.local_addr()).unwrap();
    let (_, source) = receive(&forward);
    socket().send_to(b"stranger", source).unwrap();
    wait_until("the stranger to be counted", || relay.counters().refused_stranger == 1);
    forward.send_to(b"video", source).unwrap();
    assert_eq!(receive(&device).0, b"video", "the stranger's datagram never reached the device");
    device.send_to(b"more input", relay.local_addr()).unwrap();
    assert_eq!(receive(&forward), (b"more input".to_vec(), source), "the device carries on");
    // The answer is counted once its send has returned, which can be just after the device has it.
    wait_until("the answer to be counted", || relay.counters().down_packets == 1);
    let counters = relay.counters();
    assert_eq!((counters.down_packets, counters.refused_stranger, counters.errors), (1, 1, 0));
}

#[test]
fn only_a_guest_off_loopback_has_its_answers_checked() {
    let listen = "127.0.0.1:0".parse().unwrap();
    assert!(!Config::new(listen, "127.0.0.1:7791".parse().unwrap()).only_upstream_answers);
    assert!(Config::new(listen, "172.20.0.5:7791".parse().unwrap()).only_upstream_answers);
}

#[test]
fn each_device_has_a_socket_of_its_own_and_gets_only_its_answers() {
    let (relay, forward) = relay_with(|_| {});
    let (first, second) = (socket(), socket());
    first.send_to(b"one", relay.local_addr()).unwrap();
    second.send_to(b"two", relay.local_addr()).unwrap();
    let (a, from_a) = receive(&forward);
    let (b, from_b) = receive(&forward);
    assert_ne!(a, b);
    assert_ne!(from_a, from_b);
    let (from_first, from_second) = if a == b"one" { (from_a, from_b) } else { (from_b, from_a) };
    forward.send_to(b"for second", from_second).unwrap();
    forward.send_to(b"for first", from_first).unwrap();
    assert_eq!(receive(&first).0, b"for first");
    assert_eq!(receive(&second).0, b"for second");
    assert_eq!(relay.clients().len(), 2);
}

#[test]
fn a_device_keeps_the_same_socket_for_as_long_as_it_is_heard() {
    let (relay, forward) = relay_with(|_| {});
    let device = socket();
    let mut sources = Vec::new();
    for _ in 0..5 {
        device.send_to(b"again", relay.local_addr()).unwrap();
        sources.push(receive(&forward).1);
    }
    assert!(sources.windows(2).all(|pair| pair[0] == pair[1]));
    assert_eq!(relay.counters().clients_started, 1);
}

#[test]
fn an_idle_device_is_dropped_and_can_come_back() {
    let (relay, forward) = relay_with(|config| config.idle_timeout = Duration::from_millis(300));
    let device = socket();
    device.send_to(b"hello", relay.local_addr()).unwrap();
    let (_, first_source) = receive(&forward);
    wait_until("the idle device to be dropped", || relay.clients().is_empty());
    assert_eq!(relay.counters().clients_expired, 1);
    device.send_to(b"hello again", relay.local_addr()).unwrap();
    let (got, second_source) = receive(&forward);
    assert_eq!(got, b"hello again");
    assert_ne!(first_source, second_source, "a returning device gets a fresh socket");
    forward.send_to(b"video", second_source).unwrap();
    assert_eq!(receive(&device).0, b"video");
}

#[test]
fn a_device_that_keeps_sending_is_not_dropped() {
    let (relay, forward) = relay_with(|config| config.idle_timeout = Duration::from_millis(400));
    let device = socket();
    for _ in 0..12 {
        device.send_to(b"input", relay.local_addr()).unwrap();
        receive(&forward);
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(relay.clients().len(), 1);
    assert_eq!(relay.counters().clients_expired, 0);
}

#[test]
fn the_most_devices_are_kept_and_the_one_over_is_counted_and_dropped() {
    let (relay, forward) = relay_with(|config| config.max_clients = 2);
    let devices = [socket(), socket(), socket()];
    for device in &devices {
        device.send_to(b"hi", relay.local_addr()).unwrap();
    }
    receive(&forward);
    receive(&forward);
    wait_until("the refusal to be counted", || relay.counters().refused_full == 1);
    assert_eq!(relay.clients().len(), 2);
}

#[test]
fn one_address_takes_no_more_than_four_places_and_another_still_gets_one() {
    let (relay, forward) = relay_with(|_| {});
    let devices: Vec<UdpSocket> = (0..5).map(|_| socket()).collect();
    for device in &devices {
        device.send_to(b"hi", relay.local_addr()).unwrap();
    }
    for _ in 0..4 {
        receive(&forward);
    }
    wait_until("the refusal to be counted", || relay.counters().refused_full == 1);
    assert_eq!(relay.clients().len(), 4);
    let elsewhere = UdpSocket::bind("127.0.0.2:0").unwrap();
    elsewhere.send_to(b"hi", relay.local_addr()).unwrap();
    receive(&forward);
    assert_eq!(relay.clients().len(), 5);
}

#[test]
fn a_place_the_guest_never_answers_goes_within_seconds_and_an_answered_one_stays() {
    let (relay, forward) = relay_with(|_| {});
    let answered = socket();
    answered.send_to(b"hi", relay.local_addr()).unwrap();
    let (_, from) = receive(&forward);
    forward.send_to(b"back", from).unwrap();
    receive(&answered);
    let unanswered = socket();
    unanswered.send_to(b"hi", relay.local_addr()).unwrap();
    receive(&forward);
    let end = Instant::now() + Duration::from_secs(8);
    while relay.counters().clients_expired == 0 {
        assert!(Instant::now() < end, "the unanswered place is still held");
        thread::sleep(Duration::from_millis(50));
    }
    let left = relay.clients();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].address, answered.local_addr().unwrap());
}

#[test]
fn one_device_going_quiet_changes_nothing_for_another() {
    let (relay, forward) = relay_with(|config| config.idle_timeout = Duration::from_millis(300));
    let (quiet, busy) = (socket(), socket());
    quiet.send_to(b"once", relay.local_addr()).unwrap();
    receive(&forward);
    busy.send_to(b"input", relay.local_addr()).unwrap();
    let (_, busy_source) = receive(&forward);
    // The quiet one expires while the busy one carries on, in both directions.
    for _ in 0..8 {
        busy.send_to(b"input", relay.local_addr()).unwrap();
        assert_eq!(receive(&forward).1, busy_source);
        forward.send_to(b"video", busy_source).unwrap();
        assert_eq!(receive(&busy).0, b"video");
        thread::sleep(Duration::from_millis(60));
    }
    wait_until("the quiet device to be dropped", || relay.clients().len() == 1);
    assert_eq!(relay.clients()[0].address, busy.local_addr().unwrap());
}

#[test]
fn a_burst_for_one_device_arrives_whole_and_in_order() {
    let (relay, forward) = relay_with(|_| {});
    let device = socket();
    // The whole burst is on its way before the test reads any of it, and the default buffer would not hold it.
    socket2::SockRef::from(&device).set_recv_buffer_size(4 << 20).unwrap();
    device.send_to(b"start", relay.local_addr()).unwrap();
    let (_, source) = receive(&forward);
    const BURST: u32 = 139;
    for number in 0..BURST {
        let mut datagram = vec![0u8; 1200];
        datagram[..4].copy_from_slice(&number.to_be_bytes());
        forward.send_to(&datagram, source).unwrap();
    }
    for number in 0..BURST {
        let (got, _) = receive(&device);
        assert_eq!(got.len(), 1200);
        assert_eq!(got[..4], number.to_be_bytes());
    }
}

#[test]
fn counters_add_up_what_went_through() {
    let (relay, forward) = relay_with(|_| {});
    let device = socket();
    device.send_to(&[0u8; 64], relay.local_addr()).unwrap();
    let (_, source) = receive(&forward);
    forward.send_to(&[0u8; 1200], source).unwrap();
    receive(&device);
    // A datagram is counted once it has been sent, so the device can have it a moment before that.
    wait_until("the counters", || {
        let counters = relay.counters();
        counters.up_packets == 1 && counters.down_packets == 1
    });
    let counters = relay.counters();
    assert_eq!((counters.up_packets, counters.up_bytes), (1, 64));
    assert_eq!((counters.down_packets, counters.down_bytes), (1, 1200));
    let clients = relay.clients();
    assert_eq!((clients[0].up_packets, clients[0].down_packets), (1, 1));
}

#[test]
fn stopping_waits_for_every_thread_and_gives_the_port_back() {
    let (relay, forward) = relay_with(|_| {});
    let address = relay.local_addr();
    let device = socket();
    device.send_to(b"hi", address).unwrap();
    receive(&forward);
    let began = Instant::now();
    relay.stop();
    assert!(began.elapsed() < Duration::from_secs(2), "stopping took {:?}", began.elapsed());
    UdpSocket::bind(address).expect("the port is free again");
}

/// The forward sends to `source` without a break until this is dropped.
struct Endless(Arc<AtomicBool>, Option<thread::JoinHandle<()>>);

impl Endless {
    fn start(from: &UdpSocket, source: SocketAddr) -> Self {
        let over = Arc::new(AtomicBool::new(false));
        let (from, ended) = (from.try_clone().unwrap(), Arc::clone(&over));
        let sends = thread::spawn(move || {
            while !ended.load(Ordering::Relaxed) {
                let _ = from.send_to(&[0u8; 1200], source);
            }
        });
        Self(over, Some(sends))
    }
}

impl Drop for Endless {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
        let _ = self.1.take().map(thread::JoinHandle::join);
    }
}

#[test]
fn stopping_takes_no_longer_while_the_guest_sends_without_a_break() {
    let (relay, forward) = relay_with(|_| {});
    let address = relay.local_addr();
    let device = socket();
    device.send_to(b"hi", address).unwrap();
    let endless = Endless::start(&forward, receive(&forward).1);
    receive(&device);
    let (stopped, stops) = mpsc::channel();
    let stopping = thread::spawn(move || {
        relay.stop();
        let _ = stopped.send(());
    });
    let in_time = stops.recv_timeout(Duration::from_secs(2));
    let port = UdpSocket::bind(address);
    // Before the test ends, so that nothing of it goes on either way.
    drop(endless);
    stopping.join().unwrap();
    in_time.expect("the relay still runs");
    port.expect("the port is free again");
}

#[test]
fn an_idle_device_is_dropped_while_the_guest_sends_without_a_break() {
    let (relay, forward) = relay_with(|config| config.idle_timeout = Duration::from_millis(300));
    let device = socket();
    device.send_to(b"hi", relay.local_addr()).unwrap();
    let _endless = Endless::start(&forward, receive(&forward).1);
    receive(&device);
    wait_until("the idle device to be dropped", || relay.counters().clients_expired == 1);
    assert!(relay.clients().is_empty());
}

#[test]
fn a_place_the_guest_never_answers_goes_while_others_send_to_it() {
    let (relay, forward) = relay_with(|config| {
        config.only_upstream_answers = true;
        config.unanswered_timeout = Duration::from_millis(300);
    });
    let device = socket();
    device.send_to(b"hi", relay.local_addr()).unwrap();
    let _endless = Endless::start(&socket(), receive(&forward).1);
    wait_until("the unanswered place to go", || relay.counters().clients_expired == 1);
    assert!(relay.counters().refused_stranger > 0);
}

#[test]
fn a_port_in_use_is_an_error_and_not_a_panic() {
    let taken = socket();
    let config = Config::new(taken.local_addr().unwrap(), "127.0.0.1:9".parse().unwrap());
    assert!(Relay::start(config).is_err());
}

#[test]
fn a_guest_port_nobody_listens_on_is_counted_and_the_device_carries_on_once_it_does() {
    // The port is free between the two binds, so another test can take it. Then it starts again.
    for _ in 0..10 {
        if refused_then_found() {
            return;
        }
    }
    panic!("the freed port was taken every time");
}

/// False when the guest's port was taken by something else before the stand-in got it back.
fn refused_then_found() -> bool {
    let gone = socket();
    let upstream = gone.local_addr().unwrap();
    drop(gone);
    let relay = Relay::start(Config::new("127.0.0.1:0".parse().unwrap(), upstream)).unwrap();
    let device = socket();
    device.send_to(b"lost", relay.local_addr()).unwrap();
    if cfg!(windows) {
        // Windows hands the refusal to the device's socket as `ConnectionReset` on its next receive.
        wait_until("the refusal to be counted", || relay.counters().errors == 1);
    } else {
        // Linux tells an unconnected socket nothing of it.
        wait_until("the send to be counted", || relay.counters().up_packets == 1);
        assert_eq!(relay.counters().errors, 0);
    }
    let Ok(forward) = UdpSocket::bind(upstream) else { return false };
    forward.set_read_timeout(Some(WAIT)).unwrap();
    device.send_to(b"found", relay.local_addr()).unwrap();
    let (got, from) = receive(&forward);
    assert_eq!(got, b"found");
    forward.send_to(b"video", from).unwrap();
    assert_eq!(receive(&device).0, b"video");
    assert_eq!(relay.counters().clients_started, 1, "the device kept its socket");
    true
}

#[test]
#[cfg_attr(windows, ignore = "binds this PC's network address, which Windows' firewall may ask about")]
fn sent_from_the_network_the_forward_sees_this_pc_s_address_and_its_answers_come_back() {
    // QEMU's user network with the host's loopback kept from the guest refuses the guest's answer to
    // 127.0.0.1, so the guest must see the PC's own address.
    let (relay, forward) = relay_with(|config| config.send_from_network = true);
    let device = socket();
    device.send_to(b"input", relay.local_addr()).unwrap();
    let (_, source) = receive(&forward);
    match guesthouse_relay::lan_address() {
        Some(lan) => assert_eq!(source.ip(), lan),
        None => assert!(source.ip().is_loopback(), "with no network it stays on loopback"),
    }
    // QEMU answers from a port of its own on loopback.
    socket().send_to(b"video", source).unwrap();
    assert_eq!(receive(&device).0, b"video");
}

/// A way that a test holds the other end of, as the network of a guest with no address on this PC is.
struct Held {
    to_guest: Mutex<Sender<Vec<u8>>>,
    from_guest: Mutex<Receiver<Vec<u8>>>,
}

impl Way for Held {
    fn send(&self, data: &[u8]) -> io::Result<()> {
        self.to_guest.lock().unwrap().send(data.to_vec()).map_err(|_| io::ErrorKind::BrokenPipe.into())
    }

    fn recv(&self, patience: Duration) -> io::Result<Vec<u8>> {
        self.from_guest.lock().unwrap().recv_timeout(patience).map_err(|error| match error {
            RecvTimeoutError::Timeout => io::ErrorKind::TimedOut.into(),
            RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe.into(),
        })
    }
}

#[test]
fn each_device_goes_through_a_way_of_its_own_where_there_is_no_socket_to_the_guest() {
    let (opened, ways) = channel();
    let opened = Mutex::new(opened);
    let (relay, forward) = relay_with(|config| {
        config.through = Some(Through::new(move || {
            let ((to_guest, asked), (answer, from_guest)) = (channel(), channel());
            opened.lock().unwrap().send((asked, answer)).map_err(|_| io::ErrorKind::BrokenPipe)?;
            Ok(Box::new(Held { to_guest: Mutex::new(to_guest), from_guest: Mutex::new(from_guest) }))
        }));
    });
    let (one, two) = (socket(), socket());
    one.send_to(b"one", relay.local_addr()).unwrap();
    let (asked_one, answer_one) = ways.recv_timeout(WAIT).unwrap();
    two.send_to(b"two", relay.local_addr()).unwrap();
    let (asked_two, answer_two) = ways.recv_timeout(WAIT).unwrap();
    assert_eq!(asked_one.recv_timeout(WAIT).unwrap(), b"one");
    assert_eq!(asked_two.recv_timeout(WAIT).unwrap(), b"two");
    answer_two.send(b"for two".to_vec()).unwrap();
    answer_one.send(b"for one".to_vec()).unwrap();
    assert_eq!((receive(&one).0, receive(&two).0), (b"for one".to_vec(), b"for two".to_vec()));

    // The guest's end goes, and the device gets a new way with its next datagram.
    drop(answer_one);
    wait_until("the device to lose its place", || relay.clients().len() == 1);
    one.send_to(b"again", relay.local_addr()).unwrap();
    let (asked, answer) = ways.recv_timeout(WAIT).unwrap();
    assert_eq!(asked.recv_timeout(WAIT).unwrap(), b"again");
    answer.send(b"back".to_vec()).unwrap();
    assert_eq!(receive(&one).0, b"back");

    // With no way left to open, nothing stops, and nothing goes to the address in the settings.
    drop((ways, answer));
    wait_until("the device to lose its place again", || relay.clients().len() == 1);
    one.send_to(b"nowhere", relay.local_addr()).unwrap();
    wait_until("the failure to be counted", || relay.counters().errors >= 3);
    forward.set_nonblocking(true).unwrap();
    assert!(forward.recv_from(&mut [0; 16]).is_err());
    relay.stop();
    assert!(asked_two.recv_timeout(WAIT).is_err(), "stopping gives the ways back");
}

/// A guest that has always something to say.
struct NeverSilent;

impl Way for NeverSilent {
    fn send(&self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn recv(&self, _: Duration) -> io::Result<Vec<u8>> {
        Ok(vec![0; 1200])
    }
}

#[test]
fn a_way_that_always_has_something_ends_with_the_relay_and_with_its_device() {
    let (relay, _forward) = relay_with(|config| {
        config.through = Some(Through::new(|| Ok(Box::new(NeverSilent))));
        config.idle_timeout = Duration::from_secs(1);
    });
    let (address, device) = (relay.local_addr(), socket());
    device.send_to(b"hi", address).unwrap();
    receive(&device);
    wait_until("the idle device to be dropped", || relay.counters().clients_expired == 1);
    device.send_to(b"hi", address).unwrap();
    wait_until("the device to be back", || relay.clients().len() == 1);
    let began = Instant::now();
    relay.stop();
    assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
    UdpSocket::bind(address).expect("the port is free again");
}
