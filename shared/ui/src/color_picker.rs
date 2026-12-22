//! Choosing one of the custom theme's colours by eye: a square of shades and a strip of hues, which
//! drop from the colour's swatch in Settings. The field beside the swatch takes it as #RRGGBB.

use crate::areas::PageCx;
use crate::components::{lifted, raised};
use crate::local::Local;
use crate::text_input::TextFieldId;
use crate::theme::with_alpha;
use gpui::{
    AnyElement, Bounds, CursorStyle, Div, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, Styled, canvas, div, linear_color_stop,
    linear_gradient, px, relative, rgba,
};
use std::rc::Rc;

const WIDTH: f32 = 224.0;
const SQUARE: f32 = 148.0;
const STRIP: f32 = 16.0;
const PAD: f32 = 12.0;
const KNOB: f32 = 16.0;

/// The full turn of hues, and a whole of the other two parts. Whole numbers, so that a choice can be
/// compared, and fine enough that no step of a screen's colours is skipped.
const TURN: u32 = 3600;
const WHOLE: u32 = 1000;

/// The part of the picker the pointer holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Shade,
    Hue,
}

/// The open picker: whose colour it is, and the colour. The hue is kept apart from the colour, as a
/// grey has none and would lose it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Picker {
    pub field: TextFieldId,
    hue: u32,
    saturation: u32,
    value: u32,
    held: Option<Part>,
}

impl Picker {
    pub fn new(field: TextFieldId, rgb: u32) -> Self {
        let [r, g, b] = [rgb >> 16 & 255, rgb >> 8 & 255, rgb & 255].map(|part| part as f32 / 255.0);
        let (most, least) = (r.max(g).max(b), r.min(g).min(b));
        let span = most - least;
        let sixth = if span == 0.0 {
            0.0
        } else if most == r {
            ((g - b) / span).rem_euclid(6.0)
        } else if most == g {
            (b - r) / span + 2.0
        } else {
            (r - g) / span + 4.0
        };
        let whole = |part: f32| (part * WHOLE as f32).round() as u32;
        Self {
            field,
            hue: (sixth / 6.0 * TURN as f32).round() as u32 % TURN,
            saturation: if most == 0.0 { 0 } else { whole(span / most) },
            value: whole(most),
            held: None,
        }
    }

    /// The colour as 24-bit RGB.
    pub fn rgb(self) -> u32 {
        let (s, v) = (self.saturation as f32 / WHOLE as f32, self.value as f32 / WHOLE as f32);
        let sixth = self.hue as f32 / TURN as f32 * 6.0;
        let part = |shift: f32| {
            let k = (shift + sixth).rem_euclid(6.0);
            let level = v - v * s * k.min(4.0 - k).clamp(0.0, 1.0);
            (level * 255.0).round() as u32
        };
        part(5.0) << 16 | part(3.0) << 8 | part(1.0)
    }

    pub fn hex(self) -> String {
        format!("#{:06x}", self.rgb())
    }

    pub fn is_held(self) -> bool {
        self.held.is_some()
    }

    pub fn let_go(self) -> Self {
        Self { held: None, ..self }
    }

    /// The pointer on `part`, `across` and `down` it from 0 to 1.
    fn moved(self, part: Part, across: f32, down: f32) -> Self {
        let whole = |part: f32| (part.clamp(0.0, 1.0) * WHOLE as f32).round() as u32;
        let held = Some(part);
        match part {
            Part::Shade => Self { saturation: whole(across), value: WHOLE - whole(down), held, ..self },
            Part::Hue => {
                let hue = (across.clamp(0.0, 1.0) * (TURN - 1) as f32).round() as u32;
                Self { hue, held, ..self }
            }
        }
    }
}

/// The open picker's sheet.
pub(crate) fn render_picker(picker: Picker, cx: &PageCx) -> AnyElement {
    let p = cx.p;
    cx.menu_drawn.set(true);
    let pure = with_alpha(Picker { saturation: WHOLE, value: WHOLE, ..picker }.rgb(), 1.0);
    let (white, black) = (0xffffffff, 0x000000ff);
    let clear = |color: u32| rgba(color & 0xffffff00);
    let layer = || div().absolute().inset_0().rounded(px(12.0));
    let square = div()
        .relative()
        .w_full()
        .h(px(SQUARE))
        .rounded(px(12.0))
        .bg(pure)
        .cursor(CursorStyle::Crosshair)
        .child(layer().bg(linear_gradient(
            90.0,
            linear_color_stop(rgba(white), 0.0),
            linear_color_stop(clear(white), 1.0),
        )))
        .child(layer().bg(linear_gradient(
            180.0,
            linear_color_stop(clear(black), 0.0),
            linear_color_stop(rgba(black), 1.0),
        )))
        .child(knob(
            picker.saturation as f32 / WHOLE as f32,
            1.0 - picker.value as f32 / WHOLE as f32,
            with_alpha(picker.rgb(), 1.0),
        ))
        .child(follow(picker, Part::Shade, cx));
    div()
        .id("color-picker")
        .occlude()
        .w(px(WIDTH))
        .p(px(PAD))
        .rounded(px(18.0))
        .bg(p.modal_bg)
        .border_1()
        .border_color(p.border)
        .shadow(lifted(p))
        .flex()
        .flex_col()
        .gap(px(PAD))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(square)
        .child(hues(picker, pure, cx))
        .into_any_element()
}

/// The strip of hues: a gradient has two ends, so it is six of them side by side.
fn hues(picker: Picker, pure: gpui::Rgba, cx: &PageCx) -> Div {
    let at = |sixth: u32| {
        let hue = sixth * TURN / 6 % TURN;
        with_alpha(Picker { hue, saturation: WHOLE, value: WHOLE, ..picker }.rgb(), 1.0)
    };
    let sixths = (0..6).map(|n| {
        let part = div().flex_1().h_full().bg(linear_gradient(
            90.0,
            linear_color_stop(at(n), 0.0),
            linear_color_stop(at(n + 1), 1.0),
        ));
        match n {
            0 => part.rounded_l_full(),
            5 => part.rounded_r_full(),
            _ => part,
        }
    });
    div()
        .relative()
        .w_full()
        .h(px(STRIP))
        .cursor(CursorStyle::PointingHand)
        .child(div().absolute().inset_0().flex().children(sixths))
        .child(knob(picker.hue as f32 / TURN as f32, 0.5, pure))
        .child(follow(picker, Part::Hue, cx))
}

/// The ring on what is chosen, its middle `across` and `down` its part.
fn knob(across: f32, down: f32, color: gpui::Rgba) -> Div {
    div()
        .absolute()
        .left(relative(across))
        .top(relative(down))
        .ml(px(-KNOB / 2.0))
        .mt(px(-KNOB / 2.0))
        .size(px(KNOB))
        .rounded_full()
        .bg(color)
        .border_2()
        .border_color(rgba(0xffffffff))
        .shadow(raised())
}

/// Hears the pointer over `part`, and beyond it while the button is held.
fn follow(picker: Picker, part: Part, cx: &PageCx) -> impl IntoElement {
    let perform = Rc::clone(&cx.perform);
    let paint = move |bounds: Bounds<Pixels>, (), window: &mut gpui::Window, _: &mut gpui::App| {
        let at = move |point: Point<Pixels>| {
            let across = (point.x - bounds.origin.x) / bounds.size.width;
            let down = (point.y - bounds.origin.y) / bounds.size.height;
            [crate::local::Act::Window(Local::Pick(picker.moved(part, across, down)))]
        };
        let does = Rc::clone(&perform);
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && event.button == MouseButton::Left && bounds.contains(&event.position) {
                does(&at(event.position), window, cx);
            }
        });
        let does = Rc::clone(&perform);
        // Always heard: a quick press is let go of before a frame shows the part held.
        window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
            if phase.bubble() {
                does(&[crate::local::Act::Window(Local::Picked)], window, cx);
            }
        });
        if picker.held != Some(part) {
            return;
        }
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase.bubble() && event.dragging() {
                perform(&at(event.position), window, cx);
            }
        });
    };
    canvas(|_, _, _| (), paint).absolute().inset_0().size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIELD: TextFieldId = TextFieldId::CustomBgColor;

    #[test]
    fn a_color_comes_back_as_it_was() {
        for rgb in [0x000000, 0xffffff, 0x3b82f6, 0x161618, 0xf2f4f8, 0xff0000, 0x00ff00, 0x0000ff, 0x89b4fa]
        {
            let picker = Picker::new(FIELD, rgb);
            assert_eq!(picker.hex(), format!("#{rgb:06x}"));
        }
    }

    #[test]
    fn a_grey_keeps_the_hue_that_was_chosen() {
        let blue = Picker::new(FIELD, 0x3b82f6);
        let grey = blue.moved(Part::Shade, 0.0, 0.5);
        assert_eq!(grey.rgb(), 0x808080);
        let back = grey.moved(Part::Shade, 1.0, 0.0);
        assert_eq!(back.hue, blue.hue);
        assert!(back.is_held() && !back.let_go().is_held());
    }

    #[test]
    fn beyond_an_edge_is_the_edge() {
        let picker = Picker::new(FIELD, 0x3b82f6);
        assert_eq!(picker.moved(Part::Shade, -3.0, 9.0).rgb(), 0x000000);
        assert_eq!(picker.moved(Part::Hue, 2.0, 0.0).moved(Part::Shade, 1.0, 0.0).rgb() >> 16, 0xff);
    }
}
