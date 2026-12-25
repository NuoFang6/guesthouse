use super::*;

fn all() -> Vec<Word> {
    let part = Rectangle { left: -1, top: 2, right: i32::MAX, bottom: i32::MIN };
    let made = Made { format: 87, has_red_first: true, by_card: 1234, by_processor: 567 };
    let copy = Order { number: 3, surface: 4, size: (800, 600), part, pitch: None, within: 1900 };
    let mut all = vec![
        Word::Prepare,
        Word::Open { surface: 1 << 40, handle: 0x24 },
        Word::Forget { surface: 7 },
        Word::Copy(copy),
        Word::Copy(Order { pitch: Some(3328), ..copy }),
        Word::Model(Model { number: 6, size: (800, 600), pitch: Some(3328) }),
        Word::Model(Model { number: 7, size: (800, 600), pitch: None }),
        Word::Modelled { number: 6, data: vec![7; MOST_DATA] },
        Word::Begun { number: 6 },
        Word::Buffer { handle: 0x28, bytes: 1 << 33 },
        Word::Ready("a card".into()),
        Word::NoCard(String::new()),
        Word::Copied { number: 9, made },
    ];
    let at = Some(Place { bus: 3, device: 0, function: 1 });
    let screens = [Screen::Card(Vendor::Amd, at), Screen::Card(Vendor::Nvidia, None), Screen::Warp];
    all.extend(screens.map(Word::Start));
    let not = |kind| Word::NotCopied { number: 5, kind, why: "it can't".into() };
    all.extend([NotMade::Refused, NotMade::NotYet, NotMade::Failed].map(not));
    all
}

#[test]
fn each_word_is_read_as_it_was_written() {
    let mut pipe = Vec::new();
    all().iter().for_each(|word| word.send(&mut pipe).unwrap());
    let mut from = &pipe[..];
    for word in all() {
        assert_eq!(Word::read(&mut from).unwrap(), Some(word));
    }
    assert_eq!(Word::read(&mut from).unwrap(), None);
}

#[test]
fn a_word_that_is_cut_or_changed_is_an_error_and_no_panic() {
    for word in all() {
        let bytes = word.encode();
        let has_text = matches!(word, Word::Ready(_) | Word::NoCard(_) | Word::NotCopied { .. });
        // One with the most data has no room for a byte more, but may have less.
        let has_data = matches!(word, Word::Modelled { .. });
        for cut in 0..bytes.len() {
            assert!(Word::parse(&bytes[..cut]).is_none() || has_text || has_data, "{word:?} of {cut} bytes");
        }
        assert!(Word::parse(&[&bytes[..], &[0]].concat()).is_none() || has_text, "{word:?} and a byte");
        for at in 0..bytes.len() {
            for value in [0, 1, 0x7F, 0xFF] {
                let mut wrong = bytes.clone();
                wrong[at] = value;
                let _ = Word::parse(&wrong);
            }
        }
    }
    assert!(Word::read(&mut &(LONGEST as u32 + 1).to_le_bytes()[..]).is_err());
    assert!(Word::read(&mut &[1, 0][..]).is_err());
}

#[test]
fn a_long_reason_is_cut_between_two_letters() {
    let word = Word::NotCopied { number: 1, kind: NotMade::Failed, why: "ä".repeat(LONGEST) };
    let mut pipe = Vec::new();
    word.send(&mut pipe).unwrap();
    let Some(Word::NotCopied { why, .. }) = Word::read(&mut &pipe[..]).unwrap() else { panic!() };
    assert!(why.len() > 100 && why.chars().all(|letter| letter == 'ä'), "{} bytes", why.len());
}

#[test]
fn an_order_is_for_a_part_of_the_surface_that_isnt_too_large() {
    let order = |[left, top, right, bottom]: [i32; 4], size| {
        let part = Rectangle { left, top, right, bottom };
        Order { number: 1, surface: 1, size, part, pitch: None, within: 1 }.bytes()
    };
    assert_eq!(order([0, 0, 800, 600], (800, 600)), Some(800 * 600 * 4));
    assert_eq!(order([799, 599, 800, 600], (800, 600)), Some(4));
    assert_eq!(order([0, 0, 7680, 4320], (7680, 4320)), Some(MOST_BYTES));
    for (part, size) in [
        ([0, 0, 801, 600], (800, 600)),
        ([-1, 0, 10, 10], (800, 600)),
        ([10, 10, 10, 20], (800, 600)),
        ([20, 10, 10, 20], (800, 600)),
        ([i32::MIN, i32::MIN, i32::MAX, i32::MAX], (u32::MAX, u32::MAX)),
        ([0, 0, i32::MAX, i32::MAX], (u32::MAX, u32::MAX)),
        ([0, 0, 7681, 4320], (7681, 4320)),
        // Few pixels, but as many rows as nothing has.
        ([0, 0, 1, 1 << 20], (1, 1 << 20)),
        ([0, 0, 1 << 20, 1], (1 << 20, 1)),
    ] {
        assert_eq!(order(part, size), None, "{part:?} of {size:?}");
    }
}

#[test]
fn a_picture_in_rows_has_whole_ones_that_a_card_can_copy() {
    assert_eq!(bytes_in_rows((800, 600), 3328), Some(3328 * 600));
    assert_eq!(bytes_in_rows((832, 600), 3328), Some(3328 * 600));
    assert_eq!(bytes_in_rows((7680, 4320), 30720), Some(MOST_BYTES));
    for (size, pitch) in [
        ((800, 600), 0),
        ((800, 600), 3200),
        ((800, 600), 3072),
        ((833, 600), 3328),
        ((0, 600), 3328),
        ((800, 0), 3328),
        ((1, 1 << 20), 256),
        ((7680, 4321), 30720),
        ((u32::MAX, u32::MAX), 0xFFFF_FF00),
    ] {
        assert_eq!(bytes_in_rows(size, pitch), None, "{size:?} {pitch}");
        assert!(!Model { number: 1, size, pitch: Some(pitch) }.is_right());
        let part = Rectangle { left: 0, top: 0, right: 1, bottom: 1 };
        let order = Order { number: 1, surface: 1, size, part, pitch: Some(pitch), within: 1 };
        assert_eq!(order.bytes(), None);
    }
}

#[test]
fn nothing_but_zeros_isnt_direct3ds_data() {
    let zeros = [Vec::new(), vec![0; 200]];
    assert!(zeros.iter().all(|data| !is_direct3ds(data)));
    assert!(!is_direct3ds(&vec![1; MOST_DATA + 1]));
    assert!(is_direct3ds(&[0, 1]));
}
