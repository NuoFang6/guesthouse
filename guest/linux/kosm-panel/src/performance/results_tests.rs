//! Unit tests for `results.rs`: round-trip storage, lenient parsing, unreadable/newer-version
//! protection, foreign backup rotation (`.old` through `.old.9`), file-only error wording, and
//! order-based 200-entry capping.

use super::*;

fn scratch_dir(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("kosm-results-{label}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

// Made-up result for storage tests.
fn sample(unix: u64, fps: f32) -> BenchResult {
    BenchResult {
        chip: Some("Apple M6".into()),
        guest: Guest::Linux,
        api: Api::Vulkan,
        preset: Preset::STANDARD,
        program_version: "1.89".into(),
        driver: Some("0.1.25".into()),
        score: Some(2000),
        fps,
        median_fps: Some(fps * 1.05),
        low_fps: Some(fps * 0.8),
        unix,
        note: Some("made-up test entry".into()),
    }
}

#[test]
fn round_trip_and_forget() {
    let dir = scratch_dir("roundtrip");
    assert!(load(&dir).is_empty());

    let first = sample(100, 12.46);
    let second = BenchResult {
        guest: Guest::Windows,
        api: Api::Direct3D12,
        median_fps: None,
        low_fps: None,
        score: None,
        note: None,
        ..sample(200, 52.76)
    };
    add(&dir, &first).unwrap();
    add(&dir, &second).unwrap();

    let text = fs::read_to_string(dir.join(FILE_NAME)).unwrap();
    assert!(text.contains("\"vulkan\"") && text.contains("\"linux\""));
    assert!(text.contains("\"direct3d12\"") && text.contains("\"windows\""));
    assert!(text.contains("\"median_fps\""));
    assert_eq!(load(&dir), vec![first, second]);

    forget(&dir).unwrap();
    assert!(!dir.join(FILE_NAME).exists());
    assert!(load(&dir).is_empty());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unknown_fields_ignored_and_broken_entries_left_out() {
    let dir = scratch_dir("lenient");
    let raw = json!({
        "format": FORMAT,
        "version": FORMAT_VERSION,
        "extra_top": true,
        "results": [
            {
                "chip": "Apple\u{0007} M6",
                "guest": "linux",
                "api": "vulkan",
                "preset": { "width": 1920, "height": 1080, "asteroids": 200000, "temporal": true, "extra": 1 },
                "program_version": "1.89",
                "driver": "0.1.25",
                "score": 2084,
                "fps": 12.5,
                "low_fps": 9.5,
                "unix": 500,
                "unknown_field": "ignored"
            },
            { "guest": "linux", "api": "vulkan", "fps": -5.0 },
            "not an object"
        ]
    });
    fs::write(dir.join(FILE_NAME), serde_json::to_string_pretty(&raw).unwrap()).unwrap();
    let loaded = load(&dir);
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].chip.as_deref(), Some("Apple M6"));
    // Old files saved before `median_fps` existed load cleanly with `None`.
    assert_eq!(loaded[0].median_fps, None);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn foreign_files_rotate_across_free_backup_names_and_error_when_full() {
    let dir = scratch_dir("foreign-rot");
    let dir_str = dir.to_string_lossy().into_owned();
    let first_foreign = r#"{"other_tool": 1}"#;
    fs::write(dir.join(FILE_NAME), first_foreign).unwrap();

    assert!(load(&dir).is_empty());
    // Forget leaves a foreign file untouched.
    forget(&dir).unwrap();
    assert_eq!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), first_foreign);

    let entry = sample(300, 30.0);
    add(&dir, &entry).unwrap();
    assert_eq!(fs::read_to_string(dir.join(BACKUP_NAME)).unwrap(), first_foreign);
    assert_eq!(load(&dir), vec![entry.clone()]);

    // A second foreign file moves to `.old.1`, leaving `.old` untouched.
    let second_foreign = "not json at all";
    fs::write(dir.join(FILE_NAME), second_foreign).unwrap();
    add(&dir, &entry).unwrap();
    assert_eq!(fs::read_to_string(dir.join(BACKUP_NAME)).unwrap(), first_foreign);
    assert_eq!(fs::read_to_string(dir.join("benchmarks.json.old.1")).unwrap(), second_foreign);

    // Fill `.old.2` through `.old.9`: next foreign file must error without overwriting any backup.
    for i in 2..=MAX_BACKUP_INDEX {
        fs::write(dir.join(format!("{BACKUP_NAME}.{i}")), format!("keep-{i}")).unwrap();
    }
    let last_foreign = "final foreign";
    fs::write(dir.join(FILE_NAME), last_foreign).unwrap();
    let err = add(&dir, &entry).unwrap_err();
    assert!(err.contains(FILE_NAME) && !err.contains(&dir_str), "{err}");
    assert_eq!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), last_foreign);
    assert_eq!(fs::read_to_string(dir.join(BACKUP_NAME)).unwrap(), first_foreign);
    assert_eq!(fs::read_to_string(dir.join("benchmarks.json.old.9")).unwrap(), "keep-9");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn newer_format_version_is_refused_and_never_touched() {
    let dir = scratch_dir("newer");
    let dir_str = dir.to_string_lossy().into_owned();
    let newer = r#"{"format":"kosmodrom-benchmarks","version":2,"future_field":true}"#;
    fs::write(dir.join(FILE_NAME), newer).unwrap();

    assert!(load(&dir).is_empty());
    let add_err = add(&dir, &sample(400, 25.0)).unwrap_err();
    assert!(
        add_err.contains(FILE_NAME) && add_err.contains("version 2") && !add_err.contains(&dir_str),
        "{add_err}"
    );
    assert!(!dir.join(BACKUP_NAME).exists());
    assert_eq!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), newer);

    let forget_err = forget(&dir).unwrap_err();
    assert!(forget_err.contains(FILE_NAME) && !forget_err.contains(&dir_str), "{forget_err}");
    assert_eq!(fs::read_to_string(dir.join(FILE_NAME)).unwrap(), newer);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn unreadable_file_is_not_treated_as_foreign_and_never_touched() {
    // A directory at `benchmarks.json` is not a regular file on any OS or privilege level.
    let dir = scratch_dir("unreadable-dir");
    let dir_str = dir.to_string_lossy().into_owned();
    let path = dir.join(FILE_NAME);
    fs::create_dir(&path).unwrap();
    fs::write(path.join("marker"), b"keep").unwrap();

    assert!(load(&dir).is_empty());
    let add_err = add(&dir, &sample(500, 30.0)).unwrap_err();
    assert!(add_err.contains(FILE_NAME) && !add_err.contains(&dir_str), "{add_err}");
    assert!(!dir.join(BACKUP_NAME).exists());
    assert!(path.join("marker").exists());

    let forget_err = forget(&dir).unwrap_err();
    assert!(forget_err.contains(FILE_NAME) && !forget_err.contains(&dir_str), "{forget_err}");
    assert!(path.join("marker").exists());
    fs::remove_dir_all(&dir).unwrap();

    // On Unix, a file with mode 000 triggers an I/O open error and must not be moved or removed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("unreadable-perm");
        let dir_str = dir.to_string_lossy().into_owned();
        let path = dir.join(FILE_NAME);
        let original = "locked content";
        fs::write(&path, original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(&path).is_err() {
            assert!(load(&dir).is_empty());
            let add_err = add(&dir, &sample(501, 31.0)).unwrap_err();
            assert!(add_err.contains(FILE_NAME) && !add_err.contains(&dir_str), "{add_err}");
            assert!(!dir.join(BACKUP_NAME).exists());

            let forget_err = forget(&dir).unwrap_err();
            assert!(forget_err.contains(FILE_NAME) && !forget_err.contains(&dir_str), "{forget_err}");
        }
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn keeps_only_the_last_two_hundred_entries_by_file_order() {
    let dir = scratch_dir("cap200-order");
    // Give the earliest entry a much larger timestamp than the newly appended one to prove
    // file order, not the clock, decides what is kept.
    let mut initial: Vec<BenchResult> =
        (1..=200u64).map(|i| sample(2_000_000_000 - i * 10, 10.0 + i as f32 * 0.1)).collect();
    initial[0].score = Some(1);
    initial[1].score = Some(2);
    write_atomic(&dir.join(FILE_NAME), &initial).unwrap();

    let appended = BenchResult { score: Some(201), ..sample(10, 55.0) };
    add(&dir, &appended).unwrap();

    let loaded = load(&dir);
    assert_eq!(loaded.len(), MAX_ENTRIES);
    assert_eq!(loaded.first().unwrap().score, Some(2));
    assert_eq!(loaded.last().unwrap().score, Some(201));
    assert_eq!(loaded.last().unwrap().unix, 10);

    // Session append obeys the same order-based 200 cap.
    let mut session = loaded;
    let extra = BenchResult { score: Some(202), ..sample(5, 60.0) };
    append_session(&mut session, extra);
    assert_eq!(session.len(), MAX_ENTRIES);
    assert_eq!(session.last().unwrap().score, Some(202));
    fs::remove_dir_all(&dir).unwrap();
}
