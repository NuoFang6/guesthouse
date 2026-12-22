//! Software UI painter using `tiny-skia` and `fontdue` with the shared `ThemePalette` and `screen_bar`.
//!
//! Renders crisp anti-aliased RGBA surfaces for the floating pill bar, More menu, Force Off dialog,
//! performance overlay HUD, toast pill, booting spinner, and app-windows opening dialog.
//! Zero GTK, Cairo, or Pango dependency.

use crate::bar_state::{BarState, confirm_box, confirm_buttons};
use fontdue::{Font, FontSettings};
use guesthouse_basics::screen_bar::{Hit, Layout, Rect};
use guesthouse_basics::theme::{Color, ThemePalette};
use std::collections::HashMap;
use std::fs;
use std::process::Command;
use tiny_skia::{FillRule, LineCap, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

const FONT_SIZE_NAME: f32 = 13.5;
const FONT_SIZE_HINT: f32 = 12.0;
const FONT_SIZE_MENU: f32 = 13.0;
const FONT_SIZE_HUD: f32 = 12.0;
const FONT_SIZE_TITLE: f32 = 15.0;

struct GlyphKey {
    ch: char,
    px_tenths: u16,
    mono: bool,
}

impl PartialEq for GlyphKey {
    fn eq(&self, other: &Self) -> bool {
        self.ch == other.ch && self.px_tenths == other.px_tenths && self.mono == other.mono
    }
}
impl Eq for GlyphKey {}
impl std::hash::Hash for GlyphKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.ch.hash(state);
        self.px_tenths.hash(state);
        self.mono.hash(state);
    }
}

pub struct Painter {
    sans: Option<Font>,
    mono: Option<Font>,
    glyphs: HashMap<GlyphKey, (fontdue::Metrics, Vec<u8>)>,
}

impl Painter {
    pub fn new() -> Self {
        let sans = load_font(false);
        let mono = load_font(true).or_else(|| load_font(false));
        Self { sans, mono, glyphs: HashMap::new() }
    }

    pub fn measure_text(&self, text: &str, size_px: f32, mono: bool) -> f32 {
        let font = if mono { self.mono.as_ref() } else { self.sans.as_ref() };
        let Some(font) = font else {
            return text.chars().count() as f32 * size_px * 0.56;
        };
        text.chars().map(|ch| font.metrics(ch, size_px).advance_width).sum()
    }

    /// Recomputes the pill bar and More menu layout in logical pixels.
    pub fn layout_bar(&self, state: &mut BarState, win_w: f32) {
        let name_w = self.measure_text(&state.machine_name, FONT_SIZE_NAME, false).clamp(48.0, 220.0) + 12.0;
        let hint_w = if state.hint.is_empty() {
            0.0
        } else {
            // Keep hint width stable across capture/uncapture so buttons do not jump under the pointer.
            let min_hint = self.measure_text(
                &format!(
                    "{} captures mouse · {} fullscreen",
                    guesthouse_app_core::screen::keys::CAPTURE_KEYS,
                    guesthouse_app_core::screen::keys::FULLSCREEN_KEYS
                ),
                FONT_SIZE_HINT,
                false,
            );
            self.measure_text(&state.hint, FONT_SIZE_HINT, false).max(min_hint).min(420.0) + 12.0
        };
        state.layout = Layout::with_buttons(win_w, 1.0, name_w, hint_w, &state.buttons);
        let more_rect = state
            .layout
            .buttons
            .iter()
            .find(|(h, _)| *h == Hit::More)
            .map(|(_, r)| *r)
            .unwrap_or(state.layout.pill);
        let menu_w = 244.0_f32.min(win_w - 20.0).max(160.0);
        let mut menu_h = 12.0;
        for item in &state.menu_items {
            if item.separator_before {
                menu_h += 9.0;
            }
            menu_h += 30.0;
        }
        let left = (more_rect.right - menu_w).clamp(10.0, (win_w - menu_w - 10.0).max(10.0));
        let top = state.layout.bottom() + 6.0;
        state.menu_rect = Rect { left, top, right: left + menu_w, bottom: top + menu_h };
    }

    /// Paints the pill bar (and open More menu) into a tight pixmap sized for the bar overlay.
    /// Returns `(pixmap, x_logical, y_logical)` in premultiplied RGBA8888.
    pub fn paint_bar_overlay(
        &mut self,
        state: &BarState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
        scale: f32,
    ) -> Option<(Pixmap, i32, i32)> {
        if !state.bar_shown() && !state.menu_open {
            return None;
        }
        let mut bounds = state.layout.pill;
        if state.menu_open {
            bounds.left = bounds.left.min(state.menu_rect.left);
            bounds.top = bounds.top.min(state.menu_rect.top);
            bounds.right = bounds.right.max(state.menu_rect.right);
            bounds.bottom = bounds.bottom.max(state.menu_rect.bottom);
        }
        let pad = 4.0;
        let ox = (bounds.left - pad).max(0.0).floor();
        let oy = (bounds.top - pad).max(0.0).floor();
        let w_log = (bounds.right + pad - ox).min(win_w - ox).ceil().max(1.0);
        let h_log = (bounds.bottom + pad - oy).min(win_h - oy).ceil().max(1.0);
        let pw = (w_log * scale).round().max(1.0) as u32;
        let ph = (h_log * scale).round().max(1.0) as u32;
        let mut pm = Pixmap::new(pw, ph)?;
        self.draw_pill(&mut pm, state, palette, ox, oy, scale);
        if state.menu_open {
            self.draw_menu(&mut pm, state, palette, ox, oy, scale);
        }
        Some((pm, ox as i32, oy as i32))
    }

    /// Paints the full window overlay layer (bar, menu, HUD, toast, spinner, confirm modal, remote
    /// notice) into a single `win_w x win_h` pixmap for Vulkan single-pass compositing on X11/fallback.
    pub fn paint_full_overlay(
        &mut self,
        state: &BarState,
        palette: &ThemePalette,
        win_w: u32,
        win_h: u32,
        scale: f32,
        spinner_phase: f32,
    ) -> Option<Pixmap> {
        let mut pm = Pixmap::new(win_w.max(1), win_h.max(1))?;
        let wf = win_w as f32 / scale;
        let hf = win_h as f32 / scale;
        if !state.has_picture && state.remote_notice.is_none() {
            self.draw_spinner(&mut pm, (wf * 0.5, hf * 0.5), 18.0, 3.0, scale, palette.accent, spinner_phase);
        }
        if let Some(notice) = &state.remote_notice {
            self.draw_toast_pill(&mut pm, notice, wf * 0.5, hf * 0.5, scale, palette);
        }
        if state.overlay_on && !state.overlay_text.is_empty() {
            self.draw_hud(&mut pm, &state.overlay_text, 12.0, 12.0, scale, palette);
        }
        if state.bar_shown() {
            self.draw_pill(&mut pm, state, palette, 0.0, 0.0, scale);
        }
        if state.menu_open {
            self.draw_menu(&mut pm, state, palette, 0.0, 0.0, scale);
        }
        if let Some(toast) = &state.toast {
            self.draw_toast_pill(&mut pm, &toast.text, wf * 0.5, hf - 42.0, scale, palette);
        }
        if state.confirm_force_off {
            self.draw_confirm(&mut pm, state, palette, wf, hf, scale);
        }
        Some(pm)
    }

    /// Paints the performance overlay HUD into its own tight subsurface pixmap.
    pub fn paint_hud_overlay(
        &mut self,
        text: &str,
        palette: &ThemePalette,
        scale: f32,
    ) -> Option<(Pixmap, i32, i32)> {
        if text.is_empty() {
            return None;
        }
        let lines: Vec<&str> = text.lines().collect();
        let max_w = lines.iter().map(|l| self.measure_text(l, FONT_SIZE_HUD, true)).fold(0.0_f32, f32::max);
        let w_log = (max_w + 22.0).ceil().max(40.0);
        let h_log = (lines.len() as f32 * 16.0 + 14.0).ceil().max(24.0);
        let mut pm = Pixmap::new((w_log * scale).round() as u32, (h_log * scale).round() as u32)?;
        self.draw_hud(&mut pm, text, 0.0, 0.0, scale, palette);
        Some((pm, 12, 12))
    }

    /// Paints a toast notification or remote-view notice into a tight subsurface pixmap.
    pub fn paint_toast_overlay(
        &mut self,
        text: &str,
        palette: &ThemePalette,
        scale: f32,
    ) -> Option<(Pixmap, u32, u32)> {
        let tw = self.measure_text(text, FONT_SIZE_MENU, false);
        let w_log = (tw + 32.0).ceil().clamp(80.0, 620.0);
        let h_log = 36.0;
        let pw = (w_log * scale).round() as u32;
        let ph = (h_log * scale).round() as u32;
        let mut pm = Pixmap::new(pw, ph)?;
        self.draw_toast_pill(&mut pm, text, w_log * 0.5, h_log * 0.5, scale, palette);
        Some((pm, w_log as u32, h_log as u32))
    }

    /// Paints the Force Off confirmation modal into a window-sized subsurface pixmap.
    pub fn paint_confirm_overlay(
        &mut self,
        state: &BarState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
        scale: f32,
    ) -> Option<Pixmap> {
        if !state.confirm_force_off {
            return None;
        }
        let mut pm =
            Pixmap::new((win_w * scale).round().max(1.0) as u32, (win_h * scale).round().max(1.0) as u32)?;
        self.draw_confirm(&mut pm, state, palette, win_w, win_h, scale);
        Some(pm)
    }

    /// Paints the booting spinner into a small centered subsurface pixmap.
    pub fn paint_spinner_overlay(
        &mut self,
        palette: &ThemePalette,
        scale: f32,
        phase: f32,
    ) -> Option<Pixmap> {
        let side = (64.0 * scale).round().max(16.0) as u32;
        let mut pm = Pixmap::new(side, side)?;
        self.draw_spinner(&mut pm, (32.0, 32.0), 18.0, 3.0, scale, palette.accent, phase);
        Some(pm)
    }

    fn draw_pill(
        &mut self,
        pm: &mut Pixmap,
        state: &BarState,
        palette: &ThemePalette,
        ox: f32,
        oy: f32,
        scale: f32,
    ) {
        let p = state.layout.pill;
        if p.width() <= 0.0 || p.height() <= 0.0 {
            return;
        }
        let bg = palette.card_bg.with_alpha_u8(236);
        let radius = p.height() * 0.5 * scale;
        fill_rounded_rect(
            pm,
            (p.left - ox) * scale,
            (p.top - oy) * scale,
            p.width() * scale,
            p.height() * scale,
            radius,
            bg,
        );
        stroke_rounded_rect(
            pm,
            (p.left - ox + 0.5) * scale,
            (p.top - oy + 0.5) * scale,
            (p.width() - 1.0) * scale,
            (p.height() - 1.0) * scale,
            radius,
            1.0 * scale,
            palette.border_strong,
        );
        let n = state.layout.name;
        self.draw_text(
            pm,
            &state.machine_name,
            (n.left - ox + 8.0) * scale,
            (n.top - oy + 23.0) * scale,
            FONT_SIZE_NAME * scale,
            palette.text,
            false,
        );
        if !state.hint.is_empty() {
            let h = state.layout.hint;
            self.draw_text(
                pm,
                &state.hint,
                (h.left - ox + 2.0) * scale,
                (h.top - oy + 22.0) * scale,
                FONT_SIZE_HINT * scale,
                palette.muted,
                false,
            );
        }
        let s = state.layout.separator;
        let sx = ((s.left + s.right) * 0.5 - ox) * scale;
        fill_rect(
            pm,
            sx,
            (s.top - oy + 8.0) * scale,
            1.0 * scale,
            (s.height() - 16.0) * scale,
            palette.border_strong,
        );

        for &(hit, rect) in &state.layout.buttons {
            let hovered = state.hovered == Some(hit);
            let active = (hit == Hit::Capture && state.captured) || (hit == Hit::More && state.menu_open);
            if active || hovered {
                let fill = if hit == Hit::Close && hovered {
                    palette.red
                } else if active {
                    palette.accent_bg
                } else {
                    palette.hover_bg
                };
                fill_rounded_rect(
                    pm,
                    (rect.left - ox + 2.0) * scale,
                    (rect.top - oy + 2.0) * scale,
                    (rect.width() - 4.0) * scale,
                    (rect.height() - 4.0) * scale,
                    (rect.height() * 0.5 - 2.0) * scale,
                    fill,
                );
            }
            let fg = if hit == Hit::Close && hovered {
                palette.on_accent
            } else if active {
                palette.accent
            } else {
                palette.text
            };
            let cx = ((rect.left + rect.right) * 0.5 - ox) * scale;
            let cy = ((rect.top + rect.bottom) * 0.5 - oy) * scale;
            draw_button_icon(pm, hit, cx, cy, scale, fg, state.fullscreen);
        }
    }

    fn draw_menu(
        &mut self,
        pm: &mut Pixmap,
        state: &BarState,
        palette: &ThemePalette,
        ox: f32,
        oy: f32,
        scale: f32,
    ) {
        let r = state.menu_rect;
        fill_rounded_rect(
            pm,
            (r.left - ox) * scale,
            (r.top - oy) * scale,
            r.width() * scale,
            r.height() * scale,
            10.0 * scale,
            palette.modal_bg,
        );
        stroke_rounded_rect(
            pm,
            (r.left - ox + 0.5) * scale,
            (r.top - oy + 0.5) * scale,
            (r.width() - 1.0) * scale,
            (r.height() - 1.0) * scale,
            10.0 * scale,
            1.0 * scale,
            palette.border_strong,
        );
        let mut cur_y = r.top + 6.0;
        for (i, item) in state.menu_items.iter().enumerate() {
            if item.separator_before {
                fill_rect(
                    pm,
                    (r.left - ox + 10.0) * scale,
                    (cur_y - oy + 4.0) * scale,
                    (r.width() - 20.0) * scale,
                    1.0 * scale,
                    palette.border,
                );
                cur_y += 9.0;
            }
            if state.hovered_menu == Some(i) && item.enabled {
                fill_rounded_rect(
                    pm,
                    (r.left - ox + 5.0) * scale,
                    (cur_y - oy + 1.0) * scale,
                    (r.width() - 10.0) * scale,
                    28.0 * scale,
                    6.0 * scale,
                    palette.hover_bg,
                );
            }
            let fg = if !item.enabled { palette.muted } else { palette.text };
            if item.checked == Some(true) {
                let cx = (r.left - ox + 16.0) * scale;
                let cy = (cur_y - oy + 15.0) * scale;
                draw_checkmark(pm, cx, cy, scale, palette.accent);
            }
            self.draw_text(
                pm,
                &item.label,
                (r.left - ox + 28.0) * scale,
                (cur_y - oy + 19.5) * scale,
                FONT_SIZE_MENU * scale,
                fg,
                false,
            );
            cur_y += 30.0;
        }
    }

    fn draw_hud(&mut self, pm: &mut Pixmap, text: &str, x: f32, y: f32, scale: f32, palette: &ThemePalette) {
        let lines: Vec<&str> = text.lines().collect();
        let max_w = lines.iter().map(|l| self.measure_text(l, FONT_SIZE_HUD, true)).fold(0.0_f32, f32::max);
        let w = max_w + 20.0;
        let h = lines.len() as f32 * 16.0 + 12.0;
        let bg = Color { r: 8, g: 8, b: 12, a: 185 };
        fill_rounded_rect(pm, x * scale, y * scale, w * scale, h * scale, 6.0 * scale, bg);
        stroke_rounded_rect(
            pm,
            (x + 0.5) * scale,
            (y + 0.5) * scale,
            (w - 1.0) * scale,
            (h - 1.0) * scale,
            6.0 * scale,
            1.0 * scale,
            palette.border,
        );
        let fg = Color { r: 245, g: 247, b: 252, a: 255 };
        for (i, line) in lines.iter().enumerate() {
            self.draw_text(
                pm,
                line,
                (x + 10.0) * scale,
                (y + 18.0 + i as f32 * 16.0) * scale,
                FONT_SIZE_HUD * scale,
                fg,
                true,
            );
        }
    }

    fn draw_toast_pill(
        &mut self,
        pm: &mut Pixmap,
        text: &str,
        cx: f32,
        cy: f32,
        scale: f32,
        palette: &ThemePalette,
    ) {
        let tw = self.measure_text(text, FONT_SIZE_MENU, false);
        let w = (tw + 28.0).clamp(72.0, 600.0);
        let h = 34.0;
        let x = cx - w * 0.5;
        let y = cy - h * 0.5;
        let bg = palette.modal_bg.with_alpha_u8(240);
        fill_rounded_rect(pm, x * scale, y * scale, w * scale, h * scale, 17.0 * scale, bg);
        stroke_rounded_rect(
            pm,
            (x + 0.5) * scale,
            (y + 0.5) * scale,
            (w - 1.0) * scale,
            (h - 1.0) * scale,
            17.0 * scale,
            1.0 * scale,
            palette.border_strong,
        );
        self.draw_text(
            pm,
            text,
            (x + (w - tw) * 0.5) * scale,
            (y + 21.5) * scale,
            FONT_SIZE_MENU * scale,
            palette.text,
            false,
        );
    }

    fn draw_confirm(
        &mut self,
        pm: &mut Pixmap,
        state: &BarState,
        palette: &ThemePalette,
        win_w: f32,
        win_h: f32,
        scale: f32,
    ) {
        fill_rect(pm, 0.0, 0.0, win_w * scale, win_h * scale, palette.modal_scrim);
        let b = confirm_box(win_w, win_h);
        fill_rounded_rect(
            pm,
            b.left * scale,
            b.top * scale,
            b.width() * scale,
            b.height() * scale,
            12.0 * scale,
            palette.modal_bg,
        );
        stroke_rounded_rect(
            pm,
            (b.left + 0.5) * scale,
            (b.top + 0.5) * scale,
            (b.width() - 1.0) * scale,
            (b.height() - 1.0) * scale,
            12.0 * scale,
            1.0 * scale,
            palette.border_strong,
        );
        self.draw_text(
            pm,
            "Force Off?",
            (b.left + 20.0) * scale,
            (b.top + 34.0) * scale,
            FONT_SIZE_TITLE * scale,
            palette.text,
            false,
        );
        self.draw_text(
            pm,
            "This cuts the power. The guest gets no",
            (b.left + 20.0) * scale,
            (b.top + 60.0) * scale,
            FONT_SIZE_MENU * scale,
            palette.subtext,
            false,
        );
        self.draw_text(
            pm,
            "chance to save anything.",
            (b.left + 20.0) * scale,
            (b.top + 78.0) * scale,
            FONT_SIZE_MENU * scale,
            palette.subtext,
            false,
        );
        let (cancel, confirm) = confirm_buttons(win_w, win_h);
        let cancel_bg =
            if state.hovered_confirm == Some(false) { palette.surface1 } else { palette.surface0 };
        fill_rounded_rect(
            pm,
            cancel.left * scale,
            cancel.top * scale,
            cancel.width() * scale,
            cancel.height() * scale,
            8.0 * scale,
            cancel_bg,
        );
        let cw = self.measure_text("Cancel", FONT_SIZE_MENU, false);
        self.draw_text(
            pm,
            "Cancel",
            (cancel.left + (cancel.width() - cw) * 0.5) * scale,
            (cancel.top + 22.0) * scale,
            FONT_SIZE_MENU * scale,
            palette.text,
            false,
        );
        let confirm_bg = if state.hovered_confirm == Some(true) { palette.red } else { palette.red_bg };
        let confirm_fg = if state.hovered_confirm == Some(true) { palette.on_accent } else { palette.red };
        fill_rounded_rect(
            pm,
            confirm.left * scale,
            confirm.top * scale,
            confirm.width() * scale,
            confirm.height() * scale,
            8.0 * scale,
            confirm_bg,
        );
        let fw = self.measure_text("Force Off", FONT_SIZE_MENU, false);
        self.draw_text(
            pm,
            "Force Off",
            (confirm.left + (confirm.width() - fw) * 0.5) * scale,
            (confirm.top + 22.0) * scale,
            FONT_SIZE_MENU * scale,
            confirm_fg,
            false,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_spinner(
        &self,
        pm: &mut Pixmap,
        (cx, cy): (f32, f32),
        radius: f32,
        width: f32,
        scale: f32,
        color: Color,
        phase: f32,
    ) {
        let r = radius * scale;
        let mut pb = PathBuilder::new();
        let steps = 20;
        let start = phase;
        let sweep = std::f32::consts::TAU * 0.7;
        for i in 0..=steps {
            let a = start + sweep * (i as f32 / steps as f32);
            let x = cx * scale + r * a.cos();
            let y = cy * scale + r * a.sin();
            if i == 0 {
                pb.move_to(x, y);
            } else {
                pb.line_to(x, y);
            }
        }
        if let Some(path) = pb.finish() {
            stroke_path(pm, &path, width * scale, color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_text(
        &mut self,
        pm: &mut Pixmap,
        text: &str,
        x: f32,
        baseline_y: f32,
        size_px: f32,
        color: Color,
        mono: bool,
    ) {
        let has_font = if mono { self.mono.is_some() } else { self.sans.is_some() };
        if !has_font {
            return;
        }
        let px_tenths = (size_px * 10.0).round().clamp(10.0, 2000.0) as u16;
        let mut cursor_x = x;
        let w = pm.width() as i32;
        let h = pm.height() as i32;
        let data = pm.data_mut();
        for ch in text.chars() {
            let key = GlyphKey { ch, px_tenths, mono };
            if !self.glyphs.contains_key(&key) {
                let font = if mono { self.mono.as_ref() } else { self.sans.as_ref() };
                if let Some(font) = font {
                    let (metrics, bitmap) = font.rasterize(ch, size_px);
                    self.glyphs.insert(GlyphKey { ch, px_tenths, mono }, (metrics, bitmap));
                }
            }
            let Some((metrics, bitmap)) = self.glyphs.get(&key) else { continue };
            let gx0 = cursor_x.round() as i32 + metrics.xmin;
            let gy0 = baseline_y.round() as i32 - metrics.height as i32 - metrics.ymin;
            for row in 0..metrics.height {
                let py = gy0 + row as i32;
                if py < 0 || py >= h {
                    continue;
                }
                for col in 0..metrics.width {
                    let px = gx0 + col as i32;
                    if px < 0 || px >= w {
                        continue;
                    }
                    let cov = bitmap[row * metrics.width + col];
                    if cov == 0 {
                        continue;
                    }
                    let a = ((u32::from(cov) * u32::from(color.a) + 127) / 255) as u8;
                    blend_premul_rgba(data, (py * w + px) as usize * 4, color.r, color.g, color.b, a);
                }
            }
            cursor_x += metrics.advance_width;
        }
    }
}

impl Default for Painter {
    fn default() -> Self {
        Self::new()
    }
}

/// Converts a `tiny_skia::Pixmap` (premultiplied RGBA8888) into premultiplied BGRA8888 (`wl_shm` ARGB8888).
pub fn rgba_to_wl_argb8888(rgba: &[u8], out: &mut [u8]) {
    for (src, dst) in rgba.as_chunks::<4>().0.iter().zip(out.as_chunks_mut::<4>().0.iter_mut()) {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = src[3];
    }
}

fn blend_premul_rgba(buf: &mut [u8], idx: usize, r: u8, g: u8, b: u8, a: u8) {
    let sa = u32::from(a);
    let inv = 255 - sa;
    let sr = (u32::from(r) * sa + 127) / 255;
    let sg = (u32::from(g) * sa + 127) / 255;
    let sb = (u32::from(b) * sa + 127) / 255;
    buf[idx] = (sr + (u32::from(buf[idx]) * inv + 127) / 255).min(255) as u8;
    buf[idx + 1] = (sg + (u32::from(buf[idx + 1]) * inv + 127) / 255).min(255) as u8;
    buf[idx + 2] = (sb + (u32::from(buf[idx + 2]) * inv + 127) / 255).min(255) as u8;
    buf[idx + 3] = (sa + (u32::from(buf[idx + 3]) * inv + 127) / 255).min(255) as u8;
}

fn paint_of(color: Color) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color.r, color.g, color.b, color.a);
    paint.anti_alias = true;
    paint
}

fn fill_rect(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: Color) {
    let mut paint = paint_of(color);
    paint.anti_alias = false;
    if let Some(rect) =
        tiny_skia::Rect::from_xywh(x.round(), y.round(), w.round().max(1.0), h.round().max(1.0))
    {
        pm.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub(crate) fn fill_rounded_rect(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        pm.fill_path(&path, &paint_of(color), FillRule::Winding, Transform::identity(), None);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stroke_rounded_rect(
    pm: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    width: f32,
    color: Color,
) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        stroke_path(pm, &path, width, color);
    }
}

fn stroke_path(pm: &mut Pixmap, path: &Path, width: f32, color: Color) {
    let stroke = Stroke { width, line_cap: LineCap::Round, ..Stroke::default() };
    pm.stroke_path(path, &paint_of(color), &stroke, Transform::identity(), None);
}

pub(crate) fn draw_checkmark(pm: &mut Pixmap, cx: f32, cy: f32, s: f32, color: Color) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.0 * s, cy);
    pb.line_to(cx - 1.0 * s, cy + 3.0 * s);
    pb.line_to(cx + 4.5 * s, cy - 3.5 * s);
    if let Some(path) = pb.finish() {
        stroke_path(pm, &path, 1.8 * s, color);
    }
}

fn draw_button_icon(pm: &mut Pixmap, hit: Hit, cx: f32, cy: f32, s: f32, color: Color, fullscreen: bool) {
    let mut pb = PathBuilder::new();
    match hit {
        Hit::Capture => {
            // Mouse icon: rounded capsule + scroll wheel tick.
            stroke_rounded_rect(pm, cx - 5.0 * s, cy - 7.0 * s, 10.0 * s, 14.0 * s, 5.0 * s, 1.5 * s, color);
            pb.move_to(cx, cy - 4.5 * s);
            pb.line_to(cx, cy - 1.5 * s);
        }
        Hit::Fullscreen => {
            let d = 5.5 * s;
            let l = 3.2 * s;
            if fullscreen {
                pb.move_to(cx - d, cy - l);
                pb.line_to(cx - l, cy - l);
                pb.line_to(cx - l, cy - d);
                pb.move_to(cx + d, cy + l);
                pb.line_to(cx + l, cy + l);
                pb.line_to(cx + l, cy + d);
            } else {
                pb.move_to(cx - d, cy - d + l);
                pb.line_to(cx - d, cy - d);
                pb.line_to(cx - d + l, cy - d);
                pb.move_to(cx + d, cy + d - l);
                pb.line_to(cx + d, cy + d);
                pb.line_to(cx + d - l, cy + d);
            }
        }
        Hit::More => {
            for dx in [-4.5_f32, 0.0, 4.5] {
                if let Some(dot) =
                    rounded_rect_path(cx + dx * s - 1.3 * s, cy - 1.3 * s, 2.6 * s, 2.6 * s, 1.3 * s)
                {
                    pm.fill_path(&dot, &paint_of(color), FillRule::Winding, Transform::identity(), None);
                }
            }
            return;
        }
        Hit::Minimize => {
            pb.move_to(cx - 5.0 * s, cy + 1.0 * s);
            pb.line_to(cx + 5.0 * s, cy + 1.0 * s);
        }
        Hit::Maximize => {
            stroke_rounded_rect(pm, cx - 5.0 * s, cy - 5.0 * s, 10.0 * s, 10.0 * s, 1.5 * s, 1.5 * s, color);
            return;
        }
        Hit::Close => {
            let d = 4.5 * s;
            pb.move_to(cx - d, cy - d);
            pb.line_to(cx + d, cy + d);
            pb.move_to(cx + d, cy - d);
            pb.line_to(cx - d, cy + d);
        }
        _ => return,
    }
    if let Some(path) = pb.finish() {
        stroke_path(pm, &path, 1.6 * s, color);
    }
}

fn load_font(mono: bool) -> Option<Font> {
    let family = if mono { "monospace" } else { "sans-serif" };
    if let Ok(out) = Command::new("fc-match").args(["-f", "%{file}", family]).output()
        && out.status.success()
    {
        let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if let Ok(bytes) = fs::read(&path)
            && let Ok(font) = Font::from_bytes(bytes, FontSettings::default())
        {
            return Some(font);
        }
    }
    let candidates: &[&str] = if mono {
        &[
            "/usr/share/fonts/Adwaita/AdwaitaMono-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
            "/usr/share/fonts/liberation/LiberationMono-Regular.ttf",
            "/usr/share/fonts/gnu-free/FreeMono.otf",
        ]
    } else {
        &[
            "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/gnu-free/FreeSans.otf",
        ]
    };
    for path in candidates {
        if let Ok(bytes) = fs::read(path)
            && let Ok(font) = Font::from_bytes(bytes, FontSettings::default())
        {
            return Some(font);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use guesthouse_basics::theme::{AccentColor, BackdropMode, CustomThemeColors, ThemeFlavor};

    #[test]
    fn bar_and_hud_paint_nonzero_pixels() {
        let mut painter = Painter::new();
        let palette = ThemePalette::build(
            ThemeFlavor::Dark,
            AccentColor::Blue,
            BackdropMode::FrostedGlass,
            &CustomThemeColors::default(),
            true,
            true,
        );
        let mut state = BarState::new(
            "Windows 11".into(),
            true,
            false,
            vec![Hit::Capture, Hit::Fullscreen, Hit::More, Hit::Minimize, Hit::Maximize, Hit::Close],
        );
        state.hint = "Ctrl+Alt+M captures mouse".into();
        state.overlay_text = "240 fps\nGPU 12%".into();
        painter.layout_bar(&mut state, 1280.0);
        let (pm, _, _) = painter.paint_bar_overlay(&state, &palette, 1280.0, 720.0, 1.25).unwrap();
        assert!(pm.data().iter().any(|&b| b != 0));
        let (hud, _, _) = painter.paint_hud_overlay(&state.overlay_text, &palette, 1.25).unwrap();
        assert!(hud.data().iter().any(|&b| b != 0));
    }
}
