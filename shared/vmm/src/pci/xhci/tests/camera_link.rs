// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! The camera's way to its helper, with a guest's driver on one side and a helper of the test's on the other.

use super::*;
use crate::pci::CameraLink;
use kosm_bus_host::camera::{HELLO, LONGEST_PACKET, PICTURE_BYTES, asked, in_parts, made_up};
use kosm_bus_host::packet_pipe::PacketPipe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(5);
/// Longer than the VMM goes on asking once the guest has enough.
const A_WHILE: Duration = Duration::from_millis(700);
const PICTURE_AT: u64 = RAM_BASE + 0x30000;
/// Set in the first bytes of a payload that ends its picture.
const IS_LAST: u8 = 2;

struct Rig {
    guest: Harness,
    slot: u8,
    transfers: u64,
    helper: PacketPipe,
    link: CameraLink,
}

impl Rig {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let next = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!(r"\\.\pipe\guesthouse-test-link-{}-{next}", std::process::id()));
        let helper = PacketPipe::serve(&path).unwrap();
        let mut guest = Harness::new(None).0;
        assert!(!is_plugged_in(&guest));
        let link = CameraLink::connect(&path, Arc::clone(&guest.xhci)).unwrap();
        assert!(helper.accept(SOON).unwrap());
        let mut hello = [0; LONGEST_PACKET];
        assert_eq!(helper.receive(&mut hello, Some(SOON)).unwrap(), Some(HELLO.len()));
        assert!(is_plugged_in(&guest));
        let slot = guest.setup_slot(PORT_CAMERA as u8);
        guest.configure_eps(slot, 1 << 3, true, false);
        guest.send_ep0_in(slot, [0x00, 0x09, 0x01, 0, 0, 0, 0, 0], 0);
        Self { guest, slot, transfers: 0, helper, link }
    }

    fn ring(&self) {
        self.guest.xhci.bar_write(0, DBOFF + u64::from(self.slot) * 4, 4, 3);
    }

    /// Has the guest wait for a whole picture in one transfer.
    fn wait_for_picture(&mut self) {
        let size = PICTURE_BYTES as u32 + 2;
        // A transfer block holds no more than 64 KiB.
        let pieces = size.div_ceil(0x10000);
        for piece in 0..pieces {
            let at = piece * 0x10000;
            let more = if piece + 1 < pieces { 1 << 4 } else { 1 << 5 };
            let trb = Trb {
                param: PICTURE_AT + u64::from(at),
                status: (size - at).min(0x10000),
                control: (TRB_NORMAL << 10) | more | 1,
            };
            assert!(trb.write(&self.guest.mem, EP1_IN_RING + self.transfers * 16));
            self.transfers += 1;
        }
        self.ring();
    }

    fn picture(&mut self) -> Vec<u8> {
        let event = self.guest.wait_evt();
        assert_eq!((event.status >> 24) & 0xff, CC_SUCCESS);
        let mut payload = vec![0; PICTURE_BYTES + 2];
        self.guest.mem.read_bytes(PICTURE_AT, &mut payload).unwrap();
        assert_eq!(payload[0], 2);
        assert_ne!(payload[1] & IS_LAST, 0);
        payload.split_off(2)
    }

    /// The number of the use that the VMM asks for within this time.
    fn asked(&self, patience: Duration) -> Option<u32> {
        let mut packet = [0; LONGEST_PACKET];
        let size = self.helper.receive(&mut packet, Some(patience)).unwrap()?;
        Some(asked(&packet[..size]).expect("it says nothing else"))
    }

    fn send(&self, of_use: u32, picture: &[u8]) {
        assert!(in_parts(of_use, picture, |part| self.helper.send_within(part, SOON).unwrap()));
    }

    /// Whether it soon stops asking.
    fn falls_silent(&self) -> bool {
        let started = Instant::now();
        while started.elapsed() < SOON {
            if self.asked(A_WHILE).is_none() {
                return true;
            }
        }
        false
    }
}

fn is_plugged_in(guest: &Harness) -> bool {
    let port = PORT_REGS_BASE + (PORT_CAMERA as u64 - 1) * PORT_REGS_STRIDE;
    guest.xhci.bar_read(0, port, 4) as u32 & PORTSC_CCS != 0
}

fn is_unplugged_soon(guest: &Harness) -> bool {
    let started = Instant::now();
    while is_plugged_in(guest) && started.elapsed() < SOON {
        thread::sleep(Duration::from_millis(5));
    }
    !is_plugged_in(guest)
}

#[test]
fn pictures_are_asked_for_only_while_the_guest_waits_for_them() {
    let mut rig = Rig::new();
    assert_eq!(rig.asked(A_WHILE), None, "a camera that is only plugged in is not used");
    for n in 1..=2 {
        rig.wait_for_picture();
        assert_eq!(rig.asked(SOON), Some(n));
        rig.send(n, &made_up(n));
        assert!(rig.picture() == made_up(n));
        assert!(rig.falls_silent(), "the guest has its picture and wants no other");
    }
}

/// A guest on a busy PC takes seconds for a picture, piece by piece, and has no transfer waiting in between.
#[test]
fn a_slow_guest_gets_the_whole_of_a_picture() {
    const PIECE: u32 = 0x10000;
    let mut rig = Rig::new();
    let mut whole = Vec::new();
    let mut ends = false;
    while !ends {
        let trb = Trb { param: PICTURE_AT, status: PIECE, control: (TRB_NORMAL << 10) | (1 << 5) | 1 };
        assert!(trb.write(&rig.guest.mem, EP1_IN_RING + rig.transfers * 16));
        rig.transfers += 1;
        rig.ring();
        if whole.is_empty() {
            let of_use = rig.asked(SOON).unwrap();
            rig.send(of_use, &made_up(1));
        }
        let event = rig.guest.wait_evt();
        let mut piece = vec![0; (PIECE - (event.status & 0xff_ffff)) as usize];
        rig.guest.mem.read_bytes(PICTURE_AT, &mut piece).unwrap();
        ends = piece[1] & IS_LAST != 0;
        whole.extend_from_slice(&piece[2..]);
        thread::sleep(Duration::from_millis(150));
    }
    assert!(whole == made_up(1));
}

/// Linux takes a transfer back in that way when a program closes the camera.
#[test]
fn a_transfer_that_was_taken_back_keeps_no_camera_on() {
    let mut rig = Rig::new();
    rig.wait_for_picture();
    assert!(rig.asked(SOON).is_some());
    for n in 0..rig.transfers {
        let gone = Trb { control: (TRB_NOOP << 10) | 1, ..Default::default() };
        assert!(gone.write(&rig.guest.mem, EP1_IN_RING + n * 16));
    }
    assert!(rig.falls_silent());
}

#[test]
fn a_machine_that_is_paused_uses_no_camera() {
    let mut rig = Rig::new();
    rig.wait_for_picture();
    let first = rig.asked(SOON).unwrap();
    rig.link.set_paused(true);
    assert!(rig.falls_silent());
    rig.link.set_paused(false);
    let second = rig.asked(SOON).unwrap();
    assert_ne!(first, second);
    // A picture from before isn't the first one that the guest sees when it goes on.
    rig.send(first, &made_up(1));
    rig.send(second, &made_up(2));
    assert!(rig.picture() == made_up(2));
}

#[test]
fn a_helper_that_ends_in_the_middle_of_a_picture_takes_the_camera_with_it() {
    let mut rig = Rig::new();
    rig.wait_for_picture();
    let of_use = rig.asked(SOON).unwrap();
    let mut left = 3;
    in_parts(of_use, &made_up(1), |part| {
        left -= 1;
        rig.helper.send_within(part, SOON).unwrap() && left > 0
    });
    let Rig { guest, slot, helper, link, .. } = rig;
    drop(helper);
    assert!(is_unplugged_soon(&guest));
    // What the guest still asks of it goes nowhere.
    guest.xhci.bar_write(0, DBOFF + u64::from(slot) * 4, 4, 3);
    assert!(!guest.xhci.camera_is_waited_for());
    link.set_paused(true);
    link.shutdown();
}

#[test]
fn a_helper_that_sends_rubbish_gets_none_of_it_to_the_guest() {
    let mut rig = Rig::new();
    rig.wait_for_picture();
    let of_use = rig.asked(SOON).unwrap();
    for rubbish in [&[2][..], &[0xff; 12], &[2; LONGEST_PACKET]] {
        assert!(rig.helper.send_within(rubbish, SOON).unwrap());
    }
    rig.send(of_use.wrapping_add(1), &made_up(1));
    rig.send(of_use, &made_up(2)[..PICTURE_BYTES - 1]);
    rig.send(of_use, &made_up(3));
    assert!(rig.picture() == made_up(3));
}

#[test]
fn the_end_of_the_machine_doesnt_wait_for_a_silent_helper() {
    let mut rig = Rig::new();
    rig.wait_for_picture();
    assert!(rig.asked(SOON).is_some());
    let started = Instant::now();
    rig.link.shutdown();
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert!(!is_plugged_in(&rig.guest));
}
