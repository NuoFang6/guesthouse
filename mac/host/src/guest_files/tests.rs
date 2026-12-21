// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! Unit tests for drag-and-drop guest file transfers across legacy RPC, base64 streaming,
//! binary framing, and Kosm-Bus BAR 4 shared-memory ring transports.

use super::shm::{
    DROP_CHANNEL_WAKE_BYTE, DROP_RX_DATA_MASK, DROP_RX_DATA_OFFSET, DROP_RX_DATA_SIZE, DROP_RX_HDR_OFFSET,
    KOSM_STREAM_SHM_SIZE, c_path,
};
use super::*;
use crate::input_ring::{KOSM_BUS_RING_MAGIC, KOSM_BUS_RING_VERSION, KOSM_IRQ_ARMED, KosmRingHdr};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::symlink;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::fence;
use std::thread;

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scratch() -> Scratch {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gh-gfiles-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Scratch(dir)
}

fn decode_base64(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => 0,
    };
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    for chunk in bytes.as_chunks::<4>().0 {
        let triple = ((val(chunk[0]) as u32) << 18)
            | ((val(chunk[1]) as u32) << 12)
            | ((val(chunk[2]) as u32) << 6)
            | (val(chunk[3]) as u32);
        out.push((triple >> 16) as u8);
        if chunk[2] != b'=' {
            out.push((triple >> 8) as u8);
        }
        if chunk[3] != b'=' {
            out.push(triple as u8);
        }
    }
    out
}

#[test]
fn disabled_desktop_drop_never_opens_the_source_or_agent() {
    let path = Path::new("absent");
    assert_eq!(send_files_while(path, &[path.into()], || false).unwrap_err(), "File transfer cancelled");
}

#[test]
fn filename_validation_and_base64_round_trip() {
    assert_eq!(safe_guest_filename("notes.txt").unwrap(), "notes.txt");
    assert!(safe_guest_filename("").is_err());
    assert!(safe_guest_filename("..").is_err());
    assert!(safe_guest_filename("bad:name.txt").is_err());
    assert!(safe_guest_filename("trailing.").is_err());
    let sample = b"Hello Guesthouse guest transfer!";
    assert_eq!(decode_base64(&encode_base64(sample)), sample);
}

#[test]
fn sends_multi_chunk_files_and_dedups_folder_collisions_without_following_symlinks() {
    let dir = scratch();
    let sock = dir.0.join("agent.sock");
    let a_dir = dir.0.join("a");
    let b_dir = dir.0.join("b");
    fs::create_dir_all(&a_dir).unwrap();
    fs::create_dir_all(&b_dir).unwrap();
    let payload = vec![b'X'; CHUNK_RAW_BYTES + 513];
    fs::write(a_dir.join("note.txt"), &payload).unwrap();
    fs::write(b_dir.join("note.txt"), b"second copy").unwrap();

    let sym = dir.0.join("link.txt");
    symlink(a_dir.join("note.txt"), &sym).unwrap();
    assert!(send_files(&sock, &[sym]).unwrap_err().contains("Symlinks"));

    let listener = UnixListener::bind(&sock).unwrap();
    let received = thread::spawn(move || {
        let mut active: HashMap<String, (String, Vec<u8>)> = HashMap::new();
        let mut finished: Vec<(String, Vec<u8>)> = Vec::new();
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            let mut reader = BufReader::new(stream);
            reader.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            match req["op"].as_str().unwrap() {
                "hello" => {
                    writeln!(reader.get_mut(), r#"{{"ok":true,"guest":"linux","version":2}}"#).unwrap();
                    // Let the host set its read timeout and take the reply before we close.
                    assert!(reader.fill_buf().unwrap().is_empty());
                    continue;
                }
                "drop_begin" => {
                    assert!(req.get("bytes").is_none());
                    active.insert(
                        req["id"].as_str().unwrap().to_owned(),
                        (req["name"].as_str().unwrap().to_owned(), Vec::new()),
                    );
                }
                "drop_chunk" => {
                    let data = decode_base64(req["data"].as_str().unwrap());
                    assert!(data.len() <= CHUNK_RAW_BYTES);
                    active.get_mut(req["id"].as_str().unwrap()).unwrap().1.extend(data);
                }
                "drop_end" => {
                    assert!(req.get("sha256").is_none());
                    let done = active.remove(req["id"].as_str().unwrap()).unwrap();
                    finished.push(done);
                }
                op => panic!("unexpected operation: {op}"),
            }
            writeln!(reader.get_mut(), r#"{{"ok":true}}"#).unwrap();
            assert!(reader.fill_buf().unwrap().is_empty());
            if finished.len() == 2 {
                break;
            }
        }
        finished
    });

    let report = send_files(&sock, &[a_dir, b_dir]).unwrap();
    assert_eq!(report.sent, vec!["note.txt", "note (2).txt"]);
    assert_eq!(report.bytes as usize, payload.len() + b"second copy".len());
    let done = received.join().unwrap();
    assert_eq!(done[0].0, "note.txt");
    assert_eq!(done[0].1, payload);
    assert_eq!(done[1].0, "note (2).txt");
    assert_eq!(done[1].1, b"second copy");
}

#[test]
fn streams_all_files_on_the_hello_connection_with_sizes_and_checksums() {
    let dir = scratch();
    let sock = dir.0.join("agent.sock");
    let paths = [dir.0.join("data.bin"), dir.0.join("empty")];
    let data: Vec<u8> = (0..STREAM_CHUNK_BYTES * 2 + 17).map(|i| (i % 251) as u8).collect();
    fs::write(&paths[0], &data).unwrap();
    fs::write(&paths[1], []).unwrap();
    let expected = [data, Vec::new()];
    let bytes = expected[0].len();
    let listener = UnixListener::bind(&sock).unwrap();
    let helper = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let (req, stream) = receive(&mut reader);
        assert_eq!(req, json!({"op":"hello"}));
        writeln!(stream, r#"{{"ok":true,"guest":"linux","version":4,"drop_stream":1}}"#).unwrap();
        let digests = [
            "8141bc5d3c59f47710c85160191cd4ed4a158eb8e4dba755babddfe19e58bd28",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ];
        for ((file, name), digest) in expected.iter().zip(["data (2).bin", "empty"]).zip(digests) {
            let (req, stream) = receive(&mut reader);
            assert_eq!(req["op"], "drop_begin");
            assert_eq!(req["bytes"], file.len());
            let id = req["id"].clone();
            writeln!(stream, r#"{{"ok":true}}"#).unwrap();
            for chunk in file.chunks(STREAM_CHUNK_BYTES) {
                let (req, stream) = receive(&mut reader);
                assert_eq!(req["op"], "drop_chunk");
                assert_eq!(req["id"], id);
                assert_eq!(decode_base64(req["data"].as_str().unwrap()), chunk);
                writeln!(stream, r#"{{"ok":true}}"#).unwrap();
            }
            let (req, stream) = receive(&mut reader);
            assert_eq!(req["op"], "drop_end");
            assert_eq!(req["id"], id);
            assert_eq!(req["sha256"], digest);
            writeln!(stream, "{}", json!({"ok":true,"name":name})).unwrap();
        }
        // Keep the shared port open until the host has taken the last reply.
        assert!(reader.fill_buf().unwrap().is_empty());
    });
    let report = send_files(&sock, &paths).unwrap();
    assert_eq!(report.sent, ["data (2).bin", "empty"]);
    assert_eq!(report.bytes, bytes as u64);
    helper.join().unwrap();
}

fn receive(stream: &mut BufReader<UnixStream>) -> (Value, &mut UnixStream) {
    let mut line = String::new();
    stream.read_line(&mut line).unwrap();
    (serde_json::from_str(&line).unwrap(), stream.get_mut())
}

#[test]
fn mid_file_disconnect_reports_failure() {
    let dir = scratch();
    let sock = dir.0.join("agent.sock");
    let path = dir.0.join("data");
    fs::write(&path, vec![1; STREAM_CHUNK_BYTES + 1]).unwrap();
    let listener = UnixListener::bind(&sock).unwrap();
    let helper = thread::spawn(move || {
        let mut reader = BufReader::new(listener.accept().unwrap().0);
        let (_, stream) = receive(&mut reader);
        writeln!(stream, r#"{{"ok":true,"drop_stream":1}}"#).unwrap();
        let (begin, stream) = receive(&mut reader);
        assert_eq!(begin["bytes"], STREAM_CHUNK_BYTES + 1);
        writeln!(stream, r#"{{"ok":true}}"#).unwrap();
        let (chunk, _) = receive(&mut reader);
        assert_eq!(chunk["op"], "drop_chunk");
        // Lose the guest after the first chunk, before the file can be committed.
    });
    assert!(send_files(&sock, &[path]).is_err());
    helper.join().unwrap();
}

#[test]
fn streams_binary_chunks_without_base64_when_drop_bin_advertised() {
    let dir = scratch();
    let sock = dir.0.join("agent.sock");
    let paths = [dir.0.join("bin.dat"), dir.0.join("empty")];
    let data: Vec<u8> = (0..BIN_CHUNK_BYTES * 2 + 137).map(|i| (i % 251) as u8).collect();
    fs::write(&paths[0], &data).unwrap();
    fs::write(&paths[1], []).unwrap();
    let expected = [data.clone(), Vec::new()];
    let expected_sha: [String; 2] = [
        Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect(),
        Sha256::digest([]).iter().map(|b| format!("{b:02x}")).collect(),
    ];

    let listener = UnixListener::bind(&sock).unwrap();
    let helper = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let (req, stream) = receive(&mut reader);
        assert_eq!(req, json!({"op":"hello"}));
        writeln!(stream, r#"{{"ok":true,"guest":"linux","version":5,"drop_stream":1,"drop_bin":1}}"#)
            .unwrap();
        for ((file, name), digest) in expected.iter().zip(["bin (2).dat", "empty"]).zip(expected_sha) {
            let (req, stream) = receive(&mut reader);
            assert_eq!(req["op"], "drop_begin");
            assert_eq!(req["drop_bin"], 1);
            assert_eq!(req["bytes"], file.len());
            let id = req["id"].clone();
            writeln!(stream, r#"{{"ok":true}}"#).unwrap();

            let mut got = Vec::new();
            loop {
                let mut hdr = [0u8; 4];
                reader.read_exact(&mut hdr).unwrap();
                let clen = u32::from_le_bytes(hdr) as usize;
                if clen == 0 {
                    break;
                }
                assert!(clen <= BIN_CHUNK_BYTES);
                let mut chunk = vec![0u8; clen];
                reader.read_exact(&mut chunk).unwrap();
                got.extend_from_slice(&chunk);
            }
            assert_eq!(&got, file);

            let (req, stream) = receive(&mut reader);
            assert_eq!(req["op"], "drop_end");
            assert_eq!(req["id"], id);
            assert_eq!(req["sha256"], digest);
            writeln!(stream, "{}", json!({"ok":true,"name":name})).unwrap();
        }
        assert!(reader.fill_buf().unwrap().is_empty());
    });

    let report = send_files(&sock, &paths).unwrap();
    assert_eq!(report.sent, ["bin (2).dat", "empty"]);
    assert_eq!(report.bytes, data.len() as u64);
    helper.join().unwrap();
}

#[test]
fn binary_drop_sends_zero_sentinel_when_cancelled_mid_file() {
    let dir = scratch();
    let sock = dir.0.join("agent.sock");
    let path = dir.0.join("big.bin");
    fs::write(&path, vec![0x5a; BIN_CHUNK_BYTES * 2 + 19]).unwrap();
    let listener = UnixListener::bind(&sock).unwrap();
    let helper = thread::spawn(move || {
        let mut reader = BufReader::new(listener.accept().unwrap().0);
        let (_, stream) = receive(&mut reader);
        writeln!(stream, r#"{{"ok":true,"drop_stream":1,"drop_bin":1}}"#).unwrap();
        let (begin, stream) = receive(&mut reader);
        assert_eq!(begin["drop_bin"], 1);
        writeln!(stream, r#"{{"ok":true}}"#).unwrap();
        let mut hdr = [0u8; 4];
        reader.read_exact(&mut hdr).unwrap();
        let first = u32::from_le_bytes(hdr) as usize;
        assert_eq!(first, BIN_CHUNK_BYTES);
        let mut discard = vec![0u8; first];
        reader.read_exact(&mut discard).unwrap();
        reader.read_exact(&mut hdr).unwrap();
        assert_eq!(u32::from_le_bytes(hdr), 0, "cancellation must emit 0-length terminator");
    });
    let calls = AtomicU64::new(0);
    let err = send_files_while(&sock, &[path], || calls.fetch_add(1, Ordering::Relaxed) < 3).unwrap_err();
    assert_eq!(err, "File transfer cancelled");
    helper.join().unwrap();
}

#[test]
fn streams_files_over_kosm_bus_shm_with_wrap_around_and_backpressure() {
    let dir = scratch();
    let sock = dir.0.join("agent.sock");
    let shm_path = dir.0.join(KOSM_STREAM_SHM_FILE);
    let wake_path = dir.0.join(KOSM_STREAM_WAKE_FILE);
    let space_path = dir.0.join(KOSM_DROP_SPACE_WAKE_FILE);

    // Create 12 MiB kosm-stream.shm and initialize Ch 2 RX ring header at +0x35_4000.
    let shm_file =
        fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&shm_path).unwrap();
    shm_file.set_len(KOSM_STREAM_SHM_SIZE as u64).unwrap();
    let mapped = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            KOSM_STREAM_SHM_SIZE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            shm_file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(mapped, libc::MAP_FAILED);
    let base_addr = mapped as usize;
    let hdr = unsafe { &*((base_addr + DROP_RX_HDR_OFFSET) as *const KosmRingHdr) };
    hdr.version.store(KOSM_BUS_RING_VERSION, Ordering::Relaxed);
    hdr.service_id.store(4, Ordering::Relaxed);
    hdr.data_offset.store((DROP_RX_DATA_OFFSET - DROP_RX_HDR_OFFSET) as u32, Ordering::Relaxed);
    hdr.data_size.store(DROP_RX_DATA_SIZE as u32, Ordering::Relaxed);
    hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Relaxed);
    hdr.magic.store(KOSM_BUS_RING_MAGIC, Ordering::Release);

    // Create wake FIFOs (open O_RDWR so neither end blocks on open).
    let c_wake = c_path(&wake_path).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_wake.as_ptr(), 0o600) }, 0);
    let raw_wake = unsafe { libc::open(c_wake.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    assert!(raw_wake >= 0);
    let wake_rx = unsafe { OwnedFd::from_raw_fd(raw_wake) };

    let c_space = c_path(&space_path).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c_space.as_ptr(), 0o600) }, 0);
    let raw_space =
        unsafe { libc::open(c_space.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    assert!(raw_space >= 0);
    let space_tx = unsafe { OwnedFd::from_raw_fd(raw_space) };

    // 5.2 MiB file (> 4 MiB ring -> exercises wrap-around + full-ring backpressure) + 0-byte file.
    let big_len = DROP_RX_DATA_SIZE + 1_234_567;
    let big_data: Vec<u8> = (0..big_len).map(|i| ((i.wrapping_mul(31) ^ (i >> 8)) & 0xff) as u8).collect();
    let big_sha: String = Sha256::digest(&big_data).iter().map(|b| format!("{b:02x}")).collect();
    let empty_sha: String = Sha256::digest([]).iter().map(|b| format!("{b:02x}")).collect();
    let paths = [dir.0.join("big.bin"), dir.0.join("empty.bin")];
    fs::write(&paths[0], &big_data).unwrap();
    fs::write(&paths[1], []).unwrap();

    let expected_big = big_data.clone();
    let listener = UnixListener::bind(&sock).unwrap();
    let helper = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream);
        let (req, stream) = receive(&mut reader);
        assert_eq!(req, json!({"op":"hello"}));
        writeln!(
            stream,
            r#"{{"ok":true,"guest":"linux","version":6,"drop_stream":1,"drop_bin":1,"drop_shm":1}}"#
        )
        .unwrap();

        let hdr = unsafe { &*((base_addr + DROP_RX_HDR_OFFSET) as *const KosmRingHdr) };
        let ring_data = (base_addr + DROP_RX_DATA_OFFSET) as *const u8;
        let mut saw_ch2_wake = false;

        for (expected, name, digest) in [
            (expected_big.as_slice(), "big.bin", big_sha.as_str()),
            (&[][..], "empty.bin", empty_sha.as_str()),
        ] {
            let (req, stream) = receive(&mut reader);
            assert_eq!(req["op"], "drop_begin");
            assert_eq!(req["drop_shm"], 1);
            assert_eq!(req["bytes"], expected.len());
            let id = req["id"].clone();
            writeln!(stream, r#"{{"ok":true,"ready":true}}"#).unwrap();

            let mut got = Vec::with_capacity(expected.len());
            while got.len() < expected.len() {
                let mut pfd = libc::pollfd { fd: wake_rx.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let head = hdr.head.load(Ordering::Acquire);
                let tail = hdr.tail.load(Ordering::Relaxed);
                if head == tail {
                    hdr.irq_state.store(KOSM_IRQ_ARMED, Ordering::Release);
                    fence(Ordering::SeqCst);
                    if hdr.head.load(Ordering::Acquire) == tail {
                        unsafe { libc::poll(&mut pfd, 1, 50) };
                    }
                }
                let mut wb = [0u8; 32];
                loop {
                    let n = unsafe { libc::read(wake_rx.as_raw_fd(), wb.as_mut_ptr().cast(), wb.len()) };
                    if n > 0 {
                        for &b in &wb[..n as usize] {
                            assert_eq!(b, DROP_CHANNEL_WAKE_BYTE);
                            saw_ch2_wake = true;
                        }
                    } else {
                        break;
                    }
                }
                let head = hdr.head.load(Ordering::Acquire);
                let tail = hdr.tail.load(Ordering::Relaxed);
                let avail = head.wrapping_sub(tail) as usize;
                if avail > 0 {
                    let take = avail.min(expected.len() - got.len());
                    let pos = (tail as usize) & DROP_RX_DATA_MASK;
                    let first = take.min(DROP_RX_DATA_SIZE - pos);
                    let start = got.len();
                    got.resize(start + take, 0);
                    unsafe {
                        std::ptr::copy_nonoverlapping(ring_data.add(pos), got.as_mut_ptr().add(start), first);
                        if take > first {
                            std::ptr::copy_nonoverlapping(
                                ring_data,
                                got.as_mut_ptr().add(start + first),
                                take - first,
                            );
                        }
                    }
                    hdr.tail.store(tail.wrapping_add(take as u64), Ordering::Release);
                    fence(Ordering::SeqCst);
                    if hdr.prod_sleeping.load(Ordering::Acquire) != 0 {
                        let one = 1u8;
                        unsafe {
                            libc::write(space_tx.as_raw_fd(), (&one as *const u8).cast(), 1);
                        }
                    }
                }
            }
            assert_eq!(got.len(), expected.len());
            assert_eq!(got, expected);

            let (req, stream) = receive(&mut reader);
            assert_eq!(req["op"], "drop_end");
            assert_eq!(req["id"], id);
            assert_eq!(req["sha256"], digest);
            writeln!(stream, "{}", json!({"ok":true,"name":name})).unwrap();
        }
        assert!(saw_ch2_wake, "must receive channel-2 wake byte on kosm-stream.wake");
        assert!(reader.fill_buf().unwrap().is_empty());
    });

    let report = send_files(&sock, &paths).unwrap();
    assert_eq!(report.sent, ["big.bin", "empty.bin"]);
    assert_eq!(report.bytes, big_len as u64);
    helper.join().unwrap();
    unsafe { libc::munmap(mapped, KOSM_STREAM_SHM_SIZE) };
}

#[test]
fn falls_back_to_drop_bin_when_kosm_stream_shm_is_absent() {
    let dir = scratch();
    let sock = dir.0.join("agent.sock");
    let path = dir.0.join("fallback.bin");
    let payload = b"fallback over unix socket binary framing";
    let digest: String = Sha256::digest(payload).iter().map(|b| format!("{b:02x}")).collect();
    fs::write(&path, payload).unwrap();

    let listener = UnixListener::bind(&sock).unwrap();
    let helper = thread::spawn(move || {
        let mut reader = BufReader::new(listener.accept().unwrap().0);
        let (_, stream) = receive(&mut reader);
        writeln!(
            stream,
            r#"{{"ok":true,"guest":"linux","version":6,"drop_stream":1,"drop_bin":1,"drop_shm":1}}"#
        )
        .unwrap();
        let (begin, stream) = receive(&mut reader);
        assert_eq!(begin["op"], "drop_begin");
        assert_eq!(begin["drop_bin"], 1);
        assert!(begin.get("drop_shm").is_none());
        writeln!(stream, r#"{{"ok":true}}"#).unwrap();

        let mut hdr = [0u8; 4];
        reader.read_exact(&mut hdr).unwrap();
        let len = u32::from_le_bytes(hdr) as usize;
        let mut data = vec![0u8; len];
        reader.read_exact(&mut data).unwrap();
        assert_eq!(data, payload);
        reader.read_exact(&mut hdr).unwrap();
        assert_eq!(u32::from_le_bytes(hdr), 0);

        let (end, stream) = receive(&mut reader);
        assert_eq!(end["op"], "drop_end");
        assert_eq!(end["sha256"], digest);
        writeln!(stream, r#"{{"ok":true,"name":"fallback.bin"}}"#).unwrap();
        assert!(reader.fill_buf().unwrap().is_empty());
    });

    let report = send_files(&sock, &[path]).unwrap();
    assert_eq!(report.sent, ["fallback.bin"]);
    assert_eq!(report.bytes, payload.len() as u64);
    helper.join().unwrap();
}
