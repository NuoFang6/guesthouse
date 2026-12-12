//! Zero-coalescing Wayland keyboard/pointer input, `xkbcommon` host shortcut detection,
//! pointer lock (`zwp_pointer_constraints_v1`), relative motion (`zwp_relative_pointer_v1`),
//! keyboard shortcuts inhibit (`zwp_keyboard_shortcuts_inhibit_manager_v1`), and custom guest cursor.

use crate::frames::guest_cursor::CursorPicture;
use crate::wayland::key_repeat::{KeyRepeat, repeats_without_keymap};
use crate::wayland::shm_pool::{ShmBufferTag, ShmPool};
use std::os::fd::OwnedFd;
use std::time::Instant;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_keyboard::WlKeyboard, wl_pointer::WlPointer,
    wl_seat::WlSeat, wl_shm::WlShm, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
    zwp_relative_pointer_v1::ZwpRelativePointerV1,
};
use xkbcommon::xkb;

/// Host shortcuts intercepted locally before forwarding to the guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostShortcut {
    ReleaseAndUnfullscreen,
    ToggleFullscreen,
    ToggleCapture,
    ToggleOverlay,
}

/// Pure `xkbcommon` keymap & modifier state for host shortcut matching.
pub struct KeyboardState {
    ctx: xkb::Context,
    keymap: Option<xkb::Keymap>,
    state: Option<xkb::State>,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

impl KeyboardState {
    pub fn new() -> Self {
        Self {
            ctx: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            keymap: None,
            state: None,
            ctrl: false,
            alt: false,
            shift: false,
            logo: false,
        }
    }

    pub fn load_keymap_fd(&mut self, fd: OwnedFd, size: u32) {
        // SAFETY: Wayland keymap fd is a valid read-only shm fd of `size` bytes.
        let keymap = unsafe {
            xkb::Keymap::new_from_fd(
                &self.ctx,
                fd,
                size as usize,
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
        };
        if let Ok(Some(km)) = keymap {
            let st = xkb::State::new(&km);
            self.keymap = Some(km);
            self.state = Some(st);
        }
    }

    pub fn update_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        if let Some(st) = &mut self.state {
            st.update_mask(depressed, latched, locked, 0, 0, group);
            self.ctrl = st.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE);
            self.alt = st.mod_name_is_active(xkb::MOD_NAME_ALT, xkb::STATE_MODS_EFFECTIVE);
            self.shift = st.mod_name_is_active(xkb::MOD_NAME_SHIFT, xkb::STATE_MODS_EFFECTIVE);
            self.logo = st.mod_name_is_active(xkb::MOD_NAME_LOGO, xkb::STATE_MODS_EFFECTIVE);
        }
    }

    /// Checks whether pressing `evdev_code` (Wayland keycode = evdev) triggers a host shortcut.
    pub fn match_shortcut(&self, evdev_code: u32) -> Option<HostShortcut> {
        if !(self.ctrl && self.alt && !self.shift && !self.logo) {
            return None;
        }
        let xkb_code = xkb::Keycode::new(evdev_code + 8);
        if let Some(st) = &self.state {
            let sym = st.key_get_one_sym(xkb_code).raw();
            return match_keysym(sym);
        }
        match_evdev_fallback(evdev_code)
    }

    /// Whether the keymap has this key repeat while held. Modifiers and locks don't.
    pub fn key_repeats(&self, evdev_code: u32) -> bool {
        match &self.keymap {
            Some(keymap) => keymap.key_repeats(xkb::Keycode::new(evdev_code + 8)),
            None => repeats_without_keymap(evdev_code),
        }
    }
}

impl Default for KeyboardState {
    fn default() -> Self {
        Self::new()
    }
}

pub fn match_keysym(sym: u32) -> Option<HostShortcut> {
    match sym {
        0x0067 | 0x0047 => Some(HostShortcut::ReleaseAndUnfullscreen), // g / G
        0xff0d | 0xff8d => Some(HostShortcut::ToggleFullscreen),       // Return / KP_Enter
        0x006d | 0x004d => Some(HostShortcut::ToggleCapture),          // m / M
        0x0070 | 0x0050 => Some(HostShortcut::ToggleOverlay),          // p / P
        _ => None,
    }
}

fn match_evdev_fallback(evdev: u32) -> Option<HostShortcut> {
    match evdev {
        34 => Some(HostShortcut::ReleaseAndUnfullscreen), // KEY_G
        28 | 96 => Some(HostShortcut::ToggleFullscreen),  // KEY_ENTER / KEY_KPENTER
        50 => Some(HostShortcut::ToggleCapture),          // KEY_M
        25 => Some(HostShortcut::ToggleOverlay),          // KEY_P
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppliedCursor {
    None,
    Hidden,
    Shape(Shape),
    Guest(u64),
}

/// Manages Wayland seat devices, pointer lock, relative pointer, shortcut inhibition, and cursor.
pub struct SeatInput {
    pub seat: Option<WlSeat>,
    pub pointer: Option<WlPointer>,
    pub keyboard: Option<WlKeyboard>,
    pub cursor_shape: Option<WpCursorShapeDeviceV1>,
    pub relative_pointer: Option<ZwpRelativePointerV1>,
    pub locked_pointer: Option<ZwpLockedPointerV1>,
    pub shortcuts_inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    pub kbd: KeyboardState,
    pub repeat: KeyRepeat,
    pub last_enter_serial: u32,
    pub last_input_serial: u32,
    pub pointer_x: f64,
    pub pointer_y: f64,
    pub pointer_inside: bool,
    pub pointer_surface_id: Option<u32>,
    cursor_surface: Option<WlSurface>,
    cursor_shm: ShmPool,
    pub custom_cursor: Option<CursorPicture>,
    pub cursor_hidden_by_guest: bool,
    cursor_gen: u64,
    applied_cursor: AppliedCursor,
    applied_enter_serial: u32,
}

impl SeatInput {
    pub fn new() -> Self {
        Self {
            seat: None,
            pointer: None,
            keyboard: None,
            cursor_shape: None,
            relative_pointer: None,
            locked_pointer: None,
            shortcuts_inhibitor: None,
            kbd: KeyboardState::new(),
            repeat: KeyRepeat::new(),
            last_enter_serial: 0,
            last_input_serial: 0,
            pointer_x: 0.0,
            pointer_y: 0.0,
            pointer_inside: false,
            pointer_surface_id: None,
            cursor_surface: None,
            cursor_shm: ShmPool::new(),
            custom_cursor: None,
            cursor_hidden_by_guest: false,
            cursor_gen: 0,
            applied_cursor: AppliedCursor::None,
            applied_enter_serial: 0,
        }
    }

    /// A key that goes to the guest went down or up, for the repeat to follow.
    pub fn note_key(&mut self, evdev_code: u32, down: bool) {
        if down {
            self.repeat.pressed(evdev_code, self.kbd.key_repeats(evdev_code), Instant::now());
        } else {
            self.repeat.released(evdev_code);
        }
    }

    pub fn set_guest_cursor(&mut self, cursor: Option<CursorPicture>, hidden: bool) {
        self.cursor_hidden_by_guest = hidden;
        self.custom_cursor = cursor;
        self.cursor_gen = self.cursor_gen.wrapping_add(1);
    }

    pub fn guest_cursor_gen(&self) -> u64 {
        self.cursor_gen
    }

    pub fn invalidate_cursor(&mut self) {
        self.applied_cursor = AppliedCursor::None;
    }

    pub fn bind_pointer<D>(
        &mut self,
        seat: &WlSeat,
        cursor_mgr: Option<&WpCursorShapeManagerV1>,
        qh: &QueueHandle<D>,
    ) where
        D: Dispatch<WlPointer, ()> + Dispatch<WpCursorShapeDeviceV1, ()> + 'static,
    {
        if self.pointer.is_some() {
            return;
        }
        let ptr = seat.get_pointer(qh, ());
        self.cursor_shape = cursor_mgr.map(|m| m.get_pointer(&ptr, qh, ()));
        self.pointer = Some(ptr);
    }

    pub fn bind_keyboard<D>(&mut self, seat: &WlSeat, qh: &QueueHandle<D>)
    where
        D: Dispatch<WlKeyboard, ()> + 'static,
    {
        if self.keyboard.is_some() {
            return;
        }
        self.keyboard = Some(seat.get_keyboard(qh, ()));
    }

    /// The seat lost its keyboard. The compositor sends nothing more to the old object, so it
    /// goes, and the keyboard that comes next is bound anew.
    pub fn drop_keyboard(&mut self) {
        self.repeat.clear();
        if let Some(keyboard) = self.keyboard.take()
            && keyboard.version() >= 3
        {
            keyboard.release();
        }
    }

    pub fn lock_pointer<D>(
        &mut self,
        constraints: Option<&ZwpPointerConstraintsV1>,
        rel_mgr: Option<&ZwpRelativePointerManagerV1>,
        surface: &WlSurface,
        qh: &QueueHandle<D>,
    ) -> bool
    where
        D: Dispatch<ZwpLockedPointerV1, ()> + Dispatch<ZwpRelativePointerV1, ()> + 'static,
    {
        if self.locked_pointer.is_some() {
            return true;
        }
        let (Some(mgr), Some(ptr)) = (constraints, &self.pointer) else {
            return false;
        };
        if let Some(old_rel) = self.relative_pointer.take() {
            old_rel.destroy();
        }
        self.relative_pointer = rel_mgr.map(|m| m.get_relative_pointer(ptr, qh, ()));
        // Use Lifetime::Oneshot so the compositor never silently re-locks after focus returns.
        let locked = mgr.lock_pointer(surface, ptr, None, Lifetime::Oneshot, qh, ());
        self.locked_pointer = Some(locked);
        self.hide_pointer_cursor();
        true
    }

    pub fn unlock_pointer(&mut self) {
        if let Some(rel) = self.relative_pointer.take() {
            rel.destroy();
        }
        if let Some(locked) = self.locked_pointer.take() {
            locked.destroy();
        }
        self.applied_cursor = AppliedCursor::None;
    }

    pub fn set_shortcuts_inhibited<D>(
        &mut self,
        inhibit: bool,
        mgr: Option<&ZwpKeyboardShortcutsInhibitManagerV1>,
        surface: &WlSurface,
        qh: &QueueHandle<D>,
    ) where
        D: Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> + 'static,
    {
        if inhibit {
            if self.shortcuts_inhibitor.is_none()
                && let (Some(mgr), Some(seat)) = (mgr, &self.seat)
            {
                self.shortcuts_inhibitor = Some(mgr.inhibit_shortcuts(surface, seat, qh, ()));
            }
        } else if let Some(inh) = self.shortcuts_inhibitor.take() {
            inh.destroy();
        }
    }

    pub fn hide_pointer_cursor(&mut self) {
        if self.applied_cursor == AppliedCursor::Hidden && self.applied_enter_serial == self.last_enter_serial
        {
            return;
        }
        if let Some(ptr) = &self.pointer {
            ptr.set_cursor(self.last_enter_serial, None, 0, 0);
            self.applied_cursor = AppliedCursor::Hidden;
            self.applied_enter_serial = self.last_enter_serial;
        }
    }

    pub fn set_cursor_shape(&mut self, shape: Shape) {
        if !self.pointer_inside {
            return;
        }
        if self.applied_cursor == AppliedCursor::Shape(shape)
            && self.applied_enter_serial == self.last_enter_serial
        {
            return;
        }
        if let Some(dev) = &self.cursor_shape {
            dev.set_shape(self.last_enter_serial, shape);
            self.applied_cursor = AppliedCursor::Shape(shape);
            self.applied_enter_serial = self.last_enter_serial;
        }
    }

    pub fn apply_guest_cursor<D>(
        &mut self,
        compositor: &WlCompositor,
        shm: &WlShm,
        captured: bool,
        over_ui: bool,
        qh: &QueueHandle<D>,
    ) where
        D: Dispatch<WlSurface, ()> + Dispatch<WlShmPool, ()> + Dispatch<WlBuffer, ShmBufferTag> + 'static,
    {
        if !self.pointer_inside {
            return;
        }
        if captured {
            self.hide_pointer_cursor();
            return;
        }
        if over_ui {
            self.set_cursor_shape(Shape::Default);
            return;
        }
        if self.cursor_hidden_by_guest {
            self.hide_pointer_cursor();
            return;
        }
        let Some(pic) = self.custom_cursor.clone() else {
            self.set_cursor_shape(Shape::Default);
            return;
        };
        // Fast path: do not re-upload wl_shm or call set_cursor on every pointer motion event.
        if self.applied_cursor == AppliedCursor::Guest(self.cursor_gen)
            && self.applied_enter_serial == self.last_enter_serial
        {
            return;
        }
        let Some(ptr) = &self.pointer else { return };
        let surf = self.cursor_surface.get_or_insert_with(|| compositor.create_surface(qh, ())).clone();
        if let Some(buf) = self.cursor_shm.upload_cursor(shm, qh, &pic) {
            // Assign the cursor role before committing the surface so Mutter applies the buffer
            // immediately on the very first commit (required when cursor updates are cached).
            ptr.set_cursor(self.last_enter_serial, Some(&surf), pic.hot_x, pic.hot_y);
            surf.attach(Some(&buf), 0, 0);
            surf.damage_buffer(0, 0, pic.width as i32, pic.height as i32);
            surf.commit();
            self.applied_cursor = AppliedCursor::Guest(self.cursor_gen);
            self.applied_enter_serial = self.last_enter_serial;
        }
    }
}

impl Default for SeatInput {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_match_expected_keysyms() {
        assert_eq!(match_keysym(0x006d), Some(HostShortcut::ToggleCapture));
        assert_eq!(match_keysym(0x004d), Some(HostShortcut::ToggleCapture));
        assert_eq!(match_keysym(0xff0d), Some(HostShortcut::ToggleFullscreen));
        assert_eq!(match_keysym(0x0070), Some(HostShortcut::ToggleOverlay));
        assert_eq!(match_keysym(0x0067), Some(HostShortcut::ReleaseAndUnfullscreen));
        assert_eq!(match_keysym(0x0061), None);
    }
}
