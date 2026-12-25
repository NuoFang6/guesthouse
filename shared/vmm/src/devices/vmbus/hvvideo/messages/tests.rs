// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1

use super::super::memory;
use super::*;

/// A message as Linux writes it, whose second length counts its own header too.
fn from_guest(kind: u32, body: &[u8]) -> Vec<u8> {
    let length = 8 + body.len() as u32;
    let mut packet = [1, length, kind, length].map(u32::to_le_bytes).concat();
    packet.extend(body);
    packet
}

#[test]
fn every_message_is_read_as_the_guest_means_it() {
    let numbers = |numbers: &[u32]| numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>();
    let context = 0x0102_0304_0506_0708u64;
    let minus = |n: i32| n.cast_unsigned();
    let output = Output { is_on: true, offset: 16, depth: 32, width: 800, height: 600, pitch: 3200 };
    let part = ShapePart {
        index: 2,
        is_coloured: true,
        width: 32,
        height: 31,
        hot_x: 4,
        hot_y: 5,
        data: &[9, 8, 7],
    };
    let rectangle = Rectangle { left: -1, top: 2, right: 3, bottom: 4 };
    let place = [&context.to_le_bytes()[..], &[1], &(1u64 << 40).to_le_bytes()].concat();
    let none = [&context.to_le_bytes()[..], &[0], &(1u64 << 40).to_le_bytes()].concat();
    let of_output =
        [&context.to_le_bytes()[..], &[1, 1], &numbers(&[16]), &[32], &numbers(&[800, 600, 3200])].concat();
    for (kind, body, meant) in [
        (1, vec![3, 0, 5, 0], Request::Version(Version { major: 3, minor: 5 })),
        (3, place, Request::VideoMemory { context, at: Some(1 << 40) }),
        (3, none, Request::VideoMemory { context, at: None }),
        (5, of_output, Request::Situation { context, output: Some(output) }),
        (5, [&context.to_le_bytes()[..], &[0]].concat(), Request::Situation { context, output: None }),
        (
            7,
            [&[1u8, 0][..], &numbers(&[minus(-2), 7])].concat(),
            Request::PointerPosition { x: -2, y: 7, visible: true },
        ),
        (8, [&[2u8, 1][..], &numbers(&[32, 31, 4, 5]), &[9, 8, 7]].concat(), Request::PointerShape(part)),
        (10, [&[0u8, 1][..], &numbers(&[minus(-1), 2, 3, 4])].concat(), Request::Changes(vec![rectangle])),
        (10, vec![0, 0], Request::Changes(vec![])),
        (11, vec![], Request::BiosInfo),
        (13, vec![64], Request::Sizes { most: 64 }),
        (15, vec![], Request::Capabilities),
    ] {
        let packet = from_guest(kind, &body);
        assert_eq!(parse(&packet), Ok(meant), "{kind}");
        // Nothing is read of a packet that ends too early.
        for end in 0..packet.len() {
            assert_eq!(parse(&packet[..end]), Err(Wrong::TooShort), "{kind}, {end} bytes");
        }
    }
    for kind in [0, 2, 9, 17, u32::MAX] {
        assert_eq!(parse(&from_guest(kind, &[0; 64])), Err(Wrong::Unknown(kind)));
    }
}

#[test]
fn an_area_counts_if_some_of_it_is_on_the_screen() {
    let on = |left, top, right, bottom| Rectangle { left, top, right, bottom }.is_on(100, 50);
    assert!(on(0, 0, 100, 50) && on(-5, -5, 1, 1) && on(99, 49, i32::MAX, i32::MAX));
    assert!(on(i32::MIN, i32::MIN, i32::MAX, i32::MAX));
    for (left, top, right, bottom) in [
        (5, 5, 5, 9),
        (9, 5, 5, 9),
        (100, 0, 200, 50),
        (0, 50, 100, 60),
        (-9, 0, 0, 50),
        (0, i32::MIN, 9, -1),
    ] {
        assert!(!on(left, top, right, bottom), "{left} {top} {right} {bottom}");
    }
    assert!(!Rectangle { left: 0, top: 0, right: 9, bottom: 9 }.is_on(0, 0));
}

#[test]
fn a_guest_gets_as_many_sizes_as_it_has_room_for_and_the_first_is_the_one_to_begin_with() {
    for (most, count) in [(64, SIZES.len()), (255, SIZES.len()), (3, 3), (0, 0)] {
        let packet = sizes(most, SIZES[0]);
        let body = &packet[16..];
        assert_eq!(body[128..131], [count as u8, 0, 0]);
        assert_eq!(body.len(), 131 + count * 4);
        if count > 0 {
            assert_eq!((le16(body, 131), le16(body, 133)), SIZES[0]);
        }
    }
}

#[test]
fn each_size_is_there_once_and_fits_into_the_memory() {
    assert!(SIZES.len() <= MOST_SIZES);
    for (n, &(width, height)) in SIZES.iter().enumerate() {
        assert!(usize::from(width) * usize::from(height) * 4 <= memory::SIZE, "{width}x{height}");
        assert!(!SIZES[..n].contains(&(width, height)), "{width}x{height}");
    }
}

#[test]
fn answers_are_as_long_as_a_driver_expects() {
    let version = Version { major: 3, minor: 5 };
    for (packet, kind, length) in [
        (version_response(version), 2, 6),
        (video_memory_ack(1), 4, 8),
        (situation_ack(1), 6, 8),
        (feature_change(version, SIZES[0]), 9, 132),
        (feature_change(Version { minor: 6, ..version }, SIZES[0]), 9, 132),
        (feature_change(Version { minor: 3, ..version }, SIZES[0]), 9, 4),
        (feature_change(Version { minor: 0x103, ..version }, SIZES[0]), 9, 4),
        (bios_info(), 12, 16),
        (capabilities(), 16, 64),
    ] {
        let header = [0, 4, 8, 12].map(|at| le32(&packet, at));
        assert_eq!(header, [1, 8 + length, kind, length]);
        assert_eq!(packet.len(), 16 + length as usize);
    }
}

#[test]
fn a_viewers_size_comes_first_and_once() {
    for (first, count) in [((1024, 768), SIZES.len()), ((1000, 700), SIZES.len() + 1)] {
        let packet = sizes(64, first);
        let listed: Vec<_> =
            packet[16 + 131..].as_chunks::<4>().0.iter().map(|size| (le16(size, 0), le16(size, 2))).collect();
        assert_eq!((listed[0], listed.len(), packet[16 + 128]), (first, count, count as u8));
        assert_eq!(listed.iter().filter(|size| **size == first).count(), 1);
    }
}

#[test]
fn a_size_that_no_guest_is_asked_for_becomes_the_nearest() {
    for (viewer, asked) in [
        ((1920, 1080), (1920, 1080)),
        ((1283, 721), (1282, 720)),
        ((0, 0), (640, 480)),
        ((5120, 1440), (4094, 1440)),
        ((u32::MAX, u32::MAX), (4094, 4094)),
    ] {
        assert_eq!(nearest(viewer.0, viewer.1), asked);
    }
}

#[test]
fn the_monitors_block_is_whole_and_names_its_size() {
    for size in [SIZES[0], (640, 480), (2560, 1440), (3840, 2160), (4094, 4094)] {
        let block = edid::block(size);
        assert_eq!(block[..8], [0, 255, 255, 255, 255, 255, 255, 0]);
        assert_eq!(block.iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte)), 0);
        let timing = &block[54..72];
        let upper = |low: usize| u32::from(timing[low]) | u32::from(timing[low + 2] >> 4) << 8;
        let gap = |low: usize| u32::from(timing[low]) | u32::from(timing[low + 1] & 15) << 8;
        let ((width, height), (across, down)) = ((upper(2), upper(5)), (gap(3), gap(6)));
        assert_eq!((width, height), (size.0.into(), size.1.into()));
        let clock = u32::from(le16(timing, 0)) * 10_000;
        let rate = f64::from(clock) / f64::from((width + across) * (height + down));
        assert!((rate - 60.0).abs() < 0.1 || clock == 655_350_000, "{size:?} at {rate} Hz");
        // Long enough for the least gap that VESA has.
        assert!(across == 160 && f64::from(down) / f64::from(height + down) / 60.0 > 0.000_459, "{size:?}");
    }
}
