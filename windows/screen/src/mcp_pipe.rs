//! Headless local screen and input server for `guesthouse-viewer.exe --mcp-pipe <PIPE>`.
//! Serves `guesthouse_mcp_core::wire::serve_stdio` over a per-session named pipe restricted to
//! SYSTEM and the current user, using on-demand D3D11 staging readback (never touching the live
//! viewer's copy-free frame path).

use std::fs::File;
use std::io::BufReader;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant};

use guesthouse_frames_core::guest_view::{Change, GuestView};
use guesthouse_frames_core::wire::{MOST_CLIPBOARD_BYTES, Mode, Packet};
use guesthouse_frames_core::{Format, Frame};
use guesthouse_hcs::hvsock::handoff::OwnVmm;
use guesthouse_mcp_core::encode::{EncodeOptions, EncodedImage, FrameView, PixelFormat, encode_screenshot};
use guesthouse_mcp_core::keys::{EvdevStep, to_evdev};
use guesthouse_mcp_core::wire::{
    CapturedFrame, ClipboardAsk, InputAsk, LocalScreenBackend, ResizeAsk, RpcError, ScreenshotAsk,
    serve_stdio,
};
use serde_json::{Value, json};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_B8G8R8X8_TYPELESS, DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM_SRGB,
    DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
    DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
    DXGI_FORMAT_R16G16B16A16_TYPELESS,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FlushFileBuffers, PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT,
};
use windows::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects};
use windows::core::PCWSTR;

use crate::d3d::Device;
use crate::frame_memory::FrameMemory;
use crate::guest_slots::HeadlessSlots;
use crate::handed::{self, Later};
use crate::link::Link;
use crate::to_helper::ToHelper;
use crate::viewer::{Connection, Report};

const PIPE_BUFFER: u32 = 256 * 1024;
const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;OW)";
const DEFAULT_WIDTH: u32 = 1280;
const DEFAULT_HEIGHT: u32 = 800;
const DEFAULT_REFRESH_MHZ: u32 = 60_000;
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the own VMM may take to answer for what is typed.
const INPUT_PATIENCE: Duration = Duration::from_secs(2);
const SLOT_KEY_RETRIES: u32 = 50;
const SLOT_KEY_RETRY_WAIT: Duration = Duration::from_millis(1);

struct Wake(HANDLE);
// SAFETY: Win32 event handles can be signaled and closed from any thread.
unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}
impl Drop for Wake {
    fn drop(&mut self) {
        // SAFETY: owned event handle.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

enum PumpCmd {
    Screenshot { ask: ScreenshotAsk, reply: SyncSender<Result<CapturedFrame, RpcError>> },
    Input { ask: InputAsk, reply: SyncSender<Result<usize, RpcError>> },
    Resize { ask: ResizeAsk, reply: SyncSender<Result<(u32, u32), RpcError>> },
    Clipboard { ask: ClipboardAsk, reply: SyncSender<Result<(), RpcError>> },
    Status { reply: SyncSender<Result<Value, RpcError>> },
    Stop,
}

/// Copies a GPU `ID3D11Texture2D` to a staging buffer on `device`, maps it, and encodes PNG/JPEG.
pub fn readback_texture(
    device: &Device,
    texture: &ID3D11Texture2D,
    req_format: &str,
    quality: u8,
    max_width: Option<u32>,
) -> Result<EncodedImage, String> {
    // SAFETY: COM calls on valid D3D11 device/context/texture; mapped memory is unmapped before return.
    unsafe {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        let fmt = pixel_format(desc.Format)?;
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            ..desc
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        device
            .device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .map_err(|e| format!("create staging texture: {e}"))?;
        let staging = staging.ok_or("CreateTexture2D returned None")?;
        device.context.CopyResource(&staging, texture);
        let mut mapped = Default::default();
        device
            .context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| format!("map staging texture: {e}"))?;
        let stride = mapped.RowPitch as usize;
        let len = stride * desc.Height as usize;
        let bytes = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), len);
        let res = encode_screenshot(
            FrameView { pixels: bytes, width: desc.Width, height: desc.Height, stride, format: fmt },
            EncodeOptions { format: req_format, quality, max_width },
        );
        device.context.Unmap(&staging, 0);
        res
    }
}

fn pixel_format(fmt: DXGI_FORMAT) -> Result<PixelFormat, String> {
    match fmt {
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => {
            Ok(PixelFormat::Bgra8)
        }
        DXGI_FORMAT_B8G8R8X8_UNORM | DXGI_FORMAT_B8G8R8X8_UNORM_SRGB | DXGI_FORMAT_B8G8R8X8_TYPELESS => {
            Ok(PixelFormat::Bgrx8)
        }
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
            Ok(PixelFormat::Rgba8)
        }
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS => {
            Ok(PixelFormat::Xbgr2101010Pq { sdr_white_nits: 0 })
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => Ok(PixelFormat::Rgba16F),
        other => Err(format!("unsupported DXGI format {} for screenshot", other.0)),
    }
}

/// The card to open the machine's pictures on. There is none where they are in memory, as nothing is drawn here.
fn card_for(connection: &Connection) -> Result<Option<Device>, String> {
    if connection.screen.as_ref().is_some_and(|screen| screen.memory().is_some()) {
        return Ok(None);
    }
    Device::on_preferred_card(connection.card.as_deref()).map(Some).map_err(|e| format!("d3d11: {e}"))
}

fn name_of(card: &Option<Device>) -> &str {
    card.as_ref().map_or("no card", |card| &card.adapter)
}

/// Runs the headless named-pipe server for `pipe_name` until the client disconnects.
pub fn run(
    vm: u128,
    connection: Connection,
    to_helper: Option<ToHelper>,
    pipe_name: &str,
    linux: bool,
    report: Report,
) -> Result<(), String> {
    let pipe = create_restricted_pipe(pipe_name)?;
    let device = card_for(&connection)?;
    report(&format!("mcp-pipe on {} ({pipe_name}, linux={linux})", name_of(&device)));

    let event = unsafe { CreateEventW(None, false, false, None) }.map_err(|e| e.to_string())?;
    let wake = std::sync::Arc::new(Wake(event));
    let (cmd_tx, cmd_rx) = mpsc::sync_channel::<PumpCmd>(16);

    let pump_wake = std::sync::Arc::clone(&wake);
    let pump = std::thread::Builder::new()
        .name("mcp frame pump".into())
        .spawn(move || run_pump(vm, device, connection, to_helper, linux, cmd_rx, pump_wake))
        .map_err(|e| e.to_string())?;

    // Wait for one MCP client on the pipe.
    // SAFETY: `pipe` is a valid named pipe handle created above.
    let connected = unsafe { ConnectNamedPipe(HANDLE(pipe.as_raw_handle()), None) }.is_ok()
        || std::io::Error::last_os_error().raw_os_error() == Some(ERROR_PIPE_CONNECTED.0 as i32);
    if !connected {
        let _ = cmd_tx.send(PumpCmd::Stop);
        let _ = unsafe { SetEvent(wake.0) };
        let _ = pump.join();
        return Err(format!("ConnectNamedPipe {pipe_name} failed: {}", std::io::Error::last_os_error()));
    }

    let file = File::from(pipe);
    let mut backend = PipeBackend { tx: cmd_tx.clone(), wake: std::sync::Arc::clone(&wake) };
    let res = serve_stdio(&mut backend, BufReader::new(&file), &file);
    // SAFETY: flush outbound responses before closing the pipe handle.
    let _ = unsafe { FlushFileBuffers(HANDLE(file.as_raw_handle())) };
    let _ = cmd_tx.send(PumpCmd::Stop);
    let _ = unsafe { SetEvent(wake.0) };
    if let Ok(Some(why)) = pump.join() {
        report(&why);
    }
    res.map_err(|e| format!("mcp-pipe io: {e}"))
}

/// Grabs one frame from `connection` without opening a window and atomically writes the preview JPEG. Not for a
/// machine whose window is open: the connection alone can have taken the picture from it.
pub fn snapshot_once(
    vm: u128,
    connection: Connection,
    name: &str,
    folder: &std::path::Path,
    report: Report,
) -> Result<(), String> {
    let device = card_for(&connection)?;
    report(&format!("snapshot on {}", name_of(&device)));
    let mut state = PumpState::new(vm, device, false, connection);
    if state.link.is_some() {
        let _ = flush_outgoing(&mut state);
    }

    let ask = ScreenshotAsk { format: "jpeg".into(), quality: 85, max_width: Some(1280), out_path: None };
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        drain_later(&mut state);
        drain_packets(&mut state);
        if let Some(frame) = state.view.next_frame() {
            if let Some(prev) = state.current.replace(frame) {
                release_frame(&mut state, prev);
            }
            state.frame_number = state.frame_number.wrapping_add(1);
        }
        let _ = flush_outgoing(&mut state);

        if state.current.is_some()
            && let Ok(captured) = capture_current(&mut state, &ask)
        {
            crate::preview::write_atomic(folder, name, &captured.image.bytes)
                .map_err(|e| format!("writing preview: {e}"))?;
            report(&format!("saved {} byte preview", captured.image.bytes.len()));
            if let Some(cur) = state.current.take() {
                release_frame(&mut state, cur);
            }
            let _ = flush_outgoing(&mut state);
            return Ok(());
        }

        let wait_ms = deadline.saturating_duration_since(Instant::now()).as_millis().min(50) as u32;
        let mut events = Vec::new();
        events.extend(state.link.as_ref().map(Link::arrived));
        events.extend(state.later.as_ref().map(Later::arrived));
        if events.is_empty() {
            std::thread::sleep(Duration::from_millis(u64::from(wait_ms)));
        } else {
            // SAFETY: valid event handles owned by `link` and `later`.
            unsafe { WaitForMultipleObjects(&events, false, wait_ms) };
        }
    }
    Err("timed out waiting for a preview frame".into())
}

struct PipeBackend {
    tx: SyncSender<PumpCmd>,
    wake: std::sync::Arc<Wake>,
}

impl PipeBackend {
    fn ask<T>(&self, build: impl FnOnce(SyncSender<Result<T, RpcError>>) -> PumpCmd) -> Result<T, RpcError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx.send(build(reply_tx)).map_err(|_| RpcError::transport("frame pump stopped"))?;
        // SAFETY: event handle stays open while `self.wake` lives.
        let _ = unsafe { SetEvent(self.wake.0) };
        reply_rx.recv().map_err(|_| RpcError::transport("frame pump dropped request"))?
    }
}

impl LocalScreenBackend for PipeBackend {
    fn screenshot(&mut self, ask: ScreenshotAsk) -> Result<CapturedFrame, RpcError> {
        self.ask(|reply| PumpCmd::Screenshot { ask, reply })
    }

    fn input(&mut self, ask: InputAsk) -> Result<usize, RpcError> {
        self.ask(|reply| PumpCmd::Input { ask, reply })
    }

    fn resize(&mut self, ask: ResizeAsk) -> Result<(u32, u32), RpcError> {
        self.ask(|reply| PumpCmd::Resize { ask, reply })
    }

    fn clipboard(&mut self, ask: ClipboardAsk) -> Result<(), RpcError> {
        self.ask(|reply| PumpCmd::Clipboard { ask, reply })
    }

    fn status(&mut self) -> Result<Value, RpcError> {
        self.ask(|reply| PumpCmd::Status { reply })
    }
}

struct PendingShot {
    ask: ScreenshotAsk,
    reply: SyncSender<Result<CapturedFrame, RpcError>>,
    deadline: Instant,
}

struct PumpState {
    vm: u128,
    /// See [`card_for`].
    device: Option<Device>,
    linux: bool,
    link: Option<Link>,
    link_closed: bool,
    /// Why the last VMM that the service handed over isn't shown. It hands each over once.
    next_failed: Option<String>,
    /// Whether the link was to a VMM that has gone, and the service may still hand over the next.
    awaits_vmm: bool,
    helper: Option<Link>,
    /// In its place for a Windows guest on the own VMM. It takes only the clipboard's texts.
    to_helper: Option<ToHelper>,
    later: Option<Later>,
    view: GuestView,
    asked: Option<Mode>,
    pictures: Vec<Option<ID3D11Texture2D>>,
    /// Where the own VMM puts them, when that's in memory.
    places: Vec<u64>,
    guest_slots: Option<HeadlessSlots>,
    current: Option<Frame>,
    frame_number: u32,
    pending_shot: Option<PendingShot>,
}

impl PumpState {
    fn new(vm: u128, device: Option<Device>, linux: bool, connection: Connection) -> Self {
        Self {
            vm,
            device,
            linux,
            link: connection.screen,
            link_closed: false,
            next_failed: None,
            awaits_vmm: false,
            helper: connection.helper,
            to_helper: None,
            later: connection.later,
            view: new_guest_view(None),
            asked: None,
            pictures: Vec::new(),
            places: Vec::new(),
            guest_slots: None,
            current: None,
            frame_number: 0,
            pending_shot: None,
        }
    }

    /// What a client is told that wants a picture when none will come.
    fn disconnected(&self) -> RpcError {
        match &self.next_failed {
            Some(why) => RpcError::transport(format!("guest screen disconnected: {why}")),
            None => RpcError::transport("guest screen disconnected"),
        }
    }
}

fn new_guest_view(asked: Option<Mode>) -> GuestView {
    let xrgb = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
    let argb = Format { fourcc: u32::from_le_bytes(*b"AR24"), modifier: 0 };
    let refresh = asked.map_or(DEFAULT_REFRESH_MHZ, |m| m.refresh_millihertz).max(1);
    GuestView::new(vec![xrgb, argb], refresh, asked)
}

/// Runs until it's told to stop, and says why it showed no VMM last, if it couldn't.
fn run_pump(
    vm: u128,
    device: Option<Device>,
    connection: Connection,
    to_helper: Option<ToHelper>,
    linux: bool,
    cmd_rx: Receiver<PumpCmd>,
    wake: std::sync::Arc<Wake>,
) -> Option<String> {
    let mut state = PumpState::new(vm, device, linux, connection);
    state.to_helper = to_helper;
    if state.link.is_some() {
        let _ = flush_outgoing(&mut state);
    }

    loop {
        drain_incoming(&mut state);
        try_fulfill_pending_shot(&mut state);

        while let Ok(cmd) = cmd_rx.try_recv() {
            drain_incoming(&mut state);
            match cmd {
                PumpCmd::Stop => {
                    if let Some(cur) = state.current.take() {
                        release_frame(&mut state, cur);
                        let _ = flush_outgoing(&mut state);
                    }
                    return state.next_failed;
                }
                PumpCmd::Screenshot { ask, reply } => {
                    if state.link.is_none() && state.link_closed {
                        let _ = reply.send(Err(state.disconnected()));
                    } else if state.current.is_some() {
                        let _ = reply.send(capture_current(&mut state, &ask));
                    } else {
                        state.pending_shot =
                            Some(PendingShot { ask, reply, deadline: Instant::now() + FIRST_FRAME_TIMEOUT });
                    }
                }
                PumpCmd::Input { ask, reply } => {
                    let _ = reply.send(send_input(&mut state, ask));
                }
                PumpCmd::Resize { ask, reply } => {
                    let _ = reply.send(send_resize(&mut state, ask));
                }
                PumpCmd::Clipboard { ask, reply } => {
                    let _ = reply.send(send_clipboard(&mut state, ask));
                }
                PumpCmd::Status { reply } => {
                    let (w, h) = current_dimensions(&state);
                    let _ = reply.send(Ok(json!({
                        "connected": state.link.is_some(),
                        "has_helper": state.helper.is_some()
                            || state.to_helper.as_mut().is_some_and(ToHelper::is_there),
                        "linux": state.linux,
                        "width": w,
                        "height": h,
                        "frame_number": state.frame_number,
                    })));
                }
            }
        }
        if state.link.is_some() || state.helper.is_some() {
            let _ = flush_outgoing(&mut state);
        }

        let timeout = match &state.pending_shot {
            Some(shot) => shot.deadline.saturating_duration_since(Instant::now()).as_millis().min(50) as u32,
            None => INFINITE,
        };
        let mut events = vec![wake.0];
        events.extend(state.link.as_ref().map(Link::arrived));
        events.extend(state.later.as_ref().map(Later::arrived));
        // SAFETY: valid auto-reset event handles owned by `wake`, `link`, and `later`.
        unsafe { WaitForMultipleObjects(&events, false, timeout) };
    }
}

fn drain_incoming(state: &mut PumpState) {
    drain_later(state);
    drain_packets(state);
    if let Some(frame) = state.view.next_frame() {
        if let Some(prev) = state.current.replace(frame) {
            release_frame(state, prev);
        }
        state.frame_number = state.frame_number.wrapping_add(1);
    }
}

fn drain_later(state: &mut PumpState) {
    // Asked before the records are taken, as one can come right before the end.
    let is_over = state.later.as_ref().is_none_or(Later::is_over);
    for record in state.later.as_ref().map(Later::take).unwrap_or_default() {
        let Ok(record) = record else { continue };
        if let Some(shared) = record.screen.filter(|_| state.link.is_none())
            && let Ok(screen) = handed::link(&shared)
        {
            state.link = Some(screen);
            state.link_closed = false;
            state.view = new_guest_view(state.asked);
        }
        if let Some(shared) = record.helper.filter(|_| state.helper.is_none())
            && let Ok(session) = handed::link(&shared)
        {
            state.helper = Some(session);
            if let Some(mode) = state.asked {
                state.view.resize(mode);
            }
        }
        match record.own_vmm {
            None => {}
            // The VMM is still the same.
            Some(input @ OwnVmm::Input(_)) => {
                if let Some(link) = &mut state.link {
                    link.take_input(input);
                }
            }
            // In place of the VMM before, whose end may not have been read yet.
            Some(vmm) => {
                forget_vmm(state);
                let next =
                    Link::open_vmm(vmm, false).map_err(|error| format!("the machine's next VMM: {error}"));
                (state.link_closed, state.awaits_vmm) = (next.is_err(), false);
                (state.link, state.next_failed) = match next {
                    Ok(next) => (Some(next), None),
                    Err(why) => (None, Some(why)),
                };
            }
        }
    }
    if state.awaits_vmm && is_over {
        (state.link_closed, state.awaits_vmm) = (true, false);
    }
}

/// Lets go of all that is of a VMM which has gone. Nobody is left to give a frame back to.
fn forget_vmm(state: &mut PumpState) {
    state.link = None;
    state.view = new_guest_view(state.asked);
    state.current = None;
    state.pictures.clear();
    state.places.clear();
}

fn drain_packets(state: &mut PumpState) {
    let packets = state.link.as_ref().map(Link::take).unwrap_or_default();
    for pkt in packets {
        let Ok(packet) = pkt else {
            // A screenshot that is asked for meanwhile waits for the next one as it does for the first picture.
            let may_come = state.later.as_ref().is_some_and(|later| !later.is_over());
            if may_come && state.link.as_ref().is_some_and(Link::may_have_a_next) {
                forget_vmm(state);
                state.awaits_vmm = true;
                break;
            }
            state.link = None;
            state.link_closed = true;
            if let Some(prev) = state.current.take() {
                release_frame(state, prev);
            }
            break;
        };
        match state.view.take(packet) {
            Ok(Change::Buffers { handles, .. }) => {
                if let Some(prev) = state.current.take() {
                    release_frame(state, prev);
                }
                if state.link.as_ref().is_some_and(|link| link.memory().is_some()) {
                    state.places = handles;
                    continue;
                }
                let open = |device: &Device| handles.iter().map(|h| device.open(*h).ok()).collect();
                let Some(device) = &state.device else { continue };
                state.pictures = open(device);
                if state.pictures.iter().all(Option::is_none)
                    && state.guest_slots.is_none()
                    && let Some(&first) = handles.first()
                    && let Some(other) = Device::on_card_opening(first, &device.adapter)
                {
                    state.pictures = open(&other);
                    state.device = Some(other);
                }
                if let Some(link) = &state.link {
                    let opened = handles.iter().zip(&state.pictures).filter(|(_, picture)| picture.is_some());
                    link.close_opened(opened.map(|(&handle, _)| handle));
                }
            }
            Ok(Change::MakeSlots(wanted)) => {
                if let Some(prev) = state.current.take() {
                    release_frame(state, prev);
                }
                let Some(device) = &state.device else { continue };
                match HeadlessSlots::make(device, state.vm, wanted) {
                    Ok((slots, handles)) => {
                        state.view.slots_made(wanted, handles);
                        state.guest_slots = Some(slots);
                    }
                    Err(_) if state.guest_slots.is_none() => {
                        for other in Device::other_cards(&device.adapter) {
                            if let Ok((slots, handles)) = HeadlessSlots::make(&other, state.vm, wanted) {
                                state.device = Some(other);
                                state.view.slots_made(wanted, handles);
                                state.guest_slots = Some(slots);
                                break;
                            }
                        }
                    }
                    Err(_) => {}
                }
            }
            Ok(Change::NoPicture) => {
                if let Some(prev) = state.current.take() {
                    release_frame(state, prev);
                }
            }
            _ => {}
        }
    }
}

fn release_frame(state: &mut PumpState, frame: Frame) {
    if let Some(slots) = &mut state.guest_slots
        && slots.wanted.generation == frame.generation
    {
        slots.give_back(frame.slot);
    }
    state.view.shown(frame);
}

fn try_fulfill_pending_shot(state: &mut PumpState) {
    let ready = state.current.is_some();
    let disconnected = state.link.is_none() && state.link_closed;
    let expired = state.pending_shot.as_ref().is_some_and(|shot| Instant::now() >= shot.deadline);
    if !ready && !disconnected && !expired {
        return;
    }
    if let Some(PendingShot { ask, reply, .. }) = state.pending_shot.take() {
        let res = if ready {
            capture_current(state, &ask)
        } else if disconnected {
            Err(state.disconnected())
        } else {
            Err(RpcError::timeout("timed out waiting for guest frame"))
        };
        let _ = reply.send(res);
    }
}

fn capture_current(state: &mut PumpState, ask: &ScreenshotAsk) -> Result<CapturedFrame, RpcError> {
    let frame = state.current.ok_or_else(|| RpcError::timeout("no frame available yet"))?;
    let mine = state.guest_slots.as_ref().is_some_and(|s| s.wanted.generation == frame.generation);
    let started = Instant::now();
    let image = if let Some(memory) = state.link.as_ref().and_then(Link::memory) {
        read_from_memory(memory, &state.places, &frame, ask).map_err(RpcError::transport)?
    } else if mine {
        let slots = state.guest_slots.as_mut().ok_or_else(|| RpcError::transport("missing slots"))?;
        // Keep the keyed mutex held while `state.current` owns this frame so repeated screenshots
        // on a still screen succeed; `release_frame` gives the slot back when a newer frame arrives.
        let mut acquired = false;
        for attempt in 0..SLOT_KEY_RETRIES {
            if slots.take(frame.slot).is_some() {
                acquired = true;
                break;
            }
            if attempt + 1 < SLOT_KEY_RETRIES {
                std::thread::sleep(SLOT_KEY_RETRY_WAIT);
            }
        }
        if !acquired {
            return Err(RpcError::timeout("guest still holds frame slot"));
        }
        let tex = slots.take(frame.slot).ok_or_else(|| RpcError::timeout("guest still holds frame slot"))?;
        readback_texture(card(&state.device)?, tex, &ask.format, ask.quality, ask.max_width)
            .map_err(RpcError::transport)?
    } else {
        let tex = state
            .pictures
            .get(frame.slot as usize)
            .and_then(Option::as_ref)
            .ok_or_else(|| RpcError::transport("missing guest buffer texture"))?;
        readback_texture(card(&state.device)?, tex, &ask.format, ask.quality, ask.max_width)
            .map_err(RpcError::transport)?
    };
    Ok(CapturedFrame {
        image,
        frame_number: Some(state.frame_number),
        capture_us: Some(started.elapsed().as_micros() as u64),
    })
}

fn card(device: &Option<Device>) -> Result<&Device, RpcError> {
    device.as_ref().ok_or_else(|| RpcError::transport("no graphics card is open"))
}

/// Encodes a picture of the own VMM's as it is in its memory.
fn read_from_memory(
    memory: &FrameMemory,
    places: &[u64],
    frame: &Frame,
    ask: &ScreenshotAsk,
) -> Result<EncodedImage, String> {
    let place = *places.get(frame.slot as usize).ok_or("a picture in a slot that there isn't")?;
    let picture = &frame.descriptor;
    let pixels = memory.copy(place, picture)?;
    let (width, height, stride) = (picture.width, picture.height, picture.stride as usize);
    // The other one that the view takes has no alpha, and may have anything in its place.
    let has_alpha = picture.format.fourcc == u32::from_le_bytes(*b"AR24");
    let format = if has_alpha { PixelFormat::Bgra8 } else { PixelFormat::Bgrx8 };
    encode_screenshot(
        FrameView { pixels: &pixels, width, height, stride, format },
        EncodeOptions { format: &ask.format, quality: ask.quality, max_width: ask.max_width },
    )
}

fn current_dimensions(state: &PumpState) -> (u32, u32) {
    if let (Some(frame), Some(_)) = (&state.current, state.link.as_ref().and_then(Link::memory)) {
        return (frame.descriptor.width, frame.descriptor.height);
    }
    if let Some(slots) = &state.guest_slots {
        return (slots.wanted.width, slots.wanted.height);
    }
    if let Some(Some(tex)) = state.pictures.iter().find(|p| p.is_some()) {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid texture pointer.
        unsafe { tex.GetDesc(&mut desc) };
        return (desc.Width, desc.Height);
    }
    state.asked.map_or((DEFAULT_WIDTH, DEFAULT_HEIGHT), |m| (m.width, m.height))
}

fn send_input(state: &mut PumpState, ask: InputAsk) -> Result<usize, RpcError> {
    if let Some(link) = &mut state.link {
        link.mend_input();
    }
    if let Some(input) = state.link.as_ref().and_then(Link::vmm_input) {
        input.ready(INPUT_PATIENCE).map_err(RpcError::transport)?;
    }
    let (w, h) = current_dimensions(state);
    let steps = to_evdev(&ask.actions, ask.coord_space, w, h).map_err(RpcError::invalid)?;
    let count = ask.actions.len();
    for step in steps {
        match step {
            EvdevStep::Input(input) => state.view.input(input),
            EvdevStep::Sleep(ms) => {
                flush_outgoing(state).map_err(RpcError::transport)?;
                sleep_pumping(state, Duration::from_millis(ms));
            }
        }
    }
    flush_outgoing(state).map_err(RpcError::transport)?;
    // The own VMM may have given the input to a window. A guest's session doesn't say.
    if let Some(input) = state.link.as_ref().and_then(Link::vmm_input) {
        input.taken(INPUT_PATIENCE).map_err(RpcError::transport)?;
    }
    Ok(count)
}

/// Waits for `duration` while continuing to drain incoming guest frames and send slot releases,
/// so `wait_ms` actions never starve the guest's 3-slot ring and the next screenshot sees the
/// settled frame.
fn sleep_pumping(state: &mut PumpState, duration: Duration) {
    let deadline = Instant::now() + duration;
    loop {
        drain_incoming(state);
        if state.link.is_some() || state.helper.is_some() {
            let _ = flush_outgoing(state);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if remaining.is_zero() {
            break;
        }
        let wait_ms = (remaining.as_millis().min(50) as u32).max(1);
        let mut events = Vec::new();
        events.extend(state.link.as_ref().map(Link::arrived));
        events.extend(state.later.as_ref().map(Later::arrived));
        if events.is_empty() {
            std::thread::sleep(Duration::from_millis(u64::from(wait_ms)));
        } else {
            // SAFETY: valid event handles owned by `link` and `later`.
            unsafe { WaitForMultipleObjects(&events, false, wait_ms) };
        }
    }
}

fn send_resize(state: &mut PumpState, ask: ResizeAsk) -> Result<(u32, u32), RpcError> {
    let refresh = ask
        .refresh
        .map(|hz| hz * 1000)
        .unwrap_or_else(|| state.asked.map_or(DEFAULT_REFRESH_MHZ, |m| m.refresh_millihertz));
    let mode = Mode { width: ask.width, height: ask.height, refresh_millihertz: refresh };
    state.asked = Some(mode);
    state.view.resize(mode);
    flush_outgoing(state).map_err(RpcError::transport)?;
    Ok((ask.width, ask.height))
}

const NO_CLIPBOARD: &str =
    "the clipboard can be set only in a Windows guest that Guesthouse's screen helper is in";

fn send_clipboard(state: &mut PumpState, ask: ClipboardAsk) -> Result<(), RpcError> {
    let action = ask.action.trim();
    if !action.is_empty() && !action.eq_ignore_ascii_case("set") {
        return Err(RpcError::unsupported("only clipboard 'set' is supported"));
    }
    if state.linux && state.to_helper.is_none() {
        return Err(RpcError::unsupported(NO_CLIPBOARD));
    }
    if ask.text.len() > MOST_CLIPBOARD_BYTES {
        return Err(RpcError::invalid(format!("clipboard text exceeds {MOST_CLIPBOARD_BYTES} bytes")));
    }
    if let Some(to_helper) = &mut state.to_helper {
        return to_helper.set_clipboard(ask.text).map_err(RpcError::transport);
    }
    state.view.clipboard(ask.text);
    flush_outgoing(state).map_err(RpcError::transport)?;
    Ok(())
}

fn route_outgoing(packets: Vec<Packet>, linux: bool) -> (Vec<Packet>, Vec<Packet>) {
    packets
        .into_iter()
        .partition(|pkt| !linux && matches!(pkt, Packet::Input(_) | Packet::Mode(_) | Packet::Clipboard(_)))
}

fn flush_outgoing(state: &mut PumpState) -> Result<(), String> {
    let (for_helper, for_guest) = route_outgoing(state.view.outgoing(), state.linux);
    if !for_guest.is_empty() {
        let Some(link) = &mut state.link else {
            return Err("guest screen is not connected".into());
        };
        if let Err(e) = link.send(for_guest) {
            state.link = None;
            state.link_closed = true;
            return Err(format!("writing to guest screen: {e}"));
        }
    }
    if !for_helper.is_empty() {
        let Some(helper) = &mut state.helper else {
            return Err("guest session helper is not connected".into());
        };
        if let Err(e) = helper.send(for_helper) {
            state.helper = None;
            return Err(format!("writing to guest session helper: {e}"));
        }
    }
    Ok(())
}

fn create_restricted_pipe(name: &str) -> Result<OwnedHandle, String> {
    let wide_sddl: Vec<u16> = std::ffi::OsStr::new(PIPE_SDDL).encode_wide().chain([0]).collect();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid null-terminated SDDL string; freed via LocalFree below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(wide_sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(|e| format!("pipe security descriptor: {e}"))?;

    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let wide_name: Vec<u16> = std::ffi::OsStr::new(name).encode_wide().chain([0]).collect();
    // SAFETY: null-terminated pipe name and valid SECURITY_ATTRIBUTES; `sd` freed after call.
    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide_name.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER,
            PIPE_BUFFER,
            0,
            Some(&attrs),
        )
    };
    // SAFETY: `sd` was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    let _ = unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(format!("CreateNamedPipeW {name}: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: valid handle returned by CreateNamedPipeW.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D11::{D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

    #[test]
    fn d3d11_staging_readback_encodes_gpu_texture_to_png() {
        let device = Device::for_tests();
        // 4x4 BGRA8 solid blue pixel [B=255, G=0, R=0, A=255].
        let row = [255u8, 0, 0, 255].repeat(4);
        let pixels = row.repeat(4);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 4,
            Height: 4,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: windows::Win32::Graphics::Direct3D11::D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init =
            D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: 16, SysMemSlicePitch: 0 };
        let mut tex: Option<ID3D11Texture2D> = None;
        // SAFETY: `pixels` outlives CreateTexture2D.
        unsafe {
            device.device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)).unwrap();
        }
        let tex = tex.unwrap();
        let encoded = readback_texture(&device, &tex, "png", 80, None).unwrap();
        assert_eq!((encoded.width, encoded.height), (4, 4));
        assert_eq!(encoded.format, "png");
        assert!(encoded.bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    /// It draws nothing, so it opens no card.
    #[test]
    fn a_next_vmm_that_cannot_be_reached_ends_the_view_and_says_why() {
        use guesthouse_hcs::hvsock::handoff::{Handoff, HelperSays};
        use std::io::Write;
        let (input, mut service) = std::io::pipe().unwrap();
        let later = Some(Later::read(input).unwrap());
        let connection = Connection { screen: None, helper: None, later, card: None };
        let mut state = PumpState::new(0, None, true, connection);
        state.awaits_vmm = true;
        // The way to the guest's screen helper isn't the VMM's, and no later record brings another.
        let (to_helper, mut tells, _texts) = crate::to_helper::tests::made();
        state.to_helper = Some(to_helper);
        let vmm = OwnVmm::Named {
            process: std::process::id(),
            frames: r"\\.\pipe\guesthouse-mcp-test-of-none".into(),
            input: String::new(),
        };
        let next = Handoff { vm: 0, name: "win".into(), screen: None, helper: None, own_vmm: Some(vmm) };
        service.write_all(&next.record()).unwrap();
        let started = Instant::now();
        while !state.link_closed {
            assert!(started.elapsed() < Duration::from_secs(60), "it waits on");
            drain_later(&mut state);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(state.link.is_none() && !state.awaits_vmm);
        tells.write_all(&[HelperSays::There as u8]).unwrap();
        while !state.to_helper.as_mut().expect("it's kept").is_there() {
            assert!(started.elapsed() < Duration::from_secs(60), "the service isn't heard");
            std::thread::sleep(Duration::from_millis(1));
        }
        let told = state.disconnected().message;
        assert!(told.contains("disconnected: the machine's next VMM: the VMM's pipe"), "{told}");
    }

    #[test]
    fn initial_mcp_view_does_not_force_resize() {
        let mut view = new_guest_view(None);
        let packets = view.outgoing();
        assert!(!packets.iter().any(|p| matches!(p, Packet::Mode(_))));
    }

    #[test]
    fn route_outgoing_sends_windows_input_mode_and_clipboard_to_helper_only() {
        let input = Packet::Input(guesthouse_frames_core::input::Input::Key { code: 28, down: true });
        let mode = Packet::Mode(Mode { width: 1600, height: 900, refresh_millihertz: 60_000 });
        let clip = Packet::Clipboard("café".into());
        let hello = new_guest_view(None).outgoing().into_iter().next().unwrap();

        let (win_helper, win_guest) =
            route_outgoing(vec![hello.clone(), input.clone(), mode.clone(), clip.clone()], false);
        assert_eq!(win_helper.len(), 3);
        assert_eq!(win_guest.len(), 1);

        let (lin_helper, lin_guest) = route_outgoing(vec![hello, input, mode, clip], true);
        assert!(lin_helper.is_empty());
        assert_eq!(lin_guest.len(), 4);
    }

    #[test]
    fn pixel_format_accepts_hdr_10bit_and_fp16() {
        assert_eq!(
            pixel_format(DXGI_FORMAT_R10G10B10A2_UNORM).unwrap(),
            PixelFormat::Xbgr2101010Pq { sdr_white_nits: 0 }
        );
        assert_eq!(pixel_format(DXGI_FORMAT_R16G16B16A16_FLOAT).unwrap(), PixelFormat::Rgba16F);
    }
}
