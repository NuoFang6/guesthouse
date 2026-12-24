//! A guest's screen in a window of its own, on the thread that calls [`run`]: the guest's frames
//! drawn as they come ([`crate::draw`]), each given back once the GPU has read it, and the guest
//! asked for the window's size when the person has finished resizing it. The person's keyboard and
//! mouse go to the guest ([`crate::window_input`]), and the guest's cursor is the window's own
//! ([`crate::cursor`]). The window's messages and the guest's packets are waited on together, so
//! nothing polls.

use std::path::Path;
use std::time::{Duration, Instant};

use guesthouse_frames_core::guest_view::{Change, GuestView};
use guesthouse_frames_core::wire::{Mode, Packet, SESSION_PORT};
use guesthouse_frames_core::{Format, Frame};
use guesthouse_hcs::hvsock::handoff::OwnVmm;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::UI::WindowsAndMessaging::{MsgWaitForMultipleObjects, QS_ALLINPUT};

use crate::bar;
use crate::clipboard::pc::WindowClipboard;
use crate::clipboard::{self, Clipboard};
use crate::cursor::Cursor;
use crate::d3d::Device;
use crate::display;
use crate::draw::{Draw, Picture};
use crate::frame_memory::FrameMemory;
use crate::guest_slots::GuestSlots;
use crate::handed::{self, Later};
use crate::link::Link;
use crate::measure::Measure;
use crate::pill::Content;
use crate::vmm_input::VmmInput;
use crate::window::{
    TOLD, active_work_area, capture, client_size, is_fullscreen, is_maximized, is_minimized, make_window,
    make_window_placed, pump, scale, show_cursor, toggle_fullscreen, window_rect, work_area_for,
};
use crate::window_input::{Raw, Translate, letter, m_key};
use crate::window_state::{self, SavedWindow};

/// How long a window whose VMM has gone waits for the next one. A guest that restarts often is started again only
/// after 16 s.
const NEXT_VMM: Duration = Duration::from_secs(60);
/// How long the bar says that a text has come from the guest.
const COPIED_SHOWS: Duration = Duration::from_secs(2);

/// What a viewer saw, for its log.
pub type Report<'a> = &'a mut dyn FnMut(&str);

/// The guest's sockets: its screen (a Linux guest's presenter, a Windows guest's display driver)
/// and a Windows guest's session helper, and where those that weren't up when the viewer opened
/// come from later (the service's hand-overs, [`crate::handed`]).
pub struct Connection {
    pub screen: Option<Link>,
    pub helper: Option<Link>,
    pub later: Option<Later>,
    pub card: Option<String>,
}

impl Connection {
    /// Connects to both itself, which needs an administrator (the lab's examples); the product's
    /// service connects them and hands them over.
    pub fn connect(vm: u128) -> Result<Self, String> {
        let screen = Link::connect(vm)?;
        // A Linux guest has no helper, and says so quickly.
        let helper = Link::connect_to(vm, SESSION_PORT, Duration::from_millis(500)).ok();
        Ok(Self { screen: Some(screen), helper, later: None, card: None })
    }
}

/// Shows VM `vm`'s screen in a window titled `title` until the window is closed or the guest's
/// stream ends. On Guesthouse's own VMM a guest that restarts can get another VMM, and the window waits
/// for that one as long as the service may still hand it over. `width` and `height` are the window's
/// first client size and the size the guest is asked for. `measure` logs delays along the way
/// ([`crate::measure`]); it moves the guest's pointer on its own.
pub fn run(
    vm: u128,
    connection: Connection,
    title: &str,
    width: u32,
    height: u32,
    measure: bool,
    report: Report,
) -> Result<(), String> {
    let mut device =
        Device::on_preferred_card(connection.card.as_deref()).map_err(|error| format!("d3d11: {error}"))?;
    report(&format!("drawing on {}", device.adapter));
    let settings =
        std::env::var_os("LOCALAPPDATA").map(|base| std::path::PathBuf::from(base).join("Guesthouse"));
    let remember = width == 0 || height == 0;
    let (window, mut last_normal, mut last_saved) = if remember {
        let initial = match settings.as_deref().and_then(|folder| window_state::read(folder, title)) {
            Some(saved) => window_state::clamp_to_work(saved, work_area_for(saved)),
            None => window_state::default_window(active_work_area()),
        };
        let window = make_window_placed(title, initial).map_err(|error| format!("the window: {error}"))?;
        (window, (initial.x, initial.y, initial.width, initial.height), None)
    } else {
        let window = make_window(title, width, height).map_err(|error| format!("the window: {error}"))?;
        (window, (0, 0, width, height), None)
    };
    let (actual_w, actual_h) = client_size(window);
    let init_w = if actual_w > 0 { actual_w } else { width.max(1280) };
    let init_h = if actual_h > 0 { actual_h } else { height.max(720) };
    report(&format!("window opened at {init_w}x{init_h}"));
    let mut draw = Draw::new(&device, window).map_err(|error| format!("the swap chain: {error}"))?;
    draw.sdr_white = display::sdr_white(window);
    report(&format!("the window's monitor shows SDR white at {:.0} nits", draw.sdr_white * 80.0));
    // The bar over the picture: this machine's setting, and the window width and scale it's laid
    // out for.
    TOLD.with(|told| told.kept.set(settings.as_deref().is_some_and(|folder| bar::read_kept(folder, title))));
    let mut laid_out = (0u32, 0.0f32);
    let Connection { screen: mut link, mut helper, later, .. } = connection;
    // Text is copied and pasted between this PC and a Linux guest on Guesthouse's own VMM, by this machine's
    // setting.
    let mut clipboard = None;
    let mut machine = None;
    // For a moment after a text has come from the guest, the bar says so in place of the machine's name.
    let copied_from = format!("Copied from {title}");
    let mut copied_until: Option<Instant> = None;
    let mut name = title;
    take_clipboard(link.as_mut(), &mut clipboard, &mut machine, window, settings.as_deref(), title, report);
    // A Windows guest's session helper: the keyboard, the pointer and the window's size go there,
    // as only the user's session can use them. It's there from the start: a Windows guest's driver
    // sends its first frame only once Windows draws, which the helper has it do when a viewer comes.
    if helper.is_some() {
        report("the guest's session helper is connected");
    }
    if link.is_none() {
        report("waiting for the guest's screen to answer");
    }
    let xrgb = Format { fourcc: u32::from_le_bytes(*b"XR24"), modifier: 0 };
    let argb = Format { fourcc: u32::from_le_bytes(*b"AR24"), modifier: 0 };
    let refresh = display::refresh_millihertz(window);
    report(&format!("the window's monitor refreshes at {:.3} Hz", f64::from(refresh) / 1000.0));
    let mut asked = Mode { width: init_w, height: init_h, refresh_millihertz: refresh };
    let new_view = |asked: Mode| GuestView::new(vec![xrgb, argb], refresh.max(1), Some(asked));
    let mut view = new_view(asked);
    let mut pictures: Vec<Option<Picture>> = Vec::new();
    // Where the own VMM puts them, when that's in memory, and what was wrong there last.
    let mut places: Vec<u64> = Vec::new();
    let mut not_loaded: Option<String> = None;
    // A Windows guest's ring, which this side makes, and the one before it while its frames are
    // still out; and whether the frame to draw waits for the guest to let go of its slot.
    let mut guest_slots: Option<GuestSlots> = None;
    let mut old_slots: Option<GuestSlots> = None;
    let mut key_wait = false;
    // The frame on screen, held (not given back) so it can be drawn again when the window changes;
    // and frames no longer on screen, each with the fence value of the last draw that may read it,
    // given back once the GPU passes it. A frame given back may have its buffer freed by the guest
    // (seen: a GPU fault on the host when a released buffer was drawn after a guest's new ring),
    // so a frame is never drawn after it goes back.
    let mut current: Option<Frame> = None;
    let mut retiring: Vec<(u64, Frame)> = Vec::new();
    let mut counted = (0u64, Instant::now());
    let mut translate = Translate::default();
    let is_measuring = measure;
    let mut measure = measure.then(|| Measure::new(qpc_frequency()));
    let mut last_preview: Option<Instant> = None;
    const PREVIEW_INTERVAL: Duration = Duration::from_secs(8);
    let mut guest_cursor: Option<Cursor> = None;
    // The size of the picture last drawn, which the pointer's place is reckoned in.
    let mut picture_size: Option<(u32, u32)> = None;
    // Since when the VMM is gone, and what the link said then.
    let mut lost: Option<(Instant, String)> = None;
    let save_window_state = |last_normal: &mut (i32, i32, u32, u32), last_saved: &mut Option<SavedWindow>| {
        if !remember || is_fullscreen() || is_minimized(window) {
            return;
        }
        if !is_maximized(window)
            && let Some(rect) = window_rect(window)
            && rect.2 >= 320
            && rect.3 >= 200
        {
            *last_normal = rect;
        }
        let next = SavedWindow {
            x: last_normal.0,
            y: last_normal.1,
            width: last_normal.2,
            height: last_normal.3,
            maximized: is_maximized(window),
        };
        if *last_saved != Some(next)
            && let Some(folder) = &settings
            && window_state::write(folder, title, next).is_ok()
        {
            *last_saved = Some(next);
        }
    };
    send(&mut view, &mut link, &mut helper, report)?;
    loop {
        // SAFETY: waits on two events this owns and the thread's messages.
        let mut timeout = if key_wait {
            1
        } else {
            measure.as_ref().map_or(u32::MAX, |measure| {
                measure.wait(Instant::now()).as_millis().min(u128::from(u32::MAX - 1)) as u32
            })
        };
        // The bar's timers: the pointer resting at the top edge, or gone off the window.
        if let Some(at) = TOLD.with(|told| told.bar.borrow().next_tick()) {
            let until = at.saturating_duration_since(Instant::now()).as_micros().div_ceil(1000);
            timeout = timeout.min(until.min(u128::from(u32::MAX - 1)) as u32);
        }
        if let Some((since, _)) = &lost {
            let may_come = later.as_ref().is_some_and(|later| !later.is_over());
            let left = if may_come { NEXT_VMM.saturating_sub(since.elapsed()) } else { Duration::ZERO };
            timeout = timeout.min(left.as_millis() as u32 + 1);
        }
        let next_look = clipboard.as_ref().and_then(Clipboard::next_look);
        if let Some(at) = [next_look, copied_until].into_iter().flatten().min() {
            let until = at.saturating_duration_since(Instant::now()).as_micros().div_ceil(1000);
            timeout = timeout.min(until.min(u128::from(u32::MAX - 1)) as u32);
        }
        // The bar that says how to let go of the captured pointer.
        if let Some(until) = TOLD.with(|told| told.bar_told_until.get()) {
            timeout = timeout.min(until.saturating_duration_since(Instant::now()).as_millis() as u32 + 1);
        }
        // What the last turn changed about the bar is still to be drawn.
        if TOLD.with(|told| told.bar_changed.get()) {
            timeout = 0;
        }
        let mut events = vec![draw.passed];
        events.extend(link.as_ref().map(Link::arrived));
        events.extend(later.as_ref().map(Later::arrived));
        events.extend(clipboard.as_ref().map(Clipboard::arrived));
        unsafe { MsgWaitForMultipleObjects(Some(&events), false, timeout, QS_ALLINPUT) };
        if !pump() {
            if !is_measuring
                && last_preview.is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
                && let (Some(folder), Some(frame)) = (&settings, current.as_ref())
            {
                let mine = guest_slots.as_ref().is_some_and(|s| s.wanted.generation == frame.generation);
                let pic = if mine {
                    guest_slots.as_ref().and_then(|s| s.picture(frame.slot))
                } else {
                    pictures.get(frame.slot as usize).and_then(Option::as_ref)
                };
                if let Some(pic) = pic
                    && let Ok(encoded) =
                        crate::mcp_pipe::readback_texture(&device, &pic.texture, "jpeg", 85, Some(1280))
                {
                    let _ = crate::preview::write_atomic(folder, title, &encoded.bytes);
                }
            }
            save_window_state(&mut last_normal, &mut last_saved);
            return Ok(());
        }
        let mut redraw = TOLD.with(|told| told.repaint.take());
        if TOLD.with(|told| told.resized.take()) {
            draw.fit().map_err(|error| format!("resizing the swap chain: {error}"))?;
            redraw = true;
            capture::follow(window);
        }
        if let Some(shares) = TOLD.with(|told| told.clipboard.get().filter(|_| told.clipboard_changed.take()))
        {
            if let Some(clipboard) = &mut clipboard {
                clipboard.set_shares(shares);
            }
            if let Some(folder) = &settings
                && let Err(error) = clipboard::write_shared(folder, title, machine, shares)
            {
                report(&format!("saving the clipboard's setting: {error}"));
            }
        }
        if let Some(clipboard) = &mut clipboard
            && clipboard.look(TOLD.with(|told| told.focused.get()), Instant::now())
        {
            copied_until = Some(Instant::now() + COPIED_SHOWS);
        }
        if let Some((answer, at)) = clipboard.as_mut().and_then(Clipboard::take_answer)
            && let Some(input) = link.as_ref().and_then(Link::vmm_input)
        {
            input.answered(answer, at);
        }
        if let Some(clipboard) = clipboard.as_mut().filter(|clipboard| clipboard.is_over())
            && TOLD.with(|told| told.clipboard.take()).is_some()
        {
            report("there is no way to the guest's clipboard any more");
            clipboard.leave();
        }
        copied_until = copied_until.filter(|until| *until > Instant::now());
        let (client_width, _) = client_size(window);
        let window_scale = scale(window);
        let name_now = if copied_until.is_some() { copied_from.as_str() } else { title };
        if (client_width, window_scale) != laid_out || name != name_now {
            name = name_now;
            let layout = draw
                .bar_layout(client_width as f32, window_scale, name)
                .map_err(|error| format!("the bar: {error}"))?;
            if laid_out.0 == 0 {
                let pill = layout.pill;
                report(&format!("the bar: {}..{} x {}..{}", pill.left, pill.right, pill.top, pill.bottom));
            }
            TOLD.with(|told| {
                *told.layout.borrow_mut() = layout;
                told.scale.set(window_scale);
            });
            laid_out = (client_width, window_scale);
            redraw = true;
        }
        TOLD.with(|told| {
            if told.bar_told_until.get().is_some_and(|until| until <= Instant::now()) {
                told.bar_told_until.set(None);
                told.bar.borrow_mut().dismiss();
                told.bar_changed.set(true);
            }
            let situation = told.situation();
            if told.bar.borrow_mut().tick(situation, Instant::now()) {
                told.bar_changed.set(true);
            }
        });
        redraw |= TOLD.with(|told| told.bar_changed.take());
        if TOLD.with(|told| told.kept_changed.take())
            && let Some(folder) = &settings
            && let Err(error) = bar::write_kept(folder, title, TOLD.with(|told| told.kept.get()))
        {
            report(&format!("saving the bar's setting: {error}"));
        }
        if TOLD.with(|told| told.settled.take() && !told.sizing.get()) {
            save_window_state(&mut last_normal, &mut last_saved);
            // The window's size, and its monitor's refresh: it may have moved to another monitor.
            let (width, height) = client_size(window);
            draw.sdr_white = display::sdr_white(window);
            let mode = Mode { width, height, refresh_millihertz: display::refresh_millihertz(window) };
            if width > 0 && height > 0 && mode != asked {
                report(&format!(
                    "asking the guest for {width}x{height} at {:.3} Hz",
                    f64::from(mode.refresh_millihertz) / 1000.0
                ));
                view.resize(mode);
                asked = mode;
            }
        }
        let mut input_is_new = false;
        // Sockets that answered since the viewer opened: the guest's screen starts a new view (what
        // was said to no one is said again); a helper takes the keyboard, the pointer and the size.
        // Asked before the records are taken, as one can come right before the end.
        let is_over = later.as_ref().is_none_or(Later::is_over);
        for record in later.as_ref().map(Later::take).unwrap_or_default() {
            let record = match record {
                Ok(record) => record,
                Err(error) => {
                    report(&format!("the service's hand-over: {error}"));
                    continue;
                }
            };
            if let Some(shared) = record.screen.filter(|_| link.is_none()) {
                match handed::link(&shared) {
                    Ok(screen) => {
                        report("the guest's screen answered");
                        link = Some(screen);
                        view = new_view(asked);
                    }
                    Err(error) => report(&format!("the guest's screen's socket: {error}")),
                }
            }
            if let Some(shared) = record.helper.filter(|_| helper.is_none()) {
                match handed::link(&shared) {
                    Ok(session) => {
                        report("the guest's session helper answered");
                        helper = Some(session);
                        view.resize(asked);
                    }
                    Err(error) => report(&format!("the session helper's socket: {error}")),
                }
            }
            match record.own_vmm {
                None => {}
                // The VMM is still the same.
                Some(input @ OwnVmm::Input(_)) => {
                    input_is_new |= link.as_mut().is_some_and(|link| link.take_input(input));
                }
                Some(vmm) => match Link::open_vmm(vmm, false) {
                    // In place of the one before, whose end may not have been read yet.
                    Ok(next) => {
                        report("the machine's next VMM shows the screen");
                        (link, lost, picture_size) = (Some(next), None, None);
                        view = new_view(asked);
                        forget(&mut pictures, &mut places, &mut current, &mut retiring);
                        let (folder, link) = (settings.as_deref(), link.as_mut());
                        take_clipboard(link, &mut clipboard, &mut machine, window, folder, title, report);
                        (redraw, input_is_new) = (true, true);
                    }
                    Err(error) => report(&format!("the machine's next VMM: {error}")),
                },
            }
        }
        if let Some((_, why)) = lost.take_if(|(since, _)| is_over || since.elapsed() >= NEXT_VMM) {
            return Err(why);
        }
        for packet in link.as_ref().map(Link::take).unwrap_or_default() {
            let packet = match packet {
                Ok(packet) => packet,
                Err(why) if later.is_some() && link.as_ref().is_some_and(Link::may_have_a_next) => {
                    report(&format!("waiting for the machine's next VMM: {why}"));
                    (link, lost, picture_size) = (None, Some((Instant::now(), why)), None);
                    view = new_view(asked);
                    forget(&mut pictures, &mut places, &mut current, &mut retiring);
                    let folder = settings.as_deref();
                    take_clipboard(None, &mut clipboard, &mut machine, window, folder, title, report);
                    redraw = true;
                    break;
                }
                Err(why) => return Err(why),
            };
            match view.take(packet) {
                Ok(Change::Buffers { generation, handles }) if has_memory(&link) => {
                    // Each gets a texture of this side's once a picture comes that is in it.
                    pictures = handles.iter().map(|_| None).collect();
                    report(&format!("ring {generation}: {} places in memory", handles.len()));
                    places = handles;
                    retiring.extend(current.take().map(|frame| (draw.last_value(), frame)));
                }
                Ok(Change::Buffers { generation, handles }) => {
                    pictures = handles.iter().map(|handle| open(&draw, &device, *handle, report)).collect();
                    // None opened here, and nothing of this card's is held yet: the guest's card is
                    // another, so the window draws on that one (one swap chain to a window, so the
                    // old one goes first).
                    if pictures.iter().all(Option::is_none)
                        && current.is_none()
                        && retiring.is_empty()
                        && guest_slots.is_none()
                        && let Some(&first) = handles.first()
                        && let Some(other) = Device::on_card_opening(first, &device.adapter)
                    {
                        report(&format!("the guest's buffers are on {}: drawing there", other.adapter));
                        let sdr_white = draw.sdr_white;
                        drop(draw);
                        device = other;
                        draw =
                            Draw::new(&device, window).map_err(|error| format!("the swap chain: {error}"))?;
                        draw.sdr_white = sdr_white;
                        let (cw, _) = client_size(window);
                        let ws = scale(window);
                        if let Ok(layout) = draw.bar_layout(cw as f32, ws, name) {
                            TOLD.with(|told| {
                                *told.layout.borrow_mut() = layout;
                                told.scale.set(ws);
                            });
                            laid_out = (cw, ws);
                        } else {
                            laid_out = (0, 0.0);
                        }
                        pictures =
                            handles.iter().map(|handle| open(&draw, &device, *handle, report)).collect();
                    }
                    if let Some(link) = &link {
                        let opened = handles.iter().zip(&pictures).filter(|(_, picture)| picture.is_some());
                        link.close_opened(opened.map(|(&handle, _)| handle));
                    }
                    let opened = pictures.iter().flatten().count();
                    report(&format!("ring {generation}: {} buffers, {opened} opened", handles.len()));
                    retiring.extend(current.take().map(|frame| (draw.last_value(), frame)));
                }
                Ok(Change::MakeSlots(wanted)) => match GuestSlots::make(&device, &draw, vm, wanted) {
                    Ok((made, handles)) => {
                        report(&format!(
                            "ring {}: {} slots of {}x{} (DXGI format {}) made in guest process {}",
                            wanted.generation,
                            wanted.slots,
                            wanted.width,
                            wanted.height,
                            wanted.dxgi_format,
                            wanted.process_id
                        ));
                        view.slots_made(wanted, handles);
                        old_slots = guest_slots.replace(made);
                        retiring.extend(current.take().map(|frame| (draw.last_value(), frame)));
                    }
                    Err(error) => {
                        let mut switched = false;
                        if current.is_none() && retiring.is_empty() && guest_slots.is_none() {
                            for other in Device::other_cards(&device.adapter) {
                                if let Ok((raw, handles)) =
                                    crate::guest_slots::create_raw_slots(&other, vm, &wanted)
                                {
                                    report(&format!(
                                        "the guest's ring is on {}: switching from {}",
                                        other.adapter, device.adapter
                                    ));
                                    let sdr_white = draw.sdr_white;
                                    drop(draw);
                                    device = other;
                                    draw = Draw::new(&device, window)
                                        .map_err(|e| format!("the swap chain: {e}"))?;
                                    draw.sdr_white = sdr_white;
                                    let (cw, _) = client_size(window);
                                    let ws = scale(window);
                                    if let Ok(layout) = draw.bar_layout(cw as f32, ws, name) {
                                        TOLD.with(|told| {
                                            *told.layout.borrow_mut() = layout;
                                            told.scale.set(ws);
                                        });
                                        laid_out = (cw, ws);
                                    } else {
                                        laid_out = (0, 0.0);
                                    }
                                    let made = GuestSlots::from_raw(&draw, wanted, raw)?;
                                    report(&format!(
                                        "ring {}: {} slots of {}x{} (DXGI format {}) made in guest process {}",
                                        wanted.generation,
                                        wanted.slots,
                                        wanted.width,
                                        wanted.height,
                                        wanted.dxgi_format,
                                        wanted.process_id
                                    ));
                                    view.slots_made(wanted, handles);
                                    old_slots = guest_slots.replace(made);
                                    retiring.extend(current.take().map(|frame| (draw.last_value(), frame)));
                                    switched = true;
                                    break;
                                }
                            }
                        }
                        if !switched {
                            report(&format!("the guest's ring: {error}"));
                        }
                    }
                },
                Ok(Change::NoPicture) => {
                    retiring.extend(current.take().map(|frame| (draw.last_value(), frame)));
                    redraw = true;
                }
                Ok(Change::Cursor(picture)) => match Cursor::from_picture(&picture) {
                    Ok(made) => {
                        TOLD.with(|told| told.cursor.set(Some(made.0)));
                        // The old one goes once the window has the new one.
                        show_cursor(window);
                        drop(guest_cursor.replace(made));
                    }
                    Err(error) => report(&format!("the guest's cursor: {error}")),
                },
                Ok(Change::CursorMoved(moved)) => {
                    if let Some(measure) = &mut measure {
                        measure.cursor_moved(Instant::now());
                    }
                    if TOLD.with(|told| told.cursor_hidden.replace(!moved.visible)) == moved.visible {
                        show_cursor(window);
                    }
                }
                Ok(_) => {}
                Err(refused) => report(&format!("refused a packet: {refused:?}")),
            }
        }
        let mut replaced = None;
        let mut arrived = None;
        if let Some(frame) = view.next_frame() {
            if let Some(memory) = link.as_ref().and_then(Link::memory) {
                let slot = frame.slot as usize;
                let loaded = load(&draw, &device, memory, &places, &mut pictures, &frame);
                if let Err(error) = loaded {
                    // Nothing is shown of it. A VMM that goes on so is written down once.
                    pictures.get_mut(slot).map(Option::take);
                    if not_loaded.as_ref() != Some(&error) {
                        report(&error);
                        not_loaded = Some(error);
                    }
                }
            }
            replaced = current.replace(frame);
            counted.0 += 1;
            redraw = true;
            arrived = Some(qpc_now());
            if let Some(measure) = &mut measure {
                measure.frame_arrived(Instant::now());
            }
        }
        // Until the guest's picture comes, the bar shows and says so.
        let has_picture = current.is_some();
        if TOLD.with(|told| told.has_picture.replace(has_picture)) != has_picture {
            redraw = true;
            // The arrow of the wait gives way to the guest's pointer, or to none.
            show_cursor(window);
        }
        redraw |= std::mem::take(&mut key_wait);
        if redraw {
            let made_here = |frame: &Frame| {
                guest_slots.as_ref().is_some_and(|slots| slots.wanted.generation == frame.generation)
            };
            let mine = current.as_ref().is_some_and(made_here);
            let picture = match current {
                // A slot of the ring this side made is drawn only once the guest has let go of it.
                Some(frame) if mine => guest_slots.as_mut().and_then(|slots| slots.take(frame.slot)),
                Some(frame) => pictures.get(frame.slot as usize).and_then(Option::as_ref),
                None => None,
            };
            if mine && picture.is_none() {
                key_wait = true;
            } else {
                if let Some(picture) = picture {
                    picture_size = Some((picture.width, picture.height));
                }
                let shown = TOLD.with(|told| told.bar_shown().then(|| told.layout.borrow().clone()));
                let content = Content {
                    name,
                    hint: hint(),
                    hover: TOLD.with(|told| told.hover.get()),
                    fullscreen: is_fullscreen(),
                    maximized: is_maximized(window),
                };
                let bar = shown.as_ref().map(|layout| (layout, &content));
                draw.show(picture, bar).map_err(|error| drawing_failed(&draw, error))?;
                if !is_measuring
                    && let (Some(folder), Some(pic)) = (&settings, picture)
                    && last_preview.is_none_or(|t| t.elapsed() >= PREVIEW_INTERVAL)
                    && let Ok(encoded) =
                        crate::mcp_pipe::readback_texture(&device, &pic.texture, "jpeg", 85, Some(1280))
                {
                    let _ = crate::preview::write_atomic(folder, title, &encoded.bytes);
                    last_preview = Some(Instant::now());
                }
                if let (Some(measure), Some(arrived), Some(count)) =
                    (&mut measure, arrived, draw.present_count())
                {
                    measure.presented(count, arrived);
                }
            }
        }
        if let Some(measure) = &mut measure {
            if let Some((count, vblank)) = draw.on_screen() {
                measure.on_screen(count, vblank);
            }
            if let Some(input) = measure.tick(Instant::now(), picture_size.map(|size| draw.place(size))) {
                view.input(input);
            }
            for line in measure.report(Instant::now()) {
                report(&line);
            }
        }
        // The frame drawn over goes back once the GPU is past every draw that may read it: the
        // guest gets its buffer back as soon as the next frame is on screen.
        retiring.extend(replaced.map(|frame| (draw.last_value(), frame)));
        let passed = draw.passed_value();
        let (done, waiting): (Vec<_>, Vec<_>) = retiring.drain(..).partition(|(value, _)| *value <= passed);
        retiring = waiting;
        for (_, frame) in done {
            for slots in [&mut guest_slots, &mut old_slots].into_iter().flatten() {
                if slots.wanted.generation == frame.generation {
                    slots.give_back(frame.slot);
                }
            }
            view.shown(frame);
        }
        if let Some((value, _)) = retiring.first() {
            draw.wake_at(*value).map_err(|error| format!("the fence: {error}"))?;
        }
        let place = picture_size.map(|size| draw.place(size));
        input_is_new |= link.as_mut().is_some_and(Link::mend_input);
        if input_is_new {
            report("the VMM takes the keyboard and the pointer on another pipe");
            // It starts with the tablet there.
            capture::end(window);
        }
        capture::check(window);
        let own_vmm = link.as_ref().and_then(Link::vmm_input);
        TOLD.with(|told| told.own_vmm.set(own_vmm.is_some()));
        // It has the input before this turn's keys go out, and leaves it only after them.
        let focused = TOLD.with(|told| told.focused.get());
        if let Some(input) = own_vmm.filter(|_| focused) {
            input.typed_in(true);
        }
        let own_vmm = own_vmm.is_some();
        let raws = TOLD.with(|told| told.input.take());
        // A move that another follows straight after is passed over: a fast mouse gives the window
        // a move for each of its reports, and only where the pointer is now matters to the guest.
        let mut raws = raws.iter().peekable();
        while let Some(&raw) = raws.next() {
            if matches!(raw, Raw::At(..)) && matches!(raws.peek(), Some(Raw::At(..))) {
                continue;
            }
            if translate.is_fullscreen_key(raw) {
                toggle_fullscreen(window);
                continue;
            }
            if own_vmm && translate.is_capture_key(raw, m_key()) {
                send(&mut view, &mut link, &mut helper, report)?;
                toggle_capture(window, &link);
                continue;
            }
            if let Raw::Moved(x, y) = raw {
                // After what came before it.
                send(&mut view, &mut link, &mut helper, report)?;
                if let Some(input) = link.as_ref().and_then(Link::vmm_input) {
                    input.moved(x, y);
                }
                continue;
            }
            if let (Some(clipboard), Raw::Key { code, down: true }) = (&mut clipboard, raw)
                && let Some(chord) = clipboard::chord(code, translate.held_keys(), letter)
                && let Some(pause) = clipboard.pressed(chord, Instant::now())
            {
                // The guest gets the text, and only then the key that pastes it.
                send(&mut view, &mut link, &mut helper, report)?;
                if let Some(input) = link.as_ref().and_then(Link::vmm_input) {
                    input.pause(pause.length, pause.answer);
                }
            }
            for input in translate.take(raw, place) {
                view.input(input);
            }
        }
        send(&mut view, &mut link, &mut helper, report)?;
        if TOLD.with(|told| told.capture_asked.take()) {
            toggle_capture(window, &link);
        }
        if let Some(input) = link.as_ref().and_then(Link::vmm_input) {
            // It ends in the window's procedure too.
            if !TOLD.with(|told| told.captured.get()) {
                input.capture(false);
            }
            if !focused {
                input.typed_in(false);
            }
        }
        if counted.1.elapsed() >= Duration::from_secs(5) {
            let rate = counted.0 as f64 / counted.1.elapsed().as_secs_f64();
            report(&format!("{rate:.1} frames a second"));
            counted = (0, Instant::now());
        }
    }
}

/// Has the window's `clipboard` go on with the way to the guest that `link` has, or go without one. Through the VMMs of
/// one `machine` the person's choice stays, and what the guest was given stays known. `folder` and `title` say where
/// that choice was saved.
fn take_clipboard(
    link: Option<&mut Link>,
    clipboard: &mut Option<Clipboard>,
    machine: &mut Option<u128>,
    window: HWND,
    folder: Option<&Path>,
    title: &str,
    report: Report,
) {
    let went_on = match (link.and_then(Link::take_clipboard), &mut *clipboard) {
        (None, last) => {
            last.iter_mut().for_each(Clipboard::leave);
            TOLD.with(|told| told.clipboard.set(None));
            return;
        }
        (Some(way), Some(last)) if way.machine == *machine => last.go_on(way.port),
        (Some(way), last) => {
            *machine = way.machine;
            let shares = folder.is_some_and(|folder| clipboard::read_shared(folder, title, way.machine));
            Clipboard::new(way.port, Box::new(WindowClipboard::new(window)), shares)
                .map(|made| *last = Some(made))
        }
    };
    let went_on = went_on.map_err(|error| report(&format!("the clipboard: {error}")));
    let shares = clipboard.as_ref().filter(|_| went_on.is_ok()).map(Clipboard::shares);
    TOLD.with(|told| told.clipboard.set(shares));
}

/// Lets go of all that is of a VMM which has gone. Nobody is left to give a frame back to.
fn forget(
    pictures: &mut Vec<Option<Picture>>,
    places: &mut Vec<u64>,
    current: &mut Option<Frame>,
    retiring: &mut Vec<(u64, Frame)>,
) {
    pictures.clear();
    places.clear();
    *current = None;
    retiring.clear();
}

/// What the view has to say: the keyboard, the pointer and the window's size to a Windows guest's
/// session helper when there is one, everything else (and all of it for a Linux guest) to the
/// guest's screen.
fn send(
    view: &mut GuestView,
    link: &mut Option<Link>,
    helper: &mut Option<Link>,
    report: Report,
) -> Result<(), String> {
    // Until the guest's screen answers there's no one to tell; it gets a new view when it does.
    let Some(link) = link else {
        view.outgoing();
        return Ok(());
    };
    let (for_helper, for_guest): (Vec<Packet>, Vec<Packet>) = view
        .outgoing()
        .into_iter()
        .partition(|packet| helper.is_some() && matches!(packet, Packet::Input(_) | Packet::Mode(_)));
    link.send(for_guest).map_err(|error| format!("writing to the guest: {error}"))?;
    if let Some(session) = helper
        && let Err(error) = session.send(for_helper)
    {
        report(&format!("the session helper went: {error}"));
        *helper = None;
    }
    Ok(())
}

/// Captures the pointer, or lets go of it.
fn toggle_capture(window: HWND, link: &Option<Link>) {
    if TOLD.with(|told| told.captured.get()) {
        capture::end(window);
        return;
    }
    let has_mouse = |input: &VmmInput| input.capture(true);
    if !link.as_ref().and_then(Link::vmm_input).is_some_and(has_mouse) || !capture::begin(window) {
        TOLD.with(|told| {
            told.no_mouse.set(true);
            told.bar_changed.set(true);
        });
    }
}

/// What the bar's hint says: where the keys go.
fn hint() -> &'static str {
    TOLD.with(|told| match (told.has_picture.get(), told.focused.get()) {
        _ if told.captured.get() => "Mouse captured, Ctrl+Alt+M lets go of it",
        _ if told.no_mouse.get() => "The mouse can't be captured now",
        (false, _) => "Waiting for the screen",
        (true, true) => "Keys go to the guest until you switch away",
        (true, false) => "Click the screen to send it keys",
    })
}

fn qpc_frequency() -> i64 {
    let mut frequency = 0;
    // SAFETY: writes the counter's frequency.
    let _ = unsafe { QueryPerformanceFrequency(&mut frequency) };
    frequency
}

fn qpc_now() -> i64 {
    let mut now = 0;
    // SAFETY: writes the counter.
    let _ = unsafe { QueryPerformanceCounter(&mut now) };
    now
}

/// A failed draw, with why the GPU dropped the device when it did.
fn drawing_failed(draw: &Draw, error: windows::core::Error) -> String {
    match draw.removed_reason() {
        Some(reason) => format!("drawing: {error}; the device was removed: {reason}"),
        None => format!("drawing: {error}"),
    }
}

fn has_memory(link: &Option<Link>) -> bool {
    link.as_ref().is_some_and(|link| link.memory().is_some())
}

/// Copies a frame out of the own VMM's memory into its slot's texture, which is made for the first of its size.
fn load(
    draw: &Draw,
    device: &Device,
    memory: &FrameMemory,
    places: &[u64],
    pictures: &mut [Option<Picture>],
    frame: &Frame,
) -> Result<(), String> {
    let slot = frame.slot as usize;
    let (Some(&place), Some(picture)) = (places.get(slot), pictures.get_mut(slot)) else {
        return Err(format!("a picture in slot {slot}, which there isn't"));
    };
    let old = picture.as_ref().map(|picture| &picture.texture);
    let texture = memory.load(device, place, &frame.descriptor, old)?;
    if old != Some(&texture) {
        *picture = Some(draw.picture_of(texture).map_err(|error| format!("a picture: {error}"))?);
    }
    Ok(())
}

fn open(draw: &Draw, device: &Device, handle: u64, report: Report) -> Option<Picture> {
    match draw.picture(device, handle) {
        Ok(picture) => {
            report(&format!(
                "buffer {handle:#x}: {}x{} format {} bind {:#x}",
                picture.width, picture.height, picture.format.0, picture.bind_flags
            ));
            Some(picture)
        }
        Err(error) => {
            report(&format!("buffer {handle:#x} didn't open: {error}"));
            None
        }
    }
}
