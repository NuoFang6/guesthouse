//! Unit tests for GravityMark discovery, arguments and log/exit parsing (`gravitymark.rs`).

use super::*;

// Literal log from a real GravityMark 1.89 Linux Vulkan run.
pub(crate) const LITERAL_LOG: &str = "\
M:  13.50 ms: Build Version: 1.89
M:  2:48.300: Benchmark Finished
M:  2:48.300: Times: /home/user/x.times
M:  2:48.300: Apple M6
M:  2:48.300: API: Vulkan
M:  2:48.300: Platform: Linux
M:  2:48.300: Resolution: 1920x1080
M:  2:48.300: Antialiasing: Temporal
M:  2:48.300: Asteroids: 200,000
M:  2:48.300: Score: 2084
M:  2:48.300: Time: 167.3 s
M:  2:48.300: FPS: 12.5
M:  2:48.503: GravityMark 1.89 Done
";

#[test]
fn literal_log_parses_and_converts_to_result() {
    let m = parse_output(LITERAL_LOG, "", Api::Vulkan, None, Some(Exit::Code(0))).unwrap();
    assert_eq!((m.guest, m.api, m.preset), (Guest::Linux, Api::Vulkan, Preset::STANDARD));
    assert_eq!(
        (m.program_version.as_str(), m.score, m.fps, m.median_fps, m.low_fps),
        ("1.89", Some(2084), 12.5, None, None)
    );
    let r = m.into_result(Some("Apple M6".into()), Some("0.1.25".into()), 1_797_984_000);
    assert_eq!(
        (r.score, r.median_fps, r.driver.as_deref(), r.chip.as_deref()),
        (Some(2084), None, Some("0.1.25"), Some("Apple M6"))
    );

    // With frame-times statistics attached, mean, median and 1% low flow into `BenchResult`.
    let stats = TimesStats { fps: 12.46, median_fps: 12.44, low_fps: 9.74 };
    let with_times = parse_output(LITERAL_LOG, "", Api::Vulkan, Some(stats), Some(Exit::Code(0)))
        .unwrap()
        .into_result(Some("Apple M6".into()), Some("0.1.25".into()), 1_797_984_000);
    assert_eq!((with_times.fps, with_times.median_fps, with_times.low_fps), (12.46, Some(12.44), Some(9.74)));
}

#[test]
fn lines_before_benchmark_finished_do_not_count() {
    // Made-up startup lines before the literal finished summary.
    let pre = "M:   1.010 s: API: OpenGL\nM:   1.010 s: Resolution: 640x480\nM:   1.010 s: Score: 999999\n";
    let m = parse_output(&format!("{pre}{LITERAL_LOG}"), "", Api::Vulkan, None, Some(Exit::Code(0))).unwrap();
    assert_eq!((m.api, m.preset, m.score), (Api::Vulkan, Preset::STANDARD, Some(2084)));
}

#[test]
fn cancelled_and_crashed_runs_report_reason() {
    let out = "M:  13.50 ms: Build Version: 1.89\n";
    let canceled = "E:   4.712 s: Benchmark Canceled\n";
    let cases = [
        (canceled, Api::Vulkan, Some(Exit::Code(0)), "GravityMark was closed before it was done."),
        (canceled, Api::Vulkan, Some(Exit::Code(1)), "GravityMark was closed before it was done."),
        ("", Api::Vulkan, Some(Exit::Code(0)), "GravityMark was closed before it was done."),
        (
            "E: 1.0 s: warning\n",
            Api::OpenGl,
            Some(Exit::Signal(11)),
            "GravityMark crashed with OpenGL (signal 11).",
        ),
        (
            "E: 1.0 s: warning\n",
            Api::OpenGl,
            Some(Exit::Code(0xc000_0005u32 as i32)),
            "GravityMark crashed with OpenGL (0xc0000005).",
        ),
        (
            "",
            Api::Direct3D12,
            Some(Exit::Code(NTSTATUS_MIN as i32)),
            "GravityMark crashed with Direct3D 12 (0x80000000).",
        ),
        (
            "",
            Api::Direct3D12,
            Some(Exit::Code(i32::MAX)),
            "GravityMark did not finish (exit code 2147483647)",
        ),
        ("", Api::Vulkan, Some(Exit::Code(139)), "GravityMark did not finish (exit code 139)"),
        (
            "E: 0.2 s: device lost\n",
            Api::Vulkan,
            Some(Exit::Code(1)),
            "GravityMark did not finish: device lost",
        ),
    ];
    for (stderr, api, exit, expected) in cases {
        assert_eq!(parse_output(out, stderr, api, None, exit).unwrap_err(), expected);
    }
}

#[test]
fn wrong_api_and_changed_resolution_are_handled() {
    let err = parse_output(LITERAL_LOG, "", Api::OpenGl, None, Some(Exit::Code(0))).unwrap_err();
    assert!(err.contains("Vulkan") && err.contains("OpenGL"), "{err}");
    let shrunk = LITERAL_LOG.replace("1920x1080", "1920x1050");
    let m = parse_output(&shrunk, "", Api::Vulkan, None, Some(Exit::Code(0))).unwrap();
    assert_eq!((m.preset.width, m.preset.height), (1920, 1050));
    assert_ne!(m.preset, Preset::STANDARD);
}

#[test]
fn arguments_match_reference_runs() {
    let got = arguments(Api::Vulkan, Preset::STANDARD, false, Path::new("/tmp/run.times"));
    let expected: Vec<OsString> = "-vulkan -temporal 1 -width 1920 -height 1080 -fullscreen 0 -vsync 0 -asteroids 200000 -fps 1 -info 1 -sensors 0 -benchmark 1 -close 1 -times /tmp/run.times"
        .split(' ')
        .map(OsString::from)
        .collect();
    assert_eq!(got, expected);
    assert_eq!(arguments(Api::Direct3D12, Preset::STANDARD, false, Path::new("x"))[0], "-direct3d12");
    assert_eq!(arguments(Api::Direct3D11, Preset::STANDARD, false, Path::new("x"))[0], "-direct3d11");
    assert_eq!(arguments(Api::OpenGl, Preset::STANDARD, false, Path::new("x"))[0], "-opengl");
}

#[test]
fn find_checks_data_zip_order_and_dangling_symlinks() {
    let root = std::env::temp_dir().join(format!("kosm-gm-find-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let make = |folder: &str, bin: &str, with_data: bool| {
        let dir = root.join(folder);
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::write(dir.join("bin").join(bin), b"bin").unwrap();
        if with_data {
            fs::write(dir.join(DATA_ARCHIVE), b"zip").unwrap();
        }
        dir
    };
    // Missing data.zip is ignored even though its folder name sorts higher.
    let _incomplete = make("GravityMark_1.99", LINUX_BINARY, false);
    let _older = make("GravityMark_1.88", LINUX_BINARY, true);
    let newer = make("gravitymark_1.89", LINUX_BINARY, true);
    #[cfg(unix)]
    {
        let broken = root.join("GravityMark_2.00");
        fs::create_dir_all(broken.join("bin")).unwrap();
        fs::write(broken.join(DATA_ARCHIVE), b"zip").unwrap();
        std::os::unix::fs::symlink(root.join("nowhere"), broken.join("bin").join(LINUX_BINARY)).unwrap();
        std::os::unix::fs::symlink(root.join("nowhere"), root.join("GravityMark_3.00")).unwrap();
    }
    let found = find_in_unix(std::slice::from_ref(&root)).unwrap();
    assert_eq!(found.program, newer.join("bin").join(LINUX_BINARY));
    let win = make("WinGM", WINDOWS_BINARY, true);
    assert_eq!(
        find_in_windows(&[root.join("missing"), win.clone()]).unwrap().program,
        win.join("bin").join(WINDOWS_BINARY)
    );
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_vulkan_window_that_would_be_cut_takes_the_whole_screen() {
    let needs = |api, width, height| needs_fullscreen(api, Preset::STANDARD, width, height);
    assert!(needs(Api::Vulkan, 1920, 1080) && needs(Api::Vulkan, 1920, 1100));
    // Direct3D runs as the reference ones did, and a larger screen has room for the title bar.
    assert!(!needs(Api::Direct3D12, 1920, 1080) && !needs(Api::Vulkan, 2560, 1440));
    // A smaller screen can't show the preset either way.
    assert!(!needs(Api::Vulkan, 1440, 900));
    let args = arguments(Api::Vulkan, Preset::STANDARD, true, Path::new("x"));
    assert!(args.windows(2).any(|pair| pair[0] == "-fullscreen" && pair[1] == "1"));
}

#[test]
fn a_window_of_another_size_is_named_as_the_reason() {
    // Literal lines of a real run on a screen of 1920 x 1080.
    let out = "M:   4.710 s: Count: 1\nM:   4.722 s: Resizing 1920x1050 frame\n";
    let err = "E:   2.028 s: VK::error(): incomplete\nE:   4.712 s: Benchmark Canceled\n";
    let why = gave_up_reason(out, err, Api::Vulkan, Preset::STANDARD);
    assert!(why.contains("1920 × 1050 instead of 1920 × 1080"), "{why}");
    let same = "M:   1.010 s: Resizing 1920x1080 frame\n";
    let why = gave_up_reason(same, err, Api::Vulkan, Preset::STANDARD);
    assert_eq!(why, "GravityMark gave up with Vulkan: VK::error(): incomplete");
}
