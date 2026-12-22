//! Wayland protocol `Dispatch` implementations for `AppWindowsHub`.

use super::hub::AppWindowsHub;
use super::view::{ViewRole, edge_cursor_shape};
use crate::session::evdev_button_name;
use crate::wayland::clipboard::{DataSourceKind, WaylandDataEvent};
use crate::wayland::output_colours::{OutputDescTag, handle_cm_output_event, handle_desc_event};
use crate::wayland::own_surface::{BufferParamTag, PictureTag, PresentTag};
use crate::wayland::pacing::FrameDoneTag;
use crate::wayland::shm_pool::ShmBufferTag;
use guesthouse_app_core::app_windows::Request;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::{self, WlDataOffer},
    wl_data_source::{self, WlDataSource},
    wl_keyboard::{self, KeyState, WlKeyboard},
    wl_output::{self, WlOutput},
    wl_pointer::{self, Axis, ButtonState, WlPointer},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_seat::{self, Capability, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::{self, WpColorManagementOutputV1},
    wp_color_management_surface_v1::WpColorManagementSurfaceV1,
    wp_color_manager_v1::{self, WpColorManagerV1},
    wp_image_description_creator_params_v1::WpImageDescriptionCreatorParamsV1,
    wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
    wp_image_description_v1::{self, WpImageDescriptionV1},
};
use wayland_protocols::wp::content_type::v1::client::{
    wp_content_type_manager_v1::WpContentTypeManagerV1, wp_content_type_v1::WpContentTypeV1,
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
    wp_fractional_scale_v1::{self, WpFractionalScaleV1},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_manager_v1::WpLinuxDrmSyncobjManagerV1,
    wp_linux_drm_syncobj_surface_v1::WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_timeline_v1::WpLinuxDrmSyncobjTimelineV1,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation,
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::ZwpRelativePointerV1,
};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1::WpTearingControlManagerV1, wp_tearing_control_v1::WpTearingControlV1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::ZxdgToplevelDecorationV1,
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, State as TopState, WmCapabilities, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

/// How long the keyboard has to have been away from all the app windows before the guest is told. From
/// one of them to another it is away for a moment.
pub(super) const BLUR_AFTER: Duration = Duration::from_millis(80);

delegate_noop!(AppWindowsHub: ignore WlCompositor);
delegate_noop!(AppWindowsHub: ignore WlSubcompositor);
delegate_noop!(AppWindowsHub: ignore WlSubsurface);
delegate_noop!(AppWindowsHub: ignore WlSurface);
delegate_noop!(AppWindowsHub: ignore WlRegion);
delegate_noop!(AppWindowsHub: ignore WlShm);
delegate_noop!(AppWindowsHub: ignore WlShmPool);
delegate_noop!(AppWindowsHub: ignore WlDataDeviceManager);
delegate_noop!(AppWindowsHub: ignore WpViewporter);
delegate_noop!(AppWindowsHub: ignore WpViewport);
delegate_noop!(AppWindowsHub: ignore WpSinglePixelBufferManagerV1);
delegate_noop!(AppWindowsHub: ignore WpFractionalScaleManagerV1);
delegate_noop!(AppWindowsHub: ignore WpContentTypeManagerV1);
delegate_noop!(AppWindowsHub: ignore WpContentTypeV1);
delegate_noop!(AppWindowsHub: ignore WpTearingControlManagerV1);
delegate_noop!(AppWindowsHub: ignore WpTearingControlV1);
delegate_noop!(AppWindowsHub: ignore WpPresentation);
delegate_noop!(AppWindowsHub: ignore ZwpLinuxDmabufV1);
delegate_noop!(AppWindowsHub: ignore WpLinuxDrmSyncobjManagerV1);
delegate_noop!(AppWindowsHub: ignore WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(AppWindowsHub: ignore WpLinuxDrmSyncobjTimelineV1);
delegate_noop!(AppWindowsHub: ignore ZwpRelativePointerManagerV1);
delegate_noop!(AppWindowsHub: ignore ZwpRelativePointerV1);
delegate_noop!(AppWindowsHub: ignore WpCursorShapeManagerV1);
delegate_noop!(AppWindowsHub: ignore WpCursorShapeDeviceV1);
delegate_noop!(AppWindowsHub: ignore XdgActivationV1);
delegate_noop!(AppWindowsHub: ignore ZxdgDecorationManagerV1);
delegate_noop!(AppWindowsHub: ignore ZxdgToplevelDecorationV1);
delegate_noop!(AppWindowsHub: ignore XdgPositioner);
delegate_noop!(AppWindowsHub: ignore WpColorManagementSurfaceV1);
delegate_noop!(AppWindowsHub: ignore WpImageDescriptionCreatorParamsV1);

impl Dispatch<WlRegistry, ()> for AppWindowsHub {
    fn event(
        s: &mut Self,
        reg: &WlRegistry,
        ev: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "wl_compositor" => s.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_subcompositor" => s.subcompositor = Some(reg.bind(name, version.min(1), qh, ())),
                "wl_shm" => s.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => s.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "wp_viewporter" => s.viewporter = Some(reg.bind(name, version.min(1), qh, ())),
                "wp_single_pixel_buffer_manager_v1" => {
                    s.single_pixel = Some(reg.bind(name, version.min(1), qh, ()))
                }
                "wp_fractional_scale_manager_v1" => {
                    s.frac_scale_mgr = Some(reg.bind(name, version.min(1), qh, ()))
                }
                "wp_content_type_manager_v1" => {
                    s.content_type_mgr = Some(reg.bind(name, version.min(1), qh, ()))
                }
                "wp_tearing_control_manager_v1" => {
                    s.tearing_mgr = Some(reg.bind(name, version.min(1), qh, ()))
                }
                "wp_presentation" => s.presentation = Some(reg.bind(name, version.min(2), qh, ())),
                "zwp_linux_dmabuf_v1" => s.dmabuf = Some(reg.bind(name, version.min(4), qh, ())),
                "wp_linux_drm_syncobj_manager_v1" => {
                    s.syncobj_mgr = Some(reg.bind(name, version.min(1), qh, ()))
                }
                "wp_cursor_shape_manager_v1" => {
                    s.cursor_shape_mgr = Some(reg.bind(name, version.min(1), qh, ()))
                }
                "xdg_activation_v1" => s.activation = Some(reg.bind(name, version.min(1), qh, ())),
                "zxdg_decoration_manager_v1" => {
                    s.decoration_mgr = Some(reg.bind(name, version.min(1), qh, ()))
                }
                "wl_data_device_manager" => {
                    s.data_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                    if let (Some(mgr), Some(seat)) = (&s.data_mgr, &s.seat.seat) {
                        s.data.bind(mgr, seat, qh);
                    }
                }
                "wp_color_manager_v1" => {
                    let mgr: WpColorManagerV1 = reg.bind(name, version.min(2), qh, ());
                    s.colour.set_manager(mgr);
                }
                "wl_seat" if s.seat.seat.is_none() => {
                    let seat: WlSeat = reg.bind(name, version.min(9), qh, ());
                    if let Some(mgr) = &s.data_mgr {
                        s.data.bind(mgr, &seat, qh);
                    }
                    s.seat.seat = Some(seat);
                }
                "wl_output" => {
                    let out: WlOutput = reg.bind(name, version.min(4), qh, name);
                    s.colour.watch_output(&out, qh);
                    s.outputs.insert(
                        name,
                        super::screen_sync::OutputInfo {
                            wl: out,
                            scale: 1,
                            refresh_mhz: 60_000,
                            mode_w: 0,
                            mode_h: 0,
                        },
                    );
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlOutput, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WlOutput,
        ev: wl_output::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(info) = s.outputs.get_mut(&id) {
            match ev {
                wl_output::Event::Scale { factor } => info.scale = factor.max(1),
                wl_output::Event::Mode { flags: WEnum::Value(f), width, height, refresh }
                    if f.contains(wl_output::Mode::Current) =>
                {
                    info.mode_w = width.max(0);
                    info.mode_h = height.max(0);
                    info.refresh_mhz = refresh.max(0) as u32;
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for AppWindowsHub {
    fn event(
        s: &mut Self,
        seat: &WlSeat,
        ev: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = ev {
            if caps.contains(Capability::Pointer) {
                s.seat.bind_pointer(seat, s.cursor_shape_mgr.as_ref(), qh);
            }
            if caps.contains(Capability::Keyboard) {
                s.seat.bind_keyboard(seat, qh);
            } else {
                s.seat.drop_keyboard();
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for AppWindowsHub {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        ev: xdg_wm_base::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
            let _ = conn.flush();
        }
    }
}

impl Dispatch<XdgSurface, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        xdg: &XdgSurface,
        ev: xdg_surface::Event,
        &surf_id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = ev {
            xdg.ack_configure(serial);
            if let (Some(comp), Some(view)) = (s.compositor.clone(), s.views.get_mut(&surf_id)) {
                view.apply_configure(&comp, qh);
            }
            s.apply_pending_parents();
            s.redraw_view(surf_id);
        }
    }
}

impl Dispatch<XdgToplevel, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &XdgToplevel,
        ev: xdg_toplevel::Event,
        &surf_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            xdg_toplevel::Event::Configure { width, height, states } => {
                if let Some(view) = s.views.get_mut(&surf_id) {
                    if width > 0 && height > 0 {
                        view.pending_size = Some((width, height));
                    }
                    let (mut max, mut fs, mut tiled, mut act, mut susp) = (false, false, false, false, false);
                    for chunk in states.as_slice().as_chunks::<4>().0 {
                        let v = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                        if v == TopState::Maximized as u32 {
                            max = true;
                        } else if v == TopState::Fullscreen as u32 {
                            fs = true;
                        } else if v == TopState::TiledLeft as u32
                            || v == TopState::TiledRight as u32
                            || v == TopState::TiledTop as u32
                            || v == TopState::TiledBottom as u32
                        {
                            tiled = true;
                        } else if v == TopState::Activated as u32 {
                            act = true;
                        } else if v == TopState::Suspended as u32 {
                            susp = true;
                        }
                    }
                    match &mut view.role {
                        ViewRole::Toplevel {
                            maximized, fullscreen, tiled: t, activated, suspended, ..
                        } => {
                            *maximized = max;
                            *fullscreen = fs;
                            *t = tiled;
                            *activated = act;
                            *suspended = susp;
                        }
                        ViewRole::Secure { activated, .. } => *activated = act,
                        ViewRole::Popup { .. } => {}
                    }
                }
                s.on_toplevel_state_changed(surf_id);
            }
            xdg_toplevel::Event::WmCapabilities { capabilities } => {
                let can_min =
                    capabilities.as_slice().as_chunks::<4>().0.iter().any(|c| {
                        u32::from_ne_bytes([c[0], c[1], c[2], c[3]]) == WmCapabilities::Minimize as u32
                    });
                if let Some(view) = s.views.get_mut(&surf_id)
                    && let ViewRole::Toplevel { can_minimize, .. } = &mut view.role
                {
                    *can_minimize = can_min;
                }
            }
            xdg_toplevel::Event::Close => {
                if let Some(view) = s.views.get(&surf_id)
                    && !matches!(view.role, ViewRole::Secure { .. })
                {
                    let id = view.cell_id.clone();
                    s.send_request(Request::Close { id });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<XdgPopup, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &XdgPopup,
        ev: xdg_popup::Event,
        &surf_id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            xdg_popup::Event::Configure { width, height, .. } => {
                if let Some(view) = s.views.get_mut(&surf_id) {
                    if width > 0 && height > 0 {
                        view.pending_size = Some((width, height));
                    }
                    let _ = view.update_popup_lift();
                }
            }
            xdg_popup::Event::PopupDone => {
                s.close_surface(surf_id);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpFractionalScaleV1, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WpFractionalScaleV1,
        ev: wp_fractional_scale_v1::Event,
        &surf_id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = ev {
            let new_scale = (f64::from(scale.max(60)) / 120.0).clamp(0.5, 4.0);
            s.last_preferred_scale = Some(new_scale);
            let mut resized = false;
            if let Some(view) = s.views.get_mut(&surf_id)
                && (view.scale - new_scale).abs() > 0.001
            {
                view.scale = new_scale;
                let wanted = view.wanted_size();
                if view.configured && view.is_free() && (view.width, view.height) != wanted {
                    if let Some(comp) = s.compositor.clone() {
                        view.resize_parent(wanted.0, wanted.1, &comp, qh);
                    }
                    resized = true;
                } else if !view.configured {
                    view.width = wanted.0;
                    view.height = wanted.1;
                }
            }
            if resized {
                s.redraw_view(surf_id);
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WlKeyboard,
        ev: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            wl_keyboard::Event::Keymap { fd, size, .. } => s.seat.kbd.load_keymap_fd(fd, size),
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                s.seat.kbd.update_modifiers(mods_depressed, mods_latched, mods_locked, group);
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                let sid = surface.id().protocol_id();
                s.focused_surface = Some(sid);
                s.blur_at = None;
                s.dragging = false;
                s.on_surface_focused(sid);
            }
            wl_keyboard::Event::Leave { .. } => {
                s.focused_surface = None;
                s.blur_at = Some(Instant::now() + BLUR_AFTER);
                s.seat.repeat.clear();
                s.release_held_input();
            }
            wl_keyboard::Event::Key { serial, key, state: WEnum::Value(ks), .. } => {
                s.seat.last_input_serial = serial;
                let down = ks == KeyState::Pressed;
                if down && s.wake_paused() {
                    return;
                }
                s.handle_key(key, down);
                s.seat.note_key(key, down);
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => s.seat.repeat.set_info(rate, delay),
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WlPointer,
        ev: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match ev {
            wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
                s.seat.last_enter_serial = serial;
                s.seat.pointer_inside = true;
                let sid = surface.id().protocol_id();
                s.seat.pointer_surface_id = Some(sid);
                s.seat.pointer_x = surface_x;
                s.seat.pointer_y = surface_y;
                s.drag_is_over();
                s.on_pointer_move(sid, surface_x, surface_y, qh);
            }
            wl_pointer::Event::Leave { .. } => {
                s.seat.pointer_inside = false;
                s.seat.pointer_surface_id = None;
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                s.seat.pointer_x = surface_x;
                s.seat.pointer_y = surface_y;
                if let Some(sid) = s.seat.pointer_surface_id {
                    s.on_pointer_move(sid, surface_x, surface_y, qh);
                }
            }
            wl_pointer::Event::Button { serial, button, state: WEnum::Value(bs), .. } => {
                s.seat.last_input_serial = serial;
                let down = bs == ButtonState::Pressed;
                let Some(sid) = s.seat.pointer_surface_id else { return };
                if down && s.wake_paused() {
                    return;
                }
                if down && button == 0x110 {
                    let (x, y) = (s.seat.pointer_x, s.seat.pointer_y);
                    if let (Some(view), Some(seat)) = (s.views.get(&sid), &s.seat.seat) {
                        if let Some(edge) = view.resize_edge(x, y)
                            && let ViewRole::Toplevel { toplevel, .. } = &view.role
                        {
                            s.dragging = true;
                            toplevel.resize(seat, serial, edge);
                            return;
                        }
                        if view.is_on_caption_drag(x, y)
                            && let ViewRole::Toplevel { toplevel, .. } = &view.role
                        {
                            s.dragging = true;
                            toplevel._move(seat, serial);
                            return;
                        }
                    }
                }
                if let Some(name) = evdev_button_name(button) {
                    s.handle_button(sid, name, down);
                }
            }
            wl_pointer::Event::Axis { axis: WEnum::Value(Axis::VerticalScroll), value, .. } => {
                if !s.saw_axis_v120 {
                    s.handle_scroll(value, true);
                }
            }
            wl_pointer::Event::AxisValue120 { axis: WEnum::Value(Axis::VerticalScroll), value120 } => {
                s.saw_axis_v120 = true;
                s.handle_scroll(f64::from(value120) / 120.0, false);
            }
            wl_pointer::Event::Frame => s.saw_axis_v120 = false,
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ShmBufferTag> for AppWindowsHub {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        ev: wl_buffer::Event,
        tag: &ShmBufferTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = ev {
            tag.busy.store(false, Ordering::Release);
        }
    }
}

impl Dispatch<WlBuffer, PictureTag> for AppWindowsHub {
    fn event(
        s: &mut Self,
        buf: &WlBuffer,
        ev: wl_buffer::Event,
        _: &PictureTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = ev {
            let id = buf.id();
            for view in s.views.values_mut() {
                view.own.on_buffer_release(&id);
            }
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, BufferParamTag> for AppWindowsHub {
    fn event(
        s: &mut Self,
        params: &ZwpLinuxBufferParamsV1,
        ev: zwp_linux_buffer_params_v1::Event,
        tag: &BufferParamTag,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(view) = s.views.get_mut(&tag.owner)
            && view.own.on_dmabuf_params_event(params, *tag, ev)
            && view.own.commit_pending(s.presentation.as_ref(), &s.colour, None, qh)
        {
            s.map_view(tag.owner);
        }
    }

    wayland_client::event_created_child!(AppWindowsHub, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, PictureTag),
    ]);
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        ev: zwp_linux_dmabuf_feedback_v1::Event,
        &owner: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if owner == 0 {
            match ev {
                zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                    s.default_feedback_reading.format_table(&fd, size);
                }
                zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                    s.default_feedback_reading.tranche_formats(&indices);
                }
                zwp_linux_dmabuf_feedback_v1::Event::TrancheFlags { flags: WEnum::Value(flags) } => {
                    s.default_feedback_reading
                        .tranche_scanout(flags.contains(zwp_linux_dmabuf_feedback_v1::TrancheFlags::Scanout));
                }
                zwp_linux_dmabuf_feedback_v1::Event::TrancheDone => {
                    s.default_feedback_reading.tranche_done();
                }
                zwp_linux_dmabuf_feedback_v1::Event::Done => {
                    s.default_tranches = s.default_feedback_reading.done();
                }
                _ => {}
            }
            return;
        }
        if let Some(view) = s.views.get_mut(&owner) {
            let _ = view.own.on_feedback_event(ev);
        }
    }
}

impl Dispatch<WpPresentationFeedback, PresentTag> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WpPresentationFeedback,
        ev: wp_presentation_feedback::Event,
        tag: &PresentTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(view) = s.views.get_mut(&tag.owner) {
            let _ = view.own.on_presentation_event(*tag, ev, &mut s.bench);
        }
    }
}

// App windows request frame callbacks through the shared picture surface; they don't hold frames
// for them (yet), so a callback only clears that view's wait.
impl Dispatch<WlCallback, FrameDoneTag> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WlCallback,
        ev: wl_callback::Event,
        tag: &FrameDoneTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = ev
            && let Some(view) = s.views.get_mut(&tag.owner)
        {
            view.own.pacer.done(tag.serial);
        }
    }
}

impl Dispatch<WpColorManagerV1, ()> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WpColorManagerV1,
        ev: wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.colour.on_manager_event(ev);
    }
}

impl Dispatch<WpColorManagementOutputV1, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WpColorManagementOutputV1,
        ev: wp_color_management_output_v1::Event,
        &id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        handle_cm_output_event(&mut s.colour, id, ev, qh);
    }
}

impl Dispatch<WpImageDescriptionV1, OutputDescTag> for AppWindowsHub {
    fn event(
        s: &mut Self,
        desc: &WpImageDescriptionV1,
        ev: wp_image_description_v1::Event,
        &tag: &OutputDescTag,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some((owner, ready)) = handle_desc_event(desc, ev, tag, qh)
            && let Some(view) = s.views.get_mut(&owner)
        {
            view.own.on_hdr_desc_ready(ready);
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, u32> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WpImageDescriptionInfoV1,
        ev: wp_image_description_info_v1::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.colour.on_info_event(id, ev);
    }
}

impl AppWindowsHub {
    pub(super) fn handle_data_event(&mut self, ev: WaylandDataEvent) {
        match ev {
            WaylandDataEvent::HostText(text) => {
                if let Some(cw) = self.clipboard.as_mut() {
                    cw.host_text(text);
                }
            }
            WaylandDataEvent::DndHover(paths) => {
                if let Some(f) = &self.files {
                    f.stage_drop(paths);
                }
            }
            WaylandDataEvent::DndDrop => {
                if let Some(f) = &self.files {
                    f.finish();
                }
            }
            WaylandDataEvent::DndLeave => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WlDataDevice,
        ev: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let want_clip = s.clipboard.is_some();
        if let Some(ev) = s.data.on_device_event(conn, ev, want_clip) {
            s.handle_data_event(ev);
        }
    }

    wayland_client::event_created_child!(AppWindowsHub, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for AppWindowsHub {
    fn event(
        s: &mut Self,
        offer: &WlDataOffer,
        ev: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.data.on_offer_event(offer.id().protocol_id(), ev);
    }
}

impl Dispatch<WlDataSource, DataSourceKind> for AppWindowsHub {
    fn event(
        s: &mut Self,
        _: &WlDataSource,
        ev: wl_data_source::Event,
        &kind: &DataSourceKind,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.data.on_source_event(kind, ev);
    }
}

pub fn apply_hover_cursor(
    hub: &mut AppWindowsHub,
    sid: u32,
    x: f64,
    y: f64,
    qh: &QueueHandle<AppWindowsHub>,
) {
    if let Some(view) = hub.views.get(&sid)
        && let Some(edge) = view.resize_edge(x, y)
    {
        hub.seat.set_cursor_shape(edge_cursor_shape(edge));
        return;
    }
    if let (Some(comp), Some(shm)) = (&hub.compositor, &hub.shm) {
        hub.seat.apply_guest_cursor(comp, shm, false, false, qh);
    } else {
        hub.seat.set_cursor_shape(Shape::Default);
    }
}
