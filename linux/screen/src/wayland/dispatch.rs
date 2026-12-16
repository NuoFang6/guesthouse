//! Wayland protocol `Dispatch` implementations for the main screen window (`WaylandScreen`).
//! Kept separate from `mod.rs` so both files stay compact and easy to navigate.

use super::{WaylandScreen, resize_edge_at};
use crate::session::evdev_button_name;
use crate::wayland::clipboard::DataSourceKind;
use crate::wayland::output_colours::{OutputDescTag, handle_cm_output_event, handle_desc_event};
use crate::wayland::own_surface::{BufferParamTag, PictureTag, PresentTag};
use crate::wayland::shm_pool::ShmBufferTag;
use guesthouse_basics::screen_bar::Hit;
use std::sync::atomic::Ordering;
use std::time::Instant;
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_compositor::WlCompositor,
    wl_data_device::{self, WlDataDevice},
    wl_data_device_manager::WlDataDeviceManager,
    wl_data_offer::{self, WlDataOffer},
    wl_data_source::{self, WlDataSource},
    wl_keyboard::{self, KeyState, WlKeyboard},
    wl_output::{self, WlOutput},
    wl_pointer::{self, Axis, AxisSource, ButtonState, WlPointer},
    wl_region::WlRegion,
    wl_registry::{self, WlRegistry},
    wl_seat::{self, Capability, WlSeat},
    wl_shm::WlShm,
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::{self, WlSurface},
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
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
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
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
    zwp_pointer_constraints_v1::ZwpPointerConstraintsV1,
};
use wayland_protocols::wp::presentation_time::client::{
    wp_presentation::WpPresentation,
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
};
use wayland_protocols::wp::single_pixel_buffer::v1::client::wp_single_pixel_buffer_manager_v1::WpSinglePixelBufferManagerV1;
use wayland_protocols::wp::tearing_control::v1::client::{
    wp_tearing_control_manager_v1::WpTearingControlManagerV1, wp_tearing_control_v1::WpTearingControlV1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::XdgActivationV1,
};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, State as TopState, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};

delegate_noop!(WaylandScreen: ignore WlCompositor);
delegate_noop!(WaylandScreen: ignore WlSubcompositor);
delegate_noop!(WaylandScreen: ignore WlSubsurface);
delegate_noop!(WaylandScreen: ignore WlRegion);
delegate_noop!(WaylandScreen: ignore WlShm);
delegate_noop!(WaylandScreen: ignore WlShmPool);
delegate_noop!(WaylandScreen: ignore WlDataDeviceManager);
delegate_noop!(WaylandScreen: ignore WpViewporter);
delegate_noop!(WaylandScreen: ignore WpViewport);
delegate_noop!(WaylandScreen: ignore WpSinglePixelBufferManagerV1);
delegate_noop!(WaylandScreen: ignore WpFractionalScaleManagerV1);
delegate_noop!(WaylandScreen: ignore WpContentTypeManagerV1);
delegate_noop!(WaylandScreen: ignore WpContentTypeV1);
delegate_noop!(WaylandScreen: ignore WpTearingControlManagerV1);
delegate_noop!(WaylandScreen: ignore WpTearingControlV1);
delegate_noop!(WaylandScreen: ignore ZwpIdleInhibitManagerV1);
delegate_noop!(WaylandScreen: ignore ZwpIdleInhibitorV1);
delegate_noop!(WaylandScreen: ignore WpPresentation);
delegate_noop!(WaylandScreen: ignore ZwpLinuxDmabufV1);
delegate_noop!(WaylandScreen: ignore WpLinuxDrmSyncobjManagerV1);
delegate_noop!(WaylandScreen: ignore WpLinuxDrmSyncobjSurfaceV1);
delegate_noop!(WaylandScreen: ignore WpLinuxDrmSyncobjTimelineV1);
delegate_noop!(WaylandScreen: ignore ZwpRelativePointerManagerV1);
delegate_noop!(WaylandScreen: ignore ZwpPointerConstraintsV1);
delegate_noop!(WaylandScreen: ignore ZwpKeyboardShortcutsInhibitManagerV1);
delegate_noop!(WaylandScreen: ignore ZwpKeyboardShortcutsInhibitorV1);
delegate_noop!(WaylandScreen: ignore WpCursorShapeManagerV1);
delegate_noop!(WaylandScreen: ignore WpCursorShapeDeviceV1);
delegate_noop!(WaylandScreen: ignore XdgActivationV1);
delegate_noop!(WaylandScreen: ignore ZxdgDecorationManagerV1);
delegate_noop!(WaylandScreen: ignore ZxdgOutputManagerV1);
delegate_noop!(WaylandScreen: ignore WpColorManagementSurfaceV1);
delegate_noop!(WaylandScreen: ignore WpImageDescriptionCreatorParamsV1);

impl Dispatch<WlRegistry, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        reg: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version } => match interface.as_str() {
                "wl_compositor" => state.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_subcompositor" => state.subcompositor = Some(reg.bind(name, version.min(1), qh, ())),
                "wl_shm" => state.shm = Some(reg.bind(name, version.min(1), qh, ())),
                "xdg_wm_base" => state.wm_base = Some(reg.bind(name, version.min(6), qh, ())),
                "wp_viewporter" => state.viewporter = Some(reg.bind(name, version.min(1), qh, ())),
                "wp_single_pixel_buffer_manager_v1" => {
                    state.single_pixel = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_fractional_scale_manager_v1" => {
                    state.frac_scale_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_content_type_manager_v1" => {
                    state.content_type_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_tearing_control_manager_v1" => {
                    state.tearing_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_idle_inhibit_manager_v1" => {
                    state.idle_inhibit_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_presentation" => {
                    state.presentation = Some(reg.bind(name, version.min(2), qh, ()));
                }
                "zwp_linux_dmabuf_v1" => {
                    state.dmabuf = Some(reg.bind(name, version.min(4), qh, ()));
                }
                "wp_linux_drm_syncobj_manager_v1" => {
                    state.syncobj_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_relative_pointer_manager_v1" => {
                    state.rel_pointer_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    state.pointer_constraints = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    state.shortcuts_inhibit_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wp_cursor_shape_manager_v1" => {
                    state.cursor_shape_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "wl_data_device_manager" => {
                    state.data_mgr = Some(reg.bind(name, version.min(3), qh, ()));
                    if let (Some(mgr), Some(seat)) = (&state.data_mgr, &state.seat.seat) {
                        state.data.bind(mgr, seat, qh);
                    }
                }
                "xdg_activation_v1" => {
                    state.activation = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zxdg_decoration_manager_v1" => {
                    state.decoration_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                "zxdg_output_manager_v1" => {
                    let mgr: ZxdgOutputManagerV1 = reg.bind(name, version.min(3), qh, ());
                    for (&id, out) in &mut state.outputs {
                        if out.xdg.is_none() {
                            out.xdg = Some(mgr.get_xdg_output(&out.wl, qh, id));
                        }
                    }
                    state.xdg_output_mgr = Some(mgr);
                }
                "wp_color_manager_v1" => {
                    let mgr: WpColorManagerV1 = reg.bind(name, version.min(2), qh, ());
                    state.colour.set_manager(mgr);
                    let outs: Vec<WlOutput> = state.outputs.values().map(|o| o.wl.clone()).collect();
                    for o in outs {
                        state.colour.watch_output(&o, qh);
                    }
                }
                "wl_seat" if state.seat.seat.is_none() => {
                    let seat: WlSeat = reg.bind(name, version.min(9), qh, ());
                    if let Some(mgr) = &state.data_mgr {
                        state.data.bind(mgr, &seat, qh);
                    }
                    state.seat.seat = Some(seat);
                }
                "wl_output" => {
                    let wl: WlOutput = reg.bind(name, version.min(4), qh, name);
                    let xdg = state.xdg_output_mgr.as_ref().map(|m| m.get_xdg_output(&wl, qh, name));
                    state.colour.watch_output(&wl, qh);
                    state.outputs.insert(name, super::OutputInfo::new(wl, xdg));
                    state.output_order.push(name);
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(removed) = state.outputs.remove(&name) {
                    state.output_order.retain(|&n| n != name);
                    state.colour.remove_output(removed.wl.id().protocol_id());
                    state.refresh_monitor_menu();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        surf: &WlSurface,
        event: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.surface.as_ref().is_some_and(|s| s.id() == surf.id()) {
            match event {
                wl_surface::Event::Enter { output } => {
                    let pid = output.id().protocol_id();
                    state.active_output = Some(pid);
                    state.update_output_scale_and_rate();
                }
                wl_surface::Event::Leave { output }
                    if state.active_output == Some(output.id().protocol_id()) =>
                {
                    state.active_output = None;
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WpFractionalScaleV1, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            let new_scale = (f64::from(scale.max(60)) / 120.0).clamp(0.5, 4.0);
            if (state.scale - new_scale).abs() > 0.001 {
                state.scale = new_scale;
                state.overlay_dirty = true;
                state.sync_window_size_request();
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for WaylandScreen {
    fn event(
        _: &mut Self,
        base: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
            let _ = conn.flush();
        }
    }
}

impl Dispatch<XdgSurface, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        xdg: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            state.configured = true;
            state.apply_configure(qh);
        }
    }
}

impl Dispatch<XdgToplevel, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, states } => {
                if width > 0 && height > 0 {
                    state.pending_size = Some((width, height));
                }
                let raw = states.as_slice();
                let mut is_fs = false;
                let mut is_max = false;
                let mut is_act = false;
                for chunk in raw.as_chunks::<4>().0 {
                    let val = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    if val == TopState::Fullscreen as u32 {
                        is_fs = true;
                    } else if val == TopState::Maximized as u32 {
                        is_max = true;
                    } else if val == TopState::Activated as u32 {
                        is_act = true;
                    }
                }
                state.pending_fullscreen = is_fs;
                state.pending_maximized = is_max;
                state.pending_activated = is_act;
            }
            xdg_toplevel::Event::Close => {
                state.session.running = false;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for WaylandScreen {
    fn event(
        _: &mut Self,
        _: &ZxdgToplevelDecorationV1,
        _: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlOutput, u32> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(o) = state.outputs.get_mut(&id) {
            match event {
                wl_output::Event::Geometry { x, y, .. } => {
                    o.x = x;
                    o.y = y;
                }
                wl_output::Event::Mode { flags: WEnum::Value(f), width, height, refresh }
                    if f.contains(wl_output::Mode::Current) =>
                {
                    o.width = width;
                    o.height = height;
                    o.millihertz = refresh.max(0) as u32;
                }
                wl_output::Event::Scale { factor } => o.scale = factor.max(1),
                wl_output::Event::Name { name } => o.connector = name,
                wl_output::Event::Done => {
                    state.refresh_monitor_menu();
                    state.update_output_scale_and_rate();
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(o) = state.outputs.get_mut(&id) {
            match event {
                zxdg_output_v1::Event::LogicalPosition { x, y } => o.logical_pos = Some((x, y)),
                zxdg_output_v1::Event::LogicalSize { width, height } => {
                    o.logical_size = Some((width, height))
                }
                zxdg_output_v1::Event::Name { name } if o.connector.is_empty() => o.connector = name,
                zxdg_output_v1::Event::Done => state.refresh_monitor_menu(),
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        seat: &WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event {
            if caps.contains(Capability::Pointer) {
                state.seat.bind_pointer(seat, state.cursor_shape_mgr.as_ref(), qh);
            }
            if caps.contains(Capability::Keyboard) {
                state.seat.bind_keyboard(seat, qh);
            } else {
                state.seat.drop_keyboard();
            }
        }
    }
}

impl Dispatch<WlKeyboard, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { fd, size, .. } => {
                state.seat.kbd.load_keymap_fd(fd, size);
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                state.seat.kbd.update_modifiers(mods_depressed, mods_latched, mods_locked, group);
            }
            wl_keyboard::Event::Enter { serial, .. } => {
                state.seat.last_input_serial = serial;
                state.session.focused = true;
                state.sync_shortcuts_inhibit(qh);
                if let Some(cw) = state.session.clipboard.as_mut()
                    && let Some(text) = cw.take_pending_for_host()
                    && let Some(mgr) = &state.data_mgr
                {
                    state.data.set_clipboard_text(mgr, serial, text, qh);
                }
            }
            wl_keyboard::Event::Leave { .. } => {
                state.session.focused = false;
                state.seat.repeat.clear();
                state.session.release_all_input();
                let (next, step) = state.session.capture.dropped();
                state.session.capture = next;
                state.apply_capture(step, qh);
                state.sync_shortcuts_inhibit(qh);
            }
            wl_keyboard::Event::Key { serial, key, state: WEnum::Value(ks), .. } => {
                state.seat.last_input_serial = serial;
                let down = ks == KeyState::Pressed;
                if down {
                    // Escape closes modal or More menu first.
                    if key == 1 {
                        if state.session.bar.confirm_force_off {
                            state.session.bar.confirm_force_off = false;
                            state.overlay_dirty = true;
                            return;
                        }
                        if state.session.bar.menu_open {
                            state.session.bar.menu_open = false;
                            state.overlay_dirty = true;
                            return;
                        }
                    }
                    if let Some(shortcut) = state.seat.kbd.match_shortcut(key) {
                        state.handle_shortcut(shortcut, qh);
                        return;
                    }
                }
                // Zero-coalescing immediate key forward to guest.
                state.session.send_key(key, down);
                state.seat.note_key(key, down);
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => state.seat.repeat.set_info(rate, delay),
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { serial, surface, surface_x, surface_y } => {
                state.seat.last_enter_serial = serial;
                state.seat.pointer_inside = true;
                state.seat.pointer_surface_id = Some(surface.id().protocol_id());
                state.seat.pointer_x = surface_x;
                state.seat.pointer_y = surface_y;
                state.on_pointer_motion(surface_x, surface_y, qh);
            }
            wl_pointer::Event::Leave { .. } => {
                state.seat.pointer_inside = false;
                state.seat.pointer_surface_id = None;
                state.bar_button_down = false;
                state.session.bar.hovered = None;
                state.session.bar.hovered_menu = None;
                state.session.bar.hovered_confirm = None;
                state.session.bar.bar.pointer_left(Instant::now());
                state.overlay_dirty = true;
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                state.seat.pointer_x = surface_x;
                state.seat.pointer_y = surface_y;
                state.on_pointer_motion(surface_x, surface_y, qh);
            }
            wl_pointer::Event::Button { serial, button, state: WEnum::Value(bs), .. } => {
                state.seat.last_input_serial = serial;
                let down = bs == ButtonState::Pressed;
                let (x, y) = (state.seat.pointer_x as f32, state.seat.pointer_y as f32);

                if !down && button == 0x110 && state.bar_button_down {
                    state.bar_button_down = false;
                    return;
                }

                // While captured, pointer_x/y are frozen at the pre-lock point: never hit-test UI.
                if !state.session.capture.held() && down && button == 0x110 {
                    // 1. Force Off modal intercept.
                    if state.session.bar.confirm_force_off {
                        state.bar_button_down = true;
                        if let Some(confirmed) =
                            state.session.bar.hit_confirm(x, y, state.width as f32, state.height as f32)
                        {
                            state.session.bar.confirm_force_off = false;
                            if confirmed {
                                state.session.launch_task("force-off");
                            }
                            state.overlay_dirty = true;
                        }
                        return;
                    }
                    // 2. Open More menu intercept.
                    if state.session.bar.menu_open {
                        if let Some(idx) = state.session.bar.hit_menu(x, y)
                            && let Some(action) =
                                state.session.bar.menu_items.get(idx).map(|i| i.action.clone())
                        {
                            state.bar_button_down = true;
                            state.session.bar.menu_open = false;
                            state.handle_menu_action(action, qh);
                            state.overlay_dirty = true;
                            return;
                        }
                        if !state.session.bar.layout.pill.contains(x, y) {
                            state.bar_button_down = true;
                            state.session.bar.menu_open = false;
                            state.overlay_dirty = true;
                            return;
                        }
                    }
                    // 3. Pill bar hit-testing (buttons & drag move).
                    if state.session.bar.bar_shown()
                        && let Some(hit) = state.session.bar.layout.hit(x, y)
                    {
                        match hit {
                            Hit::Drag => {
                                state.bar_button_down = true;
                                if !state.fullscreen
                                    && let (Some(tl), Some(seat)) = (&state.toplevel, &state.seat.seat)
                                {
                                    tl._move(seat, serial);
                                }
                                return;
                            }
                            Hit::Guest | Hit::Edge(_) => {}
                            other => {
                                state.bar_button_down = true;
                                state.handle_bar_hit(other, qh);
                                return;
                            }
                        }
                    }
                    // 4. CSD window edge resize when not fullscreen or captured.
                    if !state.fullscreen
                        && let Some(edge) = resize_edge_at(x, y, state.width as f32, state.height as f32)
                        && let (Some(tl), Some(seat)) = (&state.toplevel, &state.seat.seat)
                    {
                        state.bar_button_down = true;
                        tl.resize(seat, serial, edge);
                        return;
                    }
                }

                // Forward immediately to guest.
                if let Some(name) = evdev_button_name(button) {
                    state.session.send_button(name, down);
                }
            }
            wl_pointer::Event::Axis { axis: WEnum::Value(Axis::VerticalScroll), value, .. } => {
                if !state.saw_axis_v120 {
                    state.session.send_scroll(value, true);
                }
            }
            wl_pointer::Event::AxisValue120 { axis: WEnum::Value(Axis::VerticalScroll), value120 } => {
                state.saw_axis_v120 = true;
                state.session.send_scroll(f64::from(value120) / 120.0, false);
            }
            wl_pointer::Event::AxisSource { axis_source: WEnum::Value(AxisSource::Wheel) } => {}
            wl_pointer::Event::Frame => {
                state.saw_axis_v120 = false;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpRelativePointerV1, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if !state.session.capture.held() {
            return;
        }
        if let zwp_relative_pointer_v1::Event::RelativeMotion { dx_unaccel, dy_unaccel, .. } = event {
            state.rel_rem_x += dx_unaccel;
            state.rel_rem_y += dy_unaccel;
            let ix = state.rel_rem_x.trunc() as i64;
            let iy = state.rel_rem_y.trunc() as i64;
            state.rel_rem_x -= ix as f64;
            state.rel_rem_y -= iy as f64;
            state.session.send_rel_motion(ix, iy);
        }
    }
}

impl Dispatch<ZwpLockedPointerV1, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwp_locked_pointer_v1::Event::Locked => {
                let alive = state.session.guest_input.as_ref().is_some_and(|g| g.alive());
                let (next, step) = state.session.capture.followed(true, false, alive);
                state.session.capture = next;
                state.apply_capture(step, qh);
            }
            zwp_locked_pointer_v1::Event::Unlocked => {
                let alive = state.session.guest_input.as_ref().is_some_and(|g| g.alive());
                let (next, step) = state.session.capture.followed(false, true, alive);
                state.session.capture = next;
                state.apply_capture(step, qh);
            }
            _ => {}
        }
    }
}

impl Dispatch<WlBuffer, ShmBufferTag> for WaylandScreen {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        tag: &ShmBufferTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            tag.busy.store(false, Ordering::Release);
        }
    }
}

impl Dispatch<WlBuffer, PictureTag> for WaylandScreen {
    fn event(
        state: &mut Self,
        buf: &WlBuffer,
        event: wl_buffer::Event,
        _: &PictureTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some(own) = &mut state.own_surface
        {
            own.on_buffer_release(&buf.id());
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, BufferParamTag> for WaylandScreen {
    fn event(
        state: &mut Self,
        params: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        tag: &BufferParamTag,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some(own) = &mut state.own_surface
            && own.on_dmabuf_params_event(params, *tag, event)
            && own.commit_pending(state.presentation.as_ref(), &state.colour, state.active_output, qh)
        {
            if own.take_parent_commit()
                && let Some(surf) = &state.surface
            {
                surf.commit();
            }
            if !state.session.bar.has_picture {
                state.session.bar.has_picture = true;
                state.overlay_dirty = true;
            }
            state.session.frames_shown += 1;
        }
    }

    wayland_client::event_created_child!(WaylandScreen, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, PictureTag),
    ]);
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, u32> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(own) = &mut state.own_surface
            && let Some(line) = own.on_feedback_event(event)
        {
            state.session.log(&line);
            state.check_hybrid_offload();
        }
    }
}

impl Dispatch<WpPresentationFeedback, PresentTag> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        tag: &PresentTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Some(own) = &mut state.own_surface
            && let Some(line) = own.on_presentation_event(*tag, event, &mut state.session.bench)
        {
            state.session.log(&line);
        }
    }
}

impl Dispatch<WpColorManagerV1, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WpColorManagerV1,
        event: wp_color_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.colour.on_manager_event(event);
    }
}

impl Dispatch<WpColorManagementOutputV1, u32> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WpColorManagementOutputV1,
        event: wp_color_management_output_v1::Event,
        &id: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        handle_cm_output_event(&mut state.colour, id, event, qh);
    }
}

impl Dispatch<WpImageDescriptionV1, OutputDescTag> for WaylandScreen {
    fn event(
        state: &mut Self,
        desc: &WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        &tag: &OutputDescTag,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let Some((_, ready)) = handle_desc_event(desc, event, tag, qh)
            && let Some(own) = &mut state.own_surface
        {
            if let Some((peak, ref_white)) = own.hdr_key() {
                let status = if ready { "ready" } else { "failed" };
                state.session.log(&format!(
                    "frames: HDR PQ image description {status} (SDR white {ref_white}, peak {peak} cd/m²)"
                ));
            }
            own.on_hdr_desc_ready(ready);
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, u32> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        &id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.colour.on_info_event(id, event) {
            let ans = state.colour.hdr_answer();
            state.session.remember_screen_hdr(ans);
        }
    }
}

impl WaylandScreen {
    pub(super) fn handle_data_event(&mut self, ev: crate::wayland::clipboard::WaylandDataEvent) {
        use crate::wayland::clipboard::WaylandDataEvent;
        match ev {
            WaylandDataEvent::HostText(text) => {
                if let Some(cw) = self.session.clipboard.as_mut() {
                    cw.host_text(text);
                }
            }
            WaylandDataEvent::DndHover(paths) => {
                if let Some(f) = &self.session.files {
                    f.stage_drop(paths);
                }
            }
            WaylandDataEvent::DndDrop => {
                if let Some(f) = &self.session.files {
                    f.finish();
                }
            }
            WaylandDataEvent::DndLeave => {}
        }
    }
}

impl Dispatch<WlDataDevice, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        conn: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let want_clip = state.session.clipboard.is_some();
        if let Some(ev) = state.data.on_device_event(conn, event, want_clip) {
            state.handle_data_event(ev);
        }
    }

    wayland_client::event_created_child!(WaylandScreen, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.data.on_offer_event(offer.id().protocol_id(), event);
    }
}

impl Dispatch<WlDataSource, DataSourceKind> for WaylandScreen {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        &kind: &DataSourceKind,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.data.on_source_event(kind, event);
    }
}

impl Dispatch<XdgActivationTokenV1, ()> for WaylandScreen {
    fn event(
        state: &mut Self,
        token_obj: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            if let Some(req) = state.pending_app_request.take() {
                state.session.ask_app(&req, Some(&token));
            }
            token_obj.destroy();
        }
    }
}

pub fn edge_to_cursor(edge: xdg_toplevel::ResizeEdge) -> Shape {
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
