//! Which page the window shows, and the pages that are not a machine's: before the service answers,
//! and Settings.

use super::GuesthouseView;
use crate::all_machines::render_all_machines;
use crate::areas::{self, PageCx};
use crate::components::{BtnKind, DivWhenExt, chip, clickable_btn, large_btn, state_chip, surface};
use crate::install_view::render_install_view;
use crate::local::{Filter, NEWS};
use crate::model::{MachineVm, ServiceView, TabId, UiAction};
use crate::overview::{drawn_preview, render_overview, stop_button};
use crate::settings_page::render_settings;
use crate::tabs::{render_hardware, render_network, render_sharing, render_storage};
use crate::welcome::render_welcome;
use gpui::{Div, FontWeight, Image, IntoElement, ParentElement, Styled, div, px};
use std::sync::Arc;

/// A page of settings is no wider than this, so that a row's control stays near its words.
const PAGE_WIDTH: f32 = 868.0;

/// A page, and the screen previews it draws.
pub(super) struct Page {
    pub content: Div,
    pub previews: Vec<Arc<Image>>,
}

impl GuesthouseView {
    pub(super) fn page(&self, cx: &PageCx) -> Page {
        let mut previews = Vec::new();
        let content = match &self.model.service {
            // Settings are the app's own: updates and a report are there with the service away too.
            _ if self.model.settings.open => {
                settings_column(page_head("Settings", None, cx), render_settings(cx))
            }
            ServiceView::Ready => self.ready_page(cx, &mut previews),
            ServiceView::Connecting => say(None, &self.model.host.connecting, None, cx),
            ServiceView::NeedsOwner { note, action_label, busy } => {
                let button = large_btn(
                    "svc-owner-btn",
                    action_label,
                    BtnKind::Primary,
                    !*busy,
                    cx.p,
                    cx.on(UiAction::RunAssignOwner),
                );
                let before = if self.model.machines.is_empty() {
                    "One step before the first machine"
                } else {
                    "One step before this machine"
                };
                say(Some(before), note, Some(button), cx)
            }
            ServiceView::ServiceAway { reason, retry_label } => {
                let button = large_btn(
                    "svc-retry-btn",
                    retry_label,
                    BtnKind::Primary,
                    true,
                    cx.p,
                    cx.on(UiAction::RetryService),
                );
                say(Some("Guesthouse isn't answering"), reason, Some(button), cx)
            }
        };
        let content = div()
            .w_full()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(cx.room.gap()))
            .children(news(cx))
            .child(content);
        Page { content, previews }
    }

    fn ready_page(&self, cx: &PageCx, previews: &mut Vec<Arc<Image>>) -> Div {
        let model = &self.model;
        let Some(m) = model.current_machine() else { return render_welcome(cx) };
        if model.shows_all_machines() {
            previews.extend(model.machines.iter().filter_map(drawn_preview).cloned());
            // Few enough to see at once, they are all shown.
            let filter = if model.machines.len() > 3 { self.filter } else { Filter::All };
            return render_all_machines(filter, cx);
        }
        if let Some(install) = &m.install_view {
            return render_install_view(m, install, cx);
        }
        let tab = model.shown_tab();
        if tab == TabId::Overview {
            previews.extend(drawn_preview(m).cloned());
            return render_overview(m, areas::machine_sections(tab, m, cx), cx);
        }
        self.tab_page(tab, m, cx)
    }

    /// A machine's page of settings: the window's own cards for the Windows app, and the areas'.
    fn tab_page(&self, tab: TabId, m: &MachineVm, cx: &PageCx) -> Div {
        let own = match tab {
            _ if self.model.areas_only => None,
            TabId::Sharing => Some(render_sharing(m, cx)),
            TabId::Hardware => Some(render_hardware(m, cx)),
            TabId::Network => Some(render_network(m, cx)),
            TabId::Storage => Some(render_storage(m, cx)),
            _ => None,
        };
        let sections = areas::machine_sections(tab, m, cx);
        let nothing = (own.is_none() && sections.is_empty()).then(|| {
            div()
                .py(px(60.0))
                .text_center()
                .text_color(cx.p.muted)
                .child("Nothing to set here for this machine.")
        });
        let body = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(18.0))
            .children(own)
            .children(sections)
            .children(nothing);
        settings_column(page_head(tab.label(), Some(m), cx), body)
    }
}

/// A page's head over its rows, centred and no wider than its rows are easy to read.
fn settings_column(head: Div, body: Div) -> Div {
    div().w_full().max_w(px(PAGE_WIDTH)).mx_auto().flex().flex_col().gap(px(14.0)).child(head).child(body)
}

/// A page's title. A machine's has its name and state, and the button that turns it on, or off for
/// what only changes while it is off.
fn page_head(title: &str, m: Option<&MachineVm>, cx: &PageCx) -> Div {
    let p = cx.p;
    let head =
        div().w_full().min_h(px(cx.room.head())).flex().flex_wrap().items_center().gap(px(12.0)).child(
            div()
                .flex_shrink_0()
                .text_size(px(26.0))
                .line_height(px(30.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_owned()),
        );
    let Some(m) = m else { return head };
    let key = m.key().to_owned();
    let button = if m.can_start {
        let start = cx.on(UiAction::StartMachine(key));
        let start = large_btn("page-start", "Start Machine", BtnKind::Primary, true, p, start);
        Some(start.into_any_element())
    } else {
        m.can_stop.then(|| stop_button(m, cx))
    };
    head.child(state_chip(m, format!("{} · {}", m.name, m.status.label()), p))
        .child(div().flex_1())
        .children(button)
}

/// News of the app itself, over whatever page shows.
fn news(cx: &PageCx) -> Option<Div> {
    let (p, model) = (cx.p, cx.model);
    let news = model.news.as_ref()?;
    let update = model.news_button.as_ref().map(|label| {
        clickable_btn("news-update", label, BtnKind::Primary, true, p, cx.on(UiAction::ApplyUpdate))
    });
    let dismiss = (!model.news_busy).then(|| {
        clickable_btn("news-dismiss", "Dismiss", BtnKind::Secondary, true, p, cx.on(UiAction::DismissNews))
    });
    Some(
        surface(p)
            .w_full()
            .flex_shrink_0()
            .min_h(px(NEWS - cx.room.gap()))
            .rounded(px(24.0))
            .pl(px(20.0))
            .pr(px(10.0))
            .py(px(9.0))
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(chip(p).text_color(p.accent).child("New"))
            // A long line, such as why an update failed, wraps beside the buttons.
            .child(div().flex_1().min_w_0().child(news.clone()))
            .child(div().flex_shrink_0().flex().gap(px(6.0)).children(update).children(dismiss)),
    )
}

/// The whole page while there are no machines to show yet: what is being waited for.
fn say(title: Option<&str>, words: &str, button: Option<gpui::Stateful<Div>>, cx: &PageCx) -> Div {
    div()
        .w_full()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .text_center()
        .children(
            title.map(|title| {
                div().text_size(px(22.0)).font_weight(FontWeight::SEMIBOLD).child(title.to_owned())
            }),
        )
        .child(div().max_w(px(520.0)).mt(px(6.0)).text_color(cx.p.muted).child(words.to_owned()))
        .when(button.is_some(), |d| d.child(div().mt(px(18.0)).children(button)))
}
