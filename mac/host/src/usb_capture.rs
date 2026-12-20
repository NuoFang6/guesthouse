// SPDX-License-Identifier: GPL-2.0-or-later
//! Hot-plug a viewer capture device and send media over its private Unix stream.
//! QMP is used only while plugging or unplugging, never for media buffers.

use crate::{control, into_c_string, machines_ffi::text, store};
use serde_json::json;
use std::ffi::c_char;
use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
struct Device {
    name: &'static str,
    model: &'static str,
    id: &'static str,
    channel: &'static str,
    lock_file: &'static str,
    write_timeout: Duration,
    native_socket: Option<&'static str>,
}

const MICROPHONE: Device = Device {
    name: "microphone",
    model: "guesthouse-usb-mic",
    id: "gh-viewer-mic",
    channel: "gh-viewer-mic-pcm",
    lock_file: "screen-mic.lock",
    write_timeout: Duration::from_millis(100),
    native_socket: Some("mic.sock"),
};
const CAMERA: Device = Device {
    name: "camera",
    model: "guesthouse-usb-camera",
    id: "gh-viewer-camera",
    channel: "gh-viewer-camera-yuy2",
    lock_file: "screen-camera.lock",
    write_timeout: Duration::from_millis(250),
    native_socket: None,
};
const CAMERA_FRAME_BYTES: usize = 640 * 480 * 2;

pub struct CaptureLink {
    stream: UnixStream,
    qmp: Option<PathBuf>,
    device: Device,
    // Released by the kernel on exit. Only its owner may replace stale QMP objects.
    _lock: File,
}

fn io(why: io::Error) -> String {
    why.to_string()
}

fn verify_peer_euid(fd: RawFd, expected_uid: libc::uid_t) -> Result<(), String> {
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `fd` is a connected AF_UNIX socket descriptor and `euid`/`egid` are writable.
    if unsafe { libc::getpeereid(fd, &mut euid, &mut egid) } != 0 {
        return Err(io(io::Error::last_os_error()));
    }
    if euid != expected_uid {
        return Err(format!(
            "Refusing to connect to capture socket owned by uid {euid} (expected {expected_uid})."
        ));
    }
    Ok(())
}

fn set_sock_nosigpipe(fd: RawFd) -> io::Result<()> {
    let one: libc::c_int = 1;
    // SAFETY: `fd` is a valid socket descriptor and `&one` points to a `c_int`.
    if unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            std::ptr::from_ref(&one).cast(),
            std::mem::size_of_val(&one) as libc::socklen_t,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn open_native_socket(sock_path: &Path, device: Device, lock: File) -> Result<CaptureLink, String> {
    let meta =
        std::fs::symlink_metadata(sock_path).map_err(|e| format!("Cannot reach the running machine: {e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("Refusing to follow symlink for {}.", sock_path.display()));
    }
    if !meta.file_type().is_socket() {
        return Err(format!("{} is not a Unix socket.", sock_path.display()));
    }
    // SAFETY: `geteuid` is always safe to call.
    let my_uid = unsafe { libc::geteuid() };
    if meta.uid() != my_uid {
        return Err(format!(
            "Refusing to connect to {} owned by uid {} (expected {my_uid}).",
            sock_path.display(),
            meta.uid()
        ));
    }
    let stream =
        UnixStream::connect(sock_path).map_err(|e| format!("Cannot reach the running machine: {e}"))?;
    verify_peer_euid(stream.as_raw_fd(), my_uid)?;
    set_sock_nosigpipe(stream.as_raw_fd()).map_err(io)?;
    stream.set_write_timeout(Some(device.write_timeout)).map_err(io)?;
    Ok(CaptureLink { stream, qmp: None, device, _lock: lock })
}

fn remove_objects(session: &mut control::Session, device: Device) -> io::Result<()> {
    let devices = session.call("qom-list", Some(json!({"path": "/machine/peripheral"})))?;
    if devices.as_array().is_some_and(|ds| ds.iter().any(|d| d["name"] == device.id)) {
        session.call("device_del", Some(json!({"id": device.id})))?;
    }
    let channels = session.call("query-chardev", None)?;
    if channels.as_array().is_some_and(|cs| cs.iter().any(|c| c["label"] == device.channel)) {
        // USB unplug may finish asynchronously. QEMU releases the backend afterwards.
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match session.call("chardev-remove", Some(json!({"id": device.channel}))) {
                Ok(_) => break,
                Err(e) if Instant::now() < deadline && e.to_string().contains("busy") => {
                    thread::sleep(Duration::from_millis(25));
                }
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

impl CaptureLink {
    fn open(machines: &Path, id: &str, device: Device) -> Result<Self, String> {
        store::find(machines, id)?;
        let run = store::run_folder(machines, id);
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(run.join(device.lock_file))
            .map_err(io)?;
        // SAFETY: lock owns this valid descriptor until the capture device is dropped.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(format!("Another viewer has the {} for this machine.", device.name));
        }

        if crate::vmm::detect_kind(&run) == crate::vmm::VmmKind::GuesthouseVmm {
            return match device.native_socket {
                Some(sock_name) => open_native_socket(&run.join(sock_name), device, lock),
                None => Err(format!(
                    "USB {} passthrough requires QEMU. Set this machine's VMM to qemu to use it.",
                    device.name
                )),
            };
        }

        // /tmp keeps sun_path short even if the machine folder's name is very long.
        let private = tempfile::Builder::new()
            .prefix("guesthouse-capture-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .map_err(io)?;
        let path = private.path().join("media");
        let listener = UnixListener::bind(&path).map_err(io)?;
        listener.set_nonblocking(true).map_err(io)?;
        let qmp = run.join("qmp.sock");
        let mut session =
            control::Session::open(&qmp).map_err(|e| format!("Cannot reach the running machine: {e}"))?;
        if session.call("device-list-properties", Some(json!({"typename": device.model}))).is_err() {
            return Err(format!(
                "This running VM has no USB {} support. Start it again with the updated Guesthouse.",
                device.name
            ));
        }
        remove_objects(&mut session, device).map_err(io)?;
        let setup = (|| -> Result<UnixStream, String> {
            session
                .call(
                    "chardev-add",
                    Some(json!({
                        "id": device.channel, "backend": {"type":"socket", "data":{
                            "addr":{"type":"unix","data":{"path":path}}, "server":false
                        }}
                    })),
                )
                .map_err(io)?;
            // With reconnect disabled QEMU's connect completes before chardev-add returns.
            let (stream, _) = listener.accept().map_err(io)?;
            stream.set_nonblocking(false).map_err(io)?;
            stream.set_write_timeout(Some(device.write_timeout)).map_err(io)?;
            session
                .call(
                    "device_add",
                    Some(json!({
                        "driver": device.model, "id": device.id, "chardev": device.channel, "bus": "xhci.0"
                    })),
                )
                .map_err(io)?;
            Ok(stream)
        })();
        match setup {
            Ok(stream) => Ok(Self { stream, qmp: Some(qmp), device, _lock: lock }),
            Err(why) => {
                let _ = remove_objects(&mut session, device);
                Err(why)
            }
        }
    }

    // A partial frame must never be followed by the start of another frame:
    // the QEMU camera uses fixed-size frames without an in-band delimiter.
    fn send(&mut self, mut data: &[u8]) -> bool {
        let deadline = Instant::now() + self.device.write_timeout;
        while !data.is_empty() {
            if Instant::now() >= deadline {
                break;
            }
            match self.stream.write(data) {
                Ok(0) => break,
                Ok(n) => data = &data[n..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        if data.is_empty() {
            return true;
        }
        let _ = self.stream.shutdown(Shutdown::Both);
        false
    }

    fn close(self) -> Result<(), String> {
        // Stop supplying media before any potentially slow QMP operation.
        let _ = self.stream.shutdown(Shutdown::Both);
        let Some(qmp) = self.qmp else {
            return Ok(());
        };
        let mut session = control::Session::open(&qmp).map_err(io)?;
        remove_objects(&mut session, self.device).map_err(io)
    }
}

/// # Safety
/// id is a C string and error is a writable pointer for a caller-owned error string.
unsafe fn open_capture(device: Device, id: *const c_char, error: *mut *mut c_char) -> *mut CaptureLink {
    // SAFETY: the C caller supplies a nul-terminated name.
    let result = unsafe { text(id) }
        .zip(store::default_folder())
        .ok_or_else(|| "No machine selected.".to_string())
        .and_then(|(id, machines)| CaptureLink::open(&machines, id, device));
    match result {
        Ok(capture) => Box::into_raw(Box::new(capture)),
        Err(why) => {
            if !error.is_null() {
                // SAFETY: the caller provided an out pointer.
                unsafe { *error = into_c_string(why) };
            }
            std::ptr::null_mut()
        }
    }
}

/// # Safety
/// id is a C string and error, if non-null, can receive a caller-owned error string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_mic_open(id: *const c_char, error: *mut *mut c_char) -> *mut CaptureLink {
    unsafe { open_capture(MICROPHONE, id, error) }
}

/// # Safety
/// id is a C string and error, if non-null, can receive a caller-owned error string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_camera_open(
    id: *const c_char,
    error: *mut *mut c_char,
) -> *mut CaptureLink {
    unsafe { open_capture(CAMERA, id, error) }
}
/// # Safety
/// mic is live and exclusively owned by this callback. bytes is readable for count bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_mic_write(mic: *mut CaptureLink, bytes: *const u8, count: usize) -> bool {
    if mic.is_null() || bytes.is_null() || !count.is_multiple_of(2) || count > 192_000 {
        return false;
    }
    // SAFETY: caller keeps the handle and buffer live for the duration of this write.
    let (mic, data) = unsafe { (&mut *mic, std::slice::from_raw_parts(bytes, count)) };
    mic.send(data)
}

/// # Safety
/// camera is live and exclusively owned by this callback. bytes is readable for count bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_camera_write(
    camera: *mut CaptureLink,
    bytes: *const u8,
    count: usize,
) -> bool {
    if camera.is_null() || bytes.is_null() || count != CAMERA_FRAME_BYTES {
        return false;
    }
    // SAFETY: caller keeps the handle and buffer live for the duration of this write.
    let (camera, data) = unsafe { (&mut *camera, std::slice::from_raw_parts(bytes, count)) };
    camera.send(data)
}

/// # Safety
/// The caller owns link, has drained its callbacks and closes it exactly once.
unsafe fn close_capture(link: *mut CaptureLink) -> *mut c_char {
    if link.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: ownership of the handle is transferred back by the caller.
    let link = unsafe { Box::from_raw(link) };
    link.close().err().map(into_c_string).unwrap_or(std::ptr::null_mut())
}

/// # Safety
/// The caller owns mic, has drained its callbacks and closes it exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_mic_close(mic: *mut CaptureLink) -> *mut c_char {
    unsafe { close_capture(mic) }
}

/// # Safety
/// The caller owns camera, has drained its callbacks and closes it exactly once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn guesthouse_camera_close(camera: *mut CaptureLink) -> *mut c_char {
    unsafe { close_capture(camera) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::fs;
    use std::io::{BufRead, BufReader, Read};

    fn camera_pair() -> (CaptureLink, UnixStream) {
        let (stream, peer) = UnixStream::pair().unwrap();
        stream.set_write_timeout(Some(CAMERA.write_timeout)).unwrap();
        (CaptureLink { stream, qmp: None, device: CAMERA, _lock: tempfile::tempfile().unwrap() }, peer)
    }

    #[test]
    fn camera_delivers_exact_frames_and_rejects_malformed_lengths() {
        let (mut camera, mut peer) = camera_pair();
        let pixels: Vec<u8> = (0..CAMERA_FRAME_BYTES).map(|i| (i % 251) as u8).collect();
        let receive = thread::spawn(move || {
            let mut data = Vec::new();
            peer.read_to_end(&mut data).unwrap();
            data
        });
        // SAFETY: camera and pixels remain alive throughout these synchronous writes.
        unsafe {
            assert!(!guesthouse_camera_write(&mut camera, pixels.as_ptr(), pixels.len() - 1));
            assert!(!guesthouse_camera_write(&mut camera, std::ptr::null(), pixels.len()));
            assert!(guesthouse_camera_write(&mut camera, pixels.as_ptr(), pixels.len()));
        }
        drop(camera);
        assert_eq!(receive.join().unwrap(), pixels);
    }

    #[test]
    fn stalled_camera_disconnects_instead_of_splicing_frames() {
        let (mut camera, mut peer) = camera_pair();
        let bytes = vec![0x4a; CAMERA_FRAME_BYTES];
        // Shrink the send buffer to force a partial write on this idle socket.
        let size: libc::c_int = 4096;
        // SAFETY: size and its length match the integer option; camera owns the fd.
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    camera.stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_SNDBUF,
                    std::ptr::from_ref(&size).cast(),
                    std::mem::size_of_val(&size) as libc::socklen_t,
                )
            },
            0
        );
        assert!(!camera.send(&bytes));
        let mut partial = Vec::new();
        peer.read_to_end(&mut partial).unwrap();
        assert!(!partial.is_empty() && partial.len() < bytes.len());
        assert_eq!(partial, bytes[..partial.len()]);
        assert!(!camera.send(&bytes));
    }

    #[test]
    fn connects_pcm_to_one_vm_and_unplugs_the_owned_device() {
        let scratch = tempfile::tempdir().unwrap();
        let machines = scratch.path().join("Machines");
        fs::create_dir_all(machines.join("test")).unwrap();
        fs::write(
            machines.join("test/machine.json"),
            r#"{"name":"Test","kind":"windows","cores":2,"memory_mb":1024,"disk":"disk.img"}"#,
        )
        .unwrap();
        let run = store::run_folder(&machines, "test");
        fs::create_dir_all(&run).unwrap();
        let listener = UnixListener::bind(run.join("qmp.sock")).unwrap();
        let peer = thread::spawn(move || {
            let mut attached = true;
            let mut channel = true; // Left by a killed viewer.
            let mut pcm = None;
            let mut plugged = 0;
            let mut unplugged = 0;
            for stream in listener.incoming().take(2) {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                writeln!(stream, r#"{{"QMP":{{}}}}"#).unwrap();
                for line in reader.by_ref().lines() {
                    let req: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    let args = &req["arguments"];
                    let result = match req["execute"].as_str().unwrap() {
                        "qmp_capabilities" | "device-list-properties" => json!({}),
                        "qom-list" if attached => json!([{"name": MICROPHONE.id}]),
                        "query-chardev" if channel => json!([{"label": MICROPHONE.channel}]),
                        "qom-list" | "query-chardev" => json!([]),
                        "device_del" => {
                            assert_eq!(args["id"], MICROPHONE.id);
                            attached = false;
                            unplugged += 1;
                            json!({})
                        }
                        "chardev-remove" => {
                            assert_eq!(args["id"], MICROPHONE.channel);
                            assert!(!attached);
                            channel = false;
                            json!({})
                        }
                        "chardev-add" => {
                            assert!(!channel);
                            channel = true;
                            let backend = &args["backend"]["data"];
                            assert_eq!(backend["server"], false);
                            let path = Path::new(backend["addr"]["data"]["path"].as_str().unwrap());
                            assert_eq!(
                                path.parent().unwrap().metadata().unwrap().permissions().mode() & 0o777,
                                0o700
                            );
                            pcm = Some(UnixStream::connect(path).unwrap());
                            json!({})
                        }
                        "device_add" => {
                            assert!(channel && !attached);
                            assert_eq!(args["id"], MICROPHONE.id);
                            assert_eq!(args["chardev"], MICROPHONE.channel);
                            assert_eq!(args["driver"], MICROPHONE.model);
                            assert_eq!(args["bus"], "xhci.0");
                            plugged += 1;
                            attached = true;
                            json!({})
                        }
                        verb => panic!("unexpected QMP request: {verb}"),
                    };
                    writeln!(stream, "{}", json!({"return": result})).unwrap();
                }
            }
            assert_eq!(plugged, 1);
            assert_eq!(unplugged, 2);
            assert!(!attached && !channel);
            let mut bytes = vec![];
            pcm.unwrap().read_to_end(&mut bytes).unwrap();
            bytes
        });
        let mut mic = CaptureLink::open(&machines, "test", MICROPHONE).unwrap();
        assert!(CaptureLink::open(&machines, "test", MICROPHONE).is_err());
        let samples = [-32768i16, -1000, 0, 1000, 32767];
        let bytes: Vec<_> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
        // SAFETY: this test is the sole owner of mic and bytes is readable.
        assert!(unsafe { guesthouse_mic_write(&mut mic, bytes.as_ptr(), bytes.len()) });
        mic.close().unwrap();
        assert_eq!(peer.join().unwrap(), bytes);
    }

    #[test]
    fn native_vmm_mic_streams_to_mic_sock_enforces_lock_and_closes_without_qmp() {
        let scratch = tempfile::tempdir().unwrap();
        let machines = scratch.path().join("Machines");
        fs::create_dir_all(machines.join("native-vm")).unwrap();
        fs::write(
            machines.join("native-vm/machine.json"),
            r#"{"name":"Native","kind":"linux","cores":2,"memory_mb":1024,"disk":"disk.img"}"#,
        )
        .unwrap();
        let run = store::run_folder(&machines, "native-vm");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();
        assert!(!run.join("qmp.sock").exists());

        let listener = UnixListener::bind(run.join("mic.sock")).unwrap();
        let peer = thread::spawn(move || {
            let (mut conn1, _) = listener.accept().unwrap();
            let mut got1 = Vec::new();
            conn1.read_to_end(&mut got1).unwrap();
            let (mut conn2, _) = listener.accept().unwrap();
            let mut got2 = Vec::new();
            conn2.read_to_end(&mut got2).unwrap();
            (got1, got2)
        });

        // Camera remains explicitly unsupported on native guesthouse-vmm.
        let cam_err = CaptureLink::open(&machines, "native-vm", CAMERA).err().unwrap();
        assert!(cam_err.contains("requires QEMU"), "unexpected camera error: {cam_err}");

        // First viewer opens mic.sock; second viewer is blocked by screen-mic.lock.
        let mut mic = CaptureLink::open(&machines, "native-vm", MICROPHONE).unwrap();
        assert!(mic.qmp.is_none());
        let dup_err = CaptureLink::open(&machines, "native-vm", MICROPHONE).err().unwrap();
        assert!(dup_err.contains("Another viewer"), "unexpected lock error: {dup_err}");

        let samples = [-32768i16, -2048, 0, 2048, 32767];
        let bytes: Vec<u8> = samples.iter().flat_map(|x| x.to_le_bytes()).collect();
        // SAFETY: sole owner of `mic` and `bytes` is readable.
        assert!(unsafe { guesthouse_mic_write(&mut mic, bytes.as_ptr(), bytes.len()) });
        mic.close().unwrap();

        // After close, lock is released and a new viewer can reconnect without QMP.
        let mut mic2 = CaptureLink::open(&machines, "native-vm", MICROPHONE).unwrap();
        let bytes2: Vec<u8> = [1234i16, -5678i16].iter().flat_map(|x| x.to_le_bytes()).collect();
        // SAFETY: sole owner of `mic2` and `bytes2` is readable.
        assert!(unsafe { guesthouse_mic_write(&mut mic2, bytes2.as_ptr(), bytes2.len()) });
        mic2.close().unwrap();

        let (got1, got2) = peer.join().unwrap();
        assert_eq!(got1, bytes);
        assert_eq!(got2, bytes2);
    }

    #[test]
    fn native_vmm_mic_rejects_symlink_and_foreign_peer_uid() {
        let scratch = tempfile::tempdir().unwrap();
        let machines = scratch.path().join("Machines");
        fs::create_dir_all(machines.join("sym-vm")).unwrap();
        fs::write(
            machines.join("sym-vm/machine.json"),
            r#"{"name":"Sym","kind":"linux","cores":2,"memory_mb":1024,"disk":"disk.img"}"#,
        )
        .unwrap();
        let run = store::run_folder(&machines, "sym-vm");
        fs::create_dir_all(&run).unwrap();
        fs::write(run.join(crate::vmm::BACKEND_MARKER_FILE), "guesthouse-vmm\n").unwrap();

        let target = scratch.path().join("real.sock");
        let _listener = UnixListener::bind(&target).unwrap();
        std::os::unix::fs::symlink(&target, run.join("mic.sock")).unwrap();

        let err = CaptureLink::open(&machines, "sym-vm", MICROPHONE).err().unwrap();
        assert!(err.contains("symlink"), "expected symlink rejection, got: {err}");

        // Direct unit check of `getpeereid` mismatch rejection.
        let (a, _b) = UnixStream::pair().unwrap();
        // SAFETY: `geteuid` is always safe to call.
        let wrong_uid = unsafe { libc::geteuid() }.wrapping_add(1);
        let uid_err = verify_peer_euid(a.as_raw_fd(), wrong_uid).unwrap_err();
        assert!(uid_err.contains("owned by uid"), "unexpected uid error: {uid_err}");
    }
}
