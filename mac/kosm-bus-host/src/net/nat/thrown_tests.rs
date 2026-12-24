// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

/// The TCP part of a segment.
fn segment(flags: u8, ack: u32, window: u16, rest: &[u8]) -> Vec<u8> {
    let header = 20 + if flags & SYN != 0 { rest.len() } else { 0 };
    let mut tcp = vec![0; 8];
    tcp.extend(ack.to_be_bytes());
    tcp.extend([(header as u8 / 4) << 4, flags]);
    tcp.extend(window.to_be_bytes());
    tcp.extend([0; 4]);
    tcp.extend(rest);
    tcp
}

#[test]
fn only_what_was_let_come_and_is_there_comes_again() {
    // The numbers begin again at 0 on the way.
    for first in [1000, 0u32.wrapping_sub(1000)] {
        let at = |n: u32| first.wrapping_add(n);
        for (unanswered, to) in [(1500, 1600), (1_000_000, 6400), (usize::MAX, 6400)] {
            let mut window = GuestWindow::of_syn(&segment(SYN, 0, 0xffff, &[1, 3, 3, 6]));
            let mut look =
                |ack, wide, rest: &[u8]| window.look_at(&segment(ACK, at(ack), wide, rest), || unanswered);
            assert!(!look(0, 100, &[]));
            assert!(!look(100, 0, &[]), "it is shut");
            assert!(!look(100, 50, b"data"), "smoltcp doesn't count that one");
            assert!(look(100, 50, &[]));
            assert!(!look(100, 50, &[]), "that one is under way");
            assert!(!look(50, 50, &[]), "an old one");
            assert!(look(101, 50, &[]));
            assert!(look(to - 1, 50, &[]));
            assert!(!look(to, 50, &[]), "it has everything");
            assert!(!look(to + 1, 50, &[]));
        }
    }
}

#[test]
fn a_window_that_is_shut_at_its_end_means_nothing() {
    let mut window = GuestWindow::of_syn(&segment(SYN, 0, 0xffff, &[1, 3, 3, 6]));
    for (ack, wide) in [(0, 100), (6400, 0), (6400, 100), (7000, 90), (12_800, 0), (12_800, 1), (12_864, 1)] {
        assert!(!window.look_at(&segment(ACK, ack, wide, &[]), || 5000), "{ack}, {wide}");
    }
}

#[test]
fn no_options_of_a_syn_and_no_length_are_too_strange() {
    let of = |options: &[u8]| scale(&segment(SYN, 0, 1, options));
    assert_eq!(of(&[2, 4, 5, 180, 1, 3, 3, 7]), 7);
    assert_eq!(of(&[3, 3, 255, 0]), MAX_SCALE);
    for options in
        [&[][..], &[3, 3, 0, 0], &[0, 3, 3, 7], &[2, 0, 0, 0], &[8, 255, 3, 3], &[1, 1, 1, 3], &[1, 1, 3, 3]]
    {
        assert_eq!(of(options), 0, "{options:?}");
    }
    let whole = segment(SYN, 0, 1, &[1, 3, 3, 7]);
    for len in 0..=whole.len() {
        for byte in [0, 0x50, 0xf0] {
            let mut tcp = whole[..len].to_vec();
            if let Some(header) = tcp.get_mut(12) {
                *header = byte;
            }
            for flags in [SYN, ACK, ACK | FIN, ACK | RST] {
                if let Some(at) = tcp.get_mut(13) {
                    *at = flags;
                }
                let mut window = GuestWindow { scale: MAX_SCALE, ..GuestWindow::default() };
                for wide in [0xffff, 0, 0xffff] {
                    if let Some(at) = tcp.get_mut(14..16) {
                        at.copy_from_slice(&u16::to_be_bytes(wide));
                    }
                    window.look_at(&tcp, || usize::MAX);
                }
            }
        }
    }
}
