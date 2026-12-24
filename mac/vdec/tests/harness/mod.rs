// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
use super::*;

/// The decoder itself between a guest that has sent everything at once, a VideoToolbox that ends
/// the units as it is told, and a pvg-host that takes surfaces or does not. One thread, so every run
/// is the same. A picture's width is the number of its unit.
const HARNESS: &str = include_str!("../async_harness.m");

#[test]
fn units_keep_their_order_and_their_place_however_videotoolbox_ends_them() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let dir =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("harness-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let source = dir.join("harness.m");
    std::fs::write(&source, HARNESS).unwrap();
    // As it is shipped, and the measurement build.
    for (name, define) in [("shipped", "-UVDEC_TIMING"), ("timing", "-DVDEC_TIMING")] {
        let program = dir.join(name);
        let mut clang = Command::new("xcrun");
        clang.args(["clang", "-O1", "-g", "-fsanitize=address,undefined", "-fno-sanitize-recover=all"]);
        clang.args(["-Wall", "-Wextra", "-Werror", "-fobjc-arc", define, "-lcompression", "-I"]).arg(here);
        for framework in
            ["Foundation", "CoreFoundation", "CoreMedia", "CoreVideo", "IOSurface", "VideoToolbox"]
        {
            clang.args(["-framework", framework]);
        }
        assert!(clang.arg(&source).arg("-o").arg(&program).status().unwrap().success());
        let run = Command::new(&program).arg(here.join("tests/resize.h264")).output().unwrap();
        assert!(run.status.success(), "{name}: {}", String::from_utf8_lossy(&run.stderr));
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_media_type_alone_can_supply_the_parameter_sets() {
    let mut decoder = Decoder::start("sets");
    for (codec, clip, split, end) in [(1, H264, 23, 166), (2, HEVC, 73, 200)] {
        for mark in [51, 52] {
            decoder.send(OPEN, DISPLAY_ORDER | 4, mark, codec, &clip[..split]);
            let h = decoder.reply();
            assert_eq!((h[1], h[3], h[4], h[8]), (0x81, 0, mark as u32, DISPLAY_ORDER | 4));
            decoder.send(DECODE, h[2], 123, 1, &clip[split..end]);
            assert_eq!(decoder.frames(h[2]), [(123, 128, 96)]);
        }
    }
    decoder.send(OPEN, 4, 0, 1, &vec![0; 3 * 4 * (2048 + 4) + 1]);
    let h = decoder.reply();
    assert_eq!((h[1], h[2], h[8]), (0x84, 0, 5));
    decoder.open(1);
}

#[test]
#[ignore = "set VDEC_TEST_STREAMS to the directory of indexed 1080p and 2160p kit streams"]
fn first_picture_in_the_sandbox() {
    let dir = std::path::PathBuf::from(std::env::var_os("VDEC_TEST_STREAMS").unwrap());
    assert_ne!(std::env::var("GUESTHOUSE_JAIL").as_deref(), Ok("off"));
    let mut decoder = Decoder::with_stderr("first", Stdio::piped());
    println!("decoder pid {}", decoder.0.id());
    for (codec, name) in [(1, "h264"), (2, "hevc")] {
        for (w, h) in [(1920, 1080), (3840, 2160)] {
            let path = dir.join(format!("{name}-{h}.bin"));
            let index = std::fs::read_to_string(path.with_extension("bin.idx")).unwrap();
            let size: usize = index.split_whitespace().nth(1).unwrap().parse().unwrap();
            let mut first = vec![0; size];
            std::fs::File::open(path).unwrap().read_exact(&mut first).unwrap();
            let id = decoder.open(codec);
            decoder.send(DECODE, id, 42, 0, &first);
            let mut pictures = decoder.frames(id);
            pictures.extend(decoder.command(id, DRAIN));
            assert_eq!(pictures, [(42, w, h)]);
            println!("{name} {w}x{h} first picture OK");
            assert!(decoder.command(id, CLOSE).is_empty());
        }
    }
    decoder.0.kill().unwrap();
    decoder.0.wait().unwrap();
    let mut log = String::new();
    decoder.0.stderr.take().unwrap().read_to_string(&mut log).unwrap();
    eprint!("{log}");
    for session in 1..=4 {
        assert!(log.contains(&format!("session {session}: hardware yes")));
    }
}
