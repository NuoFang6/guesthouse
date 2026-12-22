// SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
//! Headless stdio screen & input server for `guesthouse-vm mcp-screen MACHINE`.
//!
//! Captures screenshots on explicit `screenshot` RPCs via sibling `guesthouse-frame-snap` over
//! `rmframes`, and dispatches keyboard/pointer actions via native `vmm.sock` `send_input`.

use crate::cli::Problem;
use crate::cli::ops;
use crate::link::{HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, connect_long};
use crate::store::{self, Machine};
use crate::vmm;
use guesthouse_basics::capped_line::read_capped_line;
use guesthouse_mcp_core::encode::{EncodeOptions, FrameView, PixelFormat, encode_screenshot};
use guesthouse_mcp_core::keys::{CoordSpace, EvdevStep, InputAction, to_evdev};
use guesthouse_mcp_core::wire::{
    CapturedFrame, ClipboardAsk, InputAsk, LocalScreenBackend, ResizeAsk, RpcError, ScreenshotAsk,
    serve_stdio,
};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const SNAP_HELPER: &str = "guesthouse-frame-snap";
const RMFS_MAGIC: u32 = 0x5346_4D52;
const MAX_VMM_REPLY_BYTES: usize = 64 * 1024;
/// Inter-event delay after pointer state changes on native `vmm.sock`, matching QMP timing so
/// rapid clicks/drags never collapse press and release within a single guest poll interval.
const NATIVE_POINTER_GAP_MS: u64 = 15;
/// Inter-event delay after keyboard state changes on native `vmm.sock`, matching QMP timing.
const NATIVE_KEY_EVENT_MS: u64 = 12;

pub(super) fn run(machines: &Path, machine: &Machine) -> Result<(), Problem> {
    if !machine.allow_mcp {
        return Err(Problem::Failed(format!(
            "MCP control is off for '{}'. Enable \"Allow MCP control\" in Guesthouse.",
            machine.name
        )));
    }
    let st = ops::status_state_label(machines, machine);
    if !st.state.eq_ignore_ascii_case("running") {
        return Err(Problem::Failed(format!("{} is {}, not running.", machine.name, st.state)));
    }
    let run_dir = store::run_folder(machines, &machine.id);
    // `vmm.sock` supports concurrent multi-client sessions directly.
    let control_socket = run_dir.join(vmm::NATIVE_CONTROL_SOCKET);
    let frames_service =
        machine.frames.clone().or_else(|| machine.launch.as_ref().map(|l| l.frame_name.clone()));
    let (width, height) = initial_dimensions(machine);
    let mut backend = MacScreenBackend {
        run_dir,
        control_socket,
        clipboard: machine.clipboard.clone(),
        frames_service,
        snap_helper: find_snap_helper(),
        width,
        height,
    };
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_stdio(&mut backend, stdin.lock(), stdout.lock())?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
enum NativeInputStep {
    Send(Vec<Value>),
    Sleep(u64),
}

struct MacScreenBackend {
    run_dir: PathBuf,
    control_socket: PathBuf,
    clipboard: Option<String>,
    frames_service: Option<String>,
    snap_helper: Option<PathBuf>,
    width: u32,
    height: u32,
}

impl MacScreenBackend {
    fn snap_rmframes(&mut self, req: &ScreenshotAsk, start: Instant) -> Result<CapturedFrame, String> {
        let helper = self.snap_helper.as_ref().ok_or("guesthouse-frame-snap not found")?;
        let service = self.frames_service.as_deref().ok_or("no rmframes service")?;
        let out = self.run_dir.join(format!("mcp-snap-{}.raw", std::process::id()));
        let status = crate::environment::Child::Tool
            .command(helper)
            .arg(service)
            .arg(&out)
            .arg("1500")
            .status()
            .map_err(|e| format!("run {}: {e}", helper.display()))?;
        let raw = fs::read(&out);
        let _ = fs::remove_file(&out);
        if !status.success() {
            return Err(format!("{SNAP_HELPER} exited with {status}"));
        }
        let raw = raw.map_err(|e| format!("read snap file: {e}"))?;
        let (width, height, stride, fmt, pixels) = parse_rmfs(&raw)?;
        self.width = width;
        self.height = height;
        let opts = EncodeOptions { format: &req.format, quality: req.quality, max_width: req.max_width };
        let image = encode_screenshot(FrameView { pixels, width, height, stride, format: fmt }, opts)?;
        Ok(CapturedFrame {
            image,
            frame_number: None,
            capture_us: Some(u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)),
        })
    }
}

impl LocalScreenBackend for MacScreenBackend {
    fn connect(&mut self, _req: &Value) -> Result<Value, RpcError> {
        Ok(json!({
            "width": self.width,
            "height": self.height,
            "backend": "rmframes+vmm",
        }))
    }

    fn screenshot(&mut self, req: ScreenshotAsk) -> Result<CapturedFrame, RpcError> {
        let start = Instant::now();
        self.snap_rmframes(&req, start)
            .map_err(|e| RpcError::transport(format!("native VMM screenshot failed: {e}")))
    }

    fn input(&mut self, req: InputAsk) -> Result<usize, RpcError> {
        let steps = evdev_to_native_steps(&req.actions, req.coord_space, self.width, self.height)
            .map_err(RpcError::invalid)?;
        send_native_steps(&self.control_socket, &steps)
    }

    fn resize(&mut self, req: ResizeAsk) -> Result<(u32, u32), RpcError> {
        self.width = req.width.max(1);
        self.height = req.height.max(1);
        Ok((self.width, self.height))
    }

    fn clipboard(&mut self, req: ClipboardAsk) -> Result<(), RpcError> {
        if req.action != "set" {
            return Err(RpcError::unsupported("only clipboard set is supported on Mac local backend"));
        }
        let sock = self
            .clipboard
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| RpcError::unsupported("clipboard socket is not available"))?;
        let mut stream = UnixStream::connect(sock)
            .map_err(|e| RpcError::transport(format!("connect clipboard socket: {e}")))?;
        let line = format!("{}\n", json!({ "text": req.text }));
        stream
            .write_all(line.as_bytes())
            .map_err(|e| RpcError::transport(format!("write clipboard: {e}")))?;
        Ok(())
    }

    fn status(&mut self) -> Result<Value, RpcError> {
        Ok(json!({
            "connected": true,
            "width": self.width,
            "height": self.height,
        }))
    }
}

/// Translates MCP [`InputAction`]s into native `vmm.sock` `send_input` steps via
/// `shared/mcp/src/keys.rs::to_evdev`, preserving inter-event timing delays.
fn evdev_to_native_steps(
    actions: &[InputAction],
    space: CoordSpace,
    width: u32,
    height: u32,
) -> Result<Vec<NativeInputStep>, String> {
    let evdev_steps = to_evdev(actions, space, width, height)?;
    let w = f64::from(width.max(1));
    let h = f64::from(height.max(1));
    let mut out = Vec::with_capacity(evdev_steps.len() * 2);

    for step in evdev_steps {
        match step {
            EvdevStep::Sleep(ms) => out.push(NativeInputStep::Sleep(ms)),
            EvdevStep::Input(ev) => {
                let line = ev.line();
                let mut parts = line.split_ascii_whitespace();
                match parts.next() {
                    Some("m") => {
                        let px: f64 = parts
                            .next()
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid evdev move X coordinate")?;
                        let py: f64 = parts
                            .next()
                            .and_then(|s| s.parse().ok())
                            .ok_or("invalid evdev move Y coordinate")?;
                        let ax = ((px / w).clamp(0.0, 1.0) * 32767.0).round() as i32;
                        let ay = ((py / h).clamp(0.0, 1.0) * 32767.0).round() as i32;
                        out.push(NativeInputStep::Send(vec![
                            json!({"kind": "abs", "code": 0, "value": ax}),
                            json!({"kind": "abs", "code": 1, "value": ay}),
                            json!({"kind": "sync"}),
                        ]));
                        out.push(NativeInputStep::Sleep(NATIVE_POINTER_GAP_MS));
                    }
                    Some("b") => {
                        let code: u32 =
                            parts.next().and_then(|s| s.parse().ok()).ok_or("invalid evdev button code")?;
                        let down = parts.next() == Some("1");
                        out.push(NativeInputStep::Send(vec![
                            json!({"kind": "btn", "code": code, "down": down}),
                            json!({"kind": "sync"}),
                        ]));
                        out.push(NativeInputStep::Sleep(NATIVE_POINTER_GAP_MS));
                    }
                    Some("k") => {
                        let code: u32 =
                            parts.next().and_then(|s| s.parse().ok()).ok_or("invalid evdev key code")?;
                        let down = parts.next() == Some("1");
                        out.push(NativeInputStep::Send(vec![
                            json!({"kind": "key", "code": code, "down": down}),
                            json!({"kind": "sync"}),
                        ]));
                        out.push(NativeInputStep::Sleep(NATIVE_KEY_EVENT_MS));
                    }
                    Some("a") => {
                        let axis: u32 =
                            parts.next().and_then(|s| s.parse().ok()).ok_or("invalid evdev wheel axis")?;
                        let steps: i32 =
                            parts.next().and_then(|s| s.parse().ok()).ok_or("invalid evdev wheel steps")?;
                        // `to_evdev` uses positive vertical = down; Kosm-Input vertical wheel uses +up / -down.
                        let value = if axis == 0 { steps.saturating_neg() } else { steps };
                        out.push(NativeInputStep::Send(vec![
                            json!({"kind": "wheel", "code": axis, "value": value}),
                            json!({"kind": "sync"}),
                        ]));
                        out.push(NativeInputStep::Sleep(NATIVE_POINTER_GAP_MS));
                    }
                    _ => return Err(format!("unexpected evdev input line '{line}'")),
                }
            }
        }
    }
    Ok(out)
}

fn send_native_steps(socket: &Path, steps: &[NativeInputStep]) -> Result<usize, RpcError> {
    let failed = |e: io::Error| RpcError::transport(format!("vmm.sock send_input failed: {e}"));
    let mut stream = connect_long(socket).map_err(failed)?;
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).map_err(failed)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(failed)?;
    let mut reader = BufReader::new(stream.try_clone().map_err(failed)?);

    for step in steps {
        match step {
            NativeInputStep::Send(events) => {
                let line = format!("{}\n", json!({ "op": "send_input", "events": events }));
                stream.write_all(line.as_bytes()).map_err(failed)?;
                stream.flush().map_err(failed)?;
                let raw = read_capped_line(&mut reader, MAX_VMM_REPLY_BYTES)
                    .map_err(failed)?
                    .ok_or_else(|| RpcError::transport("guesthouse-vmm closed vmm.sock during send_input"))?;
                let reply: Value = serde_json::from_str(&raw)
                    .map_err(|e| RpcError::transport(format!("invalid vmm.sock send_input reply: {e}")))?;
                if reply["ok"].as_bool() != Some(true) {
                    let msg = reply["error"].as_str().unwrap_or("guesthouse-vmm refused send_input");
                    return Err(RpcError::transport(format!("vmm.sock send_input error: {msg}")));
                }
            }
            NativeInputStep::Sleep(ms) => thread::sleep(Duration::from_millis(*ms)),
        }
    }
    Ok(steps.len())
}

fn find_snap_helper() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [dir.join(SNAP_HELPER), dir.parent()?.join("Helpers").join(SNAP_HELPER)]
        .into_iter()
        .chain(
            (!crate::environment::isolated())
                .then(|| PathBuf::from("/Applications/Guesthouse.app/Contents/Helpers").join(SNAP_HELPER)),
        )
        .find(|candidate| candidate.is_file())
}

fn initial_dimensions(machine: &Machine) -> (u32, u32) {
    machine
        .modes
        .first()
        .and_then(|m| {
            let (wh, _) = m.split_once('@').unwrap_or((m, ""));
            let (w, h) = wh.split_once('x')?;
            Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
        })
        .unwrap_or((1920, 1080))
}

fn parse_rmfs(raw: &[u8]) -> Result<(u32, u32, usize, PixelFormat, &[u8]), String> {
    if raw.len() < 20 {
        return Err("truncated rmframes snapshot".into());
    }
    let u32_at = |off: usize| u32::from_le_bytes(raw[off..off + 4].try_into().unwrap());
    if u32_at(0) != RMFS_MAGIC {
        return Err("invalid rmframes snapshot magic".into());
    }
    let width = u32_at(4);
    let height = u32_at(8);
    let stride = u32_at(12) as usize;
    let fmt = match u32_at(16) {
        0 => PixelFormat::Bgra8,
        1 => PixelFormat::Rgba16F,
        other => return Err(format!("unsupported rmframes snapshot format {other}")),
    };
    let need = stride.checked_mul(height as usize).ok_or("snapshot size overflow")?;
    if raw.len() - 20 < need {
        return Err("truncated rmframes pixel body".into());
    }
    Ok((width, height, stride, fmt, &raw[20..20 + need]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_mcp_core::keys::MouseButton;
    use std::io::BufRead;
    use std::os::unix::net::UnixListener;

    #[test]
    fn parses_rmfs_header_and_body() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&RMFS_MAGIC.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&8u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&[1, 2, 3, 255, 4, 5, 6, 255]);
        let (w, h, stride, fmt, px) = parse_rmfs(&buf).unwrap();
        assert_eq!((w, h, stride, fmt), (2, 1, 8, PixelFormat::Bgra8));
        assert_eq!(px.len(), 8);
    }

    #[test]
    fn translates_mcp_actions_to_native_vmm_send_input_steps_with_delays() {
        let steps = evdev_to_native_steps(
            &[
                InputAction::Click { x: Some(0.5), y: Some(0.25), button: MouseButton::Right },
                InputAction::Scroll { dx: 2.0, dy: 3.0 },
                InputAction::Hotkey { keys: vec!["ctrl".into(), "c".into()] },
                InputAction::WaitMs { ms: 25 },
            ],
            CoordSpace::Normalized,
            1000,
            800,
        )
        .unwrap();

        // Click -> abs move (16384, 8192) + 15ms, btn 273 down + 15ms, btn 273 up + 15ms.
        assert_eq!(
            steps[0],
            NativeInputStep::Send(vec![
                json!({"kind": "abs", "code": 0, "value": 16384}),
                json!({"kind": "abs", "code": 1, "value": 8192}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(steps[1], NativeInputStep::Sleep(NATIVE_POINTER_GAP_MS));
        assert_eq!(
            steps[2],
            NativeInputStep::Send(vec![
                json!({"kind": "btn", "code": 273, "down": true}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(steps[3], NativeInputStep::Sleep(NATIVE_POINTER_GAP_MS));
        assert_eq!(
            steps[4],
            NativeInputStep::Send(vec![
                json!({"kind": "btn", "code": 273, "down": false}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(steps[5], NativeInputStep::Sleep(NATIVE_POINTER_GAP_MS));

        // Scroll dx=+2 (horiz right -> +2), dy=+3 (vert down -> -3 in Kosm-Input).
        assert_eq!(
            steps[6],
            NativeInputStep::Send(vec![
                json!({"kind": "wheel", "code": 1, "value": 2}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(
            steps[8],
            NativeInputStep::Send(vec![
                json!({"kind": "wheel", "code": 0, "value": -3}),
                json!({"kind": "sync"}),
            ])
        );

        // Hotkey ctrl (29) + c (46): down 29, down 46, up 46, up 29, each followed by 12ms.
        assert_eq!(
            steps[10],
            NativeInputStep::Send(vec![
                json!({"kind": "key", "code": 29, "down": true}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(steps[11], NativeInputStep::Sleep(NATIVE_KEY_EVENT_MS));
        assert_eq!(
            steps[12],
            NativeInputStep::Send(vec![
                json!({"kind": "key", "code": 46, "down": true}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(
            steps[14],
            NativeInputStep::Send(vec![
                json!({"kind": "key", "code": 46, "down": false}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(
            steps[16],
            NativeInputStep::Send(vec![
                json!({"kind": "key", "code": 29, "down": false}),
                json!({"kind": "sync"}),
            ])
        );
        assert_eq!(steps[18], NativeInputStep::Sleep(25));
    }

    #[test]
    fn native_backend_sends_send_input_over_vmm_sock_and_does_not_fallback_to_qmp_screenshot() {
        let dir = tempfile::tempdir_in("/tmp").unwrap();
        let sock = dir.path().join("vmm.sock");
        let listener = UnixListener::bind(&sock).unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut received = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    break;
                }
                let val: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(val["op"], "send_input");
                received.push(val);
                stream.write_all(b"{\"ok\":true}\n").unwrap();
                stream.flush().unwrap();
            }
            received
        });

        let mut backend = MacScreenBackend {
            run_dir: dir.path().to_path_buf(),
            control_socket: sock,
            clipboard: None,
            frames_service: None,
            snap_helper: None,
            width: 1280,
            height: 800,
        };

        // Screenshot on GuesthouseVmm must return a clear error without trying QMP screendump.
        let shot_err = match backend.screenshot(ScreenshotAsk {
            format: "png".into(),
            quality: 85,
            max_width: None,
            out_path: None,
        }) {
            Err(err) => err,
            Ok(_) => panic!("expected screenshot error when guesthouse-frame-snap is absent"),
        };
        assert!(
            shot_err.message.contains("native VMM screenshot failed"),
            "unexpected screenshot error: {}",
            shot_err.message
        );

        let count = backend
            .input(InputAsk {
                actions: vec![InputAction::Key { key: "enter".into() }],
                coord_space: CoordSpace::Pixels,
            })
            .unwrap();
        assert_eq!(count, 4); // key down, sleep, key up, sleep

        let received = server.join().unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0]["events"][0], json!({"kind": "key", "code": 28, "down": true}));
        assert_eq!(received[1]["events"][0], json!({"kind": "key", "code": 28, "down": false}));
    }
}
