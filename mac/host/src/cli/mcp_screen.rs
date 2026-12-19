// SPDX-License-Identifier: GPL-2.0-or-later
//! Headless stdio screen & input server for `guesthouse-vm mcp-screen MACHINE`.
//!
//! Captures screenshots on explicit `screenshot` RPCs via sibling `guesthouse-frame-snap` over
//! `rmframes` (or falls back to QMP `screendump` PPM), and dispatches keyboard/pointer actions via
//! QMP `input-send-event` on `qmp.sock`.

use crate::cli::Problem;
use crate::cli::ops;
use crate::control;
use crate::store::{self, Machine};
use guesthouse_mcp_core::encode::{EncodeOptions, FrameView, PixelFormat, encode_screenshot};
use guesthouse_mcp_core::keys::{QmpStep, to_qmp};
use guesthouse_mcp_core::wire::{
    CapturedFrame, ClipboardAsk, InputAsk, LocalScreenBackend, ResizeAsk, RpcError, ScreenshotAsk,
    serve_stdio,
};
use serde_json::{Value, json};
use std::fs;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

const SNAP_HELPER: &str = "guesthouse-frame-snap";
const RMFS_MAGIC: u32 = 0x5346_4D52;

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
    if crate::vmm::detect_kind(&run_dir) == crate::vmm::VmmKind::GuesthouseVmm {
        return Err(Problem::Failed(
            "MCP screen control requires QEMU. Stop the machine and set vmm to qemu (or auto with allow-mcp enabled)."
                .into(),
        ));
    }
    // A machine the agent starts: its control socket, which the agent only visits. Its input socket
    // (`machine.qmp`) is held by the machine's window, and QEMU takes one client per socket, so a
    // second client there is refused (2026-12-06). A machine run by hand: what its file names.
    let qmp = machine
        .launch
        .as_ref()
        .map(|_| crate::vmm::control_socket_for_run_dir(&run_dir))
        .or_else(|| machine.qmp.as_deref().map(PathBuf::from))
        .unwrap_or_else(|| crate::vmm::control_socket_for_run_dir(&run_dir));
    let frames_service =
        machine.frames.clone().or_else(|| machine.launch.as_ref().map(|l| l.frame_name.clone()));
    let (width, height) = initial_dimensions(machine);
    let mut backend = MacScreenBackend {
        run_dir,
        qmp,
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

struct MacScreenBackend {
    run_dir: PathBuf,
    qmp: PathBuf,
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

    fn snap_qmp(&mut self, req: &ScreenshotAsk, start: Instant) -> Result<CapturedFrame, RpcError> {
        let ppm_path = self.run_dir.join(format!("mcp-screendump-{}.ppm", std::process::id()));
        control::call(&self.qmp, "screendump", Some(json!({ "filename": ppm_path })))
            .map_err(|e| RpcError::transport(format!("QMP screendump failed: {e}")))?;
        let raw = fs::read(&ppm_path);
        let _ = fs::remove_file(&ppm_path);
        let raw = raw.map_err(|e| RpcError::transport(format!("read QMP screendump: {e}")))?;
        let (rgba, width, height) = parse_ppm_p6(&raw).map_err(RpcError::transport)?;
        self.width = width;
        self.height = height;
        let opts = EncodeOptions { format: &req.format, quality: req.quality, max_width: req.max_width };
        let image = encode_screenshot(
            FrameView {
                pixels: &rgba,
                width,
                height,
                stride: width as usize * 4,
                format: PixelFormat::Rgba8,
            },
            opts,
        )
        .map_err(RpcError::transport)?;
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
            "backend": if self.snap_helper.is_some() && self.frames_service.is_some() {
                "rmframes"
            } else {
                "qmp"
            },
        }))
    }

    fn screenshot(&mut self, req: ScreenshotAsk) -> Result<CapturedFrame, RpcError> {
        let start = Instant::now();
        if self.snap_helper.is_some()
            && self.frames_service.is_some()
            && let Ok(frame) = self.snap_rmframes(&req, start)
        {
            return Ok(frame);
        }
        self.snap_qmp(&req, start)
    }

    fn input(&mut self, req: InputAsk) -> Result<usize, RpcError> {
        let steps =
            to_qmp(&req.actions, req.coord_space, self.width, self.height).map_err(RpcError::invalid)?;
        // One conversation for the whole request: the pointer's states go as calls of their own,
        // and a new connection for each can find QEMU not yet listening again.
        let failed = |e: std::io::Error| RpcError::transport(format!("QMP input-send-event failed: {e}"));
        let mut qmp = control::Session::open(&self.qmp).map_err(failed)?;
        for step in &steps {
            match step {
                QmpStep::Events(events) => {
                    qmp.call("input-send-event", Some(json!({ "events": events }))).map_err(failed)?;
                }
                QmpStep::Sleep(ms) => thread::sleep(Duration::from_millis(*ms)),
            }
        }
        Ok(steps.len())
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

fn parse_ppm_p6(bytes: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    if !bytes.starts_with(b"P6") {
        return Err("screendump is not P6 PPM".into());
    }
    let mut tokens: [u32; 3] = [0; 3];
    let mut found = 0;
    let mut i = 2;
    while found < 3 && i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let word = std::str::from_utf8(&bytes[start..i]).map_err(|_| "bad PPM header".to_owned())?;
        tokens[found] = word.parse::<u32>().map_err(|_| "bad PPM number".to_owned())?;
        found += 1;
    }
    if found != 3 || i >= bytes.len() || tokens[0] == 0 || tokens[1] == 0 || tokens[2] != 255 {
        return Err("unsupported PPM header".into());
    }
    let body = &bytes[i + 1..];
    let pixels = usize::try_from(tokens[0])
        .ok()
        .and_then(|w| w.checked_mul(tokens[1] as usize))
        .ok_or_else(|| "PPM image too large".to_owned())?;
    let need = pixels.checked_mul(3).ok_or_else(|| "PPM byte size overflow".to_owned())?;
    if body.len() < need {
        return Err("truncated PPM body".into());
    }
    let mut rgba = Vec::with_capacity(pixels * 4);
    for chunk in body[..need].as_chunks::<3>().0 {
        rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
    }
    Ok((rgba, tokens[0], tokens[1]))
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
