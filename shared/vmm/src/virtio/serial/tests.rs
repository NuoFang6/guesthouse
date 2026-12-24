// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The device from the driver's side of its PCI function and the client's side of its sockets.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use tempfile::TempDir;

use super::control::{PORT_ADD, PORT_NAME, PORT_OPEN, PORT_READY};
use super::driver::{Driver, PAGE, PATIENCE, RAM, SIZE, queues, until};
use super::*;
use crate::pci::PciDevice;
use crate::virtio::queue::{VRING_DESC_F_INDIRECT, VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|at| (at as u32).wrapping_mul(2_654_435_761).to_be_bytes()[0] ^ seed).collect()
}

#[test]
fn it_is_a_modern_serial_controller_that_says_how_many_ports_it_has() {
    let driver = Driver::new(&["a", "b"]);
    assert_eq!(driver.pci.config_read(0, 4), 0x1043_1af4);
    assert_eq!(driver.pci.config_read(9, 2) | driver.pci.config_read(11, 1) << 16, 0x07_80_00);
    assert_eq!(driver.pci.bar_read(4, 0x3004, 4), 3, "port 0 counts");
    assert_eq!(driver.pci.bar_read(4, 0x3ffc, 8), 0);
    let bare = Driver::new(&[]);
    assert_eq!((bare.device.num_queues(), bare.pci.bar_read(4, 0x3004, 4)), (4, 1));
}

#[test]
fn a_port_is_a_socket_of_this_users_that_goes_with_the_device() {
    let folder = TempDir::new().unwrap();
    let socket = folder.path().join("a.sock");
    let config = VirtioSerialConfig {
        controller: false,
        ports: vec![SerialPortSpec { name: "a".into(), socket: socket.clone() }],
    };
    symlink(folder.path().join("elsewhere"), &socket).unwrap();
    assert!(VirtioSerialDevice::bind(&config).is_err(), "a link is not followed or replaced");
    std::fs::remove_file(&socket).unwrap();
    let device = VirtioSerialDevice::bind(&config).unwrap();
    assert_eq!(std::fs::symlink_metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(VirtioSerialDevice::bind(&config).is_err(), "it has a listener");
    device.start_worker().unwrap();
    let mut client = UnixStream::connect(&socket).unwrap();
    device.shutdown();
    assert!(!socket.exists());
    // A reset if it was still in line.
    assert!(!client.read(&mut [0; 1]).is_ok_and(|read| read != 0));
}

/// The end can come while the thread looks at what the guest last knocked for.
#[test]
fn the_device_ends_however_close_a_knock_was_before() {
    let (done, finished) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for round in 0..3000u32 {
            let config = VirtioSerialConfig { controller: true, ports: Vec::new() };
            let device = VirtioSerialDevice::bind(&config).unwrap();
            device.start_worker().unwrap();
            device.notify_queue(0);
            (0..round % 100 * 50).for_each(|_| std::hint::spin_loop());
            device.shutdown();
        }
        done.send(()).unwrap();
    });
    assert!(finished.recv_timeout(3 * PATIENCE).is_ok(), "it sleeps on");
}

#[test]
fn both_ways_carry_every_byte_at_several_ports_at_once() {
    const LEN: usize = 600_000;
    let mut driver = Driver::started(&["a", "b"]);
    let clients: Vec<UnixStream> = (1..=2).map(|id| driver.connect(id)).collect();
    for id in 1..=2 {
        driver.say(id, PORT_OPEN, 1);
        (0..SIZE).for_each(|_| driver.offer_buffer(queues(id as usize).0, PAGE as u32));
    }
    thread::scope(|scope| {
        for (client, id) in clients.iter().zip(1u8..) {
            scope.spawn(move || (&*client).write_all(&pattern(LEN, id)).unwrap());
            scope.spawn(move || {
                let mut heard = vec![0; LEN];
                (&*client).read_exact(&mut heard).unwrap();
                assert!(heard == pattern(LEN, 10 + id));
            });
        }
        let mut heard = [vec![], vec![]];
        let mut left = [LEN; 2];
        while left != [0; 2] || heard.iter().any(|heard| heard.len() != LEN) {
            for at in 0..2 {
                let id = at + 1;
                if left[at] != 0 {
                    let words = pattern(LEN, 10 + id as u8);
                    let from = LEN - left[at];
                    let now = left[at].min(PAGE as usize * usize::from(SIZE));
                    driver.write_all(id, &words[from..from + now]);
                    left[at] -= now;
                }
                let rx = queues(id).0;
                while driver.used(rx) != driver.rings[rx].1 {
                    let words = driver.received(rx);
                    heard[at].extend(words);
                    driver.offer_buffer(rx, PAGE as u32);
                }
            }
        }
        assert!(heard[0] == pattern(LEN, 1) && heard[1] == pattern(LEN, 2));
    });
}

#[test]
fn what_the_guest_writes_goes_to_nobody_without_a_client_and_waits_for_a_slow_one() {
    let mut driver = Driver::started(&["a", "b"]);
    driver.write_all(1, b"nobody hears this");
    let mut client = driver.connect(1);
    let (_, tx) = queues(1);
    let words = pattern(PAGE as usize, 3);
    let mut offered = 0usize;
    // Until the client's socket is full and the ring as well.
    until("the ring fills", || {
        let used = driver.used(tx);
        if driver.rings[tx].0.wrapping_sub(used) == SIZE {
            thread::sleep(Duration::from_millis(50));
            return driver.used(tx) == used;
        }
        driver.offer_words(tx, &words);
        offered += 1;
        false
    });
    // The other port and the control queue don't wait for it.
    driver.say(2, PORT_OPEN, 1);
    let mut other = driver.connect(2);
    driver.write_all(2, b"here");
    other.read_exact(&mut [0; 4]).unwrap();
    let mut heard = vec![0; offered * words.len()];
    client.read_exact(&mut heard).unwrap();
    assert!(heard.chunks(words.len()).all(|part| part == words));
}

#[test]
fn a_client_that_hangs_up_frees_the_ring_and_the_next_one_is_taken() {
    let mut driver = Driver::started(&["a"]);
    let (rx, tx) = queues(1);
    driver.say(1, PORT_OPEN, 1);
    let first = driver.connect(1);
    // Taken once the first has gone.
    let mut second = UnixStream::connect(&driver.sockets[0]).unwrap();
    second.write_all(b"second").unwrap();
    until("the ring fills", || {
        let used = driver.used(tx);
        if driver.rings[tx].0.wrapping_sub(used) == SIZE {
            thread::sleep(Duration::from_millis(50));
            return driver.used(tx) == used;
        }
        driver.offer_words(tx, &[1; PAGE as usize]);
        false
    });
    drop(first);
    assert_eq!(driver.heard(), (1, PORT_OPEN, 0, vec![]));
    assert_eq!(driver.heard(), (1, PORT_OPEN, 1, vec![]));
    until("the ring is free", || driver.used(tx) == driver.rings[tx].0);
    driver.offer_buffer(rx, 64);
    assert_eq!(driver.received(rx), b"second");
}

#[test]
fn a_clients_last_words_reach_the_program_that_has_the_port_open() {
    let mut driver = Driver::started(&["a"]);
    let (rx, _) = queues(1);
    driver.say(1, PORT_OPEN, 1);
    let mut client = driver.connect(1);
    client.write_all(b"goodbye").unwrap();
    drop(client);
    thread::sleep(Duration::from_millis(20));
    driver.offer_buffer(rx, 4);
    assert_eq!(driver.received(rx), b"good");
    driver.offer_buffer(rx, 64);
    assert_eq!(driver.received(rx), b"bye");
    // The end shows at the next look for more, as it does for a program that goes on reading.
    driver.offer_buffer(rx, 64);
    assert_eq!(driver.heard(), (1, PORT_OPEN, 0, vec![]));

    // Nobody waits for the words of one that left while the port was closed.
    driver.say(1, PORT_OPEN, 0);
    let mut client = driver.connect(1);
    client.write_all(b"stale").unwrap();
    drop(client);
    assert_eq!(driver.heard(), (1, PORT_OPEN, 0, vec![]));
}

#[test]
fn a_ring_with_an_entry_that_cannot_be_read_does_not_keep_the_thread_awake() {
    let mut driver = Driver::new(&["a"]);
    for q in [PORT0_TX, CONTROL_FROM_GUEST] {
        driver.unreadable = Some(q);
        driver.start(VIRTIO_CONSOLE_F_MULTIPORT);
        driver.mem.write_bytes(driver.end() - 2, &1u16.to_le_bytes()).unwrap();
        let more = driver.device.shared.guest().as_mut().unwrap().hear(|_| false);
        assert!(!more, "queue {q}");
    }
}

#[test]
fn a_client_stays_through_a_restart_of_the_guest() {
    let mut driver = Driver::started(&["a"]);
    let mut client = driver.connect(1);
    driver.say(1, PORT_OPEN, 1);
    driver.offer_buffer(queues(1).0, 64);
    driver.pci.reset();
    assert!(driver.device.shared.guest().is_none());
    client.write_all(b"early").unwrap();
    let before = driver.used(queues(1).0);
    thread::sleep(Duration::from_millis(20));
    assert_eq!(driver.used(queues(1).0), before, "nothing of the last guest's is written");

    driver.start(VIRTIO_CONSOLE_F_MULTIPORT);
    driver.set_up();
    assert_eq!(driver.heard(), (1, PORT_OPEN, 1, vec![]));
    driver.offer_buffer(queues(1).0, 64);
    driver.say(1, PORT_OPEN, 1);
    assert_eq!(driver.received(queues(1).0), b"early");
    driver.write_all(1, b"again");
    let mut heard = [0; 5];
    client.read_exact(&mut heard).unwrap();
    assert_eq!(&heard, b"again");
}

#[test]
fn a_driver_that_knows_one_port_only_has_none() {
    let mut driver = Driver::new(&["a"]);
    driver.start(0);
    let client = UnixStream::connect(&driver.sockets[0]).unwrap();
    client.set_nonblocking(true).unwrap();
    driver.offer_words(PORT0_TX, b"to a console");
    driver.taken(PORT0_TX);
    driver.offer_words(CONTROL_FROM_GUEST, &[0; 8]);
    thread::sleep(Duration::from_millis(20));
    assert_eq!(driver.used(CONTROL_FROM_GUEST), 0);
    assert_eq!((&client).read(&mut [0; 1]).unwrap_err().kind(), ErrorKind::WouldBlock);
}

#[test]
fn messages_no_driver_would_send_change_nothing() {
    let mut driver = Driver::started(&["a"]);
    for port in [0, 2, 31, u32::MAX] {
        for event in [PORT_READY, PORT_OPEN, PORT_NAME, PORT_ADD, u16::MAX] {
            driver.say(port, event, 1);
        }
    }
    driver.say(1, PORT_READY, 0);
    // Too short, nothing the device may read, and in memory that isn't there.
    let q = CONTROL_FROM_GUEST;
    driver.offer_words(q, &[1, 0, 0, 0, 3, 0, 1]);
    driver.offer_buffer(q, 8);
    let nowhere = driver.mem.base_ipa() + RAM - 4;
    let slot = driver.rings[q].0 % SIZE;
    driver.write_part(q, slot, nowhere, 8, 0, 0);
    driver.offer(q, slot);
    (0..3).for_each(|_| assert_eq!(driver.taken(q).1, 0));
    // One spread over parts is as good as any.
    let slot = driver.rings[q].0 % SIZE;
    let next = (slot + 1) % SIZE;
    driver.mem.write_bytes(driver.buffer(q, slot), &[1, 0, 0]).unwrap();
    driver.mem.write_bytes(driver.buffer(q, next), &[0, 3, 0, 1, 0, 9, 9]).unwrap();
    driver.write_part(q, slot, driver.buffer(q, slot), 3, VRING_DESC_F_NEXT, next);
    driver.write_part(q, next, driver.buffer(q, next), 7, 0, 0);
    driver.offer(q, slot);
    assert_eq!(driver.heard(), (1, PORT_NAME, 1, b"a\0".to_vec()), "and the first answer since the start");
}

#[test]
fn a_guest_that_asks_and_never_takes_an_answer_is_not_answered_for_ever() {
    let mut driver = Driver::new(&["a"]);
    driver.start(VIRTIO_CONSOLE_F_MULTIPORT);
    let q = CONTROL_FROM_GUEST;
    // Each brings an answer, and the guest has buffers for 16 of them.
    until("it hears no more", || {
        let used = driver.used(q);
        if driver.rings[q].0.wrapping_sub(used) == SIZE {
            thread::sleep(Duration::from_millis(50));
            return driver.used(q) == used;
        }
        driver.offer_words(q, &[1, 0, 0, 0, 3, 0, 1, 0]);
        false
    });
    let used = driver.used(q);
    assert!((SIZE..200).contains(&used), "{used}");
    // It goes on once the guest takes them, with no other word from it: Linux waits for that alone.
    let left = driver.rings[q].0.wrapping_sub(used);
    assert_ne!(left, 0);
    (0..left).for_each(|_| assert_eq!(driver.heard().1, PORT_NAME));
    until("the rest is heard", || driver.used(q) == driver.rings[q].0);
}

#[test]
fn rings_and_chains_that_lie_end_nothing_but_themselves() {
    let mut driver = Driver::started(&["a", "b"]);
    let mut client = driver.connect(1);
    let (rx, tx) = queues(1);
    driver.say(1, PORT_OPEN, 1);
    let nowhere = driver.mem.base_ipa() + RAM;
    for q in [tx, rx] {
        let write = if q == rx { VRING_DESC_F_WRITE } else { 0 };
        // A circle, a table in a chain, a table of 4 GiB, a part past the ring, 4 GiB of what isn't there,
        // an address that wraps, and nothing at all.
        driver.write_part(q, 0, nowhere, 16, VRING_DESC_F_NEXT | write, 1);
        driver.write_part(q, 1, nowhere, 16, VRING_DESC_F_NEXT | write, 0);
        driver.write_part(q, 2, driver.buffer(q, 0), 16, VRING_DESC_F_INDIRECT | VRING_DESC_F_NEXT, 3);
        driver.write_part(q, 3, driver.buffer(q, 0), u32::MAX - 15, VRING_DESC_F_INDIRECT, 0);
        driver.write_part(q, 4, driver.buffer(q, 0), 0, VRING_DESC_F_NEXT | write, 500);
        driver.write_part(q, 5, nowhere, u32::MAX, write, 0);
        driver.write_part(q, 6, u64::MAX - 3, u32::MAX, write, 0);
        driver.write_part(q, 7, driver.buffer(q, 0), 0, write, 0);
        for head in [0, 2, 3, 4, SIZE, u16::MAX, 5, 6, 7] {
            driver.offer(q, head);
        }
    }
    // Input for chains that have no place for it is lost with them, one read for each.
    for _ in 0..2 {
        client.write_all(b"x").unwrap();
        thread::sleep(Duration::from_millis(20));
    }
    for q in [tx, rx] {
        until("the last three come back", || driver.used(q) >= 3);
        let used = driver.used(q);
        driver.rings[q].1 = used;
    }
    driver.offer_buffer(rx, 64);
    client.write_all(b"fine").unwrap();
    assert_eq!(driver.received(rx), b"fine");
    driver.offer_words(tx, b"still fine");
    let mut heard = [0; 10];
    client.read_exact(&mut heard).unwrap();
    assert_eq!(&heard, b"still fine");

    // An index that runs away ends its ring, and the other port goes on.
    driver.mem.write_bytes(driver.base(tx) + PAGE + 2, &0x7777u16.to_le_bytes()).unwrap();
    driver.pci.bar_write(4, 0x1000 + 4 * tx as u64, 2, tx as u64);
    let mut other = driver.connect(2);
    driver.write_all(2, b"there");
    other.read_exact(&mut [0; 5]).unwrap();
    // And a ring nowhere at all is an empty one.
    driver.pci.reset();
    driver.start(VIRTIO_CONSOLE_F_MULTIPORT);
    driver.pci.bar_write(4, 0x14, 1, 0);
}

/// Windows installs a device's driver again at another address.
#[test]
fn the_controller_moves_no_other_device() {
    use crate::machine::{MachineConfig, PciSlotPlan};
    let with = |controller, link: bool| {
        let mut config = MachineConfig { cdrom: Some("/a.iso".into()), ..Default::default() };
        config.disks = vec![crate::machine::DiskSpec::from_path("/a.raw".into())];
        config.virgl_sock = Some("/virgl.sock".into());
        config.link_net_helper_sock = link.then(|| "/link.sock".into());
        config.virtio_serial.controller = controller;
        PciSlotPlan::from_config(&config).unwrap()
    };
    for link in [false, true] {
        let plan = with(true, link);
        assert_eq!(plan.virtio_serial_bdf, Some(PciBdf::new(0, 0x1d, 0)));
        assert_eq!(PciSlotPlan { virtio_serial_bdf: None, ..plan }, with(false, link));
    }
}

#[test]
fn the_sound_card_moves_no_other_device() {
    use crate::machine::{MachineConfig, PciSlotPlan};
    let with = |has_sound: bool| {
        let mut config = MachineConfig { cdrom: Some("/a.iso".into()), ..Default::default() };
        config.link_net_helper_sock = Some("/link.sock".into());
        config.virtio_serial.controller = true;
        config.sound_sock = has_sound.then(|| "/sound.sock".into());
        PciSlotPlan::from_config(&config).unwrap()
    };
    let plan = with(true);
    assert_eq!(plan.sound_bdf, Some(PciBdf::new(0, 0x1b, 0)));
    assert_eq!(PciSlotPlan { sound_bdf: None, ..plan }, with(false));
}
