use super::*;

#[test]
fn lines_are_the_linux_hosts() {
    let lines: Vec<String> = [
        Input::MoveTo { x: 12.5, y: 7.0 },
        Input::Button { code: BUTTON_LEFT, down: true },
        Input::Button { code: BUTTON_RIGHT, down: false },
        Input::Key { code: 30, down: true },
        Input::Scroll { axis: AXIS_VERTICAL, steps: -1 },
    ]
    .iter()
    .map(Input::line)
    .collect();
    assert_eq!(lines, ["m 12.5 7.0", "b 272 1", "b 273 0", "k 30 1", "a 0 -1"]);
}

#[test]
fn a_line_reads_back_as_it_was() {
    for input in [
        Input::MoveTo { x: 1919.5, y: 0.0 },
        Input::Button { code: BUTTON_EXTRA, down: false },
        Input::Key { code: 125, down: true },
        Input::Scroll { axis: AXIS_HORIZONTAL, steps: 3 },
    ] {
        assert_eq!(Input::parse(&input.line()), Some(input));
    }
}

#[test]
fn anything_else_is_refused() {
    for line in [
        "",
        "m",
        "m 1",
        "m 1 2 3",
        "m nan 2",
        "m inf 2",
        "b 272 2",
        "k 99999 1",
        "k -1 1",
        "a 2 1",
        "a 0 x",
        "x 1 1",
        "k 30  1",
    ] {
        assert_eq!(Input::parse(line), None, "{line:?}");
    }
}

#[test]
fn plain_scan_codes_are_evdevs_own_numbers() {
    assert_eq!(key_from_scan_code(0x01, false), Some(1), "Escape");
    assert_eq!(key_from_scan_code(0x1e, false), Some(30), "A");
    assert_eq!(key_from_scan_code(0x1d, false), Some(29), "left Ctrl");
    assert_eq!(key_from_scan_code(0x58, false), Some(88), "F12");
    assert_eq!(key_from_scan_code(0x00, false), None);
}

#[test]
fn extended_keys_and_the_odd_ones() {
    assert_eq!(key_from_scan_code(0x1d, true), Some(97), "right Ctrl");
    assert_eq!(key_from_scan_code(0x48, true), Some(103), "Up");
    assert_eq!(key_from_scan_code(0x5b, true), Some(125), "left Windows");
    assert_eq!(key_from_scan_code(0x45, true), Some(69), "Num Lock");
    assert_eq!(key_from_scan_code(0x45, false), Some(KEY_PAUSE), "Pause");
    assert_eq!(key_from_scan_code(0x1e, true), None);
    assert_eq!(key_from_scan_code(0x37, true), Some(99), "Print Screen");
    assert_eq!(key_from_scan_code(0x54, false), Some(99), "Print Screen with Alt");
}

#[test]
fn the_keys_past_a_plain_keyboard_have_numbers_too() {
    let f13_to_f23: Vec<_> = (0x64..=0x6e).map(|scan| key_from_scan_code(scan, false)).collect();
    assert_eq!(f13_to_f23, (183..=193).map(Some).collect::<Vec<_>>());
    assert_eq!(key_from_scan_code(0x76, false), Some(194), "F24");
    for scan in [0x72, 0xf2] {
        assert_eq!(key_from_scan_code(scan, false), Some(122), "Hangul");
    }
    assert_eq!(key_from_scan_code(0x22, true), Some(164), "play/pause");
    assert_eq!(key_from_scan_code(0x6a, true), Some(158), "back");
    for power in [0x5e, 0x5f, 0x63] {
        assert_eq!(key_from_scan_code(power, true), None, "{power:#x} is this PC's");
    }
}

#[test]
fn every_key_goes_back_to_where_it_came_from() {
    for extended in [false, true] {
        for scan in 0..0x80 {
            if let Some(key) = key_from_scan_code(scan, extended) {
                let back = scan_code_from_key(key).expect("a key that came has a way back");
                assert_eq!(key_from_scan_code(back.0, back.1), Some(key), "{scan:#x} {extended}");
            }
        }
    }
}
