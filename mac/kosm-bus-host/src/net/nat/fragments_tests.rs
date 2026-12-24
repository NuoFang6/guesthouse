// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Long datagrams in pieces, both ways.

use super::super::tests_v6::{GUEST_V6, Nat};
use super::*;
use crate::net::dhcp_dns::{
    GUEST_IPV4, GW_IPV4, GW_IPV6_ULA, GW_MAC, build_ipv4_udp_frame, build_ipv6_udp_frame,
};
use smoltcp::wire::EthernetAddress;
use std::net::UdpSocket;
use std::time::Instant;

const MTU: usize = 1500;

fn long_frame(v6: bool, port: u16, len: usize) -> Vec<u8> {
    let (mac, data) = (EthernetAddress([2, 0, 0, 0, 0, 1]), numbers(len));
    if v6 {
        build_ipv6_udp_frame(mac, GW_MAC, GUEST_V6, GW_IPV6_ULA, 5000, port, &data).unwrap()
    } else {
        build_ipv4_udp_frame(mac, GW_MAC, GUEST_IPV4, GW_IPV4, 5000, port, 7, &data).unwrap()
    }
}

fn numbers(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i / 8 + i) as u8).collect()
}

fn cut(frame: &[u8], id: u32) -> Vec<Vec<u8>> {
    let (mut pieces, mut id) = (Vec::new(), id);
    send_in_pieces(frame, MTU, &mut id, |piece| pieces.push(piece.to_vec()));
    pieces
}

#[test]
fn a_datagram_is_the_same_after_it_was_in_pieces_in_whatever_order_they_come() {
    for v6 in [false, true] {
        for len in [1400, 1472, 1473, 5000, 65_000] {
            let whole = long_frame(v6, 9, len);
            let mut pieces = cut(&whole, 1);
            assert!(pieces.iter().all(|piece| piece.len() <= ETH_HLEN + MTU));
            if whole.len() <= ETH_HLEN + MTU {
                assert_eq!(pieces, [whole]);
                continue;
            }
            for _ in 0..2 {
                let mut fragments = Fragments::default();
                let (last, others) = pieces.split_last().unwrap();
                for piece in others {
                    assert!(fragments.take(piece).is_none());
                    // One that comes twice does no harm.
                    assert!(fragments.take(piece).is_none());
                }
                assert!(fragments.take(last) == Some(whole.clone()), "{len} bytes came changed");
                assert!(fragments.0.is_empty());
                pieces.reverse();
            }
        }
    }
}

#[test]
fn pieces_that_do_not_fit_together_are_dropped() {
    // The last piece ends in the middle of a step of eight.
    let pieces = cut(&long_frame(false, 9, 5001), 1);
    let place = |piece: &[u8], place: u16| {
        let mut piece = piece.to_vec();
        piece[ETH_HLEN + 6..ETH_HLEN + 8].copy_from_slice(&place.to_be_bytes());
        piece
    };
    let bad = [
        // Over the one before.
        place(&pieces[1], MORE | 1),
        // Behind the end.
        place(&pieces[1], MORE | 1000),
        // A second end.
        place(&pieces[1], 1000),
    ];
    for bad in bad {
        let mut fragments = Fragments::default();
        assert!(fragments.take(&pieces[0]).is_none());
        assert!(fragments.take(&pieces[3]).is_none());
        assert!(fragments.take(&bad).is_none());
        assert!(fragments.0.is_empty(), "the rest is still waited for");
    }

    // Longer than any packet, or not in steps of eight.
    let mut fragments = Fragments::default();
    assert!(fragments.take(&place(&pieces[0], 0x1fff)).is_none());
    assert!(fragments.take(&place(&pieces[3], MORE)).is_none());
    for v6 in [false, true] {
        let piece = &cut(&long_frame(v6, 9, 5000), 1)[1];
        for len in 0..piece.len() {
            assert!(fragments.take(&piece[..len]).is_none());
        }
    }
    assert!(fragments.0.is_empty());
}

#[test]
fn a_guest_that_never_sends_the_rest_takes_little_memory() {
    let mut fragments = Fragments::default();
    for id in 0..100u16 {
        let mut piece = cut(&long_frame(false, 9, 65_000), 1).swap_remove(40);
        piece[ETH_HLEN + 4..ETH_HLEN + 6].copy_from_slice(&id.to_be_bytes());
        assert!(fragments.take(&piece).is_none());
    }
    assert_eq!(fragments.0.len(), MOST_WAITING);
    assert!(fragments.0.iter().all(|waiting| waiting.data.capacity() <= 2 * LONGEST));

    // Small ones without end.
    let mut fragments = Fragments::default();
    let long = long_frame(false, 9, 65_000);
    let mut most = 0;
    send_in_pieces(&long, 28, &mut 1, |piece| {
        assert!(fragments.take(piece).is_none());
        most = most.max(fragments.0.iter().map(|waiting| waiting.got.len()).max().unwrap_or(0));
    });
    assert_eq!(most, MOST_PIECES);

    if let Some(long_ago) = ConnectionInstant::now().checked_sub(PATIENCE) {
        fragments.0.iter_mut().for_each(|waiting| waiting.since = long_ago);
        assert!(fragments.take(&[]).is_none());
        assert!(fragments.0.is_empty());
    }
}

/// As from a guest that cuts for an MTU of 1500 to a program that answers with all it got. With a longer one of its
/// card it does so once it has heard that the way out takes no more.
#[test]
fn a_long_datagram_gets_to_the_host_and_back() {
    // macOS sends none over 9216 bytes.
    const LEN: usize = if cfg!(target_os = "macos") { 8000 } else { 20_000 };
    let ways = [(false, "127.0.0.1:0"), (true, "[::1]:0")];
    for ((v6, address), mtu) in ways.into_iter().flat_map(|way| [(way, MTU), (way, 32_768)]) {
        let server = UdpSocket::bind(address).unwrap();
        server.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut nat = Nat::new(true);
        nat.engine.mtu = mtu as u32;
        nat.engine.dev.tx_sink.set_mtu(mtu);
        for piece in cut(&long_frame(v6, server.local_addr().unwrap().port(), LEN), 1) {
            nat.engine.process_guest_frame(&piece);
        }
        let mut data = vec![0; 65_536];
        let (len, from) = server.recv_from(&mut data).expect("the datagram");
        assert!(data[..len] == numbers(LEN), "{len} bytes that weren't sent");
        server.send_to(&data[..len], from).unwrap();

        let end = Instant::now() + Duration::from_secs(10);
        let mut fragments = Fragments::default();
        let whole = 'whole: loop {
            assert!(Instant::now() < end, "no answer");
            let ids: Vec<usize> = nat.engine.udp_by_id.keys().copied().collect();
            for id in ids {
                nat.engine.read_udp_nat(id);
            }
            for piece in nat.answers() {
                assert!(piece.len() <= ETH_HLEN + mtu);
                let whole = if mtu > LEN { Some(piece) } else { fragments.take(&piece) };
                if let Some(whole) = whole {
                    break 'whole whole;
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(whole[whole.len() - len..] == data[..len], "the answer came changed");
    }
}
