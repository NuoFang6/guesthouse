// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::stand_in::{StandIn, batch, stand_in};
use super::*;
use crate::os_poll::{Event, Poller};
use std::time::Instant;
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::WaitForSingleObject;

fn port() -> (SwitchPort, StandIn) {
    let (port, network) = stand_in();
    (SwitchPort::new(OwnedFd::Handle(port), 1500).unwrap(), network)
}

/// What there is now, without those that are none.
fn frames(port: &mut SwitchPort) -> Vec<Vec<u8>> {
    let mut buf = vec![0; port.max_packet_size()];
    let mut frames = Vec::new();
    while let Some(len) = port.read_packet(&mut buf).unwrap() {
        if len > 0 {
            frames.push(buf[..len].to_vec());
        }
    }
    frames
}

fn wakes(port: &SwitchPort) -> bool {
    // SAFETY: no memory is passed, and the event is open.
    unsafe { WaitForSingleObject(port.wake_fd().handle(), 20_000) == WAIT_OBJECT_0 }
}

#[test]
fn a_batch_is_read_frame_by_frame_and_never_beyond_its_end() {
    let whole = batch(&[b"one", b"another one", b"", b"last"]);
    let mut read = Vec::new();
    let mut at = Some(0);
    while let Some(here) = at {
        let (frame, next) = frame_at(&whole, here).unwrap();
        read.push(&whole[frame]);
        at = next;
    }
    assert_eq!(read, [&b"one"[..], b"another one", b"", b"last"]);

    let words = |len: u32, next: u32| [len.to_le_bytes(), next.to_le_bytes()].concat();
    let refused = |batch: &[u8], at| assert!(frame_at(batch, at).is_none(), "{batch:?} at {at}");
    refused(&[], 0);
    refused(&words(0, 0)[..7], 0);
    refused(&words(1, 0), 0);
    refused(&words(u32::MAX, 0), 0);
    // One that would be read again and again, and one whose next header is within its frame.
    refused(&words(0, 1), 0);
    refused(&[words(4, 11), vec![0; 20]].concat(), 0);
    refused(&words(0, 0), 8);
    refused(&words(0, 0), usize::MAX);
    // Past the end, which shows at the next one.
    let (_, next) = frame_at(&words(0, u32::MAX), 0).unwrap();
    refused(&words(0, u32::MAX), next.unwrap());
}

#[test]
fn frames_come_in_order_and_each_wait_ends_with_one() {
    let (mut port, network) = port();
    assert!(frames(&mut port).is_empty());
    let mut heard = Vec::new();
    let mut sent = Vec::new();
    for round in 0..300u32 {
        let some: Vec<Vec<u8>> =
            (0..1 + round % 5).map(|n| [round.to_le_bytes(), n.to_le_bytes()].concat()).collect();
        network.send(&some.iter().map(Vec::as_slice).collect::<Vec<_>>());
        sent.extend(some);
        // As the engine does it: the wake is taken back, and then there is a look.
        let end = Instant::now() + Duration::from_secs(20);
        while heard.len() < sent.len() && round % 3 == 0 {
            assert!(wakes(&port) && Instant::now() < end, "round {round}");
            port.drain_wake();
            heard.extend(frames(&mut port));
        }
    }
    while heard.len() < sent.len() {
        assert!(wakes(&port));
        port.drain_wake();
        heard.extend(frames(&mut port));
    }
    assert_eq!(heard, sent);
}

#[test]
fn a_batch_that_makes_no_sense_costs_no_more_than_itself() {
    let (mut port, network) = port();
    network.send_as_it_is(&[0xff; 40]);
    network.send(&[b"after it"]);
    let mut heard = Vec::new();
    while heard.is_empty() {
        assert!(wakes(&port));
        port.drain_wake();
        heard = frames(&mut port);
    }
    assert_eq!(heard, [b"after it"]);
    assert!(!port.gone());
}

#[test]
fn a_frame_goes_out_whole_with_nothing_of_an_earlier_one() {
    let (mut port, network) = port();
    for _ in 0..WRITES {
        port.write_packet(&[7; 1514]).unwrap();
        assert_eq!(network.next(|_| true), [7; 1514]);
    }
    port.write_packet(b"short").unwrap();
    let short = network.next(|_| true);
    assert_eq!((&short[..5], short.len()), (&b"short"[..], SHORTEST));
    assert!(short[5..].iter().all(|byte| *byte == 0));
    assert!(port.write_packet(&[0; 1515]).is_err(), "longer than the network's frames");
}

/// A network that takes nothing any more doesn't stop the guest or take memory without end.
#[test]
fn what_the_network_does_not_take_is_lost_after_a_while() {
    let (mut port, network) = port();
    let taken = (0..5000).take_while(|_| port.write_packet(&[1; 1514]).is_ok()).count();
    assert!((WRITES..5000).contains(&taken), "{taken}");
    let full = port.write_packet(&[1; 1514]).unwrap_err();
    assert_eq!(full.kind(), io::ErrorKind::WouldBlock);
    for _ in 0..taken {
        network.next(|_| true);
    }
    port.write_packet(&[2; 60]).unwrap();
    assert_eq!(network.next(|_| true), [2; 60]);
}

#[test]
fn a_port_that_has_gone_wakes_and_says_so() {
    let (mut port, network) = port();
    let poller = Poller::new().unwrap();
    poller.add_read(port.wake_fd(), 1).unwrap();
    drop(network);
    let mut events = [Event::default(); 16];
    assert_eq!(poller.wait(&mut events, Some(Duration::from_secs(20))).unwrap(), 1);
    assert!(frames(&mut port).is_empty() && port.gone());
}
