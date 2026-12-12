use super::*;

fn standing(checks: &[Check], what: &str) -> Option<Standing> {
    checks.iter().find(|c| c.what == what).map(|c| c.standing)
}

#[test]
fn nothing_known_makes_no_rows() {
    assert!(checks(&Inputs::default()).is_empty());
}

#[test]
fn each_rule_says_good_or_look_at() {
    let bad = Inputs {
        memory_integrity: Some(true),
        vbs: Some(true),
        power_plan: Some(("a1841308-3541-4fab-bc81-f71556f20b4a".into(), "Power saver".into())),
        game_mode: Some(false),
        screens: vec![Screen { name: "one".into(), hertz: 60, most: 144, hdr_on: Some(true) }],
        c_drive: Some((5_000_000_000, 100_000_000_000)),
        defender_realtime: Some(true),
        defender_exclusions: Some(0),
    };
    let found = checks(&bad);
    for what in [
        "Memory integrity",
        "Power plan",
        "Game Mode",
        "Refresh rate",
        "Free space on C:",
        "Defender scanning",
    ] {
        assert_eq!(standing(&found, what), Some(Standing::LookAt), "{what}");
    }
    // HDR is a fact, not a fault: only the host knows whether its viewer shows it.
    assert_eq!(standing(&found, "HDR"), Some(Standing::Good));
    assert_eq!(found.iter().find(|c| c.what == "HDR").unwrap().value, "On");
    assert!(found.iter().filter(|c| c.what != "HDR").all(|c| c.button.is_some() && c.why.is_some()));
    assert_eq!(found.iter().find(|c| c.what == "Refresh rate").unwrap().value, "60 Hz of 144 Hz");
    assert_eq!(found.iter().find(|c| c.what == "Power plan").unwrap().value, "Power saver");
    assert_eq!(summary(&found).0, 6);

    let good = Inputs {
        memory_integrity: Some(false),
        vbs: Some(false),
        power_plan: Some((BALANCED.into(), "Balanced".into())),
        game_mode: Some(true),
        screens: vec![Screen { name: "one".into(), hertz: 144, most: 144, hdr_on: Some(false) }],
        c_drive: Some((41_000_000_000, 100_000_000_000)),
        defender_realtime: Some(true),
        defender_exclusions: Some(2),
    };
    let found = checks(&good);
    assert_eq!(standing(&found, "HDR"), Some(Standing::Good));
    assert_eq!(found.iter().find(|c| c.what == "HDR").unwrap().value, "Off");
    assert_eq!(summary(&found), (0, "All good".into()));
    assert_eq!(found.iter().find(|c| c.what == "Free space on C:").unwrap().value, "41 GB free (41 %)");
}

#[test]
fn vbs_alone_is_named_as_such() {
    let found = checks(&Inputs { vbs: Some(true), ..Inputs::default() });
    assert_eq!(standing(&found, "Virtualization-based security"), Some(Standing::LookAt));
}

#[test]
fn several_screens_are_told_apart() {
    let screens = vec![
        Screen { name: "DISPLAY1".into(), hertz: 60, most: 60, hdr_on: None },
        Screen { name: "DISPLAY2".into(), hertz: 60, most: 120, hdr_on: None },
    ];
    let found = checks(&Inputs { screens, ..Inputs::default() });
    assert_eq!(standing(&found, "Refresh rate, DISPLAY1"), Some(Standing::Good));
    assert_eq!(standing(&found, "Refresh rate, DISPLAY2"), Some(Standing::LookAt));
}

#[test]
fn sizes_read_as_the_drive_says() {
    assert_eq!(size_text(212_000_000_000), "212 GB");
    assert_eq!(size_text(1_500_000_000), "1.5 GB");
}

#[test]
fn standings_have_words() {
    assert_eq!(
        [Standing::Good, Standing::LookAt, Standing::ByDesign].map(Standing::text),
        ["Good", "Look at", "By design"]
    );
}
