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

/// A frame with these TCP ports. The numbers are where they are in either direction.
fn tcp_frame(kind: u8, header: usize, tcp: &[u8]) -> Vec<u8> {
    let mut frame = vec![0; ETH_HLEN + header];
    frame[ETH_HLEN] = kind;
    frame.extend(tcp);
    frame
}

const KINDS: [(u8, usize); 3] = [(0x45, 20), (0x4f, 60), (0x60, 40)];

#[test]
fn an_ack_is_kept_until_its_segment_goes_out() {
    for (kind, header) in KINDS {
        let ack = |port: u16, number: u32, window: u16| {
            let mut tcp = segment(ACK, number, window, &[]);
            tcp[..2].copy_from_slice(&port.to_be_bytes());
            tcp
        };
        let data = |port: u16, number: u32, len: usize| {
            let mut tcp = vec![0; 20 + len];
            tcp[2..4].copy_from_slice(&port.to_be_bytes());
            tcp[4..8].copy_from_slice(&number.to_be_bytes());
            tcp[12] = 5 << 4;
            tcp_frame(kind, header, &tcp)
        };
        let mut repeats = Repeats::default();
        let expect = |repeats: &mut Repeats, id, tcp: &[u8]| {
            repeats.expect(id, &tcp_frame(kind, header, tcp), tcp);
        };
        expect(&mut repeats, 1, &ack(7, 8, 5));
        expect(&mut repeats, 1, &ack(7, 9, 5));
        expect(&mut repeats, 2, &ack(6, 9, 5));
        assert_eq!(repeats.all.len(), 2, "one for each connection");
        for (other, why) in [(data(7, 8, 1), "an older one"), (data(5, 9, 1), "another connection's")] {
            repeats.goes_out(&other);
            assert_eq!(repeats.all.len(), 2, "{why}");
        }
        for len in 0..=ETH_HLEN + header + 20 {
            repeats.goes_out(&data(7, 9, 1)[..len]);
            assert_eq!(repeats.all.len(), 2, "{len} bytes");
        }
        repeats.goes_out(&data(7, 9, 1));
        assert!(repeats.all.iter().map(|one| one.id).eq([2]));

        // The guest's newest window counts, and one that got on misses something else.
        repeats.hear(2, &ack(6, 9, 77));
        assert!(repeats.all[0].ack == tcp_frame(kind, header, &ack(6, 9, 77)));
        repeats.hear(3, &ack(6, 10, 78));
        assert!(repeats.all[0].ack == tcp_frame(kind, header, &ack(6, 9, 77)));
        repeats.hear(2, &ack(6, 10, 78));
        assert!(repeats.all[0].ack == tcp_frame(kind, header, &ack(6, 10, 78)));
        repeats.hear(2, &ack(6, 9, 79));
        assert!(repeats.all[0].ack == tcp_frame(kind, header, &ack(6, 10, 78)), "an old one");

        // What it sends itself moves its own number on, also round 0, and never back.
        let with_data = |seq: u32, flags: u8, len: usize| {
            let mut tcp = segment(flags, 10, 78, &vec![0; len]);
            tcp[..2].copy_from_slice(&6u16.to_be_bytes());
            tcp[4..8].copy_from_slice(&seq.to_be_bytes());
            tcp
        };
        for (seq, flags, len, next) in [
            (0, ACK, 0, 0),
            (0, ACK, 100, 100),
            (50, ACK, 10, 100),
            (100, ACK | FIN, 0, 101),
            (0x7fff_0000, ACK, 1, 0x7fff_0001),
            (0xfff0_0000, ACK, 1, 0xfff0_0001),
            (0xffff_fff0, ACK, 0x20, 0x10),
        ] {
            repeats.hear(2, &with_data(seq, flags, len));
            assert!(repeats.all[0].ack == tcp_frame(kind, header, &with_data(next, ACK, 0)), "{seq}");
        }
        for len in 0..16 {
            let mut repeats = Repeats::default();
            expect(&mut repeats, 2, &ack(6, 9, 5));
            repeats.hear(2, &ack(6, 9, 6)[..len]);
            assert!(repeats.all.is_empty(), "{len} bytes");
        }
        repeats.hear(2, &with_data(0x10, ACK | RST, 0));
        assert!(repeats.all.is_empty());
    }
}

#[test]
fn an_ack_that_comes_again_is_counted_as_smoltcp_does() {
    let count = |all: &[(u16, &[u8], bool)]| -> Vec<bool> {
        let mut window = GuestWindow::default();
        all.iter()
            .map(|(wide, data, sent)| window.is_repeated(&segment(ACK, 9, *wide, data), *sent))
            .collect()
    };
    let same = (5, &b""[..], true);
    assert_eq!(count(&[same; 5]), [false, false, false, true, true]);
    let data = (5, &b"data"[..], true);
    assert_eq!(count(&[same, same, data, same, same, same]), [false, false, false, false, false, true]);
    let idle = (5, &b""[..], false);
    assert_eq!(count(&[idle, idle, idle, idle, same, same, same])[3..], [false, false, false, true]);
    let other = (6, &b"data"[..], true);
    let wider = (6, &b""[..], true);
    assert_eq!(count(&[same, other, wider, wider, wider]), [false, false, false, false, true]);
}

/// Whatever a guest sends, no more than this is kept for it beside its queue.
#[test]
fn the_kept_acks_have_a_limit() {
    let all = crate::net::egress::NatBudget::from_total(usize::MAX).max_tcp;
    let mut repeats = Repeats::default();
    for (kind, header) in KINDS {
        for n in 0..10 * all {
            // As long a header as there can be, and much behind it.
            let mut tcp = segment(ACK, n as u32, 5, &[7; 1400]);
            tcp[12] = 15 << 4;
            repeats.expect(n % all, &tcp_frame(kind, header, &tcp), &tcp);
        }
        let bytes: usize = repeats.all.iter().map(|one| one.ack.capacity()).sum();
        assert_eq!(repeats.all.len(), all);
        assert!(bytes <= all * Repeats::MOST_BYTES && bytes < 35_000, "{bytes} bytes");
    }
    for frame in [&[][..], &[0x45; 13], &[0x45; 14], &[0x4f; 60]] {
        let mut repeats = Repeats::default();
        repeats.expect(1, frame, &segment(ACK, 1, 5, &[]));
        assert!(repeats.all.is_empty(), "{} bytes", frame.len());
    }
}

#[test]
fn a_frame_gets_another_window_and_nothing_else_changes() {
    for (kind, header) in KINDS {
        let mut frame: Vec<u8> = (0..ETH_HLEN + header + 24).map(|n| n as u8).collect();
        frame[ETH_HLEN] = kind;
        let mut expected = frame.clone();
        expected[ETH_HLEN + header + 14..][..2].copy_from_slice(&[0x12, 0x34]);
        assert!(with_window(&frame, 0x1234) == Some(expected));
        for len in 0..ETH_HLEN + header + 16 {
            assert!(with_window(&frame[..len], 1).is_none(), "{len} bytes");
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
