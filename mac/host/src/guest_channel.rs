// SPDX-License-Identifier: GPL-2.0-or-later
//! Host-to-guest virtio-serial communication channel (`run_dir/agent.sock`).
//!
//! No TCP or UDP ports are opened for guest management: QEMU exposes the virtio-serial port as an
//! owner-only Unix domain socket inside the machine's run folder. Each request is one JSON object
//! line and returns one JSON object line.

pub mod scripts;

use crate::{driver_version, store};
use guesthouse_basics::capped_line::read_capped_line;
use serde_json::{Value, json};
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const LINE_CAP: usize = 512 * 1024;
const TOTAL_LOG_CAP: usize = 256 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
pub const PORT_NAME: &str = "com.ruxn.guesthouse.agent";
pub const RPC_TIMEOUT: Duration = Duration::from_secs(10);
/// What the guest helper (`scripts`) understands, as its `hello` says: 2 sets the clock after the
/// Mac sleeps. Raise it with each change to what the helpers answer.
pub const HELPER_VERSION: u64 = 2;
/// The version the machine's helper last said, beside `driver-version.txt`.
const HELPER_FILE: &str = "helper-version.txt";

/// Reply to an `op: "hello"` guest-agent query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloReply {
    pub guest: String,
    pub driver_version: Option<String>,
    /// The helper's own version; helpers before `HELPER_VERSION` 2 said 1.
    pub helper_version: Option<u64>,
}

/// The helper version the machine last reported.
pub fn reported_helper(machine_folder: &Path) -> Option<u64> {
    std::fs::read_to_string(machine_folder.join(HELPER_FILE)).ok()?.trim().parse().ok()
}

/// Keeps the helper version the machine reported, when it changed.
pub fn record_helper(machine_folder: &Path, version: u64) {
    if reported_helper(machine_folder) != Some(version) {
        let _ = std::fs::write(machine_folder.join(HELPER_FILE), format!("{version}\n"));
    }
}

/// Path to machine `id`'s guest agent Unix socket in its run folder.
pub fn socket_path(machines: &Path, id: &str) -> PathBuf {
    store::run_folder(machines, id).join("agent.sock")
}

/// Sends one JSON-RPC request line to `socket` and waits up to `timeout` for a valid `"ok": true`
/// JSON response line.
pub fn call(socket: &Path, request: &Value, timeout: Duration) -> Result<Value, String> {
    exchange(&mut connect(socket, timeout)?, request)
}

/// Keep the port for a short conversation when a second request depends on the first.
pub(crate) fn connect(socket: &Path, timeout: Duration) -> Result<BufReader<UnixStream>, String> {
    if !socket.exists() {
        return Err("The guest channel is not ready (machine may be stopped or pre-Phase 4).".into());
    }
    let stream = UnixStream::connect(socket).map_err(|e| format!("Could not reach the guest agent: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout.max(CONNECT_TIMEOUT)));
    let _ = stream.set_write_timeout(Some(RPC_TIMEOUT));
    Ok(BufReader::new(stream))
}

pub(crate) fn exchange(reader: &mut BufReader<UnixStream>, request: &Value) -> Result<Value, String> {
    let line = ask(reader, request)?;
    let reply: Value =
        serde_json::from_str(line.trim()).map_err(|_| "Guest agent sent a malformed reply.".to_owned())?;
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        let reason =
            reply.get("error").and_then(Value::as_str).unwrap_or("The guest agent refused the request.");
        return Err(reason.to_owned());
    }
    Ok(reply)
}

/// Sends `request` and reads one line. An error here means nothing came back: the request could
/// not be sent, no line came in time, or the port closed.
pub(crate) fn ask(reader: &mut BufReader<UnixStream>, request: &Value) -> Result<String, String> {
    let stream = reader.get_mut();
    let payload = format!("{}\n", serde_json::to_string(request).map_err(|e| e.to_string())?);
    stream
        .write_all(payload.as_bytes())
        .map_err(|e| format!("Could not send request to guest agent: {e}"))?;
    let _ = stream.flush();
    read_capped_line(reader, LINE_CAP)
        .map_err(|e| format!("Guest agent response failed: {e}"))?
        .ok_or_else(|| "Guest agent closed the connection without answering.".to_owned())
}

/// Queries the guest agent `"hello"` endpoint with `timeout` and returns its OS and reported
/// graphics driver version (if provided by the guest).
pub fn hello_with_timeout(socket: &Path, timeout: Duration) -> Result<HelloReply, String> {
    let reply = call(socket, &json!({ "op": "hello" }), timeout)?;
    let guest =
        reply.get("guest").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("guest").to_owned();
    let driver_version = reply
        .get("driver_version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let helper_version = reply.get("version").and_then(Value::as_u64);
    Ok(HelloReply { guest, driver_version, helper_version })
}

/// Queries the guest agent `"hello"` endpoint using `RPC_TIMEOUT`.
pub fn hello(socket: &Path) -> Result<HelloReply, String> {
    hello_with_timeout(socket, RPC_TIMEOUT)
}

/// Checks whether the guest agent is running inside the guest (`windows` or `linux`).
pub fn ping(socket: &Path) -> Result<String, String> {
    Ok(hello(socket)?.guest)
}

/// Queries `hello` over `socket` with `timeout` and updates `machine_folder/driver-version.txt`
/// when the guest reports a valid driver version that differs from the stored one.
pub fn sync_driver_version_with_timeout(
    socket: &Path,
    machine_folder: &Path,
    timeout: Duration,
) -> Result<HelloReply, String> {
    let reply = hello_with_timeout(socket, timeout)?;
    if let Some(raw) = reply.driver_version.as_deref()
        && let Some(normalized) = driver_version::normalize_reported(raw)
        && driver_version::reported_version(machine_folder).as_deref() != Some(normalized.as_str())
    {
        let _ = driver_version::record_reported(machine_folder, &normalized);
    }
    if let Some(version) = reply.helper_version {
        record_helper(machine_folder, version);
    }
    Ok(reply)
}

/// Pings `id`'s guest agent and synchronizes its stored `driver-version.txt` if reported.
pub fn ping_and_sync(machines: &Path, id: &str) -> Result<HelloReply, String> {
    let machine = store::find(machines, id)?;
    let socket = socket_path(machines, id);
    sync_driver_version_with_timeout(&socket, Path::new(&machine.folder), RPC_TIMEOUT)
}

/// What a problem report asks a Windows guest: `guest/windows/report.ps1`, the script every host
/// has its guest run, whose answer `guesthouse_report_core::guest_answer` takes apart.
pub const REPORT_SCRIPT: &str = include_str!("../../../guest/windows/report.ps1");
/// Long enough for the event log on a slow guest, short enough not to hold up a report for long.
pub const REPORT_TIMEOUT: Duration = Duration::from_secs(30);

/// Has the guest run the report script and returns what it said. An agent installed before it knew
/// the request answers that it doesn't, which `collect_logs` is then for.
pub fn run_report(socket: &Path) -> Result<String, String> {
    let reply = call(socket, &json!({ "op": "report", "script": REPORT_SCRIPT }), REPORT_TIMEOUT)?;
    reply
        .get("text")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "The guest agent's report had no text.".to_owned())
}

/// Fetches recent guest-side logs for bug reports, keeping filenames safe and total bytes bounded.
pub fn collect_logs(socket: &Path) -> Result<Vec<(String, String)>, String> {
    let reply = call(socket, &json!({ "op": "logs" }), RPC_TIMEOUT)?;
    let entries = reply
        .get("logs")
        .and_then(Value::as_array)
        .ok_or_else(|| "Guest agent returned no logs list.".to_owned())?;
    let mut out = Vec::new();
    let mut remaining = TOTAL_LOG_CAP;
    for entry in entries {
        let Some(raw_name) = entry.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(text) = entry.get("text").and_then(Value::as_str) else {
            continue;
        };
        let safe_name = sanitize_log_name(raw_name);
        if safe_name.is_empty() || remaining == 0 {
            continue;
        }
        let clipped = if text.len() > remaining {
            let mut idx = text.len() - remaining;
            while !text.is_char_boundary(idx) && idx < text.len() {
                idx += 1;
            }
            text[idx..].to_owned()
        } else {
            text.to_owned()
        };
        remaining = remaining.saturating_sub(clipped.len());
        out.push((safe_name, clipped));
    }
    Ok(out)
}

fn sanitize_log_name(raw: &str) -> String {
    let file = Path::new(raw).file_name().and_then(|n| n.to_str()).unwrap_or("");
    file.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')).take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!("gh-gchan-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    #[test]
    fn ping_collect_logs_and_errors_over_unix_socket() {
        let dir = scratch();
        let sock = dir.0.join("agent.sock");
        assert!(ping(&sock).is_err());

        let listener = UnixListener::bind(&sock).unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().flatten().take(3) {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                let reply = match req["op"].as_str() {
                    Some("hello") => json!({ "ok": true, "guest": "windows" }),
                    Some("logs") => json!({
                        "ok": true,
                        "logs": [
                            { "name": "../../etc/passwd", "text": "guest line 1\n" },
                            { "name": "guesthouse-driver.log", "text": "driver ok\n" }
                        ]
                    }),
                    _ => json!({ "ok": false, "error": "unsupported op" }),
                };
                let mut writer = stream;
                writeln!(writer, "{reply}").unwrap();
            }
        });

        assert_eq!(ping(&sock).unwrap(), "windows");
        let logs = collect_logs(&sock).unwrap();
        assert_eq!(logs[0].0, "passwd");
        assert_eq!(logs[1].0, "guesthouse-driver.log");
        assert!(call(&sock, &json!({ "op": "bad" }), RPC_TIMEOUT).unwrap_err().contains("unsupported"));

        let machine_dir = dir.0.join("machine");
        std::fs::create_dir_all(&machine_dir).unwrap();
        let sync_sock = dir.0.join("sync.sock");
        let sync_listener = UnixListener::bind(&sync_sock).unwrap();
        thread::spawn(move || {
            if let Some(stream) = sync_listener.incoming().flatten().next() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut writer = stream;
                writeln!(
                    writer,
                    r#"{{"ok":true,"guest":"windows","version":1,"driver_version":"0.3.222.0"}}"#
                )
                .unwrap();
            }
        });
        let reply = sync_driver_version_with_timeout(&sync_sock, &machine_dir, RPC_TIMEOUT).unwrap();
        assert_eq!(reply.driver_version.as_deref(), Some("0.3.222.0"));
        assert_eq!(driver_version::reported_version(&machine_dir).as_deref(), Some("0.3.222"));
        assert_eq!(reply.helper_version, Some(1));
        assert_eq!(reported_helper(&machine_dir), Some(1));
    }
}
