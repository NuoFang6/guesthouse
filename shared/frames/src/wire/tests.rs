use super::*;
use crate::{Colour, Descriptor, Format, Frame, MOST_SLOTS, Release, Ring};

fn every_kind() -> Vec<Packet> {
    let format = Format { fourcc: 0x3432_5258, modifier: 0 };
    let descriptor =
        Descriptor { width: 1920, height: 1080, stride: 7680, offset: 0, format, colour: Colour::SRGB };
    vec![
        Packet::Message(Message::Ring(Ring { generation: 3, slots: 2, size: 8_294_400 })),
        Packet::Handles(Handles { generation: 3, handles: vec![0x5f8, 0x604] }),
        Packet::Message(Message::Frame(Frame { generation: 3, slot: 1, sequence: 42, descriptor })),
        Packet::Message(Message::Release(Release { generation: 3, slot: 0 })),
        Packet::NoPicture,
        Packet::Mode(Mode { width: 2560, height: 1440, refresh_millihertz: 144_000 }),
        Packet::CursorImage(CursorImage { shape: 9, pixels: vec![0xff; 32 * 32 * 4] }),
        Packet::Input(Input::MoveTo { x: 100.5, y: 3.0 }),
        Packet::Input(Input::Key { code: 30, down: false }),
        Packet::SlotsWanted(SlotsWanted {
            generation: 2,
            slots: 3,
            width: 2560,
            height: 1440,
            dxgi_format: 87,
            process_id: 1184,
        }),
    ]
}

#[test]
fn every_packet_comes_back_as_it_went() {
    for packet in every_kind() {
        let bytes = packet.encode();
        let mut stream = Reassembly::default();
        stream.feed(&bytes);
        assert_eq!(stream.take(), Ok(Some(packet)));
        assert_eq!(stream.take(), Ok(None));
    }
}

#[test]
fn packets_split_anywhere_and_run_together_are_read_in_order() {
    let packets = every_kind();
    let bytes: Vec<u8> = packets.iter().flat_map(Packet::encode).collect();
    for piece in [1, 3, 7, 64] {
        let mut stream = Reassembly::default();
        let mut read = Vec::new();
        for chunk in bytes.chunks(piece) {
            stream.feed(chunk);
            while let Some(packet) = stream.take().unwrap() {
                read.push(packet);
            }
        }
        assert_eq!(read, packets, "in pieces of {piece}");
    }
}

#[test]
fn a_length_past_the_cap_is_refused_before_anything_is_held() {
    let mut stream = Reassembly::default();
    stream.feed(&(MOST_PACKET + 1).to_le_bytes());
    assert_eq!(stream.take(), Err(WireError::BadLength(MOST_PACKET + 1)));
}

#[test]
fn a_packet_shorter_than_its_header_is_refused() {
    let mut stream = Reassembly::default();
    stream.feed(&3u32.to_le_bytes());
    stream.feed(&[0, 0, 0]);
    assert_eq!(stream.take(), Err(WireError::BadLength(3)));
}

#[test]
fn more_handles_than_slots_can_be_is_malformed() {
    let too_many = Handles { generation: 1, handles: vec![1; MOST_SLOTS as usize + 1] };
    let bytes = Packet::Handles(too_many).encode();
    assert_eq!(Packet::decode(&bytes[4..]), Err(WireError::Malformed));
}

#[test]
fn a_handle_count_that_disagrees_with_the_body_is_malformed() {
    let mut bytes = Packet::Handles(Handles { generation: 1, handles: vec![7, 8] }).encode();
    bytes.truncate(bytes.len() - 8);
    assert_eq!(Packet::decode(&bytes[4..]), Err(WireError::Malformed));
}

#[test]
fn other_streams_versions_and_kinds_are_told_apart() {
    let good = Packet::NoPicture.encode();
    let mut other = good.clone();
    other[4..8].copy_from_slice(b"XXXX");
    assert_eq!(Packet::decode(&other[4..]), Err(WireError::NotOurs));
    let mut newer = good.clone();
    newer[8..10].copy_from_slice(&(WIRE_VERSION + 1).to_le_bytes());
    assert_eq!(Packet::decode(&newer[4..]), Err(WireError::OtherVersion(WIRE_VERSION + 1)));
    let mut unknown = good;
    unknown[10..12].copy_from_slice(&99u16.to_le_bytes());
    assert_eq!(Packet::decode(&unknown[4..]), Err(WireError::UnknownKind(99)));
}

#[test]
fn a_mode_or_no_picture_with_a_wrong_body_is_malformed() {
    let mut mode = Packet::Mode(Mode { width: 1, height: 2, refresh_millihertz: 3 }).encode();
    mode.push(0);
    assert_eq!(Packet::decode(&mode[4..]), Err(WireError::Malformed));
    let mut none = Packet::NoPicture.encode();
    none.push(0);
    assert_eq!(Packet::decode(&none[4..]), Err(WireError::Malformed));
}

#[test]
fn a_bad_message_inside_says_what_was_wrong_with_it() {
    let mut bytes = Packet::Message(Message::CursorWanted).encode();
    let at = 4 + HEADER;
    bytes[at..at + 4].copy_from_slice(b"XXXX");
    assert_eq!(Packet::decode(&bytes[4..]), Err(WireError::Message(DecodeError::NotOurs)));
}

#[test]
fn the_largest_cursor_a_viewer_takes_fits_in_one_packet() {
    let image = CursorImage { shape: 1, pixels: vec![0; 256 * 256 * 4] };
    let bytes = Packet::CursorImage(image.clone()).encode();
    assert!(bytes.len() as u32 - 4 <= MOST_PACKET);
    assert_eq!(Packet::decode(&bytes[4..]), Ok(Packet::CursorImage(image)));
}

#[test]
fn a_cursor_image_with_no_shape_number_is_malformed() {
    let mut bytes = Packet::CursorImage(CursorImage { shape: 1, pixels: Vec::new() }).encode();
    bytes.truncate(bytes.len() - 4);
    assert_eq!(Packet::decode(&bytes[4..]), Err(WireError::Malformed));
}

#[test]
fn an_input_line_that_isnt_one_is_malformed() {
    let mut bytes = Packet::Input(Input::Key { code: 30, down: true }).encode();
    let last = bytes.len() - 1;
    bytes[last] = b'7';
    assert_eq!(Packet::decode(&bytes[4..]), Err(WireError::Malformed));
}

/// The bytes a Windows guest's display driver writes, which its C++ (`HostWire.h`) must match.
#[test]
fn slots_wanted_is_the_bytes_the_driver_writes() {
    let wanted = SlotsWanted {
        generation: 1,
        slots: 3,
        width: 1920,
        height: 1080,
        dxgi_format: 87,
        process_id: 0x4a0,
    };
    let hex: String = Packet::SlotsWanted(wanted).encode().iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(
        hex,
        concat!(
            "24000000",
            "47484757",
            "0100",
            "0700", // length, "GHGW", wire version 1, SLOTS_WANTED
            "01000000",
            "03000000",
            "80070000",
            "38040000",
            "57000000",         // generation, slots, 1920, 1080, format 87
            "a004000000000000", // process 0x4a0
        )
    );
}

#[test]
fn a_ring_of_no_slots_or_too_many_is_malformed() {
    for slots in [0, MOST_SLOTS + 1] {
        let wanted =
            SlotsWanted { generation: 1, slots, width: 8, height: 8, dxgi_format: 87, process_id: 1 };
        let bytes = Packet::SlotsWanted(wanted).encode();
        assert_eq!(Packet::decode(&bytes[4..]), Err(WireError::Malformed));
    }
}

/// A frame and a release as a Windows guest's display driver writes and reads them, which its C++
/// (`HostWire.h`) must match.
#[test]
fn a_frame_and_a_release_are_the_bytes_the_driver_writes_and_reads() {
    let format = Format { fourcc: u32::from_le_bytes(*b"AR24"), modifier: 0 };
    let descriptor =
        Descriptor { width: 1920, height: 1080, stride: 7680, offset: 0, format, colour: Colour::SRGB };
    let frame = Frame { generation: 1, slot: 2, sequence: 5, descriptor };
    let hex = |packet: Packet| packet.encode().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert_eq!(
        hex(Packet::Message(Message::Frame(frame))),
        concat!(
            "44000000",
            "47484757",
            "0100",
            "0100", // length 68, "GHGW", wire version 1, MESSAGE
            "47484652",
            "0200",
            "0300", // "GHFR", message version 2, FRAME
            "01000000",
            "02000000",
            "0500000000000000", // generation, slot, sequence
            "80070000",
            "38040000",
            "001e0000",
            "0000000000000000", // 1920, 1080, stride 7680, offset 0
            "41523234",
            "0000000000000000",
            "010d0001", // "AR24", modifier 0, BT.709, sRGB, identity, full
        )
    );
    assert_eq!(
        hex(Packet::Message(Message::Release(Release { generation: 1, slot: 2 }))),
        concat!("18000000", "47484757", "0100", "0100", "47484652", "0200", "0400", "01000000", "02000000")
    );
}

/// The cursor's shape, pixels and place as a Windows guest's display driver writes them, which its
/// C++ (`HostWire.h`) must match.
#[test]
fn the_cursor_is_the_bytes_the_driver_writes() {
    let hex = |packet: Packet| packet.encode().iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let shape = crate::CursorShape { shape: 4, width: 2, height: 1, pitch: 8, hot_x: 1, hot_y: 0, size: 8 };
    assert_eq!(
        hex(Packet::Message(Message::CursorShape(shape))),
        concat!(
            "2c000000", "47484757", "0100", "0100", "47484652", "0200",
            "0700", // length 44, CURSOR_SHAPE
            "04000000", "02000000", "01000000", "08000000", "01000000", "00000000", "08000000",
        )
    );
    assert_eq!(
        hex(Packet::CursorImage(CursorImage { shape: 4, pixels: vec![1, 2, 3, 4, 5, 6, 7, 8] })),
        concat!("14000000", "47484757", "0100", "0500", "04000000", "0102030405060708")
    );
    let moved = crate::CursorMove { x: -3, y: 20, visible: true, sdr_white_nits: 80 };
    assert_eq!(
        hex(Packet::Message(Message::CursorMove(moved))),
        concat!(
            "1d000000", "47484757", "0100", "0100", "47484652", "0200", "0800", "fdffffff", "14000000", "01",
            "50000000"
        )
    );
}

#[test]
fn clipboard_packet_roundtrips_utf8_and_rejects_oversized_or_bad_utf8() {
    let text = "café — 日本語\nline2".to_owned();
    let encoded = Packet::Clipboard(text.clone()).encode();
    assert_eq!(Packet::decode(&encoded[4..]), Ok(Packet::Clipboard(text)));

    let mut bad_utf8 = Packet::Clipboard("a".into()).encode();
    *bad_utf8.last_mut().unwrap() = 0xff;
    assert_eq!(Packet::decode(&bad_utf8[4..]), Err(WireError::Malformed));

    let too_big = Packet::Clipboard("x".repeat(MOST_CLIPBOARD_BYTES + 1)).encode();
    assert_eq!(Packet::decode(&too_big[4..]), Err(WireError::Malformed));
}
