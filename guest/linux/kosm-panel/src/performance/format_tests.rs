//! Unit tests for `format.rs`: bare driver version, heading summary (active vs inactive driver),
//! date bounds, Graphics APIs rows (including partial progress), elapsed text and progress share.

use super::*;

#[test]
fn bare_driver_version_strips_service_and_fourth_zero() {
    assert_eq!(bare_driver_version("ruxnwddm 0.4.4.0").as_deref(), Some("0.4.4"));
    assert_eq!(bare_driver_version("0.1.25").as_deref(), Some("0.1.25"));
    assert_eq!(bare_driver_version("kosm-mesa 0.1.25").as_deref(), Some("0.1.25"));
    assert_eq!(bare_driver_version("ruxnwddm 0.4.4.1").as_deref(), Some("0.4.4.1"));
    assert_eq!(bare_driver_version("0.4.0").as_deref(), Some("0.4.0"));
    assert_eq!(bare_driver_version("1.2.3.0.0").as_deref(), Some("1.2.3.0.0"));
    assert_eq!(bare_driver_version("ruxnwddm").as_deref(), Some("ruxnwddm"));
    assert_eq!(bare_driver_version("a.b.c.0").as_deref(), Some("a.b.c.0"));
    assert_eq!(bare_driver_version("   "), None);
}

#[test]
fn date_text_rejects_before_2026_and_past_tomorrow() {
    let now = 1_798_053_300u64; // 2026-12-23
    assert_eq!(date_text_at(0, now), None);
    assert_eq!(date_text_at(EARLIEST_SHOWN_UNIX - 1, now), None);
    assert_eq!(date_text_at(EARLIEST_SHOWN_UNIX, now).as_deref(), Some("2026-01-01"));
    assert_eq!(date_text_at(now, now).as_deref(), Some("2026-12-23"));
    assert_eq!(date_text_at(now + FUTURE_DATE_GRACE_SECS, now).as_deref(), Some("2026-12-24"));
    assert_eq!(date_text_at(now + FUTURE_DATE_GRACE_SECS + 1, now), None);
    assert_eq!(date_text_at(u64::MAX, now), None);
    assert_eq!(date_text(0), None);
    assert_eq!(date_text(u64::MAX), None);
}

#[test]
fn heading_and_api_rows_cover_all_states() {
    let sys = System {
        chip: Some("Apple M5".to_owned()),
        chip_missing: None,
        guest: "Windows 11 Pro".to_owned(),
        processors: Some(8),
        memory_bytes: Some(18 * (1 << 30)),
        driver: Some("ruxnwddm 0.4.4.0".to_owned()),
    };
    let h = heading(Some(&sys));
    assert_eq!(h.title, "Apple M5");
    assert_eq!(h.subtitle, "Windows 11 Pro · 8 processors · 18 GB · Kosmodrom driver 0.4.4");

    // Without an active Kosmodrom driver version, heading says the driver is not active.
    let inactive = System { driver: None, ..sys };
    let h_inactive = heading(Some(&inactive));
    assert_eq!(h_inactive.subtitle, "Windows 11 Pro · 8 processors · 18 GB · Kosmodrom driver not active");

    let no_chip = System {
        chip: None,
        chip_missing: Some("no Kosmodrom device page could be mapped".to_owned()),
        ..System::default()
    };
    assert_eq!(heading(Some(&no_chip)).title, "No Kosmodrom device page could be mapped");
    assert_eq!(heading(Some(&no_chip)).subtitle, "Kosmodrom driver not active");

    let probing = api_rows(true, None, &[], Some("Apple M5"));
    assert_eq!(probing.len(), APIS.len());
    assert!(probing.iter().all(|r| r.detail == "Asking the driver…" && r.pill.is_none()));

    let supports = vec![
        ApiSupport {
            api: Api::Direct3D12,
            support: Support::Works { version: "12_1".to_owned(), device: "Apple M5".to_owned() },
        },
        ApiSupport {
            api: Api::Vulkan,
            support: Support::Software { version: "1.4".to_owned(), device: "llvmpipe".to_owned() },
        },
        ApiSupport {
            api: Api::Direct3D11,
            support: Support::Translated { by: "Proton".to_owned(), into: Api::Vulkan },
        },
        ApiSupport { api: Api::OpenGl, support: Support::Failed("probe timed out".to_owned()) },
    ];
    // Partial answers show completed rows while unfinished rows stay "Asking the driver…".
    let partial = api_rows(false, Some(&supports[..1]), &[], Some("Apple M5"));
    assert_eq!(partial[0].pill, Some(("Works".to_owned(), PillTone::Green)));
    assert_eq!(partial[1].detail, "Asking the driver…");

    // Made-up saved results across chips to test API row rate filtering by current chip.
    let own = [
        BenchResult {
            chip: Some("Apple M5".to_owned()),
            guest: Guest::Windows,
            api: Api::Direct3D12,
            preset: Preset::STANDARD,
            program_version: "1.89".to_owned(),
            driver: Some("0.4.4".to_owned()),
            score: Some(8817),
            fps: 70.0,
            median_fps: None,
            low_fps: Some(35.0),
            unix: 1_797_984_000,
            note: None,
        },
        BenchResult {
            chip: Some("Apple M6".to_owned()),
            guest: Guest::Windows,
            api: Api::Vulkan,
            preset: Preset::STANDARD,
            program_version: "1.89".to_owned(),
            driver: Some("0.4.4".to_owned()),
            score: Some(9000),
            fps: 95.0,
            median_fps: None,
            low_fps: Some(50.0),
            unix: 1_797_984_100,
            note: None,
        },
        BenchResult {
            chip: None,
            guest: Guest::Windows,
            api: Api::OpenGl,
            preset: Preset::STANDARD,
            program_version: "1.89".to_owned(),
            driver: None,
            score: None,
            fps: 40.0,
            median_fps: None,
            low_fps: None,
            unix: 1_797_984_200,
            note: None,
        },
    ];
    let rows = api_rows(false, Some(&supports), &own, Some("Apple M5"));
    assert_eq!(rows[0].version.as_deref(), Some("Direct3D 12, feature level 12_1"));
    assert_eq!(rows[0].fps.as_deref(), Some("70 FPS"));
    assert_eq!(rows[0].pill, Some(("Works".to_owned(), PillTone::Green)));
    assert_eq!(rows[1].version.as_deref(), Some("Vulkan 1.4"));
    assert_eq!(rows[1].fps, None);
    assert_eq!(rows[1].pill, Some(("Software".to_owned(), PillTone::Amber)));
    assert_eq!(rows[1].note.as_deref(), Some("Draws on the processors, not on the Mac's GPU."));
    assert_eq!(rows[2].pill, Some(("Through Proton".to_owned(), PillTone::Grey)));
    assert_eq!(rows[2].detail, "Games bring it along; it draws through Vulkan.");
    assert_eq!(rows[3].pill, Some(("Fails".to_owned(), PillTone::Red)));
    assert_eq!(rows[3].fps, None);
    // While the chip is unknown, no API row shows a saved rate.
    let unknown = api_rows(false, Some(&supports), &own, None);
    assert!(unknown.iter().all(|row| row.fps.is_none()));
    assert_eq!(version_text(Api::OpenGl, "4.6"), "OpenGL 4.6");
    assert_eq!(preset_text(Preset::STANDARD, false), "1920 × 1080, 200,000 asteroids, about 3 minutes");
    assert_eq!(preset_text(Preset::STANDARD, true), "1920 × 1080, 200,000 asteroids, about 3 minutes each");
    assert!(install_hint(Guest::Linux).contains("Run the installer in your home or Downloads folder."));
    assert_eq!(runnable_apis(&[Api::Direct3D12, Api::Vulkan], &supports), vec![Api::Direct3D12]);
    assert!(no_runnable_api_reason(&[Api::Vulkan], &supports).contains("processors"));
}

#[test]
fn elapsed_and_progress_never_report_done_while_running() {
    assert_eq!(elapsed_text(0), "0:00");
    assert_eq!(elapsed_text(5), "0:05");
    assert_eq!(elapsed_text(65), "1:05");
    assert_eq!(elapsed_text(170), "2:50");
    assert_eq!(progress_share(0.0), 0.0);
    assert_eq!(progress_share(-10.0), 0.0);
    assert_eq!(progress_share(f32::NAN), 0.0);
    assert!((progress_share(85.0) - 0.5).abs() < 0.001);
    assert!(progress_share(170.0) < 1.0);
    assert!(progress_share(600.0) < 1.0);
}
