//! Cards, groups of rows and the rows themselves.

use super::DivWhenExt;
use crate::theme::Palette;
use gpui::{
    AnyElement, BoxShadow, Div, FontWeight, Hsla, IntoElement, ParentElement, Styled, div, point, px,
};

/// The least width a row's words keep before its control goes under them.
pub(crate) const WORDS_LEAST: f32 = 230.0;

/// A shadow straight down, black at `alpha`.
fn shadow(down: f32, blur: f32, alpha: f32) -> BoxShadow {
    BoxShadow {
        color: Hsla { h: 0.0, s: 0.0, l: 0.0, a: alpha },
        blur_radius: px(blur),
        spread_radius: px(0.0),
        offset: point(px(0.0), px(down)),
        inset: false,
    }
}

/// The shadow of the chosen one in a row of choices.
pub(crate) fn raised() -> Vec<BoxShadow> {
    vec![shadow(1.0, 3.0, 0.16)]
}

/// The shadow of what floats over a page: the machine bar, a toast.
pub(crate) fn floating() -> Vec<BoxShadow> {
    vec![shadow(6.0, 24.0, 0.18)]
}

/// The shadow of a menu or a sheet.
pub(crate) fn lifted(p: &Palette) -> Vec<BoxShadow> {
    vec![shadow(24.0, 70.0, if p.is_dark { 0.65 } else { 0.28 })]
}

/// A card's surface with nothing in it, and no padding.
pub(crate) fn surface(p: &Palette) -> Div {
    div().rounded(px(18.0)).bg(p.card_bg).border_1().border_color(p.border)
}

/// A padded card for what is not rows. Rows go in a [`section`].
pub fn card(p: &Palette) -> Div {
    surface(p).w_full().min_w_0().overflow_hidden().px(px(18.0)).py(px(16.0)).flex().flex_col().gap(px(12.0))
}

/// A group of rows in a card, its title over the card. Each row draws the line above itself
/// ([`setting_row`] does); the first one's falls outside the card's inside and is not seen.
pub struct Section {
    p: Palette,
    title: String,
    right: Option<AnyElement>,
    note: String,
    rows: Vec<AnyElement>,
}

/// A group titled `title`; empty, it has none.
pub fn section(title: &str, p: &Palette) -> Section {
    Section { p: *p, title: title.to_owned(), right: None, note: String::new(), rows: Vec::new() }
}

impl Section {
    /// A control at the end of the title's line.
    pub fn right(mut self, control: impl IntoElement) -> Self {
        self.right = Some(control.into_any_element());
        self
    }

    /// Words under the title that say what the whole group is about.
    pub fn note(mut self, note: &str) -> Self {
        note.clone_into(&mut self.note);
        self
    }
}

impl ParentElement for Section {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.rows.extend(elements);
    }
}

impl IntoElement for Section {
    type Element = Div;

    fn into_element(self) -> Div {
        let Self { p, title, right, note, rows } = self;
        let head = (!title.is_empty() || right.is_some()).then(|| {
            div()
                .w_full()
                .min_h(px(28.0))
                .pl(px(6.0))
                .pr(px(4.0))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .child(title),
                )
                .children(right)
        });
        let note = (!note.is_empty())
            .then(|| div().w_full().px(px(6.0)).text_size(px(12.5)).text_color(p.muted).child(note));
        let card = (!rows.is_empty()).then(|| {
            surface(&p).w_full().min_w_0().py(px(2.0)).pl(px(18.0)).pr(px(16.0)).child(
                // The first row's line is moved up out of this box, which clips it.
                div()
                    .w_full()
                    .min_w_0()
                    .overflow_hidden()
                    .child(div().w_full().mt(px(-1.0)).flex().flex_col().children(rows)),
            )
        });
        div()
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .children(head)
            .children(note)
            .children(card)
    }
}

/// What a section holds that is no row, as a question or a list: set apart as a row is.
pub fn section_block(p: &Palette) -> Div {
    div().w_full().min_w_0().py(px(10.0)).border_t_1().border_color(p.rule).flex().flex_col().gap(px(8.0))
}

/// Words under a row that say more about it.
pub fn row_note(text: &str, p: &Palette) -> Div {
    div().w_full().pb(px(10.0)).text_size(px(12.5)).text_color(p.muted).child(text.to_owned())
}

/// A row's title, and under it what it says; an empty `subtitle` is left out.
pub(crate) fn row_words(title: &str, subtitle: &str, p: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(1.0))
        .child(
            div()
                .text_size(px(13.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text)
                .child(title.to_owned()),
        )
        .when(!subtitle.is_empty(), |d| {
            d.child(div().text_size(px(12.5)).text_color(p.muted).child(subtitle.to_owned()))
        })
}

/// A row: its words, and its control at the end. Where the control doesn't fit beside the words it
/// goes under them, at the row's end.
pub fn setting_row(title: &str, subtitle: &str, right: AnyElement, p: &Palette) -> Div {
    div()
        .w_full()
        .min_h(px(52.0))
        .py(px(10.0))
        .border_t_1()
        .border_color(p.rule)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(px(12.0))
        .gap_y(px(8.0))
        .child(row_words(title, subtitle, p).flex_1().min_w(px(WORDS_LEAST)))
        .child(div().ml_auto().max_w_full().child(right))
}

/// `setting_row` with its control under the title, across the whole row: for choices whose number
/// depends on the PC, as its network interfaces, which can wrap onto more lines. Beside the title
/// they would wrap without the row growing, and the last line would hang off the card.
pub fn setting_block(title: &str, subtitle: &str, below: AnyElement, p: &Palette) -> Div {
    section_block(p).child(row_words(title, subtitle, p)).child(below)
}
