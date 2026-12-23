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

const MAGIC: u32 = 0x43454456;
const OPEN: u32 = 1;
const DECODE: u32 = 2;
const FLUSH: u32 = 3;
const CLOSE: u32 = 4;
const DRAIN: u32 = 5;
const DISPLAY_ORDER: u32 = 1;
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

/// The decoder itself between a guest that has sent everything at once, a VideoToolbox that ends
/// the units as it is told, and a pvg-host that takes surfaces or does not. One thread, so every run
/// is the same. A picture's width is the number of its unit.
const HARNESS: &str = r#"
#import <CoreMedia/CoreMedia.h>
#import <VideoToolbox/VideoToolbox.h>
#include <mach/mach.h>
#include <servers/bootstrap.h>
#include "vdec_mach_proto.h"

static OSStatus fake_create(CFAllocatorRef, CMVideoFormatDescriptionRef, CFDictionaryRef, CFDictionaryRef,
			    const VTDecompressionOutputCallbackRecord *, VTDecompressionSessionRef *);
static OSStatus fake_decode(VTDecompressionSessionRef, CMSampleBufferRef, VTDecodeFrameFlags, void *,
			    VTDecodeInfoFlags *);
static OSStatus fake_wait(VTDecompressionSessionRef);
static kern_return_t fake_look_up(mach_port_t, const char *, mach_port_t *);
static mach_msg_return_t fake_msg(mach_msg_header_t *, mach_msg_option_t, mach_msg_size_t, mach_msg_size_t,
				  mach_port_name_t, mach_msg_timeout_t, mach_port_name_t);
#define VTDecompressionSessionCreate fake_create
#define VTDecompressionSessionDecodeFrame fake_decode
#define VTDecompressionSessionWaitForAsynchronousFrames fake_wait
#define bootstrap_look_up fake_look_up
#define mach_msg fake_msg
#define main guesthouse_vdec_main
#include "guesthouse_vdec.m"
#undef main
#undef VTDecompressionSessionCreate

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "%s: line %d: %s\n", g_name, __LINE__, #x); exit(1); } } while (0)
static const char *g_name;

/* VideoToolbox: four units go in, then all four end, the last one first and the first one last. */
enum how { FINE, BAD, REFUSED, DROPPED, LOST };
struct unit { void *ref; CMTime pts; int n; };
static VTDecompressionOutputCallbackRecord g_cb;
static struct unit g_inside[MAX_ASYNC_INFLIGHT];
static int g_ninside, g_taken;
static enum how g_how[128];
static int64_t g_pts[128];

static void end_unit(struct unit u) {
	CVPixelBufferRef pb = NULL;
	if (g_how[u.n] == LOST) return;
	if (g_how[u.n] == FINE) {
		NSDictionary *attrs = @{ (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey : @{} };
		CHECK(CVPixelBufferCreate(NULL, 64 + 2 * (size_t)u.n, 64, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
					  (__bridge CFDictionaryRef)attrs, &pb) == kCVReturnSuccess);
	}
	g_cb.decompressionOutputCallback(g_cb.decompressionOutputRefCon, u.ref, pb ? noErr : kVTVideoDecoderBadDataErr,
					 kVTDecodeInfo_Asynchronous, pb, u.pts, kCMTimeInvalid);
	CVPixelBufferRelease(pb);
}

static OSStatus fake_create(CFAllocatorRef a, CMVideoFormatDescriptionRef f, CFDictionaryRef spec, CFDictionaryRef attrs,
			    const VTDecompressionOutputCallbackRecord *cb, VTDecompressionSessionRef *out) {
	g_cb = *cb;
	return VTDecompressionSessionCreate(a, f, spec, attrs, cb, out);
}

static OSStatus fake_decode(VTDecompressionSessionRef dec, CMSampleBufferRef sb, VTDecodeFrameFlags flags, void *ref,
			    VTDecodeInfoFlags *info) {
	(void)dec;
	const int n = g_taken++;
	CHECK(n < 128 && flags == kVTDecodeFrame_EnableAsynchronousDecompression);
	const CMTime pts = CMSampleBufferGetPresentationTimeStamp(sb);
	g_pts[n] = pts.value;
	if (g_how[n] == REFUSED) return kVTVideoDecoderBadDataErr;
	if (g_how[n] == DROPPED) {
		*info = kVTDecodeInfo_FrameDropped;
		return noErr;
	}
	*info = kVTDecodeInfo_Asynchronous;
	CHECK(g_ninside < MAX_ASYNC_INFLIGHT);
	g_inside[g_ninside++] = (struct unit){ ref, pts, n };
	if (g_ninside == 4) {
		g_ninside = 0;
		const int order[4] = { 3, 1, 2, 0 };
		for (int i = 0; i < 4; i++) end_unit(g_inside[order[i]]);
	}
	return noErr;
}

static OSStatus fake_wait(VTDecompressionSessionRef dec) {
	(void)dec;
	while (g_ninside > 0) end_unit(g_inside[--g_ninside]);
	return noErr;
}

/* pvg-host: its table is full until the first surface is given back, if g_full says so. */
static bool g_full;
static uint32_t g_handles;

static kern_return_t fake_look_up(mach_port_t bp, const char *name, mach_port_t *port) {
	(void)bp;
	(void)name;
	return mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, port);
}

static mach_msg_return_t fake_msg(mach_msg_header_t *h, mach_msg_option_t option, mach_msg_size_t out, mach_msg_size_t in,
				  mach_port_name_t reply, mach_msg_timeout_t ms, mach_port_name_t notify) {
	(void)option; (void)out; (void)in; (void)reply; (void)ms; (void)notify;
	const mach_msg_id_t id = h->msgh_id;
	if (id == VDEC_MACH_MSG_IMPORT)
		mach_port_deallocate(mach_task_self(), ((vdec_mach_import_msg *)h)->surface.name);
	if (id == VDEC_MACH_MSG_RELEASE) g_full = false;
	h->msgh_id = id | 0x8000;
	if (id == VDEC_MACH_MSG_HELLO) {
		h->msgh_size = sizeof(vdec_mach_hello_ack_msg);
		((vdec_mach_hello_ack_msg *)h)->status = VDEC_MACH_STATUS_OK;
	} else if (id == VDEC_MACH_MSG_IMPORT) {
		vdec_mach_import_ack_msg *ack = (vdec_mach_import_ack_msg *)h;
		memset(&ack->version, 0, sizeof(*ack) - sizeof(*h));
		h->msgh_size = sizeof(*ack);
		ack->status = g_full ? VDEC_MACH_STATUS_FULL : VDEC_MACH_STATUS_OK;
		ack->surface_handle = g_full ? 0 : VDEC_MACH_SURFACE_OWN | ++g_handles;
	}
	return MACH_MSG_SUCCESS;
}

/* The guest. */
static uint8_t g_clip[227];
static int g_guest, g_host;
struct answer { uint32_t err; int first, frames; };
static struct answer g_answer[128];
static int g_nanswer, g_nframe;
static struct { int64_t pts; int n; } g_frame[128];

static void start(const char *name) {
	g_name = name;
	int fd[2], size = 1 << 20;
	CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fd) == 0);
	for (int i = 0; i < 2; i++) {
		CHECK(setsockopt(fd[i], SOL_SOCKET, SO_SNDBUF, &size, sizeof(size)) == 0);
		CHECK(setsockopt(fd[i], SOL_SOCKET, SO_RCVBUF, &size, sizeof(size)) == 0);
	}
	g_guest = fd[0];
	g_host = fd[1];
	memset(g_how, 0, sizeof(g_how));
	g_ninside = g_taken = g_nanswer = g_nframe = 0;
	const struct vdec_msg_hdr open = { .magic = VDEC_MAGIC, .cmd = VDEC_CMD_OPEN, .extra = VDEC_CODEC_H264,
					   .session_id = VDEC_OPEN_DISPLAY_ORDER | VDEC_OPEN_IOSURFACE };
	CHECK(write(g_guest, &open, sizeof(open)) == sizeof(open));
}

static void ask(uint32_t cmd, int64_t pts, const uint8_t *unit, uint32_t len) {
	const struct vdec_msg_hdr h = { .magic = VDEC_MAGIC, .cmd = cmd, .session_id = 1, .payload_len = len,
					.pts_lo = (uint32_t)pts, .pts_hi = (uint32_t)((uint64_t)pts >> 32),
					.extra = cmd == VDEC_CMD_FREE_SURFACE };
	CHECK(write(g_guest, &h, sizeof(h)) == sizeof(h) && write(g_guest, unit, len) == (ssize_t)len);
}
static void idr(int64_t pts) { ask(VDEC_CMD_DECODE, pts, g_clip, 166); }
static void other(int64_t pts) { ask(VDEC_CMD_DECODE, pts, g_clip + 166, 61); }
static void just(uint32_t cmd) { ask(cmd, 0, g_clip, 0); }

static void run(int answers) {
	shutdown(g_guest, SHUT_WR);
	handle_client(g_host);
	close(g_host);
	struct vdec_msg_hdr h;
	CHECK(read(g_guest, &h, sizeof(h)) == sizeof(h) && h.cmd == VDEC_RSP_OK);
	CHECK(h.extra == (VDEC_FEAT_DISPLAY_ORDER | VDEC_FEAT_IOSURFACE));
	for (int first = 0; read(g_guest, &h, sizeof(h)) == sizeof(h);) {
		if (h.cmd == VDEC_RSP_SURFACE) {
			struct vdec_surface_meta meta;
			CHECK(read(g_guest, &meta, sizeof(meta)) == sizeof(meta));
			g_frame[g_nframe].pts = (int64_t)meta.pts;
			g_frame[g_nframe++].n = ((int)meta.width - 64) / 2;
			continue;
		}
		CHECK(h.cmd == VDEC_RSP_DONE || h.cmd == VDEC_RSP_ERR);
		g_answer[g_nanswer++] = (struct answer){ h.cmd == VDEC_RSP_ERR ? h.extra : 0, first, g_nframe - first };
		first = g_nframe;
	}
	close(g_guest);
	CHECK(g_nanswer == answers);
	CHECK(g_held_bytes == 0 && g_area == 0);
}

/* The frames that came, by the numbers of their units. */
static void came(const int *n, int count) {
	CHECK(g_nframe == count);
	for (int i = 0; i < count; i++) {
		if (g_frame[i].n != n[i]) fprintf(stderr, "frame %d is unit %d, not %d\n", i, g_frame[i].n, n[i]);
		CHECK(g_frame[i].n == n[i] && g_frame[i].pts == g_pts[n[i]]);
	}
}
#define CAME(...) came((const int[]){ __VA_ARGS__ }, sizeof((const int[]){ __VA_ARGS__ }) / sizeof(int))

static void units_that_end_out_of_order(void) {
	start("out of order");
	idr(0);
	other(4); other(2); other(1); other(3);
	just(VDEC_CMD_DRAIN);
	idr(10);
	other(12); other(12); other(12); other(12);
	just(VDEC_CMD_DRAIN);
	other(12); other(11); other(12); other(11);
	just(VDEC_CMD_FLUSH); /* nothing of the last four, but for what had left before */
	other(7); other(7); other(7); other(7);
	just(VDEC_CMD_DRAIN);
	run(22);
	for (int i = 0; i < g_nanswer; i++) CHECK(g_answer[i].err == 0);
	const int flushed = g_answer[15].first + g_answer[15].frames - g_answer[12].first;
	CHECK(g_answer[16].frames == 0 && flushed == g_nframe - 14);
	memmove(&g_frame[10], &g_frame[10 + flushed], sizeof(g_frame[0]) * 4);
	g_nframe -= flushed;
	CAME(0, 3, 2, 4, 1, 5, 6, 7, 8, 9, 14, 15, 16, 17);
}

static void units_without_a_picture(void) {
	start("without a picture");
	g_how[1] = BAD; g_how[3] = REFUSED; g_how[4] = DROPPED; g_how[6] = LOST; g_how[8] = BAD;
	idr(0);
	for (int i = 1; i <= 7; i++) other(i);
	just(VDEC_CMD_DRAIN);
	other(8);  /* bad, and nobody knows before unit 11 went in */
	idr(9);
	other(10);
	other(11);
	just(VDEC_CMD_DRAIN);
	run(14);
	CAME(0, 2, 5, 7, 9, 10, 11);
	/* Units 3 and 4 say it themselves, unit 1 is known with unit 6, and unit 6 is forgotten by the
	 * DRAIN, unit 8 by the IDR behind it. */
	for (int i = 0; i < g_nanswer; i++) CHECK(g_answer[i].err == (i == 3 || i == 4 || i == 6 ? 3u : 0u));
}

static void a_host_without_room(void) {
	/* The bad unit ends in the same DECODE that first has more frames than it may keep. */
	enum { UNITS = 40, WRONG = 14, FIRST = 16 };
	start("no room");
	g_full = true;
	g_how[WRONG] = BAD;
	idr(0);
	for (int i = 1; i < UNITS; i++) other(i);
	just(VDEC_CMD_FREE_SURFACE);
	other(100);
	just(VDEC_CMD_DRAIN);
	run(UNITS + 3);
	/* No frame, no word of the bad unit, and in the end no unit is taken any more. */
	const int taken = g_taken - 1;
	CHECK(g_pts[taken] == 100 && taken == MAX_ASYNC_PICTURES + 1);
	for (int i = 0; i < taken; i++) CHECK(g_pts[i] == i);
	for (int i = 0; i < UNITS; i++) {
		CHECK(g_answer[i].frames == 0 && (g_answer[i].err == 0 || g_answer[i].err == VDEC_ERR_BACKPRESSURE));
		CHECK((i < taken && i != FIRST) || g_answer[i].err == VDEC_ERR_BACKPRESSURE);
	}
	/* There is room: every picture there was, the bad unit's error, then nothing is left of either. */
	CHECK(g_answer[UNITS].err == 0 && g_answer[UNITS + 1].err == 3 && g_answer[UNITS + 2].err == 0);
	CHECK(g_nframe == taken);
	for (int i = 0; i < g_nframe; i++) CHECK(g_frame[i].n == (i < WRONG ? i : i + 1));
}

#ifdef VDEC_TIMING
static void more_units_than_timing_slots(void) {
	g_name = "timing";
	struct vdec_session *s = calloc(1, sizeof(*s));
	s->timing = calloc(VDEC_TIMING_MAX, sizeof(*s->timing));
	struct vdec_timing *last = &s->timing[VDEC_TIMING_MAX - 1];
	s->display_order = true;
	s->ntiming = VDEC_TIMING_MAX;
	last->written = 7;
	timing_written(s);
	CHECK(last->written == 7);
	for (int async = 0; async < 2; async++) {
		s->async_mode = async;
		last->written = 9; /* as frame_emit_iosurface() leaves it */
		timing_move(s, VDEC_TIMING_MAX, 7);
		CHECK(last->written == 7);
	}
	timing_move(s, 5, 7);
	CHECK(last->written == 7 && s->timing[5].written > 7);
	s->ntiming--;
	timing_written(s);
	CHECK(s->timing[VDEC_TIMING_MAX - 2].written > 7 && last->written == 7);
	free(s->timing);
	free(s);
}
#endif

int main(int argc, char **argv) {
	g_name = "clip";
	FILE *f = argc == 2 ? fopen(argv[1], "rb") : NULL;
	CHECK(f && fread(g_clip, 1, sizeof(g_clip), f) == sizeof(g_clip));
	fclose(f);
	g_vdec_service = "none";
	units_that_end_out_of_order();
	units_without_a_picture();
	a_host_without_room();
#ifdef VDEC_TIMING
	more_units_than_timing_slots();
#endif
	return 0;
}
"#;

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
