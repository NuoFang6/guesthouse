//! Headless stdio screen & input server for `guesthouse-vm mcp-screen MACHINE`.
//!
//! Reads a single frame on explicit `screenshot` RPC from `frames.sock` (`wants_memory = true`) or
//! falls back to QMP `screendump` PPM when `frames.sock` is unavailable (e.g., plain/AMD/Intel
//! setups before framebuffer handoff). Dispatches MCP input actions to `forwarded-input.sock`
//! (evdev lines) or QMP `input-send-event`.

use super::mcp_forwarded::{ForwardedScreen, NoFrame};
use super::mcp_frames::{FrameClient, GrabError, RawFrame};
use super::mcp_guest;
use super::mcp_pointer::Pointer;
use crate::context::Context;
use crate::failure::{Failure, Result};
use crate::forwarded_input::ForwardedInput;
use crate::machine::{Kind, Machine};
use crate::monitor::Command as Qmp;
use crate::slots;
use crate::tasks::{State, status};
use crate::vm_args::FORWARDED_INPUT_SOCKET;
use guesthouse_daemon::slot::Slot;
use guesthouse_frames_core::input::Input;
use guesthouse_mcp_core::encode::{EncodeOptions, FrameView, PixelFormat, encode_screenshot};
use guesthouse_mcp_core::keys::{CoordSpace, EvdevStep, InputAction, QmpStep, to_evdev, to_qmp};
use guesthouse_mcp_core::wire::{
    CapturedFrame, ClipboardAsk, InputAsk, LocalScreenBackend, ResizeAsk, RpcError, ScreenshotAsk,
    serve_stdio,
};
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

const MCP_PPM_FILE: &str = "mcp-screendump.ppm";
/// How long a frame is waited for before the screen is taken to be still.
const STILL_SCREEN_WAIT: Duration = Duration::from_millis(250);
const NUDGE_HOLD: Duration = Duration::from_millis(60);
/// How many times a screenshot connects to the frame socket before it gives up on it.
const FRAME_TRIES: usize = 3;

pub(super) fn run(context: &Context, machine: &Machine) -> Result<()> {
    if !machine.allow_mcp {
        return Err(Failure(format!(
            "MCP control is off for '{}'. Enable \"Allow MCP control\" in Guesthouse.",
            machine.name
        )));
    }
    let found = status(context, machine);
    let Some(slot) = found.slot else {
        return Err(Failure(format!("{} is not running.", machine.name)));
    };
    crate::pause::refuse(found.state)?;
    if found.state != State::Running {
        return Err(Failure(format!(
            "{} is {}, not running.",
            machine.name,
            found.state.name().to_lowercase()
        )));
    }
    let slot = slots::number(slot);
    let mut backend = LinuxScreenBackend::new(context, machine, slot);
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve_stdio(&mut backend, stdin.lock(), stdout.lock())?;
    Ok(())
}

struct LinuxScreenBackend<'a> {
    context: &'a Context,
    machine: &'a Machine,
    slot: Slot,
    frames: Option<FrameClient>,
    shown: Option<ForwardedScreen>,
    forwarded: Option<ForwardedInput>,
    pointer: Pointer,
    width: u32,
    height: u32,
}

impl<'a> LinuxScreenBackend<'a> {
    fn new(context: &'a Context, machine: &'a Machine, slot: Slot) -> Self {
        let (width, height) = parse_dimensions(&machine.screen).unwrap_or((1920, 1080));
        let run = context.run_folder(Some(slot));
        let frames = FrameClient::connect(&run);
        let forwarded = ForwardedInput::connect(&run.join(FORWARDED_INPUT_SOCKET)).ok();
        let pointer = Pointer::of(&run);
        Self { context, machine, slot, frames, shown: None, forwarded, pointer, width, height }
    }

    fn captured(
        &mut self,
        raw: &RawFrame,
        req: &ScreenshotAsk,
        start: Instant,
    ) -> std::result::Result<CapturedFrame, RpcError> {
        (self.width, self.height) = (raw.width, raw.height);
        encode(raw, req, start)
    }

    fn send_qmp(&self, actions: &[InputAction], space: CoordSpace) -> std::result::Result<usize, RpcError> {
        let steps = to_qmp(actions, space, self.width, self.height).map_err(RpcError::invalid)?;
        for step in &steps {
            match step {
                QmpStep::Events(events) => {
                    let cmd = Qmp::new("input-send-event", json!({"events": events}));
                    let ans = self
                        .context
                        .ask_monitor(Some(self.slot), &cmd)
                        .ok_or_else(|| RpcError::transport("QMP input-send-event did not answer"))?;
                    if let Some(err) = ans.get("error") {
                        return Err(RpcError::transport(format!(
                            "QMP input-send-event failed: {}",
                            guesthouse_basics::json_text::compact(err)
                        )));
                    }
                }
                QmpStep::Sleep(ms) => thread::sleep(Duration::from_millis(*ms)),
            }
        }
        Ok(steps.len())
    }

    /// Waits for the newest frame of the frame socket. A screen that sends none for a moment is taken to be
    /// still, and the guest is made to draw: a viewer that has just come is sent nothing unless
    /// the one before it left the newest picture behind.
    fn framed(&mut self) -> Option<std::result::Result<(), GrabError>> {
        let waited = self.frames.as_mut()?.grab_within(STILL_SCREEN_WAIT).map(drop);
        if matches!(waited, Err(GrabError::Transient)) && self.frames.as_ref()?.has_ring() {
            // Each place is held for a frame's time: aside and back at once is no move at all to
            // whoever draws the pointer (seen: no frame came of it most times).
            for step in self.pointer.nudge(self.width, self.height) {
                let _ = self.send_qmp(&[step], CoordSpace::Pixels);
                thread::sleep(NUDGE_HOLD);
            }
        }
        Some(self.frames.as_mut()?.grab().map(drop))
    }

    /// The session's input port of a guest on the forwarded card, connected again if it closed.
    fn find_forwarded(&mut self) {
        if self.forwarded.as_ref().is_some_and(|f| !f.alive()) {
            self.forwarded = None;
        }
        if self.forwarded.is_none() {
            let sock = self.context.run_folder(Some(self.slot)).join(FORWARDED_INPUT_SOCKET);
            if sock.exists() {
                self.forwarded = ForwardedInput::connect(&sock).ok();
            }
        }
    }

    fn dump_ppm_path(&self) -> PathBuf {
        self.context.run_folder(Some(self.slot)).join(MCP_PPM_FILE)
    }

    fn qmp_screenshot(
        &mut self,
        req: &ScreenshotAsk,
        start: Instant,
    ) -> std::result::Result<CapturedFrame, RpcError> {
        let ppm_path = self.dump_ppm_path();
        let command = Qmp::new("screendump", json!({"filename": ppm_path}));
        let answer = self
            .context
            .ask_monitor(Some(self.slot), &command)
            .ok_or_else(|| RpcError::transport("QMP screendump did not answer"))?;
        if let Some(err) = answer.get("error") {
            return Err(RpcError::transport(format!(
                "QMP screendump failed: {}",
                guesthouse_basics::json_text::compact(err)
            )));
        }
        let raw =
            fs::read(&ppm_path).map_err(|e| RpcError::transport(format!("read QMP screendump: {e}")))?;
        let _ = fs::remove_file(&ppm_path);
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

impl LocalScreenBackend for LinuxScreenBackend<'_> {
    fn connect(&mut self, _req: &Value) -> std::result::Result<Value, RpcError> {
        Ok(json!({
            "width": self.width,
            "height": self.height,
            "backend": if self.frames.is_some() { "frames.sock" } else { "qmp" },
        }))
    }

    fn screenshot(&mut self, req: ScreenshotAsk) -> std::result::Result<CapturedFrame, RpcError> {
        let start = Instant::now();
        let run = self.context.run_folder(Some(self.slot));
        if self.machine.kind == Kind::Linux {
            // Its desktop is on the forwarded card. Until there is one, QEMU's console is the screen.
            if self.shown.as_ref().is_none_or(|shown| !shown.alive()) {
                self.shown = ForwardedScreen::connect(&run);
            }
            return match self.shown.as_mut().map(ForwardedScreen::grab) {
                Some(Ok(raw)) => self.captured(&raw, &req, start),
                // The desktop is there and this time gave no frame. QEMU's console is not it.
                Some(Err(NoFrame::Changing)) => Err(RpcError::timeout(
                    "the guest's screen changed faster than a frame could be held. Try again",
                )),
                Some(Err(NoFrame::Unreadable(why))) => Err(RpcError::unsupported(why)),
                Some(Err(NoFrame::NoDesktop)) | None => self.qmp_screenshot(&req, start),
            };
        }
        // Another client of the frame socket, such as a person's viewer, takes this one's place when
        // it connects, so a closed client is connected again, here and once more if it closes while
        // the frame is waited for. Each then has the newest picture from the other.
        let mut ring_seen = false;
        for _ in 0..FRAME_TRIES {
            if self.frames.as_ref().is_none_or(FrameClient::closed) {
                self.frames = FrameClient::connect(&run);
            }
            let framed = self.framed();
            ring_seen |= self.frames.as_ref().is_some_and(FrameClient::has_ring);
            match framed {
                Some(Ok(())) => {
                    // The frame just waited for is in hand, so this takes no time.
                    if let Some(Ok(raw)) = self.frames.as_mut().map(FrameClient::grab) {
                        let (width, height) = (raw.width, raw.height);
                        let captured = encode(raw, &req, start);
                        (self.width, self.height) = (width, height);
                        return captured;
                    }
                }
                Some(Err(GrabError::Closed)) => self.frames = None,
                // The display driver's ring is there and no frame came of it. QEMU's console is
                // not this guest's screen, so it is not given as if it were.
                Some(Err(GrabError::Transient))
                    if self.frames.as_ref().is_some_and(FrameClient::has_ring) =>
                {
                    return Err(RpcError::timeout(
                        "the guest's screen sent no frame; another viewer may have taken the frames. Try again",
                    ));
                }
                Some(Err(GrabError::Transient)) if self.machine.kind != Kind::Windows => {
                    self.frames = None;
                    break;
                }
                _ => break,
            }
        }
        if ring_seen {
            // Every try was closed by another viewer before a frame came. The guest's screen is the
            // ring all the same, and QEMU's console, black under a display driver, is not given for it.
            return Err(RpcError::timeout(
                "another viewer took the guest's frames each time before one came. Try again",
            ));
        }
        self.qmp_screenshot(&req, start)
    }

    fn input(&mut self, req: InputAsk) -> std::result::Result<usize, RpcError> {
        self.find_forwarded();
        if let Some(fwd) = &mut self.forwarded {
            let steps = to_evdev(&req.actions, req.coord_space, self.width, self.height)
                .map_err(RpcError::invalid)?;
            for step in &steps {
                match step {
                    EvdevStep::Input(ev) => match *ev {
                        Input::MoveTo { x, y } => fwd.move_to(x, y),
                        Input::Button { code, down } => fwd.button(button_name(code), down),
                        Input::Key { code, down } => fwd.key(code, down),
                        Input::Scroll { steps: s, .. } => fwd.scroll(s),
                    },
                    EvdevStep::Sleep(ms) => thread::sleep(Duration::from_millis(*ms)),
                }
            }
            return Ok(steps.len());
        }
        let sent = self.send_qmp(&req.actions, req.coord_space)?;
        self.pointer.note(&req.actions, req.coord_space, self.width, self.height);
        Ok(sent)
    }

    fn resize(&mut self, req: ResizeAsk) -> std::result::Result<(u32, u32), RpcError> {
        let size = (req.width.max(1), req.height.max(1));
        (self.width, self.height) =
            mcp_guest::size_screen(self.context, self.machine, self.slot, size, req.refresh)?;
        Ok((self.width, self.height))
    }

    fn clipboard(&mut self, req: ClipboardAsk) -> std::result::Result<(), RpcError> {
        if req.action != "set" {
            return Err(RpcError::unsupported("the clipboard can be set, not read"));
        }
        self.find_forwarded();
        mcp_guest::set_clipboard(self.context, self.machine, self.slot, self.forwarded.as_mut(), &req.text)
    }

    fn status(&mut self) -> std::result::Result<Value, RpcError> {
        Ok(json!({
            "connected": true,
            "width": self.width,
            "height": self.height,
            "forwarded_input": self.forwarded.as_ref().is_some_and(ForwardedInput::alive),
        }))
    }
}

fn encode(
    raw: &RawFrame,
    req: &ScreenshotAsk,
    start: Instant,
) -> std::result::Result<CapturedFrame, RpcError> {
    let opts = EncodeOptions { format: &req.format, quality: req.quality, max_width: req.max_width };
    let view = FrameView {
        pixels: &raw.pixels,
        width: raw.width,
        height: raw.height,
        stride: raw.stride,
        format: raw.format,
    };
    let image = encode_screenshot(view, opts).map_err(RpcError::transport)?;
    Ok(CapturedFrame {
        image,
        frame_number: Some(raw.sequence),
        capture_us: Some(u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX)),
    })
}

fn button_name(code: u32) -> &'static str {
    match code {
        273 => "right",
        274 => "middle",
        275 => "side",
        276 => "extra",
        _ => "left",
    }
}

fn parse_dimensions(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

fn parse_ppm_p6(bytes: &[u8]) -> std::result::Result<(Vec<u8>, u32, u32), String> {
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
    fn ppm_parser_decodes_p6_with_comments() {
        let mut ppm = b"P6\n# qemu\n2 1\n255\n".to_vec();
        ppm.extend_from_slice(&[10, 20, 30, 40, 50, 60]);
        let (rgba, w, h) = parse_ppm_p6(&ppm).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgba, [10, 20, 30, 255, 40, 50, 60, 255]);
    }
}
