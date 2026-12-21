// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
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

impl Decoder {
    fn start(name: &str) -> Self {
        Self::with_stderr(name, Stdio::inherit())
    }

    fn with_stderr(name: &str, stderr: Stdio) -> Self {
        let path = std::env::temp_dir().join(format!("vdec-{name}-{}.sock", std::process::id()));
        let listener = UnixListener::bind(&path).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_guesthouse-vdec"))
            .arg("--socket")
            .arg(&path)
            .stderr(stderr)
            .spawn()
            .unwrap();
        let mut poll = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: listener owns the descriptor for the whole call.
        let ready = unsafe { libc::poll(&raw mut poll, 1, 5000) };
        std::fs::remove_file(path).unwrap();
        if ready != 1 {
            let _ = child.kill();
            let _ = child.wait();
            panic!("decoder did not connect");
        }
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        Self(child, stream)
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

    fn frames(&mut self, session: u32) -> Vec<(i64, u32, u32)> {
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
            out.push((pts, h[6], h[7]));
        }
    }

    fn command(&mut self, session: u32, cmd: u32) -> Vec<(i64, u32, u32)> {
        self.send(cmd, session, 0, 0, &[]);
        self.frames(session)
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
    for (codec, clip) in [(1, full), (2, main10)] {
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
