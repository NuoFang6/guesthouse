// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.0
//! QEMU VMM backend and QMP runtime control implementation.

use super::{FoundProcess, VmmBackend, VmmControl, VmmKind};
use crate::control::{self, Stop};
use crate::playback::Output;
use crate::state::Ending;
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

/// Runtime control backed by a QEMU QMP Unix socket (`<run_dir>/qmp.sock`).
#[derive(Debug, Clone)]
pub struct QemuControl {
    socket: PathBuf,
}

impl QemuControl {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl VmmControl for QemuControl {
    fn ping(&self) -> io::Result<()> {
        control::talk(&self.socket, None)
    }

    fn is_running(&self) -> io::Result<Option<bool>> {
        let answer = control::call(&self.socket, "query-status", None)?;
        Ok(answer["running"].as_bool())
    }

    fn stop(&self) -> io::Result<Stop> {
        control::stop(&self.socket)
    }

    fn cont(&self) -> io::Result<()> {
        control::talk(&self.socket, Some("cont"))
    }

    fn powerdown(&self) -> io::Result<()> {
        control::talk(&self.socket, Some("system_powerdown"))
    }

    fn reset(&self) -> io::Result<()> {
        control::talk(&self.socket, Some("system_reset"))
    }

    fn quit(&self) -> io::Result<()> {
        control::talk(&self.socket, Some("quit"))
    }

    fn send_key(&self, qcode: &str) -> io::Result<()> {
        control::send_key(&self.socket, qcode)
    }

    fn bytes_written(&self) -> io::Result<Option<u64>> {
        control::bytes_written(&self.socket)
    }

    fn disc_bytes_read(&self) -> io::Result<Option<u64>> {
        control::disc_bytes_read(&self.socket)
    }

    fn audio_mixer(&self, desired: Option<(u8, bool)>) -> Result<Output, String> {
        let mut qmp =
            control::Session::open(&self.socket).map_err(|_| "The VM sound output is unavailable.")?;
        let kosm_prop = |name| json!({"path": "/machine/peripheral/kosm-bus", "property": name});
        let kosm_get = |qmp: &mut control::Session, name| {
            qmp.call("qom-get", Some(kosm_prop(name))).map_err(|e| e.to_string())
        };
        if let Ok(mut level) = kosm_get(&mut qmp, "volume")
            && level.as_u64().and_then(|n| u8::try_from(n).ok()).is_some()
            && let Ok(mut muted) = kosm_get(&mut qmp, "muted")
            && muted.is_boolean()
        {
            if let Some((new_level, new_mute)) = desired {
                for (name, old, new) in [
                    ("volume", &mut level, Value::from(new_level)),
                    ("muted", &mut muted, Value::from(new_mute)),
                ] {
                    if *old != new {
                        let mut args = kosm_prop(name);
                        args["value"] = new;
                        qmp.call("qom-set", Some(args)).map_err(|e| e.to_string())?;
                        *old = kosm_get(&mut qmp, name)?;
                    }
                }
            }
            let level = level
                .as_u64()
                .and_then(|n| u8::try_from(n).ok())
                .ok_or("The VM reported an invalid volume.")?;
            let muted = muted.as_bool().ok_or("The VM reported an invalid mute state.")?;
            return Ok(Output::Mixer { level, muted });
        }
        let property = |name| json!({"path": "/audiodevs/sound", "property": name});
        let get = |qmp: &mut control::Session, name| {
            qmp.call("qom-get", Some(property(name))).map_err(|e| e.to_string())
        };
        let mut level = match get(&mut qmp, "output-volume") {
            Ok(value) => value,
            Err(e) if e.contains("output-volume") && get(&mut qmp, "type")? == "audio-coreaudio" => {
                return Ok(Output::LegacyCoreAudio);
            }
            Err(_) => return Err("This VM has no adjustable playback output.".into()),
        };
        let mut muted = get(&mut qmp, "output-muted")?;
        if let Some((new_level, new_mute)) = desired {
            for (name, old, new) in [
                ("output-volume", &mut level, Value::from(new_level)),
                ("output-muted", &mut muted, Value::from(new_mute)),
            ] {
                if *old != new {
                    let mut args = property(name);
                    args["value"] = new;
                    qmp.call("qom-set", Some(args)).map_err(|e| e.to_string())?;
                    *old = get(&mut qmp, name)?;
                }
            }
        }
        let level =
            level.as_u64().and_then(|n| u8::try_from(n).ok()).ok_or("The VM reported an invalid volume.")?;
        let muted = muted.as_bool().ok_or("The VM reported an invalid mute state.")?;
        Ok(Output::Mixer { level, muted })
    }

    fn change_disc(&self, path: Option<&str>, force: bool) -> Result<(), String> {
        let mut session = control::Session::open(&self.socket)
            .map_err(|error| format!("The disc drive is not ready: {error}"))?;
        session.change_disc(path, force)
    }

    fn ask_guest_to_eject(&self) -> Result<(), String> {
        let mut session = control::Session::open(&self.socket)
            .map_err(|error| format!("The disc drive is not ready: {error}"))?;
        session.ask_guest_to_eject()
    }
}

/// QEMU hypervisor backend implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct QemuBackend;

impl VmmBackend for QemuBackend {
    fn kind(&self) -> VmmKind {
        VmmKind::Qemu
    }

    fn control(&self, run_dir: &Path) -> Box<dyn VmmControl> {
        Box::new(QemuControl::new(self.control_socket_path(run_dir)))
    }

    fn control_for_socket(&self, socket: PathBuf) -> Box<dyn VmmControl> {
        Box::new(QemuControl::new(socket))
    }

    fn diagnose_child_exit(&self, run_dir: &Path, status: io::Result<ExitStatus>) -> Ending {
        crate::agent::ending::diagnose_child_exit(VmmKind::Qemu, run_dir, status)
    }

    fn snapshot_found(&self, run_dir: &Path) -> FoundProcess {
        crate::agent::ending::snapshot_found(VmmKind::Qemu, run_dir)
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
    use std::thread;

    fn spawn_qmp_server(
        socket: &Path,
        handler: impl Fn(&str, &Value) -> Value + Send + 'static,
    ) -> thread::JoinHandle<Vec<String>> {
        let listener = UnixListener::bind(socket).unwrap();
        thread::spawn(move || {
            let mut seen = Vec::new();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                writeln!(stream, r#"{{"QMP":{{"version":{{}},"capabilities":[]}}}}"#).unwrap();
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                writeln!(stream, r#"{{"return":{{}}}}"#).unwrap();
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let req: Value = serde_json::from_str(&line).unwrap();
                    let cmd = req["execute"].as_str().unwrap_or_default().to_string();
                    seen.push(cmd.clone());
                    let reply = handler(&cmd, &req["arguments"]);
                    let _ = writeln!(stream, "{reply}");
                    if cmd == "quit" {
                        return seen;
                    }
                }
            }
            seen
        })
    }

    #[test]
    fn qemu_control_forwards_runtime_ops_and_audio_mixer() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("qmp.sock");
        let server = spawn_qmp_server(&sock, |cmd, args| match cmd {
            "query-status" => json!({"return": {"running": true, "status": "running"}}),
            "query-blockstats" => json!({"return": [
                {"device": "hd", "stats": {"wr_bytes": 4096}},
                {"device": "cd", "stats": {"rd_bytes": 8192}},
            ]}),
            "qom-get" => match args["property"].as_str() {
                Some("output-volume") => json!({"return": 75}),
                Some("output-muted") => json!({"return": false}),
                _ => json!({"error": {"class": "GenericError", "desc": "unknown"}}),
            },
            "qom-set" => json!({"return": {}}),
            _ => json!({"return": {}}),
        });

        let ctrl = QemuControl::new(sock);
        ctrl.ping().unwrap();
        assert_eq!(ctrl.is_running().unwrap(), Some(true));
        assert!(matches!(ctrl.stop().unwrap(), Stop::Held));
        ctrl.cont().unwrap();
        ctrl.powerdown().unwrap();
        ctrl.reset().unwrap();
        ctrl.send_key("spc").unwrap();
        assert_eq!(ctrl.bytes_written().unwrap(), Some(4096));
        assert_eq!(ctrl.disc_bytes_read().unwrap(), Some(8192));
        assert_eq!(ctrl.audio_mixer(None).unwrap(), Output::Mixer { level: 75, muted: false });
        ctrl.quit().unwrap();

        let cmds = server.join().unwrap();
        assert!(cmds.contains(&"query-status".to_string()));
        assert!(cmds.contains(&"stop".to_string()));
        assert!(cmds.contains(&"cont".to_string()));
        assert!(cmds.contains(&"system_powerdown".to_string()));
        assert!(cmds.contains(&"system_reset".to_string()));
        assert!(cmds.contains(&"send-key".to_string()));
        assert!(cmds.contains(&"query-blockstats".to_string()));
        assert!(cmds.contains(&"qom-get".to_string()));
        assert!(cmds.contains(&"quit".to_string()));
    }

    #[test]
    fn qemu_control_detects_legacy_coreaudio_mixer() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("qmp.sock");
        let server = spawn_qmp_server(&sock, |cmd, args| match cmd {
            "qom-get" if args["property"] == "output-volume" => {
                json!({"error": {"class": "GenericError", "desc": "Property 'output-volume' not found"}})
            }
            "qom-get" if args["property"] == "type" => json!({"return": "audio-coreaudio"}),
            _ => json!({"return": {}}),
        });

        let ctrl = QemuControl::new(sock);
        assert_eq!(ctrl.audio_mixer(None).unwrap(), Output::LegacyCoreAudio);
        ctrl.quit().unwrap();
        let _ = server.join().unwrap();
    }

    #[test]
    fn qemu_control_uses_kosm_bus_audio_mixer_when_present() {
        use std::sync::{Arc, Mutex};
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("qmp.sock");
        let state = Arc::new(Mutex::new((204u8, false)));
        let st = Arc::clone(&state);
        let server = spawn_qmp_server(&sock, move |cmd, args| match cmd {
            "qom-get" if args["path"] == "/machine/peripheral/kosm-bus" => {
                let (vol, muted) = *st.lock().unwrap();
                match args["property"].as_str() {
                    Some("volume") => json!({"return": vol}),
                    Some("muted") => json!({"return": muted}),
                    _ => json!({"error": {"class": "GenericError", "desc": "unknown"}}),
                }
            }
            "qom-set" if args["path"] == "/machine/peripheral/kosm-bus" => {
                let mut g = st.lock().unwrap();
                match args["property"].as_str() {
                    Some("volume") => g.0 = args["value"].as_u64().unwrap() as u8,
                    Some("muted") => g.1 = args["value"].as_bool().unwrap(),
                    _ => {}
                }
                json!({"return": {}})
            }
            _ => json!({"error": {"class": "GenericError", "desc": "not found"}}),
        });

        let ctrl = QemuControl::new(sock);
        assert_eq!(ctrl.audio_mixer(None).unwrap(), Output::Mixer { level: 204, muted: false });
        assert_eq!(ctrl.audio_mixer(Some((128, true))).unwrap(), Output::Mixer { level: 128, muted: true });
        ctrl.quit().unwrap();
        let _ = server.join().unwrap();
    }
}
