// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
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
    native_socket: Some("camera.sock"),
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

const SOL_LOCAL: libc::c_int = 0;
const LOCAL_PEERPID: libc::c_int = 0x002;
const LOCAL_PEERTOKEN: libc::c_int = 0x006;

const CS_OPS_STATUS: libc::c_uint = 0;
const CS_OPS_IDENTITY: libc::c_uint = 11;
const CS_OPS_TEAMID: libc::c_uint = 14;

const CS_VALID: u32 = 0x0000_0001;
const CS_ADHOC: u32 = 0x0000_0002;
const CS_RUNTIME: u32 = 0x0001_0000;
const CS_DEBUGGED: u32 = 0x1000_0000;

const ALLOWED_CAPTURE_PEER_IDS: &[&str] = &["com.ruxn.guesthouse.kosm-helper", "com.ruxn.guesthouse.vmm"];

/// Kernel `audit_token_t` layout returned by `LOCAL_PEERTOKEN`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AuditToken {
    val: [u32; 8],
}

impl AuditToken {
    fn euid(self) -> libc::uid_t {
        self.val[1]
    }

    fn pid(self) -> libc::pid_t {
        self.val[5] as libc::pid_t
    }
}

unsafe extern "C" {
    fn csops(
        pid: libc::pid_t,
        ops: libc::c_uint,
        useraddr: *mut libc::c_void,
        usersize: libc::size_t,
    ) -> libc::c_int;
    fn csops_audittoken(
        pid: libc::pid_t,
        ops: libc::c_uint,
        useraddr: *mut libc::c_void,
        usersize: libc::size_t,
        token: *mut AuditToken,
    ) -> libc::c_int;
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CodeIdentity {
    cs_flags: u32,
    team_id: Option<String>,
    signing_id: Option<String>,
}

impl CodeIdentity {
    #[cfg(test)]
    fn is_team_signed(&self) -> bool {
        (self.cs_flags & CS_VALID) != 0
            && (self.cs_flags & CS_ADHOC) == 0
            && self.team_id.as_deref().is_some_and(|t| !t.is_empty())
    }

    fn of_self() -> Self {
        // SAFETY: `getpid` has no preconditions and never fails.
        let pid = unsafe { libc::getpid() };
        let mut cs_flags: u32 = 0;
        // SAFETY: `cs_flags` is a valid 4-byte output buffer for `CS_OPS_STATUS`.
        if unsafe { csops(pid, CS_OPS_STATUS, (&raw mut cs_flags).cast(), std::mem::size_of_val(&cs_flags)) }
            != 0
        {
            return Self { cs_flags: 0, team_id: None, signing_id: None };
        }
        let team_id = query_self_csops_string(pid, CS_OPS_TEAMID);
        let signing_id = query_self_csops_string(pid, CS_OPS_IDENTITY);
        Self { cs_flags, team_id, signing_id }
    }

    fn of_peer(pid: libc::pid_t, mut token: AuditToken) -> Result<Self, String> {
        let mut cs_flags: u32 = 0;
        // SAFETY: `cs_flags` is a valid 4-byte output buffer and `token` is a valid `AuditToken`.
        if unsafe {
            csops_audittoken(
                pid,
                CS_OPS_STATUS,
                (&raw mut cs_flags).cast(),
                std::mem::size_of_val(&cs_flags),
                &raw mut token,
            )
        } != 0
        {
            return Err(format!(
                "Cannot verify capture socket peer code-signing status: {}",
                io::Error::last_os_error()
            ));
        }
        let team_id = query_peer_csops_string(pid, CS_OPS_TEAMID, token)?;
        let signing_id = query_peer_csops_string(pid, CS_OPS_IDENTITY, token)?;
        Ok(Self { cs_flags, team_id, signing_id })
    }
}

fn parse_csops_blob(buf: &[u8]) -> Option<String> {
    if buf.len() < 8 {
        return None;
    }
    let total_len = u32::from_be_bytes(buf[4..8].try_into().ok()?) as usize;
    if total_len < 8 || total_len > buf.len() {
        return None;
    }
    let payload = &buf[8..total_len];
    let end = payload.iter().position(|&b| b == 0).unwrap_or(payload.len());
    let text = std::str::from_utf8(&payload[..end]).ok()?;
    (!text.is_empty()).then(|| text.to_owned())
}

fn query_self_csops_string(pid: libc::pid_t, op: libc::c_uint) -> Option<String> {
    let mut buf = [0u8; 1024];
    // SAFETY: `buf` is a writable 1024-byte stack buffer for kernel csops blob output.
    if unsafe { csops(pid, op, buf.as_mut_ptr().cast(), buf.len()) } == 0 {
        parse_csops_blob(&buf)
    } else {
        None
    }
}

fn query_peer_csops_string(
    pid: libc::pid_t,
    op: libc::c_uint,
    mut token: AuditToken,
) -> Result<Option<String>, String> {
    let mut buf = [0u8; 1024];
    // SAFETY: `buf` is a writable 1024-byte stack buffer and `token` is a valid `AuditToken`.
    if unsafe { csops_audittoken(pid, op, buf.as_mut_ptr().cast(), buf.len(), &raw mut token) } == 0 {
        return Ok(parse_csops_blob(&buf));
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ENOENT) {
        Ok(None)
    } else {
        Err(format!("Cannot query capture socket peer code-signing identity (op {op}): {err}"))
    }
}

fn peer_token_and_pid(fd: RawFd) -> Result<(AuditToken, libc::pid_t), String> {
    let mut token = AuditToken { val: [0u32; 8] };
    let mut token_len = std::mem::size_of::<AuditToken>() as libc::socklen_t;
    // SAFETY: `fd` is a connected AF_UNIX stream socket; `token` and `token_len` are writable.
    if unsafe {
        libc::getsockopt(fd, SOL_LOCAL, LOCAL_PEERTOKEN, (&raw mut token).cast(), &raw mut token_len)
    } != 0
    {
        return Err(format!("Cannot read capture socket peer audit token: {}", io::Error::last_os_error()));
    }
    if token_len as usize != std::mem::size_of::<AuditToken>() {
        return Err("Capture socket peer audit token has unexpected size.".to_owned());
    }

    let mut pid: libc::pid_t = 0;
    let mut pid_len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `fd` is a connected AF_UNIX stream socket; `pid` and `pid_len` are writable.
    if unsafe { libc::getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, (&raw mut pid).cast(), &raw mut pid_len) } != 0
    {
        return Err(format!("Cannot read capture socket peer pid: {}", io::Error::last_os_error()));
    }
    if pid_len as usize != std::mem::size_of::<libc::pid_t>() || pid <= 0 || token.pid() != pid {
        return Err("Capture socket peer pid does not match its audit token.".to_owned());
    }
    Ok((token, pid))
}

fn verify_peer_identity_policy(self_id: &CodeIdentity, peer_id: &CodeIdentity) -> Result<(), String> {
    let Some(expected_team) = self_id.team_id.as_deref().filter(|t| !t.is_empty()) else {
        return Ok(());
    };
    if (peer_id.cs_flags & CS_VALID) == 0 || (peer_id.cs_flags & CS_ADHOC) != 0 {
        return Err(
            "Refusing to stream microphone audio to a peer without a valid non-adhoc code signature."
                .to_owned(),
        );
    }
    if (peer_id.cs_flags & CS_RUNTIME) == 0 {
        return Err(
            "Refusing to stream microphone audio to a peer without Hardened Runtime (CS_RUNTIME).".to_owned()
        );
    }
    if (peer_id.cs_flags & CS_DEBUGGED) != 0 {
        return Err("Refusing to stream microphone audio to a peer with CS_DEBUGGED set.".to_owned());
    }
    if peer_id.team_id.as_deref() != Some(expected_team) {
        return Err(
            "Refusing to stream microphone audio to a peer with a different code-signing Team ID.".to_owned()
        );
    }
    match peer_id.signing_id.as_deref() {
        Some(id) if ALLOWED_CAPTURE_PEER_IDS.contains(&id) => Ok(()),
        other => Err(format!(
            "Refusing to stream capture data to unexpected peer identity {:?}.",
            other.unwrap_or("<none>")
        )),
    }
}

fn verify_peer_code_identity(fd: RawFd, expected_uid: libc::uid_t) -> Result<(), String> {
    let (token, pid) = peer_token_and_pid(fd)?;
    if token.euid() != expected_uid {
        return Err(format!(
            "Refusing to connect to capture socket owned by uid {} (expected {expected_uid}).",
            token.euid()
        ));
    }
    let self_id = CodeIdentity::of_self();
    let peer_id = CodeIdentity::of_peer(pid, token)?;
    verify_peer_identity_policy(&self_id, &peer_id)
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
    verify_peer_code_identity(stream.as_raw_fd(), my_uid)?;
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

        // Camera connects natively over camera.sock without QMP and streams exact 640x480 YUY2 frames.
        let cam_listener = UnixListener::bind(run.join("camera.sock")).unwrap();
        let cam_peer = thread::spawn(move || {
            let (mut conn, _) = cam_listener.accept().unwrap();
            let mut got = Vec::new();
            conn.read_to_end(&mut got).unwrap();
            got
        });
        let mut cam = CaptureLink::open(&machines, "native-vm", CAMERA).unwrap();
        assert!(cam.qmp.is_none());
        let dup_cam_err = CaptureLink::open(&machines, "native-vm", CAMERA).err().unwrap();
        assert!(dup_cam_err.contains("Another viewer"), "unexpected camera lock error: {dup_cam_err}");
        let frame = vec![0x7au8; CAMERA_FRAME_BYTES];
        // SAFETY: sole owner of `cam` and `frame` is readable for `frame.len()` bytes.
        assert!(unsafe { guesthouse_camera_write(&mut cam, frame.as_ptr(), frame.len()) });
        cam.close().unwrap();
        assert_eq!(cam_peer.join().unwrap(), frame);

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

    #[test]
    fn peer_token_and_csops_audittoken_extract_self_identity_over_unix_socket() {
        let (a, _b) = UnixStream::pair().unwrap();
        // SAFETY: `geteuid` and `getpid` have no preconditions.
        let my_uid = unsafe { libc::geteuid() };
        let my_pid = unsafe { libc::getpid() };

        let (token, pid) = peer_token_and_pid(a.as_raw_fd()).unwrap();
        assert_eq!(pid, my_pid);
        assert_eq!(token.pid(), my_pid);
        assert_eq!(token.euid(), my_uid);

        let peer_id = CodeIdentity::of_peer(pid, token).unwrap();
        let self_id = CodeIdentity::of_self();
        assert_eq!(peer_id, self_id);
        assert_ne!(peer_id.cs_flags, 0, "macOS process must report non-zero cs_flags");

        verify_peer_code_identity(a.as_raw_fd(), my_uid).unwrap();
        let wrong_err = verify_peer_code_identity(a.as_raw_fd(), my_uid.wrapping_add(1)).unwrap_err();
        assert!(wrong_err.contains("owned by uid"), "unexpected uid error: {wrong_err}");
    }

    #[test]
    fn peer_code_identity_policy_enforces_team_id_validity_and_allowed_identifiers() {
        let team_self = CodeIdentity {
            cs_flags: CS_VALID | CS_RUNTIME,
            team_id: Some("TEAM123456".to_owned()),
            signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
        };
        assert!(team_self.is_team_signed());

        // Allowed helper and VMM identities with matching Team ID, Hardened Runtime, and not debugged pass.
        for allowed in ALLOWED_CAPTURE_PEER_IDS {
            let peer = CodeIdentity {
                cs_flags: CS_VALID | CS_RUNTIME,
                team_id: Some("TEAM123456".to_owned()),
                signing_id: Some((*allowed).to_owned()),
            };
            verify_peer_identity_policy(&team_self, &peer).unwrap();
        }

        // Missing CS_RUNTIME and set CS_DEBUGGED are rejected explicitly.
        let no_runtime = CodeIdentity {
            cs_flags: CS_VALID,
            team_id: Some("TEAM123456".to_owned()),
            signing_id: Some("com.ruxn.guesthouse.kosm-helper".to_owned()),
        };
        let err = verify_peer_identity_policy(&team_self, &no_runtime).unwrap_err();
        assert!(err.contains("CS_RUNTIME"), "expected CS_RUNTIME rejection, got: {err}");

        let debugged = CodeIdentity {
            cs_flags: CS_VALID | CS_RUNTIME | CS_DEBUGGED,
            team_id: Some("TEAM123456".to_owned()),
            signing_id: Some("com.ruxn.guesthouse.kosm-helper".to_owned()),
        };
        let err = verify_peer_identity_policy(&team_self, &debugged).unwrap_err();
        assert!(err.contains("CS_DEBUGGED"), "expected CS_DEBUGGED rejection, got: {err}");

        // Ad-hoc, invalid signature, missing CS_RUNTIME, set CS_DEBUGGED, wrong/missing Team ID,
        // or wrong/missing signing ID all fail.
        for bad_peer in [
            CodeIdentity {
                cs_flags: CS_VALID | CS_RUNTIME | CS_ADHOC,
                team_id: Some("TEAM123456".to_owned()),
                signing_id: Some("com.ruxn.guesthouse.kosm-helper".to_owned()),
            },
            CodeIdentity {
                cs_flags: 0,
                team_id: Some("TEAM123456".to_owned()),
                signing_id: Some("com.ruxn.guesthouse.kosm-helper".to_owned()),
            },
            no_runtime,
            debugged,
            CodeIdentity {
                cs_flags: CS_VALID | CS_RUNTIME,
                team_id: Some("EVIL999999".to_owned()),
                signing_id: Some("com.ruxn.guesthouse.kosm-helper".to_owned()),
            },
            CodeIdentity {
                cs_flags: CS_VALID | CS_RUNTIME,
                team_id: None,
                signing_id: Some("com.ruxn.guesthouse.kosm-helper".to_owned()),
            },
            CodeIdentity {
                cs_flags: CS_VALID | CS_RUNTIME,
                team_id: Some("TEAM123456".to_owned()),
                signing_id: Some("com.ruxn.guesthouse.screen".to_owned()),
            },
            CodeIdentity {
                cs_flags: CS_VALID | CS_RUNTIME,
                team_id: Some("TEAM123456".to_owned()),
                signing_id: None,
            },
        ] {
            assert!(
                verify_peer_identity_policy(&team_self, &bad_peer).is_err(),
                "must reject untrusted peer {bad_peer:?}"
            );
        }

        // Ad-hoc / unsigned dev/test self skips team-ID gating (relying on LOCAL_PEERTOKEN euid).
        let adhoc_self = CodeIdentity {
            cs_flags: CS_VALID | CS_ADHOC,
            team_id: None,
            signing_id: Some("test-runner".to_owned()),
        };
        assert!(!adhoc_self.is_team_signed());
        verify_peer_identity_policy(
            &adhoc_self,
            &CodeIdentity { cs_flags: CS_VALID | CS_ADHOC, team_id: None, signing_id: None },
        )
        .unwrap();

        // Kernel csops blob framing parser validation.
        let mut blob = Vec::new();
        let id = b"com.ruxn.guesthouse.kosm-helper\0";
        blob.extend_from_slice(&0u32.to_be_bytes());
        blob.extend_from_slice(&((8 + id.len()) as u32).to_be_bytes());
        blob.extend_from_slice(id);
        assert_eq!(parse_csops_blob(&blob).as_deref(), Some("com.ruxn.guesthouse.kosm-helper"));
        assert_eq!(parse_csops_blob(&blob[..7]), None);
        assert_eq!(parse_csops_blob(&[0, 0, 0, 0, 0, 0, 0, 9, 0]), None);
        assert_eq!(parse_csops_blob(&[0, 0, 0, 0, 0, 0, 1, 0, b'a', 0]), None);
    }
}
