// SPDX-License-Identifier: GPL-2.0-or-later
//! Native `guesthouse-vmm` backend and newline-delimited JSON RPC control client.
//!
//! Wire protocol on `<run_dir>/vmm.sock`:
//! - Each request is one JSON object terminated by `\n`:
//!   `{"op": "status" | "stop" | "cont" | "powerdown" | "reset" | "quit" | "send_key"
//!           | "blockstats" | "audio_mixer" | "disc_change" | "disc_eject", ...}`
//! - Each response is one JSON object terminated by `\n`:
//!   `{"ok": true, ...}` or `{"ok": false, "error": "..."}`.

use super::{FoundProcess, VmmBackend, VmmControl, VmmKind};
use crate::control::{DISC_LOCKED, Stop};
use crate::link::{HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, connect_long};
use crate::playback::Output;
use crate::state::Ending;
use guesthouse_basics::capped_line::read_capped_line;
use serde_json::{Value, json};
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::Duration;

/// Stop drains outstanding disk I/O; allow longer than a normal RPC round trip.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum length of a single JSON reply line from `vmm.sock`.
const MAX_REPLY_BYTES: usize = 1 << 20;

/// Runtime control backed by the native `guesthouse-vmm` Unix socket (`<run_dir>/vmm.sock`).
#[derive(Debug, Clone)]
pub struct NativeControl {
    socket: PathBuf,
}

impl NativeControl {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Sends one JSON RPC request and reads the single-line JSON reply with `read_timeout`.
    fn exchange(&self, request: &Value, read_timeout: Duration) -> io::Result<Value> {
        let mut stream = self.connect(read_timeout)?;
        let line = format!("{request}\n");
        stream.write_all(line.as_bytes())?;
        read_reply(&stream)
    }

    fn connect(&self, read_timeout: Duration) -> io::Result<UnixStream> {
        let stream = connect_long(&self.socket)?;
        stream.set_read_timeout(Some(read_timeout))?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        Ok(stream)
    }

    /// Single-shot stop without follow-up `status` query, used on tight power-management budgets.
    pub(crate) fn stop_once(&self) -> io::Result<Stop> {
        let mut stream = self.connect(HANDSHAKE_TIMEOUT)?;
        let request = json!({"op": "stop"});
        stream.write_all(format!("{request}\n").as_bytes())?;
        match read_reply(&stream) {
            Ok(reply) => parse_ok(reply).map(|_| Stop::Held),
            Err(error) => Ok(Stop::Unconfirmed(error)),
        }
    }
}

fn read_reply(stream: &UnixStream) -> io::Result<Value> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let line = read_capped_line(&mut reader, MAX_REPLY_BYTES)?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::ConnectionRefused, "guesthouse-vmm closed the socket")
    })?;
    serde_json::from_str(&line)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("invalid vmm reply: {error}")))
}

fn parse_ok(reply: Value) -> io::Result<Value> {
    if reply["ok"].as_bool() == Some(true) {
        return Ok(reply);
    }
    let reason = reply["error"].as_str().unwrap_or("guesthouse-vmm refused the request");
    Err(io::Error::other(reason))
}

fn map_disc_reply(reply: Value) -> Result<(), String> {
    if reply["ok"].as_bool() == Some(true) {
        return Ok(());
    }
    if reply["locked"].as_bool() == Some(true) {
        return Err(DISC_LOCKED.into());
    }
    let why = reply["error"].as_str().unwrap_or("unknown error");
    if why == DISC_LOCKED || why.contains("is locked") {
        Err(DISC_LOCKED.into())
    } else if why.starts_with("Cannot change the disc:") {
        Err(why.into())
    } else {
        Err(format!("Cannot change the disc: {why}"))
    }
}

impl VmmControl for NativeControl {
    fn ping(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "status"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn is_running(&self) -> io::Result<Option<bool>> {
        let reply = parse_ok(self.exchange(&json!({"op": "status"}), HANDSHAKE_TIMEOUT)?)?;
        Ok(reply["running"].as_bool())
    }

    fn stop(&self) -> io::Result<Stop> {
        let mut stream = self.connect(STOP_TIMEOUT)?;
        let request = json!({"op": "stop"});
        stream.write_all(format!("{request}\n").as_bytes())?;
        match read_reply(&stream) {
            Ok(reply) => parse_ok(reply).map(|_| Stop::Held),
            Err(error) => match self.is_running().ok().flatten() {
                Some(false) => Ok(Stop::Held),
                Some(true) => Err(error),
                None => Ok(Stop::Unconfirmed(error)),
            },
        }
    }

    fn cont(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "cont"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn powerdown(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "powerdown"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn reset(&self) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "reset"}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn quit(&self) -> io::Result<()> {
        let mut stream = self.connect(HANDSHAKE_TIMEOUT)?;
        let request = json!({"op": "quit"});
        stream.write_all(format!("{request}\n").as_bytes())?;
        // `quit` may close the control socket before sending a reply, which counts as success.
        match read_reply(&stream) {
            Ok(reply) => parse_ok(reply).map(|_| ()),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::UnexpectedEof
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    fn send_key(&self, qcode: &str) -> io::Result<()> {
        let reply = self.exchange(&json!({"op": "send_key", "qcode": qcode}), HANDSHAKE_TIMEOUT)?;
        parse_ok(reply).map(|_| ())
    }

    fn bytes_written(&self) -> io::Result<Option<u64>> {
        let reply = parse_ok(self.exchange(&json!({"op": "blockstats"}), HANDSHAKE_TIMEOUT)?)?;
        Ok(reply["hd_wr_bytes"].as_u64().or_else(|| reply["hd"]["wr_bytes"].as_u64()))
    }

    fn disc_bytes_read(&self) -> io::Result<Option<u64>> {
        let reply = parse_ok(self.exchange(&json!({"op": "blockstats"}), HANDSHAKE_TIMEOUT)?)?;
        Ok(reply["cd_rd_bytes"].as_u64().or_else(|| reply["cd"]["rd_bytes"].as_u64()))
    }

    fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<Output, String> {
        let req = match desired {
            Some((level, muted)) => json!({"op": "audio_mixer", "level": level, "muted": muted}),
            None => json!({"op": "audio_mixer"}),
        };
        let reply = self
            .exchange(&req, HANDSHAKE_TIMEOUT)
            .map_err(|_| "The VM sound output is unavailable.".to_string())?;
        let reply = parse_ok(reply).map_err(|e| e.to_string())?;
        let level = reply["level"]
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or("The VM reported an invalid volume.")?;
        let muted = reply["muted"].as_bool().ok_or("The VM reported an invalid mute state.")?;
        Ok(Output::Mixer { level, muted })
    }

    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String> {
        let req = json!({"op": "disc_change", "path": path, "force": force});
        let reply = self
            .exchange(&req, HANDSHAKE_TIMEOUT)
            .map_err(|error| format!("The disc drive is not ready: {error}"))?;
        map_disc_reply(reply)
    }

    fn ask_guest_to_eject(&self) -> Result<(), String> {
        let reply = self
            .exchange(&json!({"op": "disc_eject"}), HANDSHAKE_TIMEOUT)
            .map_err(|error| format!("The disc drive is not ready: {error}"))?;
        map_disc_reply(reply)
    }
}

/// Native `guesthouse-vmm` hypervisor backend (control and diagnostics ready for Wave 3).
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeBackend;

impl NativeBackend {
    /// Returns whether a native `guesthouse-vmm` executable is present at `binary`.
    pub fn is_available(binary: Option<&Path>) -> bool {
        binary.is_some_and(Path::is_file)
    }
}

impl VmmBackend for NativeBackend {
    fn kind(&self) -> VmmKind {
        VmmKind::GuesthouseVmm
    }

    fn control(&self, run_dir: &Path) -> Box<dyn VmmControl> {
        Box::new(NativeControl::new(self.control_socket_path(run_dir)))
    }

    fn control_for_socket(&self, socket: PathBuf) -> Box<dyn VmmControl> {
        Box::new(NativeControl::new(socket))
    }

    fn diagnose_child_exit(&self, run_dir: &Path, status: io::Result<ExitStatus>) -> Ending {
        crate::agent::ending::diagnose_child_exit(VmmKind::GuesthouseVmm, run_dir, status)
    }

    fn snapshot_found(&self, run_dir: &Path) -> FoundProcess {
        crate::agent::ending::snapshot_found(VmmKind::GuesthouseVmm, run_dir)
    }

    fn diagnose_found_exit(&self, found: &FoundProcess, run_dir: &Path) -> Ending {
        crate::agent::ending::diagnose_found_exit(found, run_dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[test]
    fn native_control_handles_full_json_rpc_surface_over_unix_socket() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        #[derive(Default)]
        struct FakeVmmState {
            running: bool,
            level: u8,
            muted: bool,
            disc: Option<String>,
            locked: bool,
            ops: Vec<String>,
        }

        let state = Arc::new(Mutex::new(FakeVmmState {
            running: true,
            level: 80,
            muted: false,
            ..Default::default()
        }));
        let server_state = Arc::clone(&state);

        let server = thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(&line).unwrap();
                let op = req["op"].as_str().unwrap_or_default().to_string();
                let mut st = server_state.lock().unwrap();
                st.ops.push(op.clone());
                let reply = match op.as_str() {
                    "status" => json!({"ok": true, "running": st.running}),
                    "stop" => {
                        st.running = false;
                        json!({"ok": true})
                    }
                    "cont" => {
                        st.running = true;
                        json!({"ok": true})
                    }
                    "powerdown" | "reset" => json!({"ok": true}),
                    "send_key" => {
                        assert_eq!(req["qcode"], "spc");
                        json!({"ok": true})
                    }
                    "blockstats" => json!({"ok": true, "hd_wr_bytes": 123_456, "cd_rd_bytes": 789_012}),
                    "audio_mixer" => {
                        if let Some(lvl) = req["level"].as_u64() {
                            st.level = lvl as u8;
                        }
                        if let Some(m) = req["muted"].as_bool() {
                            st.muted = m;
                        }
                        json!({"ok": true, "level": st.level, "muted": st.muted})
                    }
                    "disc_change" => {
                        let force = req["force"].as_bool().unwrap_or(false);
                        if st.locked && !force {
                            json!({"ok": false, "locked": true, "error": "tray is locked"})
                        } else {
                            st.disc = req["path"].as_str().map(str::to_owned);
                            json!({"ok": true})
                        }
                    }
                    "disc_eject" => {
                        st.locked = false;
                        st.disc = None;
                        json!({"ok": true})
                    }
                    "quit" => {
                        // Simulate a VMM exiting cleanly before flushing a reply.
                        drop(st);
                        return;
                    }
                    other => json!({"ok": false, "error": format!("unknown op: {other}")}),
                };
                drop(st);
                let _ = writeln!(stream, "{reply}");
            }
        });

        let ctrl = NativeControl::new(sock);
        ctrl.ping().unwrap();
        assert_eq!(ctrl.is_running().unwrap(), Some(true));
        assert!(matches!(ctrl.stop().unwrap(), Stop::Held));
        assert_eq!(ctrl.is_running().unwrap(), Some(false));
        ctrl.cont().unwrap();
        assert_eq!(ctrl.is_running().unwrap(), Some(true));
        ctrl.powerdown().unwrap();
        ctrl.reset().unwrap();
        ctrl.send_key("spc").unwrap();
        assert_eq!(ctrl.bytes_written().unwrap(), Some(123_456));
        assert_eq!(ctrl.disc_bytes_read().unwrap(), Some(789_012));
        assert_eq!(ctrl.audio_mixer(None).unwrap(), Output::Mixer { level: 80, muted: false });
        assert_eq!(ctrl.audio_mixer(Some((45, true))).unwrap(), Output::Mixer { level: 45, muted: true });

        ctrl.change_disc(Some("/tmp/demo.iso"), false).unwrap();
        assert_eq!(state.lock().unwrap().disc.as_deref(), Some("/tmp/demo.iso"));
        state.lock().unwrap().locked = true;
        assert_eq!(ctrl.change_disc(None, false).unwrap_err(), DISC_LOCKED);
        ctrl.ask_guest_to_eject().unwrap();
        assert_eq!(state.lock().unwrap().disc, None);

        ctrl.quit().unwrap();
        server.join().unwrap();
        let ops = &state.lock().unwrap().ops;
        assert!(ops.contains(&"status".to_string()));
        assert!(ops.contains(&"stop".to_string()));
        assert!(ops.contains(&"cont".to_string()));
        assert!(ops.contains(&"powerdown".to_string()));
        assert!(ops.contains(&"reset".to_string()));
        assert!(ops.contains(&"send_key".to_string()));
        assert!(ops.contains(&"blockstats".to_string()));
        assert!(ops.contains(&"audio_mixer".to_string()));
        assert!(ops.contains(&"disc_change".to_string()));
        assert!(ops.contains(&"disc_eject".to_string()));
        assert!(ops.contains(&"quit".to_string()));
    }

    #[test]
    fn native_control_rechecks_status_when_stop_reply_is_lost() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                if idx == 0 {
                    assert_eq!(req["op"], "stop");
                    // Drop without replying to simulate lost stop response.
                } else {
                    assert_eq!(req["op"], "status");
                    writeln!(stream, r#"{{"ok":true,"running":false}}"#).unwrap();
                }
            }
        });

        let ctrl = NativeControl::new(sock);
        assert!(matches!(ctrl.stop().unwrap(), Stop::Held));
        server.join().unwrap();
    }

    #[test]
    fn native_control_propagates_explicit_error_responses() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            writeln!(stream, r#"{{"ok":false,"error":"backend busy"}}"#).unwrap();
        });

        let ctrl = NativeControl::new(sock);
        let err = ctrl.reset().unwrap_err();
        assert_eq!(err.to_string(), "backend busy");
        server.join().unwrap();
    }
}
