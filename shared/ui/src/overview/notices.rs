//! The lines over a machine's Overview: what about it needs a person, each with what settles it. The
//! screen under them gives up as much height as they take, so that is known before they are drawn: one
//! too long for its line is cut, and whole under the pointer.

use crate::areas::PageCx;
use crate::areas::dialogs::{DialogsAction, MacUiAction};
use crate::components::{BtnKind, DivWhenExt, clickable_btn, tip};
use crate::local::Room;
use crate::model::{MachineVm, OverviewBannerVm, UiAction};
use gpui::{
    Div, FontWeight, InteractiveElement, IntoElement, ParentElement, StatefulInteractiveElement, Styled, div,
    px,
};

/// How high a line is with its detail under its title, and with it after the title.
const TALL: f32 = 52.0;
const LOW: f32 = 36.0;

/// The lines over one machine's page.
pub(super) struct Notices {
    shown: Vec<OverviewBannerVm>,
    low: bool,
}

impl Notices {
    /// `m`'s, on a page that has `over` of its height taken already.
    pub fn of(m: &MachineVm, over: f32, room: Room) -> Self {
        let restart = m
            .needs_restart_banner
            .as_ref()
            .map(|words| OverviewBannerVm { title: words.clone(), ..OverviewBannerVm::default() });
        let shown: Vec<_> = m.overview_banners.iter().cloned().chain(restart).collect();
        let low = low(shown.len(), over, room);
        Self { shown, low }
    }

    /// The height they take, with the space under each.
    pub fn height(&self, room: Room) -> f32 {
        height(self.shown.len(), self.low, room)
    }

    pub fn render(&self, cx: &PageCx) -> impl Iterator<Item = impl IntoElement> {
        self.shown.iter().enumerate().map(move |(n, notice)| line(n, notice, self.low, cx))
    }
}

/// Whether `count` lines have to be low ones for the page to fit the window.
fn low(count: usize, over: f32, room: Room) -> bool {
    room.short() || !room.fits(over + height(count, false, room))
}

fn height(count: usize, low: bool, room: Room) -> f32 {
    count as f32 * (if low { LOW } else { TALL } + room.gap())
}

fn line(n: usize, notice: &OverviewBannerVm, low: bool, cx: &PageCx) -> impl IntoElement + use<> {
    let p = cx.p;
    let title = div()
        .line_height(px(20.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if notice.is_error { p.red } else { p.amber })
        .truncate()
        .child(notice.title.clone());
    let detail = (!notice.detail.is_empty()).then(|| {
        div()
            .line_height(px(17.0))
            .text_size(px(12.5))
            .text_color(p.subtext)
            .truncate()
            .child(notice.detail.clone())
    });
    let whole = [notice.title.as_str(), &notice.detail].join("\n");
    let words: Div = if low {
        let title = title.flex_shrink_0().max_w_full();
        div().flex().items_center().gap(px(10.0)).child(title).children(detail.map(|detail| detail.min_w_0()))
    } else {
        div().child(title).children(detail)
    };
    div()
        .id(("ov-notice", n))
        .tooltip(tip(whole.trim_end().to_owned(), p))
        .w_full()
        .h(px(if low { LOW } else { TALL }))
        .flex_shrink_0()
        .rounded_full()
        .bg(if notice.is_error { p.red_bg } else { p.amber_bg })
        .px(px(if low { 16.0 } else { 20.0 }))
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(words.flex_1().min_w_0())
        .when(!notice.action_label.is_empty(), |d| {
            let action = MacUiAction::OverviewBanner(notice.action_id.clone());
            // As far from the line's end as from its top and foot.
            d.pr(px(if low { 4.0 } else { 12.0 })).child(clickable_btn(
                format!("ov-banner-btn-{n}"),
                &notice.action_label,
                BtnKind::Secondary,
                true,
                p,
                cx.on(UiAction::Dialogs(DialogsAction::Mac(action))),
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::TITLE_BAR;

    /// Neither the screen's foot nor the last card beside it is behind the machine bar.
    #[test]
    fn a_page_with_two_notices_fits_every_window() {
        for window in (580..1100).map(|h| h as f32) {
            for count in 0..=2 {
                let room = Room { width: 900.0, height: window - TITLE_BAR, bar: true };
                let above = height(count, low(count, 0.0, room), room);
                assert!(room.fits(above), "{count} in {window}");
            }
        }
    }

    #[test]
    fn a_notice_is_only_low_where_there_is_no_room() {
        let room = |window: f32| Room { width: 1160.0, height: window - TITLE_BAR, bar: true };
        assert!(low(1, 0.0, room(580.0)));
        assert!(!low(1, 0.0, room(660.0)));
        assert!(low(2, 0.0, room(660.0)));
        assert!(!low(2, 0.0, room(740.0)));
    }
}
