//! Pure Wayland app window (`AppView`): `xdg_toplevel`, `xdg_popup` + `xdg_positioner`, and
//! `SecureWindow`, rendering cropped guest cells via `OwnSurface` (`place_above`) with zero GTK.

use crate::frames::crop::Crop;
use crate::frames::screen_frame::Placement;
use crate::frames::slot_hold::HeldFrame;
use crate::wayland::output_colours::ColourTracker;
use crate::wayland::own_surface::{BufferParamTag, OwnSurface, OwnSurfaceGlobals, PictureTag, PresentTag};
use crate::wayland::shm_pool::{ShmBufferTag, ShmPool};
use guesthouse_app_core::app_windows::{
    Caption, Cell, Desktop, Point, Rect, Request, Size, State, Surface, crop as cell_crop, on_drag_strip,
    pixel_length, popup_place,
};
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_region::WlRegion, wl_shm::WlShm,
    wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::color_management::v1::client::{
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_v1::WpImageDescriptionV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::Shape;
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, wp_fractional_scale_v1::WpFractionalScaleV1,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
    zwp_linux_dmabuf_feedback_v1::ZwpLinuxDmabufFeedbackV1, zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1;
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation, wp_presentation_feedback::WpPresentationFeedback,
};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{Mode as DecoMode, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::XdgPopup,
    xdg_positioner::{Anchor, ConstraintAdjustment, Gravity, XdgPositioner},
    xdg_surface::XdgSurface,
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};

const EDGE_BORDER_PX: f64 = 4.0;
const EDGE_CORNER_PX: f64 = 14.0;
const POPUP_CUT: i32 = 2;
const OWN_SIZE_ECHO: Duration = Duration::from_secs(2);
const SIZE_STILL: Duration = Duration::from_millis(120);
const HOST_SIZE_HOLD: Duration = Duration::from_millis(600);
const GUEST_ANSWER: Duration = Duration::from_millis(1200);
/// How old a window has to be before the guest's frame is taken for one that has it. The guest says
/// that it is there and draws it at the same time, and the frame on its way then is of the moment
/// before: another window, or the dark behind them all.
const NEW_WINDOW_SETTLE: Duration = Duration::from_millis(40);
/// How long a new window waits for a picture of its own before it is shown without one. Longer than
/// Windows can take after a change of size: with 2 seconds a window came up black just before its
/// picture (see `plan::FIRST_FRAMES`).
const PICTURE_WAIT: Duration = Duration::from_secs(3);

/// Whether a size the compositor gave is what the view asked for recently.
pub fn asked_for(
    size: (i32, i32),
    wanted: (i32, i32),
    lately: &[((i32, i32), Instant)],
    now: Instant,
) -> bool {
    size == wanted
        || lately
            .iter()
            .any(|(had, until)| *had == size && now.saturating_duration_since(*until) < OWN_SIZE_ECHO)
}

/// Title of the secure desktop window (UAC / lock screen).
pub fn secure_title(desktop: Desktop) -> &'static str {
    match desktop {
        Desktop::Locked => "Windows is locked",
        _ => "Windows needs your answer",
    }
}

/// Builds a synthetic full-screen `Cell` representing the guest's secure desktop / lock screen.
pub fn secure_cell(screen: Size) -> Cell {
    let region = Rect { x: 0, y: 0, w: screen.w, h: screen.h };
    Cell {
        id: "secure-desktop".to_owned(),
        pid: 0,
        exe: String::new(),
        cls: String::new(),
        title: String::new(),
        cell: region,
        frame: region,
        popup: false,
        parent: String::new(),
        owner: String::new(),
        rel: Point::default(),
        state: State::Shown,
        overflow: false,
        focus: true,
        caption: Caption::default(),
        resizable: false,
        app: String::new(),
        name: String::new(),
        corner: 0,
        maximized: 0,
    }
}

pub enum ViewRole {
    Toplevel {
        toplevel: XdgToplevel,
        decoration: Option<ZxdgToplevelDecorationV1>,
        can_minimize: bool,
        maximized: bool,
        fullscreen: bool,
        tiled: bool,
        activated: bool,
        suspended: bool,
        owner_pending: Option<String>,
        app_id: Option<String>,
    },
    Popup {
        popup: XdgPopup,
        parent_cell_id: String,
        lift: i32,
    },
    Secure {
        toplevel: XdgToplevel,
        decoration: Option<ZxdgToplevelDecorationV1>,
        came_from: Option<String>,
        activated: bool,
    },
}

pub struct AppView {
    pub cell_id: String,
    pub surface_id: u32,
    pub surface: WlSurface,
    pub xdg_surface: XdgSurface,
    pub role: ViewRole,
    pub parent_viewport: Option<WpViewport>,
    pub parent_buf: Option<WlBuffer>,
    pub parent_shm: ShmPool,
    pub frac_scale: Option<WpFractionalScaleV1>,
    pub own: OwnSurface,
    pub cell: Cell,
    pub scale: f64,
    pub width: i32,
    pub height: i32,
    pub pending_size: Option<(i32, i32)>,
    pub configured: bool,
    /// The window is on the screen: its surface has a buffer.
    pub committed: bool,
    pub opened_at: Instant,
    /// It came up while the viewer was looking, and is not one of those there from before.
    pub is_new: bool,
    pub presence: super::plan::Presence,
    wanted_lately: Vec<((i32, i32), Instant)>,
    host_size: Option<((i32, i32), Instant)>,
    #[allow(clippy::type_complexity)]
    asked_size: Option<((i32, i32), (i32, i32), Instant)>,
    free_size: Option<(i32, i32)>,
    was_free: bool,
}

impl AppView {
    #[allow(clippy::too_many_arguments)]
    pub fn open_toplevel<D>(
        cell: Cell,
        app_id: Option<String>,
        is_secure: bool,
        secure_desktop: Option<Desktop>,
        came_from: Option<String>,
        globals: &OwnSurfaceGlobals<'_>,
        wm_base: &XdgWmBase,
        shm: Option<&WlShm>,
        single_pixel: Option<&WpSinglePixelBufferManagerV1>,
        frac_mgr: Option<&WpFractionalScaleManagerV1>,
        deco_mgr: Option<&ZxdgDecorationManagerV1>,
        scale: f64,
        qh: &QueueHandle<D>,
    ) -> Self
    where
        D: Dispatch<WlSurface, ()>
            + Dispatch<wayland_client::protocol::wl_subsurface::WlSubsurface, ()>
            + Dispatch<WpViewport, ()>
            + Dispatch<wayland_protocols::wp::content_type::v1::client::wp_content_type_v1::WpContentTypeV1, ()>
            + Dispatch<wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::WpTearingControlV1, ()>
            + Dispatch<wayland_protocols::wp::color_management::v1::client::wp_color_management_surface_v1::WpColorManagementSurfaceV1, ()>
            + Dispatch<ZwpLinuxDmabufFeedbackV1, u32>
            + Dispatch<wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1, ()>
            + Dispatch<WlRegion, ()>
            + Dispatch<XdgSurface, u32>
            + Dispatch<XdgToplevel, u32>
            + Dispatch<ZxdgToplevelDecorationV1, ()>
            + Dispatch<WpFractionalScaleV1, u32>
            + Dispatch<WlShmPool, ()>
            + Dispatch<WlBuffer, ShmBufferTag>
            + 'static,
{
        let surface = globals.compositor.create_surface(qh, ());
        let surface_id = surface.id().protocol_id();
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, surface_id);
        let toplevel = xdg_surface.get_toplevel(qh, surface_id);

        if is_secure {
            toplevel.set_title(secure_title(secure_desktop.unwrap_or(Desktop::Secure)).to_owned());
            toplevel.set_app_id(guesthouse_app_core::screen::WINDOW_APP_ID.to_owned());
        } else {
            toplevel.set_title(cell.title.clone());
            if let Some(id) = &app_id {
                toplevel.set_app_id(id.clone());
            } else {
                toplevel.set_app_id(guesthouse_app_core::screen::WINDOW_APP_ID.to_owned());
            }
        }

        let decoration = deco_mgr.map(|m| {
            let d = m.get_toplevel_decoration(&toplevel, qh, ());
            d.set_mode(DecoMode::ClientSide);
            d
        });

        let parent_viewport = globals.viewporter.map(|vp| vp.get_viewport(&surface, qh, ()));
        let frac_scale = frac_mgr.map(|f| f.get_fractional_scale(&surface, qh, surface_id));
        let mut parent_shm = ShmPool::new();
        let parent_buf = if let Some(sp) = single_pixel {
            Some(sp.create_u32_rgba_buffer(0, 0, 0, u32::MAX, qh, ShmBufferTag::default()))
        } else if let Some(shm) = shm {
            parent_shm.upload_1x1_black(shm, qh)
        } else {
            None
        };

        let own = OwnSurface::new(surface_id, &surface, globals, qh);
        let w = (f64::from(cell.cell.w.max(1)) / scale).round().max(1.0) as i32;
        let h = (f64::from(cell.cell.h.max(1)) / scale).round().max(1.0) as i32;
        if !cell.resizable || is_secure {
            toplevel.set_min_size(w, h);
            toplevel.set_max_size(w, h);
        }
        surface.commit();

        let owner_pending = (!is_secure && !cell.owner.is_empty()).then(|| cell.owner.clone());
        let role = if is_secure {
            ViewRole::Secure { toplevel, decoration, came_from, activated: false }
        } else {
            ViewRole::Toplevel {
                toplevel,
                decoration,
                can_minimize: true,
                maximized: false,
                fullscreen: false,
                tiled: false,
                activated: false,
                suspended: false,
                owner_pending,
                app_id,
            }
        };

        Self {
            cell_id: cell.id.clone(),
            surface_id,
            surface,
            xdg_surface,
            role,
            parent_viewport,
            parent_buf,
            parent_shm,
            frac_scale,
            own,
            cell,
            scale,
            width: w,
            height: h,
            pending_size: None,
            configured: false,
            committed: false,
            opened_at: Instant::now(),
            is_new: false,
            presence: super::plan::Presence::Up,
            wanted_lately: vec![((w, h), Instant::now())],
            host_size: None,
            asked_size: None,
            free_size: Some((w, h)),
            was_free: true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_popup<D>(
        cell: Cell,
        parent: &AppView,
        globals: &OwnSurfaceGlobals<'_>,
        wm_base: &XdgWmBase,
        shm: Option<&WlShm>,
        single_pixel: Option<&WpSinglePixelBufferManagerV1>,
        frac_mgr: Option<&WpFractionalScaleManagerV1>,
        qh: &QueueHandle<D>,
    ) -> Self
    where
        D: Dispatch<WlSurface, ()>
            + Dispatch<wayland_client::protocol::wl_subsurface::WlSubsurface, ()>
            + Dispatch<WpViewport, ()>
            + Dispatch<wayland_protocols::wp::content_type::v1::client::wp_content_type_v1::WpContentTypeV1, ()>
            + Dispatch<wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::WpTearingControlV1, ()>
            + Dispatch<wayland_protocols::wp::color_management::v1::client::wp_color_management_surface_v1::WpColorManagementSurfaceV1, ()>
            + Dispatch<ZwpLinuxDmabufFeedbackV1, u32>
            + Dispatch<wayland_protocols::wp::linux_drm_syncobj::v1::client::wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1, ()>
            + Dispatch<WlRegion, ()>
            + Dispatch<XdgSurface, u32>
            + Dispatch<XdgPopup, u32>
            + Dispatch<XdgPositioner, ()>
            + Dispatch<WpFractionalScaleV1, u32>
            + Dispatch<WlShmPool, ()>
            + Dispatch<WlBuffer, ShmBufferTag>
            + 'static,
{
        let scale = parent.scale;
        let surface = globals.compositor.create_surface(qh, ());
        let surface_id = surface.id().protocol_id();
        let xdg_surface = wm_base.get_xdg_surface(&surface, qh, surface_id);

        let w = (f64::from(cell.cell.w.max(1)) / scale).round().max(1.0) as i32;
        let h = (f64::from(cell.cell.h.max(1)) / scale).round().max(1.0) as i32;
        let parent_surf = Surface::shown(&parent.cell, scale);
        let place = popup_place(&cell, &parent.cell, parent_surf);

        let pos = wm_base.create_positioner(qh, ());
        pos.set_size(w, h);
        pos.set_anchor_rect(place.x, place.y, 1, 1);
        pos.set_anchor(Anchor::TopLeft);
        pos.set_gravity(Gravity::BottomRight);
        pos.set_constraint_adjustment(
            ConstraintAdjustment::SlideX
                | ConstraintAdjustment::SlideY
                | ConstraintAdjustment::FlipY
                | ConstraintAdjustment::ResizeY,
        );
        let popup = xdg_surface.get_popup(Some(&parent.xdg_surface), &pos, qh, surface_id);
        pos.destroy();

        let parent_viewport = globals.viewporter.map(|vp| vp.get_viewport(&surface, qh, ()));
        let frac_scale = frac_mgr.map(|f| f.get_fractional_scale(&surface, qh, surface_id));
        let mut parent_shm = ShmPool::new();
        let parent_buf = if let Some(sp) = single_pixel {
            Some(sp.create_u32_rgba_buffer(0, 0, 0, u32::MAX, qh, ShmBufferTag::default()))
        } else if let Some(shm) = shm {
            parent_shm.upload_1x1_black(shm, qh)
        } else {
            None
        };
        let own = OwnSurface::new(surface_id, &surface, globals, qh);
        surface.commit();

        Self {
            cell_id: cell.id.clone(),
            surface_id,
            surface,
            xdg_surface,
            role: ViewRole::Popup { popup, parent_cell_id: parent.cell_id.clone(), lift: 0 },
            parent_viewport,
            parent_buf,
            parent_shm,
            frac_scale,
            own,
            cell,
            scale,
            width: w,
            height: h,
            pending_size: None,
            configured: false,
            committed: false,
            opened_at: Instant::now(),
            is_new: false,
            presence: super::plan::Presence::Up,
            wanted_lately: Vec::new(),
            host_size: None,
            asked_size: None,
            free_size: None,
            was_free: true,
        }
    }

    pub fn wanted_size(&self) -> (i32, i32) {
        (
            (f64::from(self.cell.cell.w.max(1)) / self.scale).round().max(1.0) as i32,
            (f64::from(self.cell.cell.h.max(1)) / self.scale).round().max(1.0) as i32,
        )
    }

    /// Whether this is a program's window, and neither a popup nor the secure desktop's.
    pub fn is_window(&self) -> bool {
        matches!(self.role, ViewRole::Toplevel { .. })
    }

    pub fn is_free(&self) -> bool {
        match &self.role {
            ViewRole::Toplevel { maximized, fullscreen, tiled, .. } => !(*maximized || *fullscreen || *tiled),
            _ => false,
        }
    }

    pub fn is_activated(&self) -> bool {
        match &self.role {
            ViewRole::Toplevel { activated, .. } | ViewRole::Secure { activated, .. } => *activated,
            ViewRole::Popup { .. } => false,
        }
    }

    pub fn is_suspended(&self) -> bool {
        matches!(self.role, ViewRole::Toplevel { suspended: true, .. })
    }

    /// Updates the parent surface's logical size, viewport destination, opaque region, and fixed
    /// min/max bounds (for non-resizable/secure windows), then commits the parent surface. A window that
    /// isn't on the screen yet only notes the size: see [`Self::map`].
    pub fn resize_parent<D>(&mut self, w: i32, h: i32, compositor: &WlCompositor, qh: &QueueHandle<D>)
    where
        D: Dispatch<WlRegion, ()> + 'static,
    {
        let w = w.max(1);
        let h = h.max(1);
        self.width = w;
        self.height = h;
        if !self.cell.resizable || matches!(self.role, ViewRole::Secure { .. }) {
            match &self.role {
                ViewRole::Toplevel { toplevel, .. } | ViewRole::Secure { toplevel, .. } => {
                    toplevel.set_min_size(w, h);
                    toplevel.set_max_size(w, h);
                }
                ViewRole::Popup { .. } => {}
            }
        }
        if !self.committed {
            return;
        }
        if let Some(buf) = &self.parent_buf {
            if let Some(vp) = &self.parent_viewport {
                vp.set_destination(w, h);
            }
            let opaque = compositor.create_region(qh, ());
            opaque.add(0, 0, w, h);
            self.surface.set_opaque_region(Some(&opaque));
            opaque.destroy();
            // Without it the compositor takes what all its surfaces cover, and the picture's still has the
            // size before: a window made smaller stayed as large as it was for the desktop, and jumped
            // back to that when its corner was dragged next (GNOME, measured).
            self.xdg_surface.set_window_geometry(0, 0, w, h);
            self.surface.attach(Some(buf), 0, 0);
            self.surface.damage_buffer(0, 0, 1, 1);
            self.surface.commit();
        }
    }

    /// Puts the window on the screen, at the size it has by now. Its picture is on its own surface
    /// already, and comes up with it.
    pub fn map<D>(&mut self, compositor: &WlCompositor, qh: &QueueHandle<D>)
    where
        D: Dispatch<WlRegion, ()> + 'static,
    {
        self.committed = true;
        self.resize_parent(self.width, self.height, compositor, qh);
    }

    /// Whether the window has waited for a picture for as long as it is to.
    pub fn waited_too_long(&self) -> bool {
        self.opened_at.elapsed() >= PICTURE_WAIT
    }

    pub fn apply_configure<D>(&mut self, compositor: &WlCompositor, qh: &QueueHandle<D>)
    where
        D: Dispatch<WlRegion, ()> + 'static,
    {
        if let Some((w, h)) = self.pending_size.take()
            && w > 0
            && h > 0
            && (w, h) != (self.width, self.height)
        {
            let wanted = self.wanted_size();
            if !asked_for((w, h), wanted, &self.wanted_lately, Instant::now()) {
                self.host_size = Some(((w, h), Instant::now()));
            }
            self.width = w;
            self.height = h;
        }
        let (w, h) = (self.width, self.height);
        self.resize_parent(w, h, compositor, qh);
        self.configured = true;
    }

    /// Shows the cropped cell region from `frame` on this window's `OwnSurface`. Says whether a window
    /// that isn't on the screen yet has its picture now, and can go there.
    #[allow(clippy::too_many_arguments)]
    pub fn show_frame<D>(
        &mut self,
        frame: &HeldFrame,
        screen_size: Size,
        compositor: &WlCompositor,
        shm: Option<&WlShm>,
        dmabuf: Option<&ZwpLinuxDmabufV1>,
        presentation: Option<&WpPresentation>,
        colour: &ColourTracker,
        guest_sdr_nits: Option<u32>,
        qh: &QueueHandle<D>,
    ) -> bool
    where
        D: Dispatch<WlBuffer, PictureTag>
            + Dispatch<ZwpLinuxBufferParamsV1, BufferParamTag>
            + Dispatch<WlShmPool, ()>
            + Dispatch<WpPresentationFeedback, PresentTag>
            + Dispatch<wayland_client::protocol::wl_callback::WlCallback, crate::wayland::pacing::FrameDoneTag>
            + Dispatch<WpImageDescriptionCreatorParamsV1, ()>
            + Dispatch<WpImageDescriptionV1, crate::wayland::output_colours::OutputDescTag>
            + Dispatch<WpLinuxDrmSyncobjSurfaceV1, ()>
            + Dispatch<WlRegion, ()>
            + 'static,
    {
        // A minimized window's cell says where the window was, and something else is there now.
        if !self.configured || self.cell.state == State::Minimized || (self.committed && self.is_suspended())
        {
            return false;
        }
        if !self.committed && !self.cell.popup && self.opened_at.elapsed() < NEW_WINDOW_SETTLE {
            return false;
        }
        let Some(shown) = cell_crop(self.cell.cell, screen_size) else { return false };
        let crop =
            Crop { x: shown.source.x, y: shown.source.y, width: shown.source.w, height: shown.source.h };
        let cw = (f64::from(shown.source.w) / self.scale).round().max(1.0) as i32;
        let ch = (f64::from(shown.source.h) / self.scale).round().max(1.0) as i32;
        let placement = Placement {
            x: 0.0,
            y: 0.0,
            width: cw.min(self.width.max(1)),
            height: ch.min(self.height.max(1)),
        };
        let shown = self.own.show_slot(
            frame.for_reader(),
            placement,
            Some(crop),
            compositor,
            shm,
            dmabuf,
            presentation,
            colour,
            None,
            guest_sdr_nits,
            qh,
        );
        if !self.committed {
            return shown == Ok(true);
        }
        if self.own.take_parent_commit() {
            self.surface.commit();
        }
        false
    }

    /// Reconciles host window size vs guest cell size, returning `(guest_request, host_parent_resize)`.
    pub fn keep_size(&mut self, scale_pending: bool) -> (Option<Request>, Option<(i32, i32)>) {
        let ViewRole::Toplevel { .. } = &self.role else {
            return (None, None);
        };
        let wanted = self.wanted_size();
        let allocated = (self.width, self.height);
        let free = self.is_free();
        let cell_px = (self.cell.cell.w, self.cell.cell.h);
        let now = Instant::now();

        if self.asked_size.is_some_and(|(asked, _, _)| asked == cell_px) {
            self.asked_size = None;
        }
        if free && self.host_size.is_none() && allocated == wanted {
            self.free_size = Some(allocated);
        }
        match self.wanted_lately.last_mut() {
            Some((sz, until)) if *sz == wanted => *until = now,
            _ => {
                self.wanted_lately.push((wanted, now));
                if self.wanted_lately.len() > 4 {
                    self.wanted_lately.remove(0);
                }
            }
        }
        if self.was_free != free {
            self.was_free = free;
            if free && allocated != wanted {
                self.host_size = Some((allocated, now));
            }
        }
        if !free && allocated != wanted && self.host_size.is_none() {
            self.host_size = Some((allocated, now));
        }
        if let Some((sz, since)) = self.host_size {
            if sz != allocated || allocated == wanted {
                self.host_size = (allocated != wanted).then_some((allocated, now));
                return (None, None);
            }
            if since.elapsed() >= SIZE_STILL && self.cell.resizable && !scale_pending {
                let req_px = (pixel_length(allocated.0, self.scale), pixel_length(allocated.1, self.scale));
                if req_px != cell_px && !self.asked_size.is_some_and(|(a, t, _)| a == req_px && t == cell_px)
                {
                    self.asked_size = Some((req_px, cell_px, now));
                    return (
                        Some(Request::Resize { id: self.cell_id.clone(), w: req_px.0, h: req_px.1 }),
                        None,
                    );
                }
            }
            let answering =
                self.asked_size.is_some_and(|(_, t, at)| t == cell_px && at.elapsed() < GUEST_ANSWER);
            if since.elapsed() >= HOST_SIZE_HOLD && !answering && free {
                self.host_size = None;
            }
        } else if allocated != wanted && free {
            return (None, Some(wanted));
        }
        (None, None)
    }

    /// Detects 4px border / 14px corner CSD resize edge for resizable toplevels.
    pub fn resize_edge(&self, x: f64, y: f64) -> Option<xdg_toplevel::ResizeEdge> {
        if !self.cell.resizable || !self.is_free() {
            return None;
        }
        let w = f64::from(self.width);
        let h = f64::from(self.height);
        let left = x < EDGE_BORDER_PX;
        let right = x >= w - EDGE_BORDER_PX;
        let top = y < EDGE_BORDER_PX;
        let bottom = y >= h - EDGE_BORDER_PX;
        let c_left = x < EDGE_CORNER_PX;
        let c_right = x >= w - EDGE_CORNER_PX;
        let c_top = y < EDGE_CORNER_PX;
        let c_bottom = y >= h - EDGE_CORNER_PX;
        match (left, right, top, bottom) {
            (true, _, _, _) if c_top => Some(xdg_toplevel::ResizeEdge::TopLeft),
            (true, _, _, _) if c_bottom => Some(xdg_toplevel::ResizeEdge::BottomLeft),
            (_, true, _, _) if c_top => Some(xdg_toplevel::ResizeEdge::TopRight),
            (_, true, _, _) if c_bottom => Some(xdg_toplevel::ResizeEdge::BottomRight),
            (_, _, true, _) if c_left => Some(xdg_toplevel::ResizeEdge::TopLeft),
            (_, _, true, _) if c_right => Some(xdg_toplevel::ResizeEdge::TopRight),
            (_, _, _, true) if c_left => Some(xdg_toplevel::ResizeEdge::BottomLeft),
            (_, _, _, true) if c_right => Some(xdg_toplevel::ResizeEdge::BottomRight),
            (true, _, _, _) => Some(xdg_toplevel::ResizeEdge::Left),
            (_, true, _, _) => Some(xdg_toplevel::ResizeEdge::Right),
            (_, _, true, _) => Some(xdg_toplevel::ResizeEdge::Top),
            (_, _, _, true) => Some(xdg_toplevel::ResizeEdge::Bottom),
            _ => None,
        }
    }

    pub fn is_on_caption_drag(&self, x: f64, y: f64) -> bool {
        let ViewRole::Toplevel { .. } = &self.role else { return false };
        let surf = Surface::shown(&self.cell, self.scale);
        on_drag_strip(&self.cell, surf, x, y)
    }

    pub fn update_popup_lift(&mut self) -> bool {
        let ViewRole::Popup { lift, .. } = &mut self.role else { return false };
        let wanted_h = (f64::from(self.cell.cell.h.max(1)) / self.scale).round() as i32;
        let cut = wanted_h - self.height;
        if cut >= POPUP_CUT && *lift == 0 {
            *lift = cut;
            return true;
        }
        false
    }
}

impl Drop for AppView {
    fn drop(&mut self) {
        self.own.release_all();
        if let Some(f) = self.frac_scale.take() {
            f.destroy();
        }
        if let Some(vp) = self.parent_viewport.take() {
            vp.destroy();
        }
        if let Some(b) = self.parent_buf.take() {
            b.destroy();
        }
        match &mut self.role {
            ViewRole::Toplevel { toplevel, decoration, .. }
            | ViewRole::Secure { toplevel, decoration, .. } => {
                if let Some(d) = decoration.take() {
                    d.destroy();
                }
                toplevel.destroy();
            }
            ViewRole::Popup { popup, .. } => popup.destroy(),
        }
        self.xdg_surface.destroy();
        self.surface.destroy();
    }
}

pub fn edge_cursor_shape(edge: xdg_toplevel::ResizeEdge) -> Shape {
    match edge {
        xdg_toplevel::ResizeEdge::Top => Shape::NResize,
        xdg_toplevel::ResizeEdge::Bottom => Shape::SResize,
        xdg_toplevel::ResizeEdge::Left => Shape::WResize,
        xdg_toplevel::ResizeEdge::Right => Shape::EResize,
        xdg_toplevel::ResizeEdge::TopLeft => Shape::NwResize,
        xdg_toplevel::ResizeEdge::TopRight => Shape::NeResize,
        xdg_toplevel::ResizeEdge::BottomLeft => Shape::SwResize,
        xdg_toplevel::ResizeEdge::BottomRight => Shape::SeResize,
        _ => Shape::Default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_windows::plan::point_for;

    #[test]
    fn a_size_the_cell_had_a_while_ago_is_the_compositors_choice() {
        let opened = Instant::now();
        let now = opened + Duration::from_secs(8);
        let lately =
            [((1086, 563), opened), ((1536, 864), now - Duration::from_millis(300)), ((700, 450), now)];
        assert!(asked_for((700, 450), (700, 450), &lately, now));
        assert!(asked_for((1536, 864), (700, 450), &lately, now));
        assert!(!asked_for((1086, 563), (700, 450), &lately, now));
        assert!(!asked_for((800, 600), (700, 450), &lately, now));
    }

    #[test]
    fn secure_window_title_and_one_to_one_pointer_match() {
        assert_eq!(secure_title(Desktop::Secure), "Windows needs your answer");
        assert_eq!(secure_title(Desktop::Locked), "Windows is locked");
        let screen = Size { w: 1920, h: 1080 };
        let cell = secure_cell(screen);
        assert_eq!(
            point_for(&cell, Surface::shown(&cell, 1.0), Point::default(), 100.5, 200.5, screen),
            Point { x: 100, y: 200 }
        );
        assert_eq!(
            point_for(&cell, Surface::shown(&cell, 2.0), Point::default(), 100.5, 200.5, screen),
            Point { x: 201, y: 401 }
        );
        assert_eq!(
            point_for(&cell, Surface::shown(&cell, 1.0), Point::default(), 5000.0, 5000.0, screen),
            Point { x: 1919, y: 1079 }
        );
    }
}
