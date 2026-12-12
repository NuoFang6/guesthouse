//! Pure-Rust Wayland main screen backend built on `calloop` (epoll) + `wayland-client` +
//! `OwnSurface` direct scanout + `ash` Vulkan fallback/hybrid offload.

mod actions;
pub mod clipboard;
mod dispatch;
pub mod input;
pub mod key_repeat;
pub mod output_colours;
pub mod overlays;
pub mod own_surface;
pub mod pacing;
pub mod shm_pool;

use crate::bar_paint::Painter;
use crate::frames::screen_frame::{Placement, fit_picture};
use crate::frames::{CursorUpdate, FrameSource, SlotFrame};
use crate::gpu_reset;
use crate::session::ScreenSession;
use crate::session::files_worker::FileEvent;
use crate::vulkan::offload::is_cross_gpu;
use crate::vulkan::{PresentError, SurfaceTarget, VulkanPresenter};
use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use calloop_wayland_source::WaylandSource;
use clipboard::WaylandData;
use guesthouse_app_core::screen::WINDOW_APP_ID;
use guesthouse_app_core::screen::app_request::AppRequest;
use guesthouse_app_core::screen::monitors::Monitor;
use input::SeatInput;
use output_colours::ColourTracker;
use overlays::OverlayLayers;
use own_surface::{OwnSurface, OwnSurfaceGlobals};
use shm_pool::ShmPool;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_data_device_manager::WlDataDeviceManager,
    wl_output::WlOutput, wl_shm::WlShm, wl_subcompositor::WlSubcompositor, wl_surface::WlSurface,
};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::wp::content_type::v1::client::wp_content_type_manager_v1::WpContentTypeManagerV1;
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_manager_v1::WpCursorShapeManagerV1;
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::WpFractionalScaleV1,
};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1,
    zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;
use wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::ZwpPointerConstraintsV1;
use wayland_protocols::wp::presentation_time::client::wp_presentation::WpPresentation;
use wayland_protocols::wp::relative_pointer::zv1::client::zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1;
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_manager_v1::WpTearingControlManagerV1;
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{Mode as DecoMode, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::XdgSurface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1, zxdg_output_v1::ZxdgOutputV1,
};

use actions::resize_edge_at;

pub(super) struct OutputInfo {
    pub wl: WlOutput,
    pub xdg: Option<ZxdgOutputV1>,
    pub connector: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub millihertz: u32,
    pub scale: i32,
    pub logical_pos: Option<(i32, i32)>,
    pub logical_size: Option<(i32, i32)>,
}

impl OutputInfo {
    pub fn new(wl: WlOutput, xdg: Option<ZxdgOutputV1>) -> Self {
        Self {
            wl,
            xdg,
            connector: String::new(),
            x: 0,
            y: 0,
            width: 0,
            height: 0,
            millihertz: 0,
            scale: 1,
            logical_pos: None,
            logical_size: None,
        }
    }

    pub fn to_monitor(&self) -> Monitor {
        let (x, y) = self.logical_pos.unwrap_or((self.x, self.y));
        let (w, h) =
            self.logical_size.unwrap_or((self.width / self.scale.max(1), self.height / self.scale.max(1)));
        Monitor { connector: self.connector.clone(), x, y, width: w, height: h, millihertz: self.millihertz }
    }
}

pub struct WaylandScreen {
    pub session: ScreenSession,
    conn: Connection,
    qh: QueueHandle<Self>,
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
    pub idle_inhibit_mgr: Option<ZwpIdleInhibitManagerV1>,
    pub presentation: Option<WpPresentation>,
    pub dmabuf: Option<ZwpLinuxDmabufV1>,
    pub syncobj_mgr: Option<WpLinuxDrmSyncobjManagerV1>,
    pub rel_pointer_mgr: Option<ZwpRelativePointerManagerV1>,
    pub pointer_constraints: Option<ZwpPointerConstraintsV1>,
    pub shortcuts_inhibit_mgr: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    pub cursor_shape_mgr: Option<WpCursorShapeManagerV1>,
    pub data_mgr: Option<WlDataDeviceManager>,
    pub activation: Option<XdgActivationV1>,
    pub decoration_mgr: Option<ZxdgDecorationManagerV1>,
    pub xdg_output_mgr: Option<ZxdgOutputManagerV1>,
    pub colour: ColourTracker,
    pub seat: SeatInput,
    pub data: WaylandData,
    pub(super) outputs: HashMap<u32, OutputInfo>,
    pub output_order: Vec<u32>,
    pub active_output: Option<u32>,
    pub surface: Option<WlSurface>,
    pub xdg_surface: Option<XdgSurface>,
    pub toplevel: Option<XdgToplevel>,
    pub decoration: Option<ZxdgToplevelDecorationV1>,
    pub parent_viewport: Option<WpViewport>,
    pub parent_black_buf: Option<WlBuffer>,
    pub parent_shm: ShmPool,
    pub frac_scale: Option<WpFractionalScaleV1>,
    pub idle_inhibitor: Option<ZwpIdleInhibitorV1>,
    pub own_surface: Option<OwnSurface>,
    pub overlays: Option<OverlayLayers>,
    pub vulkan: Option<VulkanPresenter>,
    pub use_vulkan: bool,
    pub vulkan_tried: bool,
    pub painter: Painter,
    pub configured: bool,
    pub width: i32,
    pub height: i32,
    pub pending_size: Option<(i32, i32)>,
    pub fullscreen: bool,
    pub maximized: bool,
    pub pending_fullscreen: bool,
    pub pending_maximized: bool,
    pub pending_activated: bool,
    pub scale: f64,
    pub output_millihertz: u32,
    pub placement: Placement,
    pub overlay_dirty: bool,
    pub spinner_phase: f32,
    pub rel_rem_x: f64,
    pub rel_rem_y: f64,
    pub saw_axis_v120: bool,
    pub bar_button_down: bool,
    pub pending_app_request: Option<AppRequest>,
    pub socket_fd_token: Option<RegistrationToken>,
    pub release_ping: calloop::ping::Ping,
    pub qemu_ping: calloop::ping::Ping,
    last_slot_present: Option<SlotFrame>,
    wants_tiles: bool,
}

impl WaylandScreen {
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        session: ScreenSession,
        signals: Option<Signals>,
        activate_rx: calloop::channel::Channel<Option<String>>,
        clipboard_rx: calloop::channel::Channel<String>,
        files_rx: calloop::channel::Channel<FileEvent>,
    ) -> Result<(), String> {
        let conn = Connection::connect_to_env().map_err(|e| format!("wayland connect: {e}"))?;
        let mut event_loop: EventLoop<'static, Self> =
            EventLoop::try_new().map_err(|e| format!("calloop init: {e}"))?;
        let loop_handle = event_loop.handle();
        let mut queue = conn.new_event_queue::<Self>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());

        let (release_ping, release_src) = calloop::ping::make_ping().map_err(|e| e.to_string())?;
        let (qemu_ping, qemu_src) = calloop::ping::make_ping().map_err(|e| e.to_string())?;
        let (data_tx, data_rx) = calloop::channel::channel::<clipboard::WaylandDataEvent>();

        let init_w = (session.opened.width as i32).max(320);
        let init_h = (session.opened.height as i32).max(200);
        let start_fs = session.machine.opens_fullscreen;
        let start_max = session.opened.maximized && !start_fs;
        let wants_tiles = !session.memory_frames;

        let mut state = Self {
            session,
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
            idle_inhibit_mgr: None,
            presentation: None,
            dmabuf: None,
            syncobj_mgr: None,
            rel_pointer_mgr: None,
            pointer_constraints: None,
            shortcuts_inhibit_mgr: None,
            cursor_shape_mgr: None,
            data_mgr: None,
            activation: None,
            decoration_mgr: None,
            xdg_output_mgr: None,
            colour: ColourTracker::default(),
            seat: SeatInput::new(),
            data: WaylandData::new(data_tx),
            outputs: HashMap::new(),
            output_order: Vec::new(),
            active_output: None,
            surface: None,
            xdg_surface: None,
            toplevel: None,
            decoration: None,
            parent_viewport: None,
            parent_black_buf: None,
            parent_shm: ShmPool::new(),
            frac_scale: None,
            idle_inhibitor: None,
            own_surface: None,
            overlays: None,
            vulkan: None,
            use_vulkan: false,
            vulkan_tried: false,
            painter: Painter::new(),
            configured: false,
            width: init_w,
            height: init_h,
            pending_size: None,
            fullscreen: start_fs,
            maximized: start_max,
            pending_fullscreen: start_fs,
            pending_maximized: start_max,
            pending_activated: false,
            scale: 1.0,
            output_millihertz: 60_000,
            placement: Placement { x: 0.0, y: 0.0, width: init_w, height: init_h },
            overlay_dirty: true,
            spinner_phase: 0.0,
            rel_rem_x: 0.0,
            rel_rem_y: 0.0,
            saw_axis_v120: false,
            bar_button_down: false,
            pending_app_request: None,
            socket_fd_token: None,
            release_ping,
            qemu_ping,
            last_slot_present: None,
            wants_tiles,
        };

        // Initial roundtrips to bind globals and gather output/colour info.
        queue.roundtrip(&mut state).map_err(|e| format!("wl roundtrip 1: {e}"))?;
        queue.roundtrip(&mut state).map_err(|e| format!("wl roundtrip 2: {e}"))?;
        state.create_window()?;
        queue.roundtrip(&mut state).map_err(|e| format!("wl roundtrip 3: {e}"))?;
        state.refresh_monitor_menu();
        state.update_output_scale_and_rate();

        // Register Wayland display fd on calloop.
        WaylandSource::new(conn, queue)
            .insert(loop_handle.clone())
            .map_err(|e| format!("insert wayland source: {e}"))?;

        // Signals: SIGINT, SIGTERM, SIGHUP -> clean exit (masked before helper threads spawned).
        let signals = match signals {
            Some(s) => s,
            None => Signals::new(&[Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP])
                .map_err(|e| format!("signals: {e}"))?,
        };
        let _ = loop_handle.insert_source(signals, |_, _, s: &mut Self| {
            s.session.running = false;
        });

        // D-Bus single-instance Activate channel.
        let _ = loop_handle.insert_source(activate_rx, |ev, _, s: &mut Self| {
            if let calloop::channel::Event::Msg(token) = ev {
                s.raise_window(token.as_deref());
            }
        });

        // Guest clipboard -> Wayland clipboard.
        let _ = loop_handle.insert_source(clipboard_rx, |ev, _, s: &mut Self| {
            if let calloop::channel::Event::Msg(text) = ev
                && let Some(cw) = s.session.clipboard.as_mut()
                && let Some(text) = cw.on_guest_text(text)
                && let Some(mgr) = &s.data_mgr
            {
                let qh = s.qh.clone();
                s.data.set_clipboard_text(mgr, s.seat.last_input_serial, text, &qh);
            }
        });

        // Files worker events (toasts, pointer hold/release, drag-out).
        let _ = loop_handle.insert_source(files_rx, |ev, _, s: &mut Self| {
            if let calloop::channel::Event::Msg(fe) = ev {
                match fe {
                    FileEvent::Toast(msg) => {
                        s.session.bar.show_toast(msg, false, Instant::now());
                        s.overlay_dirty = true;
                    }
                    FileEvent::HoldPointer(held) => s.session.pointer_held = held,
                    FileEvent::PressLeft(down) => s.session.send_button("left", down),
                    FileEvent::TapEscape => s.session.tap_key(crate::session::files_worker::ESCAPE_EVDEV),
                    FileEvent::StirPointer(x, y) => {
                        s.session.send_abs_motion(x, y, s.placement.width, s.placement.height);
                    }
                    FileEvent::StartHostDrag { landing, .. } => {
                        if let (Some(mgr), Some(surf)) = (&s.data_mgr, &s.surface)
                            && let Ok(paths) = landing.wait()
                        {
                            let qh = s.qh.clone();
                            s.data.start_drag_out(mgr, surf, s.seat.last_input_serial, paths, &qh);
                        }
                    }
                }
            }
        });

        // Async host clipboard / DnD pipe completions.
        let _ = loop_handle.insert_source(data_rx, |ev, _, s: &mut Self| {
            if let calloop::channel::Event::Msg(ev) = ev {
                s.handle_data_event(ev);
            }
        });

        // Slot-release & QEMU frame wake pings.
        let _ = loop_handle.insert_source(release_src, |_, _, s: &mut Self| {
            if let Some(sock) = s.session.gpu_socket.as_mut() {
                sock.keep_up();
            }
            s.pump_frames();
        });
        let _ = loop_handle.insert_source(qemu_src, |_, _, s: &mut Self| {
            s.pump_frames();
        });

        // Periodic 250ms tick: guest sockets, machine status, window-size negotiation, spinner.
        let _ = loop_handle.insert_source(
            Timer::from_duration(Duration::from_millis(250)),
            |_, _, s: &mut Self| {
                s.tick_250ms();
                TimeoutAction::ToDuration(Duration::from_millis(250))
            },
        );

        // Periodic 1s tick: performance overlay HUD, toast expiry, bar auto-hide rest.
        let _ =
            loop_handle.insert_source(Timer::from_duration(Duration::from_secs(1)), |_, _, s: &mut Self| {
                s.tick_1s();
                TimeoutAction::ToDuration(Duration::from_secs(1))
            });

        // Initial connection attempt before entering epoll loop.
        state.ensure_sources();
        state.pump_frames();
        state.sync_overlays();

        let mut closed = None;
        while state.session.running {
            let timeout = if state.session.has_pending_abs() || state.session.has_pending_rel() {
                Some(crate::session::ABS_MIN_INTERVAL)
            } else if !state.session.bar.has_picture {
                Some(Duration::from_millis(60))
            } else if state.session.bar.bar_shown() && !state.session.bar.kept {
                Some(Duration::from_millis(250))
            } else {
                Some(Duration::from_secs(1))
            };
            let timeout = timeout.min(state.seat.repeat.wait(Instant::now()).or(timeout));
            event_loop.dispatch(timeout, &mut state).map_err(|e| format!("calloop dispatch: {e}"))?;
            if let Some(key) = state.seat.repeat.due(Instant::now()) {
                state.session.repeat_key(key);
            }
            state.session.flush_pending_abs_if_due();
            state.session.flush_pending_rel_if_due();
            if !state.session.bar.has_picture {
                state.spinner_phase = (state.spinner_phase + 0.22) % std::f32::consts::TAU;
                state.overlay_dirty = true;
            }
            let sit = state.session.bar.situation();
            if state.session.bar.bar.tick(sit, Instant::now()) {
                state.overlay_dirty = true;
            }
            state.pump_frames();
            if state.overlay_dirty {
                state.sync_overlays();
            }
            let _ = state.conn.flush();
            // A compositor that closed the connection over a protocol error wakes this loop on
            // every turn: say why once and end, rather than spin on a dead socket.
            if let Some(error) = state.conn.protocol_error() {
                closed = Some(format!(
                    "the compositor closed the connection: error {} on {}@{}: {}",
                    error.code, error.object_interface, error.object_id, error.message
                ));
                break;
            }
        }

        // Shutdown cleanly: save window geometry, log presentation stats & latency summary.
        state.save_window_state();
        if let Some(own) = &state.own_surface {
            state.session.log(&own.stats_line());
        }
        if let Some(why) = &closed {
            state.session.log(&format!("wayland: {why}"));
        }
        state.session.shutdown();
        closed.map_or(Ok(()), Err)
    }

    fn create_window(&mut self) -> Result<(), String> {
        let comp = self.compositor.as_ref().ok_or("no wl_compositor")?.clone();
        let subcomp = self.subcompositor.as_ref().ok_or("no wl_subcompositor")?.clone();
        let wm = self.wm_base.as_ref().ok_or("no xdg_wm_base")?.clone();
        let qh = self.qh.clone();

        let surface = comp.create_surface(&qh, ());
        let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_title(self.session.machine.name.clone());
        toplevel.set_app_id(WINDOW_APP_ID.to_owned());
        toplevel.set_min_size(320, 200);

        if let Some(dm) = &self.decoration_mgr {
            let dec = dm.get_toplevel_decoration(&toplevel, &qh, ());
            dec.set_mode(DecoMode::ClientSide);
            self.decoration = Some(dec);
        }
        if let Some(vp) = &self.viewporter {
            self.parent_viewport = Some(vp.get_viewport(&surface, &qh, ()));
        }
        if let Some(fs) = &self.frac_scale_mgr {
            self.frac_scale = Some(fs.get_fractional_scale(&surface, &qh, ()));
        }
        if let Some(sp) = &self.single_pixel {
            // 1x1 opaque black buffer on parent for direct scanout.
            self.parent_black_buf =
                Some(sp.create_u32_rgba_buffer(0, 0, 0, u32::MAX, &qh, shm_pool::ShmBufferTag::default()));
        } else if let Some(shm) = &self.shm {
            self.parent_black_buf = self.parent_shm.upload_1x1_black(shm, &qh);
        }
        if let Some(idle) = &self.idle_inhibit_mgr {
            self.idle_inhibitor = Some(idle.create_inhibitor(&surface, &qh, ()));
        }

        // Create direct-scanout OwnSurface (placed ABOVE parent) and detached overlay layers.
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
        let own = OwnSurface::new(1, &surface, &globals, &qh);
        let overlays =
            OverlayLayers::new(&comp, &subcomp, self.viewporter.as_ref(), &surface, &own.surface, &qh);

        if self.maximized {
            toplevel.set_maximized();
        }
        if self.fullscreen {
            toplevel.set_fullscreen(None);
        }
        // Consume any desktop launch activation token so GNOME clears its startup loading cursor.
        if let (Some(act), Some(tok)) = (&self.activation, crate::bus::start_token()) {
            act.activate(tok, &surface);
        }

        surface.commit();
        self.surface = Some(surface);
        self.xdg_surface = Some(xdg_surface);
        self.toplevel = Some(toplevel);
        self.own_surface = Some(own);
        self.overlays = Some(overlays);
        Ok(())
    }

    pub(super) fn apply_configure(&mut self, qh: &QueueHandle<Self>) {
        if let Some((w, h)) = self.pending_size.take() {
            self.width = w.max(1);
            self.height = h.max(1);
        }
        let was_fs = self.fullscreen;
        self.fullscreen = self.pending_fullscreen;
        self.maximized = self.pending_maximized;
        self.session.bar.fullscreen = self.fullscreen;
        self.session.bar.buttons =
            crate::theme::pill_buttons(self.session.button_layout.as_deref(), self.fullscreen);
        if self.fullscreen != was_fs {
            self.session.bar.bar.dismiss();
            self.session.bar.hovered = None;
            self.session.bar.menu_open = false;
        }
        self.painter.layout_bar(&mut self.session.bar, self.width as f32);

        if let (Some(surf), Some(buf)) = (&self.surface, &self.parent_black_buf)
            && !self.use_vulkan
        {
            if let Some(vp) = &self.parent_viewport {
                vp.set_destination(self.width, self.height);
            }
            if let Some(comp) = &self.compositor {
                let opaque = comp.create_region(qh, ());
                opaque.add(0, 0, self.width, self.height);
                surf.set_opaque_region(Some(&opaque));
                opaque.destroy();
            }
            surf.attach(Some(buf), 0, 0);
            surf.damage_buffer(0, 0, 1, 1);
            surf.commit();
        }

        if let Some(vk) = &mut self.vulkan {
            let pw = (f64::from(self.width) * self.scale).round().max(1.0) as u32;
            let ph = (f64::from(self.height) * self.scale).round().max(1.0) as u32;
            let _ = vk.recreate_swapchain(pw, ph);
        }

        self.placement = fit_picture(self.width, self.height, self.scale, self.session.frame_size);
        self.update_tearing_hint();
        self.sync_window_size_request();
        self.sync_overlays();
        self.sync_captured_cursor();
    }

    fn update_tearing_hint(&mut self) {
        let force_tearing = std::env::var_os("GUESTHOUSE_TEARING").is_some_and(|v| v == "1");
        let allow_async = self.fullscreen && (force_tearing || self.session.direct_frames);
        if let Some(own) = &mut self.own_surface {
            own.set_tearing(allow_async);
        }
    }

    pub(super) fn update_output_scale_and_rate(&mut self) {
        let chosen = self
            .active_output
            .and_then(|pid| self.outputs.values().find(|o| o.wl.id().protocol_id() == pid))
            .or_else(|| self.output_order.first().and_then(|id| self.outputs.get(id)));
        if let Some(out) = chosen {
            if self.frac_scale.is_none() {
                self.scale = f64::from(out.scale.max(1));
            }
            if out.millihertz > 0 {
                self.output_millihertz = out.millihertz;
            }
        }
    }

    pub(super) fn refresh_monitor_menu(&mut self) {
        let mons: Vec<Monitor> = self
            .output_order
            .iter()
            .filter_map(|id| self.outputs.get(id))
            .map(OutputInfo::to_monitor)
            .filter(|m| m.width > 0 && m.height > 0)
            .collect();
        self.session.bar.rebuild_menu(&mons);
        self.overlay_dirty = true;
    }

    pub(super) fn sync_window_size_request(&mut self) {
        if let Some(ws) = self.session.window_size.as_mut() {
            let pw = crate::session::window_size::device_pixels(self.width, self.scale).max(1) as u32;
            let ph = crate::session::window_size::device_pixels(self.height, self.scale).max(1) as u32;
            let frame = self.session.frame_size.map(|(w, h)| (w.max(1) as u32, h.max(1) as u32));
            ws.tick(Some((pw, ph)), frame);
        }
    }

    fn ensure_sources(&mut self) {
        self.session.follow_guest(Some(self.qemu_ping.clone()));
        let peak = self.colour.peak_nits_for(self.active_output);
        let offered = match &self.own_surface {
            Some(own) if self.session.gpu_socket.as_ref().is_none_or(|socket| !socket.alive()) => {
                let on_another_card = is_cross_gpu(&self.session.guest_card_pci, own.feedback_main_device);
                crate::frames::dmabuf_feedback::offered_to_daemon(&own.last_tranches, on_another_card)
            }
            _ => Vec::new(),
        };

        let wants_sync = !self.use_vulkan && self.syncobj_mgr.is_some();
        if self.session.connect_frame_socket(
            offered,
            self.output_millihertz,
            peak,
            self.wants_tiles,
            wants_sync,
            Some(self.release_ping.clone()),
        ) {
            self.register_socket_wake();
        }
    }

    fn register_socket_wake(&mut self) {
        if let Some(tok) = self.socket_fd_token.take() {
            self.loop_handle.remove(tok);
        }
        let raw_fd = self
            .session
            .gpu_socket
            .as_ref()
            .and_then(|s| s.wake_fd())
            .or_else(|| self.session.forwarded_frames.as_ref().and_then(|f| f.wake_fd()))
            .and_then(|fd| rustix::io::fcntl_dupfd_cloexec(fd, 0).ok());
        if let Some(dup) = raw_fd {
            let src = Generic::new(dup, Interest::READ, Mode::Level);
            if let Ok(tok) = self.loop_handle.insert_source(src, |_, _, s: &mut Self| {
                s.pump_frames();
                Ok(PostAction::Continue)
            }) {
                self.socket_fd_token = Some(tok);
            }
        }
    }

    pub(super) fn check_hybrid_offload(&mut self) {
        let comp_dev = self.own_surface.as_ref().and_then(|o| o.feedback_main_device);
        if is_cross_gpu(&self.session.guest_card_pci, comp_dev) {
            // Frames in memory reach the compositor in shared memory, which one on any card takes.
            // Drawn with Vulkan on the guest's card they'd be that card's buffers: Mutter on a 5090
            // refused an R9700's and closed the connection.
            if self.session.memory_frames {
                self.session
                    .log("frames: cross-GPU compositor detected; frames in memory go in shared memory");
                return;
            }
            self.session.log("frames: cross-GPU compositor detected (hybrid offload); preferring Vulkan guest offload or linear dmabuf");
            if !self.vulkan_tried {
                self.try_enable_vulkan_offload();
            }
            if !self.use_vulkan && self.wants_tiles {
                self.wants_tiles = false;
                self.reconnect_frame_socket();
            }
        }
    }

    fn try_enable_vulkan_offload(&mut self) {
        self.vulkan_tried = true;
        let Some(surf) = &self.surface else { return };
        let disp_ptr = self.conn.backend().display_ptr().cast();
        let surf_ptr = surf.id().as_ptr().cast();
        let pw = (f64::from(self.width) * self.scale).round().max(1.0) as u32;
        let ph = (f64::from(self.height) * self.scale).round().max(1.0) as u32;
        match VulkanPresenter::new(
            SurfaceTarget::Wayland { display: disp_ptr, surface: surf_ptr },
            pw,
            ph,
            &self.session.guest_card_pci,
        ) {
            Ok(vk) => {
                if vk.matched_guest_gpu {
                    self.session.log(&format!(
                        "vulkan: Wayland offload active on {} (matched guest GPU, dmabuf={})",
                        vk.device_name, vk.supports_dmabuf
                    ));
                    if let Some(own) = &mut self.own_surface {
                        own.hide();
                    }
                    self.vulkan = Some(vk);
                    self.use_vulkan = true;
                } else {
                    self.session.log(&format!(
                        "vulkan: guest GPU {} not visible to Vulkan (saw {}); falling back to linear dmabuf",
                        self.session.guest_card_pci, vk.device_name
                    ));
                }
            }
            Err(err) => {
                self.session.log(&format!(
                    "vulkan: Wayland offload unavailable ({err}); using linear dmabuf fallback"
                ));
            }
        }
    }

    fn reconnect_frame_socket(&mut self) {
        if let Some(tok) = self.socket_fd_token.take() {
            self.loop_handle.remove(tok);
        }
        self.session.gpu_socket = None;
        if let Some(own) = &mut self.own_surface {
            own.dmabuf_failed = false;
            own.release_all();
        }
        self.ensure_sources();
    }

    fn pump_frames(&mut self) {
        if !self.configured {
            return;
        }
        // Drain pending socket messages (including cursor-only packets) before reading state.
        if let Some(sock) = self.session.gpu_socket.as_mut() {
            sock.keep_up();
        }
        let unlisted = self.own_surface.as_mut().and_then(|own| own.settle_unlisted(Instant::now()));
        let rows_unlisted = unlisted.as_ref().is_some_and(|note| note.gave_up && note.rows);
        if let Some(note) = unlisted {
            self.session.log(&note.text);
        }
        // Handle dmabuf import failure automatically: tiles -> linear -> memory frames.
        if self.own_surface.as_ref().is_some_and(|o| o.dmabuf_failed) {
            if !self.vulkan_tried && !self.session.memory_frames {
                self.try_enable_vulkan_offload();
            }
            if !self.use_vulkan {
                if self.wants_tiles && !rows_unlisted {
                    self.session
                        .log("frames: tiled dmabuf refused by compositor; falling back to linear dmabuf");
                    self.wants_tiles = false;
                    self.reconnect_frame_socket();
                } else if !self.session.memory_frames {
                    self.session
                        .log("frames: linear dmabuf refused by compositor; falling back to memory frames");
                    self.session.memory_frames = true;
                    self.reconnect_frame_socket();
                }
            }
        }

        // Import explicit sync DRM timelines when a new ring generation arrives.
        if let Some(ring_sync) = self.session.gpu_socket.as_mut().and_then(FrameSource::take_ring_sync)
            && let (Some(mgr), Some(own)) = (&self.syncobj_mgr, &mut self.own_surface)
        {
            own.import_sync_timelines(mgr, &ring_sync, &self.qh);
            self.session.log(&format!(
                "frames: explicit sync (wp_linux_drm_syncobj_v1) active for ring {}",
                ring_sync.generation
            ));
        }

        if let Some(upd) = self.session.take_cursor_update() {
            match upd {
                CursorUpdate::Hidden => self.seat.set_guest_cursor(None, true),
                CursorUpdate::Picture(pic) => self.seat.set_guest_cursor(Some(pic), false),
            }
            self.refresh_cursor();
        }

        // Pull newest GPU / forwarded / QEMU frame, unless the last one isn't on screen yet.
        let t0 = Instant::now();
        let paced = self.holding_for_frame_callback(t0);
        let slot = if paced { None } else { self.session.newest_own_slot() };

        if let Some(slot) = slot {
            let d = slot.descriptor;
            let fsize = (d.width as i32, d.height as i32);
            if self.session.frame_size != Some(fsize) {
                self.session.frame_size = Some(fsize);
                self.placement = fit_picture(self.width, self.height, self.scale, self.session.frame_size);
            }
            self.session.maybe_save_thumbnail_from_slot(&slot);

            let mut committed = false;
            if self.use_vulkan {
                self.present_vulkan(Some(slot), None);
                committed = true;
            } else {
                let comp = self.compositor.clone();
                let shm = self.shm.clone();
                let dm = self.dmabuf.clone();
                let pres = self.presentation.clone();
                let qh = self.qh.clone();
                let sdr_nits = self.session.gpu_socket.as_ref().and_then(FrameSource::sdr_white_nits);
                if let (Some(own), Some(comp)) = (&mut self.own_surface, &comp) {
                    match own.show_slot(
                        slot,
                        self.placement,
                        None,
                        comp,
                        shm.as_ref(),
                        dm.as_ref(),
                        pres.as_ref(),
                        &self.colour,
                        self.active_output,
                        sdr_nits,
                        &qh,
                    ) {
                        Ok(did_commit) => {
                            committed = did_commit;
                            if own.take_parent_commit()
                                && let Some(surf) = &self.surface
                            {
                                surf.commit();
                            }
                        }
                        Err(err) => {
                            self.session.log(&format!("frames: OwnSurface show_slot error: {err}"));
                            own.dmabuf_failed = true;
                        }
                    }
                }
            }
            if committed {
                if !self.session.bar.has_picture {
                    self.session.bar.has_picture = true;
                    self.overlay_dirty = true;
                }
                self.session.frames_shown += 1;
                self.session.bench.record_recv_to_commit(t0.elapsed());
            }
        } else if !paced && let Some(cpu) = self.session.newest_qemu_frame() {
            // After a restart the guest's last frame is still held, and it would win over this one.
            self.last_slot_present = None;
            let fsize = (cpu.width as i32, cpu.height as i32);
            if self.session.frame_size != Some(fsize) {
                self.session.frame_size = Some(fsize);
                self.placement = fit_picture(self.width, self.height, self.scale, self.session.frame_size);
            }
            if !self.session.bar.has_picture {
                self.session.bar.has_picture = true;
                self.overlay_dirty = true;
            }
            self.session.maybe_save_thumbnail_from_cpu(&cpu);
            if self.use_vulkan {
                self.present_vulkan(None, Some(&cpu));
            } else if let (Some(own), Some(comp), Some(shm)) =
                (&mut self.own_surface, &self.compositor, &self.shm)
            {
                own.show_cpu(&cpu, self.placement, comp, shm, self.presentation.as_ref(), &self.qh);
                if own.take_parent_commit()
                    && let Some(surf) = &self.surface
                {
                    surf.commit();
                }
            }
            self.session.last_cpu_frame = Some(cpu);
            self.session.frames_shown += 1;
            self.session.bench.record_recv_to_commit(t0.elapsed());
        }

        self.sync_captured_cursor();
    }

    fn present_vulkan(&mut self, slot: Option<SlotFrame>, cpu: Option<&crate::frames::CpuFrame>) {
        let overlay = if self.session.bar.any_overlay_visible() {
            let pw = (f64::from(self.width) * self.scale).round().max(1.0) as u32;
            let ph = (f64::from(self.height) * self.scale).round().max(1.0) as u32;
            self.painter.layout_bar(&mut self.session.bar, self.width as f32);
            self.painter.paint_full_overlay(
                &self.session.bar,
                &self.session.palette,
                pw,
                ph,
                self.scale as f32,
                self.spinner_phase,
            )
        } else {
            None
        };
        if let Some(vk) = &mut self.vulkan {
            let active = slot.as_ref().or(self.last_slot_present.as_ref());
            match vk.present(
                active,
                cpu,
                self.placement,
                self.width as f32,
                self.height as f32,
                overlay.as_ref(),
            ) {
                Ok(()) => {
                    // `vk.present` waited on the previous frame's fence before submitting, so
                    // replacing `last_slot_present` safely drops & releases the prior ring slot.
                    if let Some(s) = slot {
                        self.last_slot_present = Some(s);
                        if let Some(sock) = self.session.gpu_socket.as_mut() {
                            sock.keep_up();
                        }
                    }
                }
                Err(PresentError::OutOfDate) => {
                    let pw = (f64::from(self.width) * self.scale).round().max(1.0) as u32;
                    let ph = (f64::from(self.height) * self.scale).round().max(1.0) as u32;
                    let _ = vk.recreate_swapchain(pw, ph);
                }
                Err(PresentError::DeviceLost) => {
                    let note = gpu_reset::Restart {
                        at: gpu_reset::now(),
                        screen: Some(self.session.machine.id.clone()),
                        fullscreen: self.fullscreen,
                    };
                    gpu_reset::start_over(&self.session.context, &note, None, &[]);
                }
                Err(PresentError::DmabufUnsupported | PresentError::Failed) => {
                    self.session.log("vulkan: Wayland WSI present failed; falling back to linear dmabuf");
                    self.last_slot_present = None;
                    self.vulkan = None;
                    self.use_vulkan = false;
                    self.wants_tiles = false;
                    self.reconnect_frame_socket();
                }
            }
        }
        self.overlay_dirty = false;
    }
}

impl Drop for WaylandScreen {
    fn drop(&mut self) {
        if let Some(tok) = self.socket_fd_token.take() {
            self.loop_handle.remove(tok);
        }
        self.vulkan = None;
        self.overlays = None;
        self.own_surface = None;
        if let Some(i) = self.idle_inhibitor.take() {
            i.destroy();
        }
        if let Some(f) = self.frac_scale.take() {
            f.destroy();
        }
        if let Some(v) = self.parent_viewport.take() {
            v.destroy();
        }
        if let Some(b) = self.parent_black_buf.take() {
            b.destroy();
        }
        if let Some(d) = self.decoration.take() {
            d.destroy();
        }
        if let Some(t) = self.toplevel.take() {
            t.destroy();
        }
        if let Some(x) = self.xdg_surface.take() {
            x.destroy();
        }
        if let Some(s) = self.surface.take() {
            s.destroy();
        }
    }
}
