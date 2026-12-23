//! Unit tests for the Performance page's pure comparison chart and driver-history model
//! (`chart.rs`), using made-up results to cover typical rate, uneven pacing notes, chip
//! separation, driver history, guest details, caps and stable heights.

use super::*;
use crate::performance::model::Guest;

// Made-up benchmark entry for unit tests of comparison ordering, widths and text.
fn made_up_result(
    api: Api,
    guest: Guest,
    chip: Option<&str>,
    driver: Option<&str>,
    unix: u64,
    fps: f32,
) -> BenchResult {
    BenchResult {
        chip: chip.map(str::to_owned),
        guest,
        api,
        preset: Preset::STANDARD,
        program_version: "1.89".to_owned(),
        driver: driver.map(str::to_owned),
        score: Some(8817),
        fps,
        median_fps: None,
        low_fps: Some(fps * 0.5),
        unix,
        note: None,
    }
}

// Made-up reference entry for comparison tests.
fn made_up_ref(api: Api, guest: Guest, chip: &str, driver: &str, fps: f32) -> Reference {
    Reference {
        result: BenchResult {
            chip: Some(chip.to_owned()),
            guest,
            api,
            preset: Preset::STANDARD,
            program_version: "1.89".to_owned(),
            driver: Some(driver.to_owned()),
            score: Some(9906),
            fps,
            median_fps: None,
            low_fps: Some(29.79),
            unix: 1_797_984_000,
            note: None,
        },
        vcpus: 8,
        memory_gib: 18,
    }
}

#[test]
fn comparison_own_best_worst_alone_missing_and_not_comparable() {
    let refs = vec![
        made_up_ref(Api::Vulkan, Guest::Linux, "Apple M6", "0.1.25", 40.0),
        made_up_ref(Api::Vulkan, Guest::Windows, "Apple M6", "0.4.4", 60.0),
        made_up_ref(Api::Direct3D12, Guest::Windows, "Apple M6", "0.4.4", 52.76),
    ];

    // Own best: driver stands with own bar, 1% low before score, reference carries guest shape.
    let best_own =
        [made_up_result(Api::Vulkan, Guest::Windows, Some("Apple M5"), Some("0.4.4"), 1_797_984_000, 80.0)];
    let cmp = comparison(Api::Vulkan, Some("Apple M5"), &best_own, &refs);
    assert_eq!(cmp.bars.len(), 3);
    assert_eq!(cmp.bars[0].kind, BarKind::ThisMac);
    assert_eq!(cmp.bars[0].label, "This Mac · Apple M5 · Windows · driver 0.4.4");
    assert_eq!(cmp.bars[0].details, "1% low 40 FPS · Score 8,817 · 2026-12-23");
    assert_eq!(cmp.bars[0].share, 1.0);
    assert!(cmp.driver_history.is_empty());
    assert_eq!(cmp.bars[1].kind, BarKind::Reference);
    assert_eq!(cmp.bars[1].label, "Apple M6 · Windows · driver 0.4.4");
    assert_eq!(cmp.bars[1].details, "1% low 29.8 FPS · Score 9,906 · 2026-12-23 · 8 processors, 18 GB");
    assert!((cmp.bars[1].share - 0.75).abs() < 0.001);
    assert_eq!(cmp.bars[2].label, "Apple M6 · Linux · driver 0.1.25");
    assert!((cmp.bars[2].share - 0.5).abs() < 0.001);
    assert_eq!(cmp.message, None);
    assert_eq!(cmp.caption.as_deref(), Some(REFERENCE_CAPTION));

    // Own worst.
    let worst_own =
        [made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.25"), 1_797_984_000, 20.0)];
    let cmp = comparison(Api::Vulkan, Some("Apple M5"), &worst_own, &refs);
    assert_eq!(cmp.bars[0].kind, BarKind::Reference);
    assert_eq!(cmp.bars[0].share, 1.0);
    assert_eq!(cmp.bars[2].kind, BarKind::ThisMac);
    assert!((cmp.bars[2].share - (20.0 / 60.0)).abs() < 0.001);

    // Own alone (no references for OpenGL).
    let gl_own =
        [made_up_result(Api::OpenGl, Guest::Linux, Some("Apple M5"), Some("0.1.25"), 1_797_984_000, 35.0)];
    let cmp = comparison(Api::OpenGl, Some("Apple M5"), &gl_own, &refs);
    assert_eq!(cmp.bars.len(), 1);
    assert_eq!(cmp.bars[0].kind, BarKind::ThisMac);
    assert_eq!(cmp.bars[0].share, 1.0);
    assert!(cmp.message.as_deref().is_some_and(|m| m.contains("No reference results")));
    assert_eq!(cmp.caption, None);

    // Own missing, with references.
    let cmp = comparison(Api::Vulkan, Some("Apple M5"), &[], &refs);
    assert_eq!(cmp.bars.len(), 2);
    assert!(cmp.bars.iter().all(|b| b.kind == BarKind::Reference));
    assert_eq!(cmp.message.as_deref(), Some("Run GravityMark to see this Mac here."));

    // Own missing, no references.
    let cmp = comparison(Api::OpenGl, Some("Apple M5"), &[], &refs);
    assert!(cmp.bars.is_empty());
    assert!(cmp.message.as_deref().is_some_and(|m| m.contains("No reference results")));

    // Not comparable (different resolution): own excluded from bars, notice shown.
    let shrunk = [BenchResult {
        preset: Preset { height: 1050, ..Preset::STANDARD },
        ..made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.25"), 1_797_984_000, 99.0)
    }];
    let cmp = comparison(Api::Vulkan, Some("Apple M5"), &shrunk, &refs);
    assert_eq!(cmp.bars.len(), 2);
    assert!(cmp.bars.iter().all(|b| b.kind == BarKind::Reference));
    assert_eq!(cmp.message.as_deref(), Some("Measured at 1920 × 1050, so it isn't compared."));

    // Not comparable (different GravityMark version): references excluded, own shown alone.
    let newer_gm = [BenchResult {
        program_version: "1.90".to_owned(),
        ..made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.25"), 1_797_984_000, 55.0)
    }];
    let cmp = comparison(Api::Vulkan, Some("Apple M5"), &newer_gm, &refs);
    assert_eq!(cmp.bars.len(), 1);
    assert_eq!(cmp.bars[0].kind, BarKind::ThisMac);
    assert!(cmp.message.as_deref().is_some_and(|m| m.contains("1.90")));
}

#[test]
fn typical_rate_stands_first_and_flags_uneven_runs_without_own_note() {
    // Made-up results testing median placement, the >25% uneven note, and own-note precedence.
    let mut steady =
        made_up_result(Api::Direct3D12, Guest::Windows, Some("Apple M5"), Some("0.4.4"), 1_797_984_000, 40.0);
    steady.median_fps = Some(50.0); // Exactly 25% above mean: not more than a quarter apart.
    steady.low_fps = Some(30.0);
    let cmp = comparison(Api::Direct3D12, Some("Apple M5"), &[steady], &[]);
    assert_eq!(cmp.bars[0].fps_text, "40 FPS");
    assert_eq!(cmp.bars[0].details, "Typically 50 FPS · 1% low 30 FPS · Score 8,817 · 2026-12-23");
    assert_eq!(cmp.bars[0].note, None);

    let mut uneven = made_up_result(
        Api::Direct3D12,
        Guest::Windows,
        Some("Apple M5"),
        Some("0.4.4"),
        1_797_984_000,
        52.76,
    );
    uneven.median_fps = Some(88.61);
    uneven.low_fps = Some(12.38);
    let cmp = comparison(Api::Direct3D12, Some("Apple M5"), &[uneven.clone()], &[]);
    assert_eq!(cmp.bars[0].fps_text, "52.8 FPS");
    assert_eq!(cmp.bars[0].details, "Typically 88.6 FPS · 1% low 12.4 FPS · Score 8,817 · 2026-12-23");
    assert_eq!(cmp.bars[0].note.as_deref(), Some("Uneven: its pictures came at very different rates."));
    assert!(cmp.bars[0].accessible_text.contains("Uneven: its pictures came at very different rates."));

    // Own note wins over the automatic uneven notice.
    let mut with_own_note = uneven;
    with_own_note.note = Some("Held back by regular stalls of about 75 ms.".to_owned());
    let cmp = comparison(Api::Direct3D12, Some("Apple M5"), &[with_own_note], &[]);
    assert_eq!(cmp.bars[0].note.as_deref(), Some("Held back by regular stalls of about 75 ms."));

    // Median more than 25% below mean is also uneven.
    let mut lower_median =
        made_up_result(Api::Direct3D12, Guest::Windows, Some("Apple M5"), Some("0.4.4"), 1_797_984_000, 40.0);
    lower_median.median_fps = Some(29.0);
    let cmp = comparison(Api::Direct3D12, Some("Apple M5"), &[lower_median], &[]);
    assert_eq!(cmp.bars[0].note.as_deref(), Some("Uneven: its pictures came at very different rates."));
}

#[test]
fn chip_separation_marks_only_current_chip_as_this_mac() {
    // Made-up account results copied across Macs, including an older run and a chip-less run.
    let saved = vec![
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M6"), Some("0.1.24"), 100, 30.0),
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M6"), Some("0.1.25"), 200, 45.0),
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.25"), 300, 25.0),
        made_up_result(Api::Vulkan, Guest::Linux, None, None, 400, 18.0),
    ];

    // On Apple M5: M5 is This Mac, newest M6 and chip-less are Earlier bars.
    let on_m5 = comparison(Api::Vulkan, Some("Apple M5"), &saved, &[]);
    assert_eq!(on_m5.bars.len(), 3);
    assert_eq!(on_m5.bars[0].kind, BarKind::Earlier);
    assert_eq!(on_m5.bars[0].label, "Your earlier result · Apple M6 · Linux · driver 0.1.25");
    assert_eq!(on_m5.bars[0].fps_text, "45 FPS");
    assert_eq!(on_m5.bars[1].kind, BarKind::ThisMac);
    assert_eq!(on_m5.bars[1].label, "This Mac · Apple M5 · Linux · driver 0.1.25");
    assert_eq!(on_m5.bars[2].kind, BarKind::Earlier);
    assert_eq!(on_m5.bars[2].label, "Your earlier result · Linux");

    // While the chip is unknown (still looking or missing), no result is called "This Mac".
    let unknown = comparison(Api::Vulkan, None, &saved, &[]);
    assert_eq!(unknown.bars.len(), 3);
    assert!(unknown.bars.iter().all(|b| b.kind == BarKind::Earlier));
    assert!(unknown.driver_history.is_empty());
    assert_eq!(unknown.bars[1].label, "Your earlier result · Apple M5 · Linux · driver 0.1.25");
    assert_eq!(unknown.bars[2].label, "Your earlier result · Linux");
    assert!(unknown.message.as_deref().is_some_and(|m| m.contains("Run GravityMark")));
}

#[test]
fn driver_history_orders_newest_first_caps_at_five_and_formats_deltas() {
    // Made-up runs on Apple M5 across 6 driver versions plus another chip and duplicate driver runs.
    let day = 86_400u64;
    let base = 1_797_984_000u64; // 2026-12-23
    let saved = vec![
        // 6th oldest driver: must be dropped by the 5-row cap.
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.20"), base - 5 * day, 8.0),
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.21"), base - 4 * day, 10.0),
        // Older run on 0.1.22 superseded by newer run on same driver.
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.22"), base - 3 * day - 10, 5.0),
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.22"), base - 3 * day, 10.4),
        // -8% from 10.4 -> 9.568 (exact -8.0%).
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.23"), base - 2 * day, 9.568),
        // +12% from 9.568 -> 10.71616 (exact +12.0%).
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.24"), base - day, 10.71616),
        // Another chip must not enter Apple M5's driver history.
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M6"), Some("0.1.99"), base - 10, 99.0),
        // Within 5% (-5.0%) of 10.71616 -> 10.180352 -> "about the same".
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.25"), base, 10.180352),
    ];
    let cmp = comparison(Api::Vulkan, Some("Apple M5"), &saved, &[]);
    assert_eq!(cmp.driver_history.len(), 5);
    assert_eq!(cmp.driver_history[0].text, "Driver 0.1.25 · 10.2 FPS · 2026-12-23");
    assert_eq!(
        cmp.driver_history[0].delta,
        Some(DriverDelta { text: "about the same".to_owned(), tone: DeltaTone::Grey })
    );
    assert_eq!(cmp.driver_history[1].text, "Driver 0.1.24 · 10.7 FPS · 2026-12-22");
    assert_eq!(
        cmp.driver_history[1].delta,
        Some(DriverDelta { text: "+12%".to_owned(), tone: DeltaTone::Green })
    );
    assert_eq!(cmp.driver_history[2].text, "Driver 0.1.23 · 9.6 FPS · 2026-12-21");
    assert_eq!(
        cmp.driver_history[2].delta,
        Some(DriverDelta { text: "\u{2212}8%".to_owned(), tone: DeltaTone::Amber })
    );
    assert_eq!(cmp.driver_history[3].text, "Driver 0.1.22 · 10.4 FPS · 2026-12-20");
    assert_eq!(
        cmp.driver_history[3].delta,
        Some(DriverDelta { text: "about the same".to_owned(), tone: DeltaTone::Grey })
    );
    assert_eq!(cmp.driver_history[4].text, "Driver 0.1.21 · 10 FPS · 2026-12-19");
    assert_eq!(cmp.driver_history[4].delta, None);

    // Same bare driver written two ways ("ruxnwddm 0.4.4.0" and "0.4.4") is one driver, so no history card.
    let same_driver = vec![
        made_up_result(
            Api::Direct3D12,
            Guest::Windows,
            Some("Apple M5"),
            Some("ruxnwddm 0.4.4.0"),
            100,
            50.0,
        ),
        made_up_result(Api::Direct3D12, Guest::Windows, Some("Apple M5"), Some("0.4.4"), 200, 52.0),
    ];
    let cmp = comparison(Api::Direct3D12, Some("Apple M5"), &same_driver, &[]);
    assert_eq!(cmp.bars[0].label, "This Mac · Apple M5 · Windows · driver 0.4.4");
    assert!(cmp.driver_history.is_empty());
}

#[test]
fn comparison_notes_eight_ref_cap_guest_details_zero_large_and_stable_height() {
    // 10 made-up references with distinct FPS, guest shapes and one note.
    let mut refs: Vec<Reference> = (1..=10u32)
        .map(|i| {
            let mut r = made_up_ref(
                Api::Direct3D11,
                Guest::Windows,
                &format!("Apple M{i}"),
                "0.4.4",
                i as f32 * 10.0,
            );
            if i == 10 {
                r.vcpus = 12;
                r.memory_gib = 32;
                r.result.note = Some("Held back by the guest display's 60 Hz.".to_owned());
            }
            r
        })
        .collect();
    let own = [made_up_result(
        Api::Direct3D11,
        Guest::Windows,
        Some("Apple M5"),
        Some("0.4.4"),
        1_797_984_000,
        55.0,
    )];
    let cmp = comparison(Api::Direct3D11, Some("Apple M5"), &own, &refs);
    assert_eq!(cmp.bars.len(), MAX_REFERENCES + 1);
    assert_eq!(cmp.bars.iter().filter(|b| b.kind == BarKind::Reference).count(), MAX_REFERENCES);
    assert_eq!(cmp.bars[0].fps_text, "100 FPS");
    assert_eq!(cmp.bars[0].note.as_deref(), Some("Held back by the guest display's 60 Hz."));
    assert!(cmp.bars[0].accessible_text.contains("Held back by the guest display's 60 Hz."));
    assert_eq!(cmp.bars[0].details, "1% low 29.8 FPS · Score 9,906 · 2026-12-23 · 12 processors, 32 GB");
    assert_eq!(cmp.bars.last().unwrap().fps_text, "30 FPS");
    assert_eq!(cmp.caption.as_deref(), Some(REFERENCE_CAPTION));

    // Single-processor guest shape uses singular "1 processor".
    refs[0].vcpus = 1;
    refs[0].memory_gib = 4;
    let single = comparison(Api::Direct3D11, None, &[], &refs[..1]);
    assert!(single.bars[0].details.ends_with("1 processor, 4 GB"));

    // Stable height across offered APIs equals the tallest offered API; None for a single API.
    let min_h =
        comparison_min_height(&[Api::Direct3D11, Api::OpenGl], Some("Apple M5"), &own, &refs).unwrap();
    let tall = comparison_body_height(&cmp);
    let short = comparison_body_height(&comparison(Api::OpenGl, Some("Apple M5"), &own, &refs));
    assert!(tall > short && (min_h - tall).abs() < 0.01);
    assert_eq!(comparison_min_height(&[Api::Direct3D11], Some("Apple M5"), &own, &refs), None);

    // Zero and very large rates never produce NaN or panic.
    let zero = [made_up_result(Api::OpenGl, Guest::Linux, Some("Apple M5"), None, 1_797_984_000, 0.0)];
    let zero_cmp = comparison(Api::OpenGl, Some("Apple M5"), &zero, &[]);
    assert_eq!(zero_cmp.bars[0].share, 0.0);
    assert_eq!(zero_cmp.bars[0].fps_text, "0 FPS");

    let huge_ref = made_up_ref(Api::OpenGl, Guest::Linux, "Apple M9", "1.0.0", 1_234_567.0);
    let large_cmp = comparison(Api::OpenGl, Some("Apple M5"), &zero, &[huge_ref]);
    assert_eq!(large_cmp.bars[0].fps_text, "1,234,567 FPS");
    assert_eq!(large_cmp.bars[0].share, 1.0);
    assert_eq!(large_cmp.bars[1].fps_text, "0 FPS");
    assert_eq!(large_cmp.bars[1].share, 0.0);
    assert_eq!(bar_share(f32::MAX, f32::MAX), 1.0);
    assert_eq!(bar_share(f32::NAN, 60.0), 0.0);
}

#[test]
fn order_not_clock_drives_history_and_earlier_and_bad_dates_are_hidden() {
    // Made-up entries with reversed/implausible timestamps: file order decides newest and driver
    // history order, while dates before 2026-01-01 or far in the future are omitted.
    let saved = vec![
        // Earlier chip run with huge future timestamp, followed by a later run with an old timestamp.
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M6"), Some("0.1.24"), u64::MAX, 10.0),
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M6"), Some("0.1.25"), 1_000_000_000, 44.0),
        // Two drivers on Apple M5 where the older entry in file order has a larger clock value.
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.24"), 1_797_984_000, 20.0),
        made_up_result(Api::Vulkan, Guest::Linux, Some("Apple M5"), Some("0.1.25"), 1_000_000_000, 30.0),
    ];
    let cmp = comparison(Api::Vulkan, Some("Apple M5"), &saved, &[]);
    assert_eq!(cmp.bars[0].kind, BarKind::Earlier);
    assert_eq!(cmp.bars[0].fps_text, "44 FPS");
    // Out-of-range 2001 date is hidden from bar details.
    assert!(!cmp.bars[0].details.contains("2001"), "{}", cmp.bars[0].details);
    assert_eq!(cmp.bars[1].kind, BarKind::ThisMac);
    assert_eq!(cmp.bars[1].fps_text, "30 FPS");
    assert!(!cmp.bars[1].details.contains("2001"), "{}", cmp.bars[1].details);

    // Driver history puts 0.1.25 first because it came later in the file, and omits its 2001 date.
    assert_eq!(cmp.driver_history.len(), 2);
    assert_eq!(cmp.driver_history[0].text, "Driver 0.1.25 · 30 FPS");
    assert_eq!(
        cmp.driver_history[0].delta,
        Some(DriverDelta { text: "+50%".to_owned(), tone: DeltaTone::Green })
    );
    assert_eq!(cmp.driver_history[1].text, "Driver 0.1.24 · 20 FPS · 2026-12-23");
    assert_eq!(cmp.driver_history[1].delta, None);
}
