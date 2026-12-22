//! The words a control says when the pointer rests on it.

use super::floating;
use crate::theme::Palette;
use gpui::{
    AnyView, App, AppContext, Context, IntoElement, ParentElement, Render, SharedString, Styled, Window, div,
    px,
};

/// A long line wraps at this width.
const WIDEST: f32 = 320.0;

struct Tip {
    words: SharedString,
    p: Palette,
}

impl Render for Tip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.p;
        // It is drawn on its own, over the window, so it names its font; and clear of the pointer.
        div().pt(px(14.0)).font_family(crate::theme::ui_font_family()).child(
            div()
                .max_w(px(WIDEST))
                .px(px(11.0))
                .py(px(5.0))
                .rounded(px(12.0))
                .bg(p.float)
                .border_1()
                .border_color(p.border)
                .shadow(floating())
                .text_size(px(12.5))
                .text_color(p.text)
                .child(self.words.clone()),
        )
    }
}

/// For `StatefulInteractiveElement::tooltip`: shows `words`.
pub(crate) fn tip(
    words: impl Into<SharedString>,
    p: &Palette,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let (words, p) = (words.into(), *p);
    move |_, cx| cx.new(|_| Tip { words: words.clone(), p }).into()
}
