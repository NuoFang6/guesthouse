// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Feed real B pictures to the sandboxed helper, in the order a demuxer sends them.
#![cfg(target_os = "macos")]

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Decoder(Child, UnixStream);

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

mod harness;

const MAGIC: u32 = 0x43454456;
const OPEN: u32 = 1;
const DECODE: u32 = 2;
const FLUSH: u32 = 3;
const CLOSE: u32 = 4;
const DRAIN: u32 = 5;
const FREE_SURFACE: u32 = 6;
const READ_SURFACE: u32 = 7;
const DISPLAY_ORDER: u32 = 1;
const LZ4: u32 = 2;
const IOSURFACE: u32 = 8;
const TEN_BIT: u32 = 16;
const TEMPORAL: u32 = 32;
const RESET: u32 = 4;

/// A frame with its pixels: time, width, height, NV12.
type Picture = (i64, u32, u32, Vec<u8>);

impl Decoder {
    fn start(name: &str) -> Self {
        Self::with_stderr(name, Stdio::inherit())
    }

    fn with_stderr(name: &str, stderr: Stdio) -> Self {
        Self::launch(name, stderr, |_| {}).0
    }

    /// One that answers a DECODE once its frame is decoded, or before (whatever this test's own
    /// environment says).
    fn with_mode(name: &str, synchronous: bool) -> Self {
        Self::launch(name, Stdio::piped(), |command| Self::mode(command, synchronous)).0
    }

    fn mode(command: &mut Command, synchronous: bool) {
        command.env("GUESTHOUSE_VDEC_SYNC", if synchronous { "1" } else { "0" });
    }

    /// The listener is for a decoder that is to connect again, for which its file has to be kept.
    fn launch(name: &str, stderr: Stdio, set: impl FnOnce(&mut Command)) -> (Self, Listener) {
        let path = std::env::temp_dir().join(format!("vdec-{name}-{}.sock", std::process::id()));
        let listener = Listener(UnixListener::bind(&path).unwrap(), path);
        let mut command = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"));
        command.arg("--socket").arg(&listener.1).stderr(stderr);
        set(&mut command);
        let mut child = command.spawn().unwrap();
        let Some(stream) = listener.accept() else {
            let _ = child.kill();
            let _ = child.wait();
            panic!("decoder did not connect");
        };
        (Self(child, stream), listener)
    }

    /// Ends the decoder and returns what it wrote to its log.
    fn log(mut self) -> String {
        self.0.kill().unwrap();
        let mut log = String::new();
        self.0.stderr.take().unwrap().read_to_string(&mut log).unwrap();
        log
    }

    fn send(&mut self, cmd: u32, session: u32, pts: i64, extra: u32, au: &[u8]) {
        let time = pts.to_le_bytes();
        let header = [
            MAGIC,
            cmd,
            session,
            u32::try_from(au.len()).unwrap(),
            u32::from_le_bytes(time[..4].try_into().unwrap()),
            u32::from_le_bytes(time[4..].try_into().unwrap()),
            0,
            0,
            extra,
        ];
        self.1.write_all(&header.map(u32::to_le_bytes).concat()).unwrap();
        self.1.write_all(au).unwrap();
    }

    fn reply(&mut self) -> [u32; 9] {
        let mut words = [[0; 4]; 9];
        self.1.read_exact(words.as_flattened_mut()).unwrap();
        let header = words.map(u32::from_le_bytes);
        assert_eq!(header[0], MAGIC);
        header
    }

    fn open(&mut self, codec: u32) -> u32 {
        self.send(OPEN, DISPLAY_ORDER, 0, codec, &[]);
        let h = self.reply();
        assert_eq!((h[1], h[3], h[8]), (0x81, 0, DISPLAY_ORDER));
        h[2]
    }

    /// Whether this Mac decodes AV1 (from M3 on). One that does not says so, as an older vdec does.
    fn has_av1(&mut self) -> bool {
        self.send(OPEN, 0, 0, 4, &[]);
        let h = self.reply();
        if h[1] == 0x81 {
            assert!(self.command(h[2], CLOSE).is_empty());
            return true;
        }
        assert_eq!((h[1], h[2], h[3], h[8]), (0x84, 0, 0, 1));
        println!("no AV1 on this Mac: its test is left out");
        false
    }

    fn frames(&mut self, session: u32) -> Vec<(i64, u32, u32)> {
        self.pictures(session).into_iter().map(|(pts, w, h, _)| (pts, w, h)).collect()
    }

    fn pictures(&mut self, session: u32) -> Vec<Picture> {
        let mut out = vec![];
        loop {
            let h = self.reply();
            assert_eq!(h[2], session);
            if h[1] == 0x83 {
                assert_eq!(h[3], 0);
                return out;
            }
            assert_eq!(h[1], 0x82, "{h:?}");
            let pts = i64::from(h[4]) | (i64::from(h[5]) << 32);
            assert_eq!(h[3], h[6] * h[7] * 3 / 2);
            let mut nv12 = vec![0; h[3] as usize];
            self.1.read_exact(&mut nv12).unwrap();
            out.push((pts, h[6], h[7], nv12));
        }
    }

    fn command(&mut self, session: u32, cmd: u32) -> Vec<(i64, u32, u32)> {
        self.send(cmd, session, 0, 0, &[]);
        self.frames(session)
    }
}

struct Listener(UnixListener, std::path::PathBuf);

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.1);
    }
}

impl Listener {
    fn accept(&self) -> Option<UnixStream> {
        let mut poll = libc::pollfd { fd: self.0.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: the listener owns the descriptor for the whole call.
        if unsafe { libc::poll(&raw mut poll, 1, 5000) } != 1 {
            return None;
        }
        let (stream, _) = self.0.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        Some(stream)
    }
}

// VideoToolbox Annex B. A white square moves across five 128x96 grey frames
// (PTS 0,4,2,1,3 in decode order), followed by a 192x128 IDR with new sets.
const H264: &[u8] = include_bytes!("resize.h264");
const HEVC: &[u8] = include_bytes!("resize.hevc");

#[test]
fn seek_drain_and_change_resolution_in_two_sessions() {
    let mut decoder = Decoder::start("play");
    let h264 = decoder.open(1);
    let hevc = decoder.open(2);
    // Pause both streams with a reference picture pending in each.
    let streams = [(h264, H264, [0, 166, 227, 267, 312, 343]), (hevc, HEVC, [0, 200, 254, 298, 335, 372])];
    for (id, clip, at) in streams {
        decoder.send(DECODE, id, 100, 1, &clip[..at[1]]);
        assert_eq!(decoder.frames(id), [(100, 128, 96)]);
        decoder.send(DECODE, id, 104, 1, &clip[at[1]..at[2]]);
        assert!(decoder.frames(id).is_empty());
    }
    assert!(decoder.command(h264, FLUSH).is_empty());
    assert!(decoder.command(h264, DRAIN).is_empty());
    assert_eq!(decoder.command(hevc, DRAIN), [(104, 128, 96)]);
    for (id, clip, at) in streams {
        let mut out = vec![];
        for (pair, pts) in at.windows(2).zip([-3, 1, -1, -2, 0]) {
            decoder.send(DECODE, id, pts, 0, &clip[pair[0]..pair[1]]);
            out.extend(decoder.frames(id));
        }
        // The new parameter sets reuse the old IDs. Old frames must leave before the new IDR.
        decoder.send(DECODE, id, 2, 0, &clip[at[5]..]);
        out.extend(decoder.frames(id));
        assert_eq!(
            out,
            [(-3, 128, 96), (-2, 128, 96), (-1, 128, 96), (0, 128, 96), (1, 128, 96), (2, 192, 128)]
        );
        assert!(decoder.command(id, DRAIN).is_empty());
        decoder.send(DECODE, id, -10, 0, &clip[..at[1]]);
        assert_eq!(decoder.frames(id), [(-10, 128, 96)]);
        assert!(decoder.command(id, DRAIN).is_empty());
        assert!(decoder.command(id, DRAIN).is_empty());
        // Rounding sample times to a coarser clock can give adjacent frames
        // equal PTS even when each has a nominal nonzero duration.
        let mut repeated = vec![];
        for (pair, pts) in at.windows(2).zip([0, 2, 1, 0, 1]) {
            decoder.send(DECODE, id, pts, 1, &clip[pair[0]..pair[1]]);
            repeated.extend(decoder.frames(id));
        }
        repeated.extend(decoder.command(id, DRAIN));
        assert_eq!(repeated.iter().map(|f| f.0).collect::<Vec<_>>(), [0, 0, 1, 1, 2]);
        assert!(decoder.command(id, CLOSE).is_empty());
    }
}

#[test]
fn full_range_and_main10_are_delivered_as_video_range_nv12() {
    // Black and white halves, neutral chroma. The sources use 0/255 and 64/940.
    let mut decoder = Decoder::start("colour");
    let full: &[u8] = include_bytes!("full.h264");
    let main10: &[u8] = include_bytes!("main10.hevc");
    // VP9 is limited range in both of its profiles here (16/235 and 64/940).
    let profile2: &[u8] = include_bytes!("profile2.vp9");
    let av1: &[u8] = include_bytes!("main10.av1");
    let with_av1 = decoder.has_av1();
    for (codec, clip) in [(1, full), (2, main10), (3, profile2), (4, av1)] {
        if codec == 4 && !with_av1 {
            continue;
        }
        let id = decoder.open(codec);
        decoder.send(DECODE, id, 0, 0, clip);
        let h = decoder.reply();
        assert_eq!((h[1], h[2], h[3], h[6], h[7]), (0x82, id, 192 * 128 * 3 / 2, 192, 128));
        let mut nv12 = vec![0u8; h[3] as usize];
        decoder.1.read_exact(&mut nv12).unwrap();
        let levels = [nv12[48], nv12[144], nv12[192 * 128], nv12[192 * 128 + 1]];
        println!("codec {codec} Y black/white and UV {levels:?}");
        for (actual, expected) in levels.into_iter().zip([16, 235, 128, 128]) {
            assert!(actual.abs_diff(expected) <= 2, "{levels:?}");
        }
        assert!(decoder.frames(id).is_empty());
        assert!(decoder.command(id, CLOSE).is_empty());
    }
}

// libvpx. The same grey 128x96 frames with the square: a key frame, a superframe of a hidden frame
// (to slot 2) and a shown one, a frame on its own. Then a key frame of 193x129.
const VP9: &[u8] = include_bytes!("hidden.vp9");
const VP9_AT: [usize; 5] = [0, 54, 103, 119, 177];

// libaom, and then through the guest's VA driver, which writes the headers. The same grey 128x96 frames
// with the square: a key frame, the fifth frame and the third (both hidden), the second, the fourth,
// the fifth again. Then a key frame of 193x129. Each unit starts with its sequence header.
const AV1: &[u8] = include_bytes!("hidden.av1");
const AV1_AT: [usize; 8] = [0, 57, 92, 126, 158, 190, 223, 265];
const AV1_SEQUENCE: usize = 12;

// FNV-1a of FFmpeg's software decode (-pix_fmt p010le -f rawvideo).
// The VP9 and AV1 streams are single IVF packets without their container headers.
const P010: [(u32, &[u8], u64); 3] = [
    (2, include_bytes!("main10.hevc"), 0x82a3_2d99_3c10_e325),
    (3, include_bytes!("profile2.vp9"), 0xaa35_c395_f050_e325),
    (4, include_bytes!("main10.av1"), 0xe0e3_7892_8ef3_9042),
];

fn packed_picture(decoder: &mut Decoder, id: u32, width: u32, height: u32, sample: u32) -> Vec<u8> {
    let h = decoder.reply();
    assert_eq!((h[1], h[2], h[4], h[5], h[6], h[7]), (0x82, id, 42, 0, width, height));
    let y = width * sample;
    let uv = width.div_ceil(2) * 2 * sample;
    assert_eq!((h[8] & 0xffff, h[8] >> 16), (y, uv));
    assert_eq!(h[3], y * height + uv * height.div_ceil(2));
    let mut bytes = vec![0; h[3] as usize];
    decoder.1.read_exact(&mut bytes).unwrap();
    assert!(decoder.frames(id).is_empty());
    bytes
}

fn check_p010(decoder: &mut Decoder, id: u32, expected: u64) {
    let bytes = packed_picture(decoder, id, 192, 128, 2);
    let hash =
        bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    assert_eq!(hash, expected);
}

#[test]
fn p010_rows_keep_their_depth_across_a_change_of_stream() {
    let mut decoder = Decoder::start("p010");
    decoder.send(OPEN, TEN_BIT, 0, 1, &[]);
    let h = decoder.reply();
    assert_eq!((h[1], h[8]), (0x81, 0)); // H.264
    assert!(decoder.command(h[2], CLOSE).is_empty());
    for (codec, clip, expected) in P010 {
        if codec == 4 && !decoder.has_av1() {
            continue;
        }
        let eight = match codec {
            2 => &HEVC[..200],
            3 => &VP9[..VP9_AT[1]],
            _ => &AV1[..AV1_AT[1]],
        };
        // The helper has no surface service here. LZ4 is only negotiated for NV12.
        for flags in [TEN_BIT, TEN_BIT | DISPLAY_ORDER, TEN_BIT | IOSURFACE | LZ4] {
            decoder.send(OPEN, flags, 0, codec, &[]);
            let h = decoder.reply();
            assert_eq!((h[1], h[8]), (0x81, flags & (TEN_BIT | DISPLAY_ORDER)));
            let id = h[2];
            decoder.send(DECODE, id, 42, 0, clip);
            check_p010(&mut decoder, id, expected);
            decoder.send(DECODE, id, 42, 0, eight);
            let converted = packed_picture(&mut decoder, id, 128, 96, 2);
            let other = decoder.open(codec);
            decoder.send(DECODE, other, 42, 0, eight);
            let nv12 = packed_picture(&mut decoder, other, 128, 96, 1);
            for (&p, b) in converted.as_chunks::<2>().0.iter().zip(nv12) {
                let v = u16::from_le_bytes(p);
                assert_eq!(v & 63, 0);
                assert!((v >> 6).abs_diff(u16::from(b) * 4) <= 3);
            }
            assert!(decoder.command(other, CLOSE).is_empty());
            decoder.send(DECODE, id, 42, 0, clip);
            check_p010(&mut decoder, id, expected);
            assert!(decoder.command(id, CLOSE).is_empty());
        }
    }
}

#[test]
fn p010_surface_readback_matches_the_software_decoder() {
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let receiver =
        std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("receiver-{}", std::process::id()));
    let mut clang = Command::new("xcrun");
    clang.current_dir(here).arg("clang").args([
        "-O2",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-fobjc-arc",
        "-I../pvg-host/shim",
    ]);
    clang.args([
        "tests/receiver.c",
        "../pvg-host/shim/vdec_import.m",
        "../pvg-host/shim/rmframes/rmframes_peer.c",
    ]);
    for framework in ["Foundation", "IOSurface", "Security"] {
        clang.args(["-framework", framework]);
    }
    assert!(clang.arg("-o").arg(&receiver).status().unwrap().success());
    let service = format!("guesthouse.p010-{}.vdec", std::process::id());
    let mut host =
        Command::new(&receiver).arg(&service).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    host.stdout.take().unwrap().read_exact(&mut [0]).unwrap();
    let mut decoder = Decoder::launch("p010-surface", Stdio::inherit(), |c| {
        c.args(["--vdec-service", &service]);
    })
    .0;
    for (codec, clip, expected) in P010 {
        if codec == 4 && !decoder.has_av1() {
            continue;
        }
        decoder.send(OPEN, IOSURFACE | TEN_BIT, 0, codec, &[]);
        let h = decoder.reply();
        assert_eq!((h[1], h[8]), (0x81, IOSURFACE | TEN_BIT));
        let id = h[2];
        decoder.send(DECODE, id, 42, 0, clip);
        let h = decoder.reply();
        assert_eq!((h[1], h[2], h[3], h[4], h[6], h[7]), (0x86, id, 64, 42, 192, 128));
        let mut meta = [[0; 4]; 16];
        decoder.1.read_exact(meta.as_flattened_mut()).unwrap();
        let data = meta.map(u32::from_le_bytes);
        let handle = h[8];
        assert_eq!(&data[4..10], &[handle, 192, 128, u32::from_le_bytes(*b"P010"), 0, 2]);
        assert!(data[10] >= 384 && data[11] >= 384);
        assert!(decoder.frames(id).is_empty());
        decoder.send(READ_SURFACE, id, 0, handle, &[]);
        check_p010(&mut decoder, id, expected);
        decoder.send(FREE_SURFACE, id, 0, handle, &[]);
        assert!(decoder.frames(id).is_empty());
        decoder.send(READ_SURFACE, id, 0, handle, &[]);
        let h = decoder.reply();
        assert_eq!((h[1], h[2], h[3], h[8]), (0x84, id, 0, 2));
        assert!(decoder.command(id, CLOSE).is_empty());
    }
    drop(decoder);
    assert!(host.wait().unwrap().success());
    std::fs::remove_file(receiver).unwrap();
}

/// One DECODE: the command of its last answer and the frames before it.
fn one(decoder: &mut Decoder, id: u32, pts: i64, unit: &[u8]) -> (u32, Vec<(u32, u32, Vec<u8>)>) {
    decoder.send(DECODE, id, pts, 0, unit);
    let mut frames = vec![];
    loop {
        let h = decoder.reply();
        assert_eq!(h[2], id);
        if h[1] != 0x82 {
            assert_eq!(h[3], 0);
            return (h[1], frames);
        }
        assert_eq!(i64::from(h[4]) | (i64::from(h[5]) << 32), pts);
        // A chroma row holds pairs of samples, also where the picture's width is odd.
        assert_eq!(h[3], h[6] * h[7] + h[6].div_ceil(2) * 2 * h[7].div_ceil(2));
        let mut nv12 = vec![0; h[3] as usize];
        decoder.1.read_exact(&mut nv12).unwrap();
        frames.push((h[6], h[7], nv12));
    }
}

/// Where the white square begins in the row through its middle.
fn square(frame: &(u32, u32, Vec<u8>)) -> Option<usize> {
    let row = 48 * frame.0 as usize;
    frame.2[row..row + frame.0 as usize].iter().position(|luma| *luma > 180)
}

#[test]
fn temporal_units_return_only_shown_pictures_and_flush_forgets_slots() {
    let mut decoder = Decoder::start("temporal");
    for codec in [1, 3, 4] {
        if codec == 4 && !decoder.has_av1() {
            continue;
        }
        decoder.send(OPEN, DISPLAY_ORDER | TEMPORAL, 0, codec, &[]);
        let h = decoder.reply();
        let id = h[2];
        assert_eq!(h[1], 0x81);
        if codec == 1 {
            assert_eq!(h[8], DISPLAY_ORDER);
            assert!(decoder.command(id, CLOSE).is_empty());
            continue;
        }
        assert_eq!(h[8], DISPLAY_ORDER | TEMPORAL);
        let seq = &AV1[..AV1_SEQUENCE];
        let key = if codec == 3 { &VP9[..54] } else { &AV1[..57] };
        let (end, key_picture) = one(&mut decoder, id, -1, key);
        assert_eq!((end, key_picture.len()), (0x83, 1));
        let existing = if codec == 3 {
            assert_eq!(one(&mut decoder, id, 1, &VP9[54..81]), (0x83, vec![]));
            vec![0x8a]
        } else {
            // Same key picture with a FRAME_HEADER (79 bits and the trailing one) and TILE_GROUP.
            let split = [seq, &[0x1a, 10], &key[14..23], &[5, 0x22, 33], &key[24..]].concat();
            let old = decoder.open(4);
            assert_eq!(one(&mut decoder, old, 0, &split), (0x84, vec![]));
            assert!(decoder.command(old, CLOSE).is_empty());
            for bad in [
                split[..24].to_vec(), // missing tiles
                [seq, &[0x22, 1, 0]].concat(),
                [key, &key[AV1_SEQUENCE..]].concat(), // two presentation times
                [seq, &[0x1a, 1, 0x88]].concat(),     // shown key frames cannot be shown again
                [seq, &[0x32, 1, 0x88]].concat(),
            ] {
                assert_eq!(one(&mut decoder, id, 0, &bad), (0x84, vec![]));
                assert_eq!(one(&mut decoder, id, 0, key).0, 0x83);
            }
            assert_eq!(one(&mut decoder, id, 0, &split), (0x83, key_picture));
            let hidden = [&AV1[57..92], &AV1[92 + AV1_SEQUENCE..126]].concat();
            assert_eq!(one(&mut decoder, id, 1, &hidden), (0x83, vec![]));
            assert_eq!(square(&one(&mut decoder, id, 1, &AV1[126..158]).1[0]), Some(16));
            [seq, &[0x1a, 1, 0xa8]].concat() // slot 2, the third picture
        };
        let (end, frames) = one(&mut decoder, id, 2, &existing);
        assert_eq!((end, frames.len()), (0x83, 1));
        assert_eq!(square(&frames[0]), Some(if codec == 3 { 60 } else { 20 }));
        assert!(decoder.command(id, DRAIN).is_empty());
        assert!(decoder.command(id, FLUSH).is_empty());
        assert_eq!(one(&mut decoder, id, 3, &existing), (0x84, vec![]));
        assert!(decoder.command(id, CLOSE).is_empty());
    }
}

#[test]
fn temporal_vp9_refuses_two_shown_frames_in_a_superframe() {
    let mut decoder = Decoder::start("vp9-two");
    decoder.send(OPEN, TEMPORAL, 0, 3, &[]);
    let h = decoder.reply();
    assert_eq!((h[1], h[8]), (0x81, TEMPORAL));
    let key = &VP9[..54];
    let two = [key, key, &[0xc1, 54, 54, 0xc1]].concat();
    assert_eq!(one(&mut decoder, h[2], 0, &two), (0x84, vec![]));
    assert_eq!(one(&mut decoder, h[2], 1, key).1.len(), 1);
    assert!(decoder.command(h[2], CLOSE).is_empty());
}

#[test]
fn temporal_av1_reads_multiple_tile_groups_and_shows_a_hidden_key_once() {
    let mut decoder = Decoder::start("av1-refs");
    if !decoder.has_av1() {
        return;
    }
    decoder.send(OPEN, TEMPORAL, 0, 4, &[]);
    let h = decoder.reply();
    assert_eq!((h[1], h[8]), (0x81, TEMPORAL));
    let id = h[2];

    // libaom, 256x128, two tiles in separate groups, grey on the left and white on the right.
    // The hidden key refreshes every slot. The two inter headers use the same tile data.
    let seq = &[0x0a, 0x0a, 0x00, 0x00, 0x00, 0x03, 0xb7, 0xff, 0xf3, 0x6b, 0xe4, 0x01];
    let key_tiles = &[
        0x22, 0x06, 0x80, 0x01, 0xb5, 0x34, 0xcc, 0x0a, 0x22, 0x09, 0xe0, 0x01, 0xc4, 0xc7, 0xc0, 0xa9, 0xbe,
        0x9c, 0xa0,
    ];
    let inter_tiles = &[0x22, 0x04, 0x80, 0x99, 0x23, 0x60, 0x22, 0x04, 0xe0, 0x99, 0x23, 0x60];
    let hidden = [
        seq.as_slice(),
        &[0x1a, 0x0b, 0x0c, 0x00, 0xff, 0x33, 0xc0, 0x00, 0x00, 0x02, 0x80, 0x00, 0xa0],
        key_tiles,
    ]
    .concat();
    let show = [seq.as_slice(), &[0x1a, 1, 0x88]].concat();
    // Short signalling names only LAST and GOLDEN (slots 0 and 1).
    let short = [
        seq.as_slice(),
        &[0x1a, 0x0e, 0x30, 0x03, 0xc0, 0xa0, 0x83, 0x63, 0x80, 0x00, 0x00, 0x05, 0x00, 0x00, 0x40, 0x20],
        inter_tiles,
    ]
    .concat();
    // frame_size_override_flag and found_ref[0] take the size from slot 0.
    let size = [
        seq.as_slice(),
        &[
            0x1a, 0x10, 0x31, 0x03, 0xc0, 0x80, 0x00, 0x00, 0x86, 0xc7, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x00,
            0x80, 0x40,
        ],
        inter_tiles,
    ]
    .concat();
    assert_eq!(one(&mut decoder, id, 0, &short), (0x84, vec![]));
    assert_eq!(one(&mut decoder, id, 1, &hidden), (0x83, vec![]));
    let mut pictures = vec![];
    for (time, unit) in [(2, &show), (3, &short), (4, &size)] {
        let (end, mut frames) = one(&mut decoder, id, time, unit);
        assert_eq!((end, frames.len()), (0x83, 1));
        let (w, h, nv12) = frames.remove(0);
        assert_eq!((w, h), (256, 128));
        assert_eq!((nv12[64], nv12[192]), (126, 235));
        pictures.push(nv12);
    }
    assert!(pictures[0] == pictures[1] && pictures[1] == pictures[2]);
    assert_eq!(one(&mut decoder, id, 5, &show), (0x84, vec![]));
    assert!(decoder.command(id, CLOSE).is_empty());
}

#[test]
fn vp9_gives_a_picture_for_every_unit_and_takes_a_new_size_at_a_key_frame() {
    let mut decoder = Decoder::start("vp9");
    let id = decoder.open(3);
    let at = VP9_AT;
    let unit = |n: usize| &VP9[at[n]..at[n + 1]];
    let (hidden, shown) = (&VP9[54..54 + 27], &VP9[54 + 27..54 + 45]);
    // As a demuxer hands it over: the superframe is one picture, the shown one.
    let mut whole = vec![];
    for n in 0..4 {
        let (end, mut frames) = one(&mut decoder, id, n as i64, unit(n));
        assert_eq!((end, frames.len()), (0x83, 1), "unit {n}");
        whole.push(frames.remove(0));
    }
    assert_eq!(
        whole.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>(),
        [(128, 96), (128, 96), (128, 96), (193, 129)]
    );
    assert_eq!(whole.iter().map(square).collect::<Vec<_>>(), [Some(12), Some(16), Some(20), Some(12)]);
    // As a VA-API program does: frame by frame, a picture for the hidden one too. Time starts again.
    let mut split = vec![];
    // show_existing_frame of slot 2, as a frame of its own.
    for (n, frame) in [unit(0), hidden, shown, unit(2), &[0x8a]].into_iter().enumerate() {
        let (end, mut frames) = one(&mut decoder, id, n as i64 - 9, frame);
        assert_eq!((end, frames.len()), (0x83, 1), "frame {n}");
        split.push(frames.remove(0));
    }
    assert!(split[0] == whole[0] && split[2] == whole[1] && split[3] == whole[2]);
    assert!(split[4] == split[1] && square(&split[1]) > square(&split[3]));
    assert!(decoder.command(id, DRAIN).is_empty());
    assert!(decoder.command(id, FLUSH).is_empty());
    assert!(decoder.command(id, CLOSE).is_empty());
}

#[test]
fn vp9_says_error_until_a_whole_frame_when_a_reference_is_missing() {
    let mut decoder = Decoder::start("vp9-lost");
    let id = decoder.open(3);
    let at = VP9_AT;
    let unit = |n: usize| &VP9[at[n]..at[n + 1]];
    let is_error = |decoder: &mut Decoder, what: &str, unit: &[u8]| {
        assert_eq!(one(decoder, id, 0, unit), (0x84, vec![]), "{what}");
    };
    let is_picture = |decoder: &mut Decoder, what: &str, unit: &[u8]| {
        let (end, frames) = one(decoder, id, 0, unit);
        assert_eq!((end, frames.len()), (0x83, 1), "{what}");
    };
    is_error(&mut decoder, "a session that starts in the middle", unit(1));
    is_error(&mut decoder, "nothing to show yet", &[0x8a]);
    is_picture(&mut decoder, "a key frame", unit(0));
    is_picture(&mut decoder, "and what builds on it", unit(1));
    // The same frame, but with a size of its own (no size taken from a reference): 130x96.
    // 86 00 40 92 .. is refresh 1, references 0 to 2, then the bit "size as reference 0".
    let scaled = [0x86, 0x00, 0x40, 0x90, 0x01, 0x02, 0x00, 0xbe, 0, 0, 0, 0];
    is_error(&mut decoder, "a frame of another size than its references", &scaled);
    is_error(&mut decoder, "a frame after one that was not decoded", unit(2));
    is_picture(&mut decoder, "the next key frame", unit(3));
    is_error(&mut decoder, "a frame for the size before", &[scaled.as_slice(), &[0; 8]].concat());
    is_picture(&mut decoder, "back to the first size", unit(0));
    is_error(&mut decoder, "a key frame without its data", &unit(0)[..12]);
    is_error(&mut decoder, "and what builds on it", unit(1));
    is_picture(&mut decoder, "a key frame again", unit(0));
    is_picture(&mut decoder, "and what builds on that", unit(1));
    assert!(decoder.command(id, CLOSE).is_empty());
}

#[test]
fn av1_gives_the_picture_of_a_units_last_frame() {
    let mut decoder = Decoder::start("av1");
    if !decoder.has_av1() {
        return;
    }
    let id = decoder.open(4);
    let unit = |n: usize| &AV1[AV1_AT[n]..AV1_AT[n + 1]];
    let mut each = vec![];
    for n in 0..7 {
        let (end, mut frames) = one(&mut decoder, id, n as i64, unit(n));
        assert_eq!((end, frames.len()), (0x83, 1), "unit {n}");
        each.push(frames.remove(0));
    }
    assert!(each[..6].iter().all(|f| (f.0, f.1) == (128, 96)));
    assert_eq!((each[6].0, each[6].1), (193, 129));
    let squares: Vec<_> = each[..6].iter().map(square).collect();
    assert_eq!(squares, [12, 28, 20, 16, 24, 28].map(Some));
    // Two frames in one DECODE, as a guest sends one again that now goes to a slot: one picture.
    let both = [unit(1), &unit(2)[AV1_SEQUENCE..]].concat();
    for (n, unit) in [(0, unit(0)), (2, &both), (3, unit(3)), (4, unit(4)), (5, unit(5))] {
        let (end, frames) = one(&mut decoder, id, n as i64 - 9, unit);
        assert_eq!((end, frames.len()), (0x83, 1), "unit {n} again");
        assert!(frames[0] == each[n], "unit {n} again");
    }
    assert!(decoder.command(id, DRAIN).is_empty());
    assert!(decoder.command(id, CLOSE).is_empty());
}

#[test]
fn av1_says_error_until_a_whole_frame_when_a_reference_is_missing() {
    let mut decoder = Decoder::start("av1-lost");
    if !decoder.has_av1() {
        return;
    }
    let id = decoder.open(4);
    let unit = |n: usize| &AV1[AV1_AT[n]..AV1_AT[n + 1]];
    let is_error = |decoder: &mut Decoder, what: &str, unit: &[u8]| {
        assert_eq!(one(decoder, id, 0, unit), (0x84, vec![]), "{what}");
    };
    let is_picture = |decoder: &mut Decoder, what: &str, unit: &[u8]| {
        let (end, frames) = one(decoder, id, 0, unit);
        assert_eq!((end, frames.len()), (0x83, 1), "{what}");
    };
    is_error(&mut decoder, "a session that starts in the middle", unit(1));
    is_picture(&mut decoder, "a key frame", unit(0));
    is_picture(&mut decoder, "and what builds on it", unit(1));
    is_error(&mut decoder, "a frame without a sequence header", &unit(2)[AV1_SEQUENCE..]);
    is_error(&mut decoder, "a frame after one that was not decoded", unit(2));
    is_picture(&mut decoder, "the next key frame", unit(6));
    is_error(&mut decoder, "a frame of the sequence before", unit(1));
    is_picture(&mut decoder, "back to the first sequence", unit(0));
    is_error(
        &mut decoder,
        "a frame of another sequence",
        &[&unit(6)[..AV1_SEQUENCE], &unit(1)[AV1_SEQUENCE..]].concat(),
    );
    is_picture(&mut decoder, "a key frame again", unit(0));
    is_picture(&mut decoder, "and what builds on that", unit(1));
    assert!(decoder.command(id, CLOSE).is_empty());
}

#[test]
fn a_replacement_decoder_needs_a_new_session_and_keyframe() {
    let mut old = Decoder::start("old");
    let id = old.open(1);
    old.send(DECODE, id, 0, 1, &H264[..166]);
    assert_eq!(old.frames(id), [(0, 128, 96)]);
    old.send(DECODE, id, 4, 1, &H264[166..227]);
    assert!(old.frames(id).is_empty());
    old.0.kill().unwrap();
    old.0.wait().unwrap();
    assert_eq!(old.1.read(&mut [0]).unwrap(), 0);

    let mut new = Decoder::start("new");
    new.send(DRAIN, id, 0, 0, &[]);
    let h = new.reply();
    assert_eq!((h[1], h[2], h[8]), (0x84, id, 2));
    let fresh = new.open(1);
    new.send(DECODE, fresh, 10, 1, &H264[..166]);
    assert_eq!(new.frames(fresh), [(10, 128, 96)]);
    assert!(new.command(fresh, DRAIN).is_empty());
    assert!(new.command(fresh, CLOSE).is_empty());
}

#[test]
fn consecutive_h264_picture_numbers_do_not_wait_for_the_level_limit() {
    // VideoToolbox High profile, no VUI restriction, no B pictures. The
    // level permits a much larger DPB than these three frames need.
    let mut decoder = Decoder::start("low-delay");
    let id = decoder.open(1);
    let clip = include_bytes!("low-delay.h264");
    for (pair, pts) in [0, 1350, 2357, clip.len()].windows(2).zip([0, 0, 5]) {
        decoder.send(DECODE, id, pts, 1, &clip[pair[0]..pair[1]]);
        assert_eq!(decoder.frames(id), [(pts, 128, 96)]);
    }
    assert!(decoder.command(id, DRAIN).is_empty());
}

/// Codec, clip and where its access units begin: an IDR and four frames of 128x96, an IDR of 192x128.
const CLIPS: [(u32, &[u8], [usize; 6]); 2] =
    [(1, H264, [0, 166, 227, 267, 312, 343]), (2, HEVC, [0, 200, 254, 298, 335, 372])];
/// When the first five are shown.
const SHOWN: [i64; 5] = [0, 4, 2, 1, 3];

/// The five frames of 128x96 as DECODEs, the first one shown at `start`. No answer is waited for.
fn send_group(decoder: &mut Decoder, id: u32, clip: &[u8], at: &[usize; 6], start: i64) {
    for (pair, shown) in at.windows(2).zip(SHOWN) {
        decoder.send(DECODE, id, start + shown, 1, &clip[pair[0]..pair[1]]);
    }
}

/// Everything that comes back for `groups` groups, a change of size, and `groups` more.
fn play(decoder: &mut Decoder, codec: u32, clip: &[u8], at: &[usize; 6], groups: i64) -> Vec<Picture> {
    let id = decoder.open(codec);
    let mut out = vec![];
    for start in [0, groups * 5 + 1] {
        for group in 0..groups {
            send_group(decoder, id, clip, at, start + group * 5);
            for _ in SHOWN {
                out.extend(decoder.pictures(id));
            }
        }
        if start == 0 {
            decoder.send(DECODE, id, groups * 5, 1, &clip[at[5]..]);
            out.extend(decoder.pictures(id));
        }
    }
    decoder.send(DRAIN, id, 0, 0, &[]);
    out.extend(decoder.pictures(id));
    assert!(decoder.command(id, CLOSE).is_empty());
    out
}

#[test]
fn asynchronous_decode_gives_the_frames_of_synchronous_decode_in_the_same_order() {
    const GROUPS: i64 = 12;
    for (codec, clip, at) in &CLIPS {
        let mut asynchronous = Decoder::with_mode(&format!("async-{codec}"), false);
        let mut synchronous = Decoder::with_mode(&format!("sync-{codec}"), true);
        let expected = play(&mut synchronous, *codec, clip, at, GROUPS);
        let actual = play(&mut asynchronous, *codec, clip, at, GROUPS);
        for pictures in [&expected, &actual] {
            let times: Vec<_> = pictures.iter().map(|p| p.0).collect();
            assert_eq!(times, (0..=GROUPS * 10).collect::<Vec<_>>(), "codec {codec}");
        }
        for (a, e) in actual.iter().zip(&expected) {
            assert_eq!((a.1, a.2), (e.1, e.2), "codec {codec}, frame {}", a.0);
            assert!(a.3 == e.3, "codec {codec}, frame {}: other pixels", a.0);
        }
        // The square moves, so equal pixels are not the pixels of one frame throughout.
        assert!(expected[0].3 != expected[1].3 && expected[1].3 != expected[2].3);
        assert!(asynchronous.log().contains(", asynchronous)"));
        assert!(!synchronous.log().contains(", asynchronous)"));
    }
}

#[test]
fn a_flush_drops_the_frames_that_are_still_being_decoded() {
    for (codec, clip, at) in &CLIPS {
        let mut synchronous = Decoder::with_mode(&format!("flush-sync-{codec}"), true);
        let expected = play(&mut synchronous, *codec, clip, at, 1);
        let mut decoder = Decoder::with_mode(&format!("flush-{codec}"), false);
        let id = decoder.open(*codec);
        for round in 0..20 {
            // The FLUSH is there before the first answer is read, a different depth each time.
            let units = 2 + round % 4;
            for (pair, shown) in at.windows(2).zip(SHOWN).take(units) {
                decoder.send(DECODE, id, 1000 + shown, 1, &clip[pair[0]..pair[1]]);
            }
            decoder.send(FLUSH, id, 0, 0, &[]);
            send_group(&mut decoder, id, clip, at, 0);
            decoder.send(DRAIN, id, 0, 0, &[]);
            for _ in 0..units {
                assert!(decoder.frames(id).iter().all(|f| f.0 >= 1000), "round {round}");
            }
            assert!(decoder.frames(id).is_empty(), "round {round}: a FLUSH has no frames");
            let mut out = decoder.pictures(id);
            assert_eq!(out.iter().map(|p| p.0).collect::<Vec<_>>(), [0], "the first frame does not wait");
            for _ in 0..5 {
                out.extend(decoder.pictures(id));
            }
            assert_eq!(out.len(), 5, "round {round}");
            assert!(out[..] == expected[..5], "codec {codec}, round {round}");
        }
        assert!(decoder.command(id, CLOSE).is_empty());
    }
}

#[test]
fn a_session_can_end_while_its_frames_are_being_decoded() {
    for (codec, clip, at) in &CLIPS {
        let (mut decoder, listener) = Decoder::launch(&format!("end-{codec}"), Stdio::inherit(), |command| {
            Decoder::mode(command, false);
        });
        let play_one = |decoder: &mut Decoder, id: u32| {
            send_group(decoder, id, clip, at, 0);
            decoder.send(DRAIN, id, 0, 0, &[]);
            let times: Vec<_> = (0..6).flat_map(|_| decoder.frames(id)).map(|f| f.0).collect();
            assert_eq!(times, [0, 1, 2, 3, 4]);
        };
        // CLOSE, more often than there are sessions, next to one that goes on.
        let other = decoder.open(*codec);
        for _ in 0..20 {
            let id = decoder.open(*codec);
            send_group(&mut decoder, id, clip, at, 1000);
            decoder.send(CLOSE, id, 0, 0, &[]);
            for _ in SHOWN {
                assert!(decoder.frames(id).iter().all(|f| f.0 >= 1000));
            }
            assert!(decoder.frames(id).is_empty());
            play_one(&mut decoder, other);
        }
        // The next owner's OPEN ends the session of one that went away.
        send_group(&mut decoder, other, clip, at, 1000);
        decoder.send(OPEN, DISPLAY_ORDER | RESET, 7, *codec, &[]);
        for _ in SHOWN {
            decoder.frames(other);
        }
        let h = decoder.reply();
        assert_eq!((h[1], h[4], h[8]), (0x81, 7, DISPLAY_ORDER | RESET));
        play_one(&mut decoder, h[2]);
        // The connection ends, and the same process connects again.
        for _ in 0..5 {
            let id = decoder.open(*codec);
            send_group(&mut decoder, id, clip, at, 1000);
            decoder.1.shutdown(std::net::Shutdown::Both).unwrap();
            decoder.1 = listener.accept().expect("it connects again");
            assert!(decoder.0.try_wait().unwrap().is_none());
            let fresh = decoder.open(*codec);
            play_one(&mut decoder, fresh);
        }
    }
}

/// One DECODE's or DRAIN's answer: ERR.extra (0 for DONE) and the frames before it.
fn answer(decoder: &mut Decoder, id: u32) -> (u32, Vec<Picture>) {
    let mut out = vec![];
    loop {
        let h = decoder.reply();
        assert_eq!(h[2], id);
        if h[1] != 0x82 {
            assert_eq!((h[1] == 0x84, h[3]), (h[8] != 0, 0), "{h:?}");
            return (h[8], out);
        }
        let mut nv12 = vec![0; h[3] as usize];
        decoder.1.read_exact(&mut nv12).unwrap();
        out.push((i64::from(h[4]) | (i64::from(h[5]) << 32), h[6], h[7], nv12));
    }
}

/// The clip's second access unit with everything behind the slice's NAL header overwritten.
fn corrupt(clip: &[u8], at: &[usize; 6], codec: u32) -> Vec<u8> {
    let mut unit = clip[at[1]..at[2]].to_vec();
    let start = unit.windows(3).rposition(|w| w == [0, 0, 1]).unwrap() + 3;
    unit[start + codec as usize..].fill(0xff);
    unit
}

#[test]
fn a_corrupt_unit_fails_neither_the_idr_after_it_nor_a_drain() {
    for (codec, clip, at) in &CLIPS {
        let bad = corrupt(clip, at, *codec);
        let idr = &clip[..at[1]];
        let mut synchronous = Decoder::with_mode(&format!("bad-sync-{codec}"), true);
        let id = synchronous.open(*codec);
        synchronous.send(DECODE, id, 0, 1, idr);
        let (end, good) = answer(&mut synchronous, id);
        assert_eq!((end, good.len()), (0, 1));
        synchronous.send(DECODE, id, 1, 1, &bad);
        assert_eq!(answer(&mut synchronous, id), (3, vec![]), "codec {codec}: VideoToolbox refuses the unit");

        let mut decoder = Decoder::with_mode(&format!("bad-{codec}"), false);
        let id = decoder.open(*codec);
        for round in 0..20 {
            let what = format!("codec {codec}, round {round}");
            // All of it is there before the first answer is read.
            decoder.send(DECODE, id, 0, 1, idr);
            decoder.send(DECODE, id, 1, 1, &bad);
            decoder.send(DECODE, id, 10, 1, idr);
            decoder.send(DRAIN, id, 0, 0, &[]);
            decoder.send(DECODE, id, 20, 1, idr);
            decoder.send(DECODE, id, 21, 1, &bad);
            decoder.send(DRAIN, id, 0, 0, &[]);
            let answers: Vec<_> = (0..7).map(|_| answer(&mut decoder, id)).collect();
            for n in [0, 2, 3, 4, 6] {
                assert_eq!(answers[n].0, 0, "{what}: answer {n} is a DONE");
            }
            // The unit's own answer says it only if VideoToolbox was that fast.
            assert!([1, 5].iter().all(|n| matches!(answers[*n].0, 0 | 3)), "{what}");
            let frames: Vec<_> = answers.into_iter().flat_map(|a| a.1).collect();
            assert_eq!(frames.iter().map(|f| f.0).collect::<Vec<_>>(), [0, 10, 20], "{what}");
            assert!(frames.iter().all(|f| f.3 == good[0].3), "{what}: other pixels");
        }
        assert!(decoder.command(id, CLOSE).is_empty());
        assert!(decoder.log().contains(", asynchronous)"));
    }
}

#[test]
fn frames_with_the_same_time_keep_their_order_in_asynchronous_decode() {
    for (codec, clip, at) in &CLIPS {
        let play = |synchronous: bool| {
            let mut decoder = Decoder::with_mode(&format!("same-{codec}-{synchronous}"), synchronous);
            let id = decoder.open(*codec);
            let mut out = vec![];
            for times in [[0, 2, 1, 0, 1], [0, 0, 0, 0, 0], [0, 1, 1, 1, 1]].repeat(8) {
                for (pair, pts) in at.windows(2).zip(times) {
                    decoder.send(DECODE, id, pts, 1, &clip[pair[0]..pair[1]]);
                }
                decoder.send(DRAIN, id, 0, 0, &[]);
                let group: Vec<_> = (0..6).flat_map(|_| decoder.pictures(id)).collect();
                assert_eq!(group.len(), 5);
                assert!(group.is_sorted_by_key(|p| p.0));
                out.extend(group);
            }
            out
        };
        assert!(play(false) == play(true), "codec {codec}");
    }
}
