//! Pure-Rust Wayland `app_windows` hub on `calloop` (epoll): manages multiple per-app
//! `xdg_toplevel` and `xdg_popup` surfaces, shared zero-copy `HeldFrame` fanout, `SecureWindow`,
//! `SuperTap`, clipboard, file drop, and guest helper layout sync.

use super::dispatch::apply_hover_cursor;
use super::identity;
use super::plan::{
    HostChange, Order, ScaleFollow, SizeFollow, Step, focus_request, follow_guest_state, follow_host_state,
    owner_window, point_for, steps, tablet_value,
};
use super::published::Published;
use super::screen_sync::OutputInfo;
use super::super_tap::SuperTap;
use super::view::{AppView, ViewRole, secure_cell};
use crate::bench::LatencyTracker;
use crate::frames::dmabuf_feedback;
use crate::frames::slot_hold::HeldFrame;
use crate::frames::socket_frames::SocketFrames;
use crate::frames::{CursorUpdate, FrameSource, RingSyncFds};
use crate::session::clipboard_worker::ClipboardWorker;
use crate::session::files_worker::{FileEvent, FileLink};
use crate::session::window_size::GuestSizer;
use crate::session::{ABS_MIN_INTERVAL, abs_flush_due, wheel_steps};
use crate::wayland::clipboard::WaylandData;
use crate::wayland::input::SeatInput;
use crate::wayland::output_colours::ColourTracker;
use crate::wayland::own_surface::OwnSurfaceGlobals;
use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use calloop_wayland_source::WaylandSource;
use guesthouse_app_core::app_windows::{
    Desktop, Fields, MachineLink, Request, Size, Status, Surface, Update, connect, modes, viewer_lock,
};
use guesthouse_app_core::context::Context;
use guesthouse_app_core::input::{Guest, INPUT_SOCKET, TABLET};
use guesthouse_app_core::log::write_log;
use guesthouse_app_core::machine::Machine;
use guesthouse_app_core::screen_gpu::memory_frames;
use guesthouse_app_core::tasks::{State as VmState, slot_of, status as vm_status};
use guesthouse_daemon::slot::Slot;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_compositor::WlCompositor, wl_data_device_manager::WlDataDeviceManager, wl_shm::WlShm,
    wl_subcompositor::WlSubcompositor,
};
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::content_type::v1::client::wp_content_type_manager_v1::WpContentTypeManagerV1;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1;
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewporter::WpViewporter;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;

pub struct AppWindowsHub {
    pub context: Arc<Context>,
    pub machine: Machine,
    pub run_slot: Slot,
    pub run_folder: PathBuf,
    _viewer_lock: viewer_lock::ViewerLock,
    conn: Connection,
    pub(super) qh: QueueHandle<Self>,
    loop_handle: LoopHandle<'static, Self>,
    pub compositor: Option<WlCompositor>,
    pub subcompositor: Option<WlSubcompositor>,
    pub shm: Option<WlShm>,
    pub wm_base: Option<XdgWmBase>,
    pub viewporter: Option<WpViewporter>,
    pub single_pixel: Option<WpSinglePixelBufferManagerV1>,
    pub frac_scale_mgr: Option<WpFractionalScaleManagerV1>,
    pub content_type_mgr: Option<WpContentTypeManagerV1>,
    pub tearing_mgr: Option<WpTearingControlManagerV1>,
    pub presentation: Option<WpPresentation>,
    pub dmabuf: Option<ZwpLinuxDmabufV1>,
    pub default_feedback: Option<ZwpLinuxDmabufFeedbackV1>,
    pub default_feedback_reading: dmabuf_feedback::Reading,
    pub default_tranches: Vec<dmabuf_feedback::Tranche>,
    pub last_preferred_scale: Option<f64>,
    pub syncobj_mgr: Option<WpLinuxDrmSyncobjManagerV1>,
    pub ring_sync: Option<RingSyncFds>,
    pub cursor_shape_mgr: Option<WpCursorShapeManagerV1>,
    pub decoration_mgr: Option<ZxdgDecorationManagerV1>,
    pub data_mgr: Option<WlDataDeviceManager>,
    pub colour: ColourTracker,
    pub seat: SeatInput,
    pub data: WaylandData,
    pub outputs: HashMap<u32, OutputInfo>,
    pub link: MachineLink,
    pub sizer: Option<GuestSizer>,
    pub can_said: bool,
    pub screen_said: Option<(Size, Size)>,
    pub gpu_socket: Option<SocketFrames>,
    pub guest_input: Option<Guest>,
    pub guest_tablet_primed: bool,
    pub clipboard: Option<ClipboardWorker>,
    pub files: Option<Arc<FileLink>>,
    pub published: Published,
    pub views: HashMap<u32, AppView>,
    pub by_cell: HashMap<String, u32>,
    pub hosted: BTreeMap<String, bool>,
    pub secure_surface: Option<u32>,
    pub focused_surface: Option<u32>,
    pub screen_size: Size,
    pub latest_frame: Option<HeldFrame>,
    pub scale_follow: ScaleFollow,
    pub size_follow: SizeFollow,
    pub super_tap: SuperTap,
    pub keys_down: BTreeSet<u32>,
    pub buttons_down: BTreeSet<&'static str>,
    pub last_pointer: Option<(i64, i64)>,
    pub pending_abs: Option<(i64, i64)>,
    pub last_abs_sent: Option<Instant>,
    pub wheel_rest: f64,
    pub saw_axis_v120: bool,
    pub memory_frames: bool,
    pub wants_tiles: bool,
    pub sync_allowed: bool,
    pub socket_fd_token: Option<RegistrationToken>,
    pub release_ping: calloop::ping::Ping,
    pub bench: LatencyTracker,
    pub running: bool,
    frames_sent: u64,
}

impl AppWindowsHub {
    pub fn run(context: Arc<Context>, machine: Machine) -> Result<(), String> {
        // Mask termination signals before spawning any helper threads so signalfd catches them cleanly.
        let sigs =
            Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP]).map_err(|e| e.to_string())?;
        let slot = slot_of(&context, &machine);
        let Some(run_slot) = slot else {
            return Err(format!("{} is not running", machine.name));
        };
        let Some(lock) = viewer_lock::take(&context, run_slot).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        let _ = lock.record_pid();
        // A machine shows either its full screen or its app windows, never both simultaneously.
        if modes::screen_open(&context, run_slot).unwrap_or(false) {
            let text = modes::screen_open_text(&machine);
            eprintln!("{text}");
            let _ = write_log(&context, &format!("app windows for {}: not started. {text}", machine.name));
            return Ok(());
        }
        let run_folder = context.run_folder(Some(run_slot));

        let link = connect(&context, &machine, slot).map_err(|f| f.to_string())?;
        identity::init(context.clone(), machine.clone(), slot);

        let conn = Connection::connect_to_env().map_err(|e| format!("wayland connect: {e}"))?;
        let mut event_loop: EventLoop<'static, Self> = EventLoop::try_new().map_err(|e| e.to_string())?;
        let loop_handle = event_loop.handle();
        let mut queue = conn.new_event_queue::<Self>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());

        let (release_ping, release_src) = calloop::ping::make_ping().map_err(|e| e.to_string())?;
        let (clip_tx, clip_rx) = calloop::channel::channel::<String>();
        let (files_tx, files_rx) = calloop::channel::channel::<FileEvent>();

        let clipboard = machine
            .clipboard
            .then(|| ClipboardWorker::start(context.clone(), machine.clone(), slot, clip_tx));
        let files = Some(FileLink::new(context.clone(), machine.clone(), slot, files_tx));
        let sizer = GuestSizer::start(context.clone(), machine.clone(), slot);
        let mem = memory_frames(&context, &machine);

        let (data_tx, data_rx) = calloop::channel::channel::<crate::wayland::clipboard::WaylandDataEvent>();
        let mut hub = Self {
            context,
            machine,
            run_slot,
            run_folder: run_folder.clone(),
            _viewer_lock: lock,
            conn: conn.clone(),
            qh: qh.clone(),
            loop_handle: loop_handle.clone(),
            compositor: None,
            subcompositor: None,
            shm: None,
            wm_base: None,
            viewporter: None,
            single_pixel: None,
            frac_scale_mgr: None,
            content_type_mgr: None,
            tearing_mgr: None,
            presentation: None,
            dmabuf: None,
            default_feedback: None,
            default_feedback_reading: dmabuf_feedback::Reading::default(),
            default_tranches: Vec::new(),
            last_preferred_scale: None,
            syncobj_mgr: None,
            ring_sync: None,
            cursor_shape_mgr: None,
            decoration_mgr: None,
            data_mgr: None,
            colour: ColourTracker::default(),
            seat: SeatInput::new(),
            data: WaylandData::new(data_tx),
            outputs: HashMap::new(),
            link,
            sizer,
            can_said: false,
            screen_said: None,
            gpu_socket: None,
            guest_input: None,
            guest_tablet_primed: false,
            clipboard,
            files,
            published: Published::new(run_folder),
            views: HashMap::new(),
            by_cell: HashMap::new(),
            hosted: BTreeMap::new(),
            secure_surface: None,
            focused_surface: None,
            screen_size: Size { w: 1920, h: 1080 },
            latest_frame: None,
            scale_follow: ScaleFollow::default(),
            size_follow: SizeFollow::default(),
            super_tap: SuperTap::default(),
            keys_down: BTreeSet::new(),
            buttons_down: BTreeSet::new(),
            last_pointer: None,
            pending_abs: None,
            last_abs_sent: None,
            wheel_rest: 0.0,
            saw_axis_v120: false,
            memory_frames: mem,
            wants_tiles: !mem,
            sync_allowed: true,
            socket_fd_token: None,
            release_ping,
            bench: LatencyTracker::default(),
            running: true,
            frames_sent: 0,
        };

        queue.roundtrip(&mut hub).map_err(|e| e.to_string())?;
        if let Some(dm) = &hub.dmabuf {
            hub.default_feedback = Some(dm.get_default_feedback(&qh, 0));
        }
        queue.roundtrip(&mut hub).map_err(|e| e.to_string())?;
        WaylandSource::new(conn, queue).insert(loop_handle.clone()).map_err(|e| e.to_string())?;

        let _ = loop_handle.insert_source(sigs, |_, _, h: &mut Self| h.running = false);
        let _ = loop_handle.insert_source(release_src, |_, _, h: &mut Self| {
            if let Some(s) = h.gpu_socket.as_mut() {
                s.keep_up();
            }
            h.pump_frames();
        });
        let _ = loop_handle.insert_source(data_rx, |ev, _, h: &mut Self| {
            if let calloop::channel::Event::Msg(ev) = ev {
                h.handle_data_event(ev);
            }
        });
        let _ = loop_handle.insert_source(clip_rx, |ev, _, h: &mut Self| {
            if let calloop::channel::Event::Msg(text) = ev
                && let Some(cw) = h.clipboard.as_mut()
                && let Some(text) = cw.on_guest_text(text)
                && let Some(mgr) = &h.data_mgr
            {
                let qh = h.qh.clone();
                h.data.set_clipboard_text(mgr, h.seat.last_input_serial, text, &qh);
            }
        });
        let _ = loop_handle.insert_source(files_rx, |ev, _, h: &mut Self| {
            if let calloop::channel::Event::Msg(FileEvent::StartHostDrag { landing, .. }) = ev
                && let (Some(mgr), Some(sid)) = (&h.data_mgr, h.focused_surface)
                && let Some(view) = h.views.get(&sid)
                && let Ok(paths) = landing.wait()
            {
                let qh = h.qh.clone();
                let surf = view.surface.clone();
                h.data.start_drag_out(mgr, &surf, h.seat.last_input_serial, paths, &qh);
            }
        });

        // 50ms helper & view-size poll (responsive layout updates without spinning CPU).
        let _ = loop_handle.insert_source(
            Timer::from_duration(Duration::from_millis(50)),
            |_, _, h: &mut Self| {
                h.poll_helper();
                h.tick_views();
                TimeoutAction::ToDuration(Duration::from_millis(50))
            },
        );

        // 2s status, reconnect, and published open-windows flush.
        let _ =
            loop_handle.insert_source(Timer::from_duration(Duration::from_secs(2)), |_, _, h: &mut Self| {
                h.tick_2s();
                TimeoutAction::ToDuration(Duration::from_secs(2))
            });

        hub.ensure_connections();
        hub.log("app windows: pure-Wayland viewer started");

        while hub.running {
            let timeout = if hub.pending_abs.is_some() {
                Some(ABS_MIN_INTERVAL)
            } else {
                Some(Duration::from_millis(100))
            };
            let timeout = timeout.min(hub.seat.repeat.wait(Instant::now()).or(timeout));
            event_loop.dispatch(timeout, &mut hub).map_err(|e| e.to_string())?;
            // A held key pressed again. Super held back as a tap isn't down in the guest.
            if let Some(key) = hub.seat.repeat.due(Instant::now())
                && hub.keys_down.contains(&key)
            {
                hub.send_guest_key(key, true);
            }
            hub.flush_pending_abs_if_due();
            hub.pump_frames();
            let _ = hub.conn.flush();
        }

        hub.release_held_input();
        hub.published.clear();
        if let Some(f) = hub.files.take() {
            f.stop();
        }
        hub.log(&format!("app windows: stopped (sent={}) {}", hub.frames_sent, hub.bench.summary()));
        Ok(())
    }

    pub fn log(&self, text: &str) {
        let _ = write_log(&self.context, text);
    }

    pub fn send_request(&mut self, req: Request) {
        self.link.client.request(req);
    }

    fn ensure_connections(&mut self) {
        if modes::screen_open(&self.context, self.run_slot).unwrap_or(false) {
            if modes::screen_open_settled(&self.context, self.run_slot) {
                self.running = false;
            }
            return;
        }
        if self.guest_input.as_ref().is_some_and(|g| !g.alive()) {
            self.guest_input = None;
            self.guest_tablet_primed = false;
        }
        if self.guest_input.is_none()
            && let Ok(g) = Guest::connect(&self.run_folder.join(INPUT_SOCKET))
        {
            self.guest_input = Some(g);
            self.guest_tablet_primed = false;
        }
        if !self.guest_tablet_primed
            && let Some(g) = self.guest_input.as_mut()
            && g.knows_mice()
        {
            g.point_with(TABLET);
            g.flush();
            self.guest_tablet_primed = true;
        }
        if self.gpu_socket.as_ref().is_some_and(|s| !s.alive()) {
            if self.gpu_socket.as_ref().is_some_and(SocketFrames::sync_rejected) {
                self.sync_allowed = false;
                self.log("frames: daemon does not support explicit sync; reconnecting with implicit sync");
            }
            if let Some(tok) = self.socket_fd_token.take() {
                self.loop_handle.remove(tok);
            }
            self.gpu_socket = None;
        }
        if self.gpu_socket.is_none() {
            let rate = self.outputs.values().map(|o| o.refresh_mhz).max().unwrap_or(60_000);
            let peak = self.colour.peak_nits_for(None);
            let offered = dmabuf_feedback::offered_formats(&self.default_tranches);
            // Multiple app-window surfaces share each `HeldFrame` simultaneously (and re-commit on
            // configure/crop changes), so they cannot share a single per-frame DRM syncobj release
            // timeline point. Keep zero-copy tiled dmabufs with implicit sync + `BufferHolds`
            // refcounting until every surface has released its `wl_buffer`.
            if let Ok(sock) = SocketFrames::connect(
                &self.run_folder,
                offered,
                rate,
                peak,
                self.memory_frames,
                self.wants_tiles,
                false,
                Some(self.release_ping.clone()),
            ) {
                self.gpu_socket = Some(sock);
                self.register_socket_wake();
            }
        }
    }

    fn register_socket_wake(&mut self) {
        if let Some(tok) = self.socket_fd_token.take() {
            self.loop_handle.remove(tok);
        }
        let dup = self
            .gpu_socket
            .as_ref()
            .and_then(|s| s.wake_fd())
            .and_then(|fd| rustix::io::fcntl_dupfd_cloexec(fd, 0).ok());
        if let Some(dup) = dup
            && let Ok(tok) = self.loop_handle.insert_source(
                Generic::new(dup, Interest::READ, Mode::Level),
                |_, _, h: &mut Self| {
                    h.pump_frames();
                    Ok(PostAction::Continue)
                },
            )
        {
            self.socket_fd_token = Some(tok);
        }
    }

    fn poll_helper(&mut self) {
        let updates = self.link.client.poll();
        for upd in updates {
            match upd {
                Update::Changes(changes) => {
                    let plan_steps = steps(&changes, self.link.client.model(), &mut self.hosted);
                    for step in plan_steps {
                        self.apply_step(step);
                    }
                }
                Update::Note(note) => self.log(&format!("app windows: {note}")),
                Update::Status(status) => {
                    self.can_said = false;
                    self.screen_said = None;
                    if matches!(status, Status::Up) {
                        self.scale_follow.link_up();
                    }
                    self.log(&format!("app windows: the link is {status:?}"));
                }
                Update::Answered { .. } => {}
            }
        }
        self.follow_screen();
    }

    fn apply_step(&mut self, step: Step) {
        match step {
            Step::Restart => {
                let ids: Vec<u32> = self.views.keys().copied().collect();
                for sid in ids {
                    self.close_surface(sid);
                }
            }
            Step::Open(id) => {
                let Some(cell) = self.link.client.model().get(&id).cloned() else { return };
                self.open_cell(cell);
            }
            Step::Close(id) => {
                if let Some(sid) = self.by_cell.get(&id).copied() {
                    self.close_surface(sid);
                }
            }
            Step::Update { id, what } => {
                let Some(cell) = self.link.client.model().get(&id).cloned() else { return };
                self.update_cell(cell, what);
            }
            Step::Screen(size) => {
                if self.screen_size != size {
                    self.scale_follow.screen_changed();
                }
                self.screen_size = size;
                self.log(&format!("app windows: the guest's screen is {}x{}", size.w, size.h));
                if let Some(sid) = self.secure_surface
                    && let Some(view) = self.views.get_mut(&sid)
                {
                    view.cell = secure_cell(size);
                }
                let sids: Vec<u32> = self.views.keys().copied().collect();
                for sid in sids {
                    self.redraw_view(sid);
                }
            }
            Step::Desktop(desktop) => self.sync_secure_desktop(desktop),
        }
    }

    fn open_cell(&mut self, cell: guesthouse_app_core::app_windows::Cell) {
        if self.by_cell.contains_key(&cell.id) {
            return;
        }
        let (Some(comp), Some(subcomp), Some(wm)) =
            (self.compositor.clone(), self.subcompositor.clone(), self.wm_base.clone())
        else {
            return;
        };
        let globals = OwnSurfaceGlobals {
            compositor: &comp,
            subcompositor: &subcomp,
            viewporter: self.viewporter.as_ref(),
            dmabuf: self.dmabuf.as_ref(),
            syncobj_mgr: self.syncobj_mgr.as_ref(),
            content_type: self.content_type_mgr.as_ref(),
            tearing: self.tearing_mgr.as_ref(),
            colour: &self.colour,
        };
        let qh = self.qh.clone();

        let view = if cell.popup {
            let Some(parent_sid) = self.by_cell.get(&cell.parent).copied() else { return };
            let Some(parent) = self.views.get(&parent_sid) else { return };
            AppView::open_popup(
                cell.clone(),
                parent,
                &globals,
                &wm,
                self.shm.as_ref(),
                self.single_pixel.as_ref(),
                self.frac_scale_mgr.as_ref(),
                &qh,
            )
        } else {
            let app_id = identity::app_id_for(&cell);
            let default_scale = self
                .last_preferred_scale
                .unwrap_or_else(|| f64::from(self.outputs.values().map(|o| o.scale).max().unwrap_or(1)));
            AppView::open_toplevel(
                cell.clone(),
                app_id,
                false,
                None,
                None,
                &globals,
                &wm,
                self.shm.as_ref(),
                self.single_pixel.as_ref(),
                self.frac_scale_mgr.as_ref(),
                self.decoration_mgr.as_ref(),
                default_scale,
                &qh,
            )
        };

        let sid = view.surface_id;
        let mut view = view;
        if let (Some(mgr), Some(rs)) = (&self.syncobj_mgr, &self.ring_sync) {
            view.own.import_sync_timelines(mgr, rs, &qh);
        }
        if let ViewRole::Toplevel { app_id: Some(ref aid), .. } = view.role {
            self.published.set(sid, aid.clone());
        }
        self.by_cell.insert(cell.id.clone(), sid);
        self.views.insert(sid, view);
        self.apply_pending_parents();
        self.log(&format!("app windows: opened {} ({})", cell.id, cell.title));
    }

    fn update_cell(&mut self, cell: guesthouse_app_core::app_windows::Cell, what: Fields) {
        let Some(&sid) = self.by_cell.get(&cell.id) else { return };
        let mut new_app_id = None;
        if let Some(view) = self.views.get_mut(&sid) {
            view.cell = cell.clone();
            if what.title
                && let ViewRole::Toplevel { toplevel, .. } = &view.role
            {
                toplevel.set_title(cell.title.clone());
            }
            if what.other
                && let ViewRole::Toplevel { toplevel, app_id, .. } = &mut view.role
                && let Some(aid) = identity::app_id_for(&cell)
                && app_id.as_deref() != Some(aid.as_str())
            {
                toplevel.set_app_id(aid.clone());
                *app_id = Some(aid.clone());
                new_app_id = Some(aid);
            }
            if what.maximized
                && let ViewRole::Toplevel { toplevel, maximized, .. } = &view.role
            {
                if *maximized {
                    toplevel.unset_maximized();
                } else {
                    toplevel.set_maximized();
                }
            }
            if what.state {
                let (next, order) = follow_guest_state(view.presence, cell.state);
                view.presence = next;
                if let ViewRole::Toplevel { toplevel, can_minimize, .. } = &view.role
                    && matches!(order, Order::Minimize)
                    && *can_minimize
                {
                    toplevel.set_minimized();
                }
            }
            if what.popup_link
                && let ViewRole::Toplevel { owner_pending, .. } = &mut view.role
            {
                *owner_pending = owner_window(&cell, &self.hosted).map(str::to_owned);
            }
        }
        if let Some(aid) = new_app_id {
            self.published.set(sid, aid);
        }
        self.apply_pending_parents();
        if what.cell {
            if let (Some(comp), Some(view)) = (self.compositor.clone(), self.views.get_mut(&sid)) {
                let wanted = view.wanted_size();
                if view.configured && view.is_free() && (view.width, view.height) != wanted {
                    let qh = self.qh.clone();
                    view.resize_parent(wanted.0, wanted.1, &comp, &qh);
                }
            }
            self.redraw_view(sid);
        }
    }

    pub(super) fn apply_pending_parents(&mut self) {
        let pairs: Vec<(u32, String)> = self
            .views
            .iter()
            .filter_map(|(&sid, v)| {
                if let ViewRole::Toplevel { owner_pending: Some(ref owner), .. } = v.role {
                    Some((sid, owner.clone()))
                } else {
                    None
                }
            })
            .collect();
        for (child_sid, owner_cell_id) in pairs {
            let owner_tl = self
                .by_cell
                .get(&owner_cell_id)
                .and_then(|osid| self.views.get(osid))
                .filter(|ov| ov.committed)
                .and_then(|ov| match &ov.role {
                    ViewRole::Toplevel { toplevel, .. } => Some(toplevel.clone()),
                    _ => None,
                });
            if let (Some(otl), Some(child)) = (owner_tl, self.views.get_mut(&child_sid))
                && let ViewRole::Toplevel { toplevel, owner_pending, .. } = &mut child.role
            {
                toplevel.set_parent(Some(&otl));
                *owner_pending = None;
            }
        }
    }

    fn sync_secure_desktop(&mut self, desktop: Desktop) {
        if desktop == Desktop::Normal {
            if let Some(sid) = self.secure_surface.take() {
                let came_from = self.views.remove(&sid).and_then(|v| match v.role {
                    ViewRole::Secure { ref came_from, .. } => came_from.clone(),
                    _ => None,
                });
                if let Some(prev) = came_from {
                    self.send_request(Request::Focus { id: prev });
                }
            }
            return;
        }
        if self.secure_surface.is_some() {
            return;
        }
        let (Some(comp), Some(subcomp), Some(wm)) =
            (self.compositor.clone(), self.subcompositor.clone(), self.wm_base.clone())
        else {
            return;
        };
        let came_from = self.focused_surface.and_then(|sid| self.views.get(&sid)).map(|v| v.cell_id.clone());
        let globals = OwnSurfaceGlobals {
            compositor: &comp,
            subcompositor: &subcomp,
            viewporter: self.viewporter.as_ref(),
            dmabuf: self.dmabuf.as_ref(),
            syncobj_mgr: self.syncobj_mgr.as_ref(),
            content_type: self.content_type_mgr.as_ref(),
            tearing: self.tearing_mgr.as_ref(),
            colour: &self.colour,
        };
        let view = AppView::open_toplevel(
            secure_cell(self.screen_size),
            None,
            true,
            Some(desktop),
            came_from,
            &globals,
            &wm,
            self.shm.as_ref(),
            self.single_pixel.as_ref(),
            self.frac_scale_mgr.as_ref(),
            self.decoration_mgr.as_ref(),
            1.0,
            &self.qh.clone(),
        );
        let sid = view.surface_id;
        self.secure_surface = Some(sid);
        self.views.insert(sid, view);
    }

    pub(super) fn close_surface(&mut self, sid: u32) {
        if let Some(view) = self.views.remove(&sid) {
            self.by_cell.remove(&view.cell_id);
            self.published.remove(sid);
            if self.focused_surface == Some(sid) {
                self.focused_surface = None;
            }
            if self.secure_surface == Some(sid) {
                self.secure_surface = None;
            }
        }
    }

    fn pump_frames(&mut self) {
        if let Some(sock) = self.gpu_socket.as_mut() {
            sock.keep_up();
            if !sock.alive() && modes::screen_open(&self.context, self.run_slot).unwrap_or(false) {
                self.running = false;
                return;
            }
        }
        let now = Instant::now();
        let unlisted: Vec<_> = self.views.values_mut().filter_map(|v| v.own.settle_unlisted(now)).collect();
        unlisted.iter().for_each(|note| self.log(&note.text));
        // Fallback tiled -> linear -> memory if any OwnSurface had dmabuf failure.
        if self.views.values().any(|v| v.own.dmabuf_failed) {
            if let Some(tok) = self.socket_fd_token.take() {
                self.loop_handle.remove(tok);
            }
            for v in self.views.values_mut() {
                v.own.dmabuf_failed = false;
                v.own.release_all();
            }
            if self.wants_tiles {
                self.log("frames: compositor refused tiled dmabuf; falling back to linear dmabuf");
                self.wants_tiles = false;
                self.gpu_socket = None;
                self.ensure_connections();
            } else if !self.memory_frames {
                self.log("frames: compositor refused linear dmabuf; falling back to memory frames");
                self.memory_frames = true;
                self.gpu_socket = None;
                self.ensure_connections();
            }
        }

        if let Some(rs) = self.gpu_socket.as_mut().and_then(FrameSource::take_ring_sync) {
            if let Some(mgr) = &self.syncobj_mgr {
                let qh = self.qh.clone();
                for view in self.views.values_mut() {
                    view.own.import_sync_timelines(mgr, &rs, &qh);
                }
            }
            self.ring_sync = Some(rs);
        }

        if let Some(upd) = self.gpu_socket.as_mut().and_then(FrameSource::take_cursor_update) {
            match upd {
                CursorUpdate::Hidden => self.seat.set_guest_cursor(None, true),
                CursorUpdate::Picture(pic) => self.seat.set_guest_cursor(Some(pic), false),
            }
            if let Some(sid) = self.seat.pointer_surface_id {
                let (x, y) = (self.seat.pointer_x, self.seat.pointer_y);
                let qh = self.qh.clone();
                apply_hover_cursor(self, sid, x, y, &qh);
            }
        }

        let t0 = Instant::now();
        if let Some(slot) = self.gpu_socket.as_mut().and_then(FrameSource::newest_slot) {
            let held = HeldFrame::new(slot);
            let (fw, fh) = held.size();
            self.screen_size = Size { w: fw, h: fh };
            self.latest_frame = Some(held);
            let sids: Vec<u32> = self.views.keys().copied().collect();
            for sid in sids {
                self.redraw_view(sid);
            }
            self.frames_sent += 1;
            self.bench.record_recv_to_commit(t0.elapsed());
        }
    }

    pub(super) fn redraw_view(&mut self, sid: u32) {
        let (Some(frame), Some(comp)) = (&self.latest_frame, self.compositor.clone()) else {
            return;
        };
        let sdr_nits = self.gpu_socket.as_ref().and_then(FrameSource::sdr_white_nits);
        let shm = self.shm.clone();
        let dm = self.dmabuf.clone();
        let pres = self.presentation.clone();
        let qh = self.qh.clone();
        if let Some(view) = self.views.get_mut(&sid) {
            view.show_frame(
                frame,
                self.screen_size,
                &comp,
                shm.as_ref(),
                dm.as_ref(),
                pres.as_ref(),
                &self.colour,
                sdr_nits,
                &qh,
            );
        }
    }

    fn tick_2s(&mut self) {
        let status = vm_status(&self.context, &self.machine);
        if !matches!(status.state, VmState::Running | VmState::Starting | VmState::Paused)
            || modes::screen_open_settled(&self.context, self.run_slot)
        {
            self.running = false;
            return;
        }
        // A paused guest answers nothing: its windows stay as they are until it goes on.
        if status.state == VmState::Paused {
            return;
        }
        self.ensure_connections();
        self.published.flush();
    }

    pub(super) fn on_toplevel_state_changed(&mut self, sid: u32) {
        let change = self.views.get_mut(&sid).map(|v| {
            let (next, hc) = follow_host_state(v.presence, v.is_activated(), v.is_suspended());
            v.presence = next;
            (v.cell_id.clone(), hc, matches!(v.role, ViewRole::Secure { .. }))
        });
        if let Some((cell_id, hc, is_sec)) = change
            && !is_sec
        {
            match hc {
                HostChange::Restore => self.send_request(Request::Restore { id: cell_id }),
                HostChange::Nothing => {}
            }
        }
    }

    pub(super) fn on_surface_focused(&mut self, sid: u32) {
        if let Some(view) = self.views.get(&sid)
            && !matches!(view.role, ViewRole::Secure { .. })
            && let Some(req) = focus_request(None, &view.cell)
        {
            self.send_request(req);
        }
    }

    pub(super) fn on_pointer_move(&mut self, sid: u32, x: f64, y: f64, qh: &QueueHandle<Self>) {
        if self.buttons_down.is_empty() {
            apply_hover_cursor(self, sid, x, y, qh);
        }
        if let Some(pt) = self.guest_point_for(sid, x, y) {
            let pos = (tablet_value(pt.x, self.screen_size.w), tablet_value(pt.y, self.screen_size.h));
            if self.pending_abs == Some(pos) || (self.pending_abs.is_none() && self.last_pointer == Some(pos))
            {
                return;
            }
            self.pending_abs = Some(pos);
            self.flush_pending_abs_if_due();
        }
    }

    fn flush_pending_abs_if_due(&mut self) {
        if self.pending_abs.is_some() && abs_flush_due(self.last_abs_sent, Instant::now()) {
            self.flush_pending_abs_now();
        }
    }

    fn flush_pending_abs_now(&mut self) {
        let Some(pos) = self.pending_abs else { return };
        let Some(guest) = self.guest_input.as_mut() else { return };
        if !guest.knows_mice() {
            return;
        }
        self.pending_abs = None;
        if !self.guest_tablet_primed {
            guest.point_with(TABLET);
            self.guest_tablet_primed = true;
        }
        if self.last_pointer != Some(pos) {
            self.last_pointer = Some(pos);
            self.last_abs_sent = Some(Instant::now());
            guest.move_to(pos.0, pos.1);
            guest.flush();
        }
    }

    pub(super) fn handle_button(&mut self, sid: u32, name: &'static str, down: bool) {
        if down {
            self.on_surface_focused(sid);
        }
        self.pending_abs = None;
        if let Some(pt) = self.guest_point_for(sid, self.seat.pointer_x, self.seat.pointer_y)
            && let Some(guest) = self.guest_input.as_mut()
        {
            let pos = (tablet_value(pt.x, self.screen_size.w), tablet_value(pt.y, self.screen_size.h));
            self.last_pointer = Some(pos);
            self.last_abs_sent = Some(Instant::now());
            guest.move_to(pos.0, pos.1);
            guest.button(name, down);
            guest.flush();
            if down {
                self.buttons_down.insert(name);
            } else {
                self.buttons_down.remove(name);
            }
        }
    }

    pub(super) fn handle_key(&mut self, evdev: u32, down: bool) {
        for (x_code, pressed) in self.super_tap.key(evdev + 8, down) {
            self.send_guest_key(x_code.saturating_sub(8), pressed);
        }
    }

    fn send_guest_key(&mut self, evdev: u32, down: bool) {
        if let Some(guest) = self.guest_input.as_mut()
            && (down || self.keys_down.contains(&evdev))
        {
            guest.key(evdev, down);
            guest.flush();
            if down {
                self.keys_down.insert(evdev);
            } else {
                self.keys_down.remove(&evdev);
            }
        }
    }

    pub(super) fn handle_scroll(&mut self, delta: f64, in_pixels: bool) {
        let steps = wheel_steps(&mut self.wheel_rest, delta, in_pixels);
        if steps == 0 {
            return;
        }
        if let Some(guest) = self.guest_input.as_mut() {
            let name = if steps > 0 { "wheel-down" } else { "wheel-up" };
            for _ in 0..steps.unsigned_abs() {
                guest.button(name, true);
                guest.button(name, false);
            }
            guest.flush();
        }
    }

    pub(super) fn release_held_input(&mut self) {
        self.super_tap.forget();
        if let Some(guest) = self.guest_input.as_mut() {
            for &code in &self.keys_down {
                guest.key(code, false);
            }
            for &btn in &self.buttons_down {
                guest.button(btn, false);
            }
            guest.flush();
        }
        self.keys_down.clear();
        self.buttons_down.clear();
    }

    fn guest_point_for(&self, sid: u32, x: f64, y: f64) -> Option<guesthouse_app_core::app_windows::Point> {
        let view = self.views.get(&sid)?;
        let surf = Surface::shown(&view.cell, view.scale);
        Some(point_for(&view.cell, surf, Default::default(), x, y, self.screen_size))
    }
}
