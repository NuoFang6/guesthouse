//! About Guesthouse, the log and the keyboard shortcuts, in the GTK app's words (`about.rs`,
//! `log_dialog.rs`, `window/actions.rs`).

use super::super::PageCx;
use super::super::dialogs::{AboutVm, DialogsAction, Link, LogVm, PluginDetailsVm, ShortcutsVm};
use super::{group_title, sheet};
use crate::components::{BtnKind, DivWhenExt, clickable_btn, copy_line};
use crate::model::UiAction;
use gpui::{
    AnyElement, Div, FontWeight, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement,
    Stateful, StatefulInteractiveElement, Styled, div, list, px,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

const WHAT_IT_IS: &str = "Runs VMs that use this PC's GPU while the PC keeps using it too: Windows, Linux, Android \
                          and macOS, on NVIDIA, AMD and Intel cards. Some of these are still previews.";
const LICENCE: &str = "Free software, under the GNU General Public License, version 2 or later.";
const MARKS: &str = "Windows, macOS, Android and the cards' names are trademarks of their owners. Guesthouse isn't \
                     made or endorsed by Microsoft, Apple, Google, NVIDIA, AMD or Intel.";
/// The most of the log's end that is drawn, as one line each.
const LOG_LINES: usize = 1000;
/// Extra vertical pixels rendered above and below the visible log viewport while scrolling.
const LOG_OVERDRAW: f32 = 120.0;

/// Cached split of the last `LOG_LINES` lines so scrolling never re-splits or re-joins the log.
struct LogLineCache {
    read: u64,
    len: usize,
    head: [u8; 64],
    tail: [u8; 64],
    lines: Arc<Vec<String>>,
}

impl Default for LogLineCache {
    fn default() -> Self {
        Self { read: 0, len: 0, head: [0; 64], tail: [0; 64], lines: Arc::new(Vec::new()) }
    }
}

impl LogLineCache {
    fn fingerprint(text: &str) -> (usize, [u8; 64], [u8; 64]) {
        let bytes = text.as_bytes();
        let mut head = [0u8; 64];
        let mut tail = [0u8; 64];
        let head_len = bytes.len().min(64);
        head[..head_len].copy_from_slice(&bytes[..head_len]);
        let tail_start = bytes.len().saturating_sub(64);
        let tail_len = bytes.len() - tail_start;
        tail[..tail_len].copy_from_slice(&bytes[tail_start..]);
        (bytes.len(), head, tail)
    }

    fn lines(&mut self, read: u64, text: &str) -> (Arc<Vec<String>>, bool) {
        let (len, head, tail) = Self::fingerprint(text);
        if self.read == read && self.len == len && self.head == head && self.tail == tail {
            return (Arc::clone(&self.lines), false);
        }
        let all: Vec<&str> = text.lines().collect();
        let shown: Vec<String> =
            all[all.len().saturating_sub(LOG_LINES)..].iter().map(|line| (*line).to_owned()).collect();
        self.read = read;
        self.len = len;
        self.head = head;
        self.tail = tail;
        self.lines = Arc::new(shown);
        (Arc::clone(&self.lines), true)
    }
}

thread_local! {
    /// Virtualized log list state, aligned to the bottom so each new read opens at the end.
    static LOG_LIST: RefCell<ListState> =
        RefCell::new(ListState::new(0, ListAlignment::Bottom, px(LOG_OVERDRAW)));
    static LOG_CACHE: RefCell<LogLineCache> = RefCell::new(LogLineCache::default());
    static ABOUT_ICON: RefCell<Option<(usize, usize, Arc<gpui::Image>)>> = const { RefCell::new(None) };
}

fn cached_svg_icon(svg: &'static [u8]) -> Arc<gpui::Image> {
    let key = (svg.as_ptr() as usize, svg.len());
    ABOUT_ICON.with(|slot| {
        let mut slot = slot.borrow_mut();
        if let Some((ptr, len, image)) = slot.as_ref()
            && (*ptr, *len) == key
        {
            return Arc::clone(image);
        }
        let image = Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Svg, svg.to_vec()));
        *slot = Some((key.0, key.1, Arc::clone(&image)));
        image
    })
}

fn centred(text: &str) -> Div {
    div().w_full().text_center().child(text.to_owned())
}

pub(super) fn about(about: &AboutVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let link = |id: &'static str, label: &str, link: Link| {
        clickable_btn(
            id,
            label,
            BtnKind::Secondary,
            true,
            p,
            cx.on(UiAction::Dialogs(DialogsAction::OpenLink(link))),
        )
    };
    let column = div()
        .w_full()
        .px(px(12.0))
        .pb(px(8.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(12.0))
        .children(about.icon_svg.map(|svg| gpui::img(cached_svg_icon(svg)).size(px(96.0))))
        .child(centred("Guesthouse").text_size(px(26.0)).font_weight(FontWeight::BOLD).text_color(p.text))
        .child(centred(&about.version).text_size(px(13.0)).text_color(p.muted))
        .child(centred(WHAT_IT_IS).text_size(px(13.5)).text_color(p.text))
        .child(
            div()
                .flex()
                .justify_center()
                .gap(px(8.0))
                .child(link("about-web", "Website", Link::Website))
                .child(link("about-issues", "Report a Problem", Link::Issues))
                .child(link("about-discord", "Discord", Link::Discord)),
        )
        .child(centred(LICENCE).text_size(px(11.5)).text_color(p.muted))
        .child(centred(MARKS).text_size(px(11.5)).text_color(p.muted));
    sheet("dlg-about", "", 500.0, cx).child(column)
}

/// Only the text scrolls. The plugin name, copy action and close button stay in view.
pub(super) fn plugin_details(details: &PluginDetailsVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let text = Arc::clone(&details.text);
    let emit = cx.emitter();
    let header = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(div().flex_1().min_w_0().text_size(px(13.0)).text_color(p.subtext).child(details.name.clone()))
        .child(clickable_btn("plugin-details-copy", "Copy", BtnKind::Secondary, true, p, move |_, w, cx| {
            emit(UiAction::CopyText(text.to_string()), w, cx);
        }));
    let body = div()
        .id("plugin-details-text")
        .w_full()
        .max_h(px(316.0))
        .overflow_y_scroll()
        .rounded(px(8.0))
        .bg(p.surface0)
        .p(px(14.0))
        .font_family(crate::theme::monospace_family())
        .text_size(px(12.0))
        .line_height(px(18.0))
        .text_color(p.text)
        .child(gpui::SharedString::from(&details.text));
    sheet("plugin-details", details.title, 660.0, cx).child(header).child(body)
}

pub(super) fn log(log: &LogVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let shown: Option<Arc<Vec<String>>> = match log.text.as_deref() {
        Some(text) if !text.is_empty() => {
            let (lines, changed) = LOG_CACHE.with(|cache| cache.borrow_mut().lines(log.read, text));
            if changed {
                LOG_LIST.with(|state| state.borrow().reset(lines.len()));
            } else {
                LOG_LIST.with(|state| {
                    let state = state.borrow();
                    if state.item_count() != lines.len() {
                        state.reset(lines.len());
                    }
                });
            }
            Some(lines)
        }
        _ => None,
    };
    // A click on a line copies it; Copy joins what is shown lazily on click.
    let body: AnyElement = match (&log.text, &shown) {
        (None, _) => div().child("Reading the log…").into_any_element(),
        (Some(_), None) => div().child("The log is empty.").into_any_element(),
        (Some(_), Some(lines)) => {
            let list_state = LOG_LIST.with(|state| state.borrow().clone());
            let list_lines = Arc::clone(lines);
            let emit = cx.emitter();
            let palette = *p;
            list(list_state, move |ix, _, _| {
                let line = &list_lines[ix];
                let copied = line.clone();
                let emit_line = Rc::clone(&emit);
                copy_line(("log-line", ix), line, &palette, move |_, w, cx| {
                    emit_line(UiAction::CopyText(copied.clone()), w, cx)
                })
                .into_any_element()
            })
            .size_full()
            .into_any_element()
        }
    };
    let text = div()
        .id("log-text")
        .h(px(440.0))
        .w_full()
        .overflow_hidden()
        .rounded(px(8.0))
        .bg(p.surface0)
        .p(px(12.0))
        .font_family(crate::theme::monospace_family())
        .text_size(px(11.5))
        .text_color(p.text)
        .child(body);
    let has_lines = shown.as_ref().is_some_and(|lines| !lines.is_empty());
    let copy_lines = shown;
    let emit_copy = cx.emitter();
    let under_title = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(12.0))
        .child(div().min_w_0().text_size(px(11.5)).text_color(p.muted).child(log.path.clone()))
        .child(
            div()
                .flex()
                .gap(px(8.0))
                .when(has_lines, |row| {
                    let lines = copy_lines.expect("checked non-empty");
                    row.child(clickable_btn(
                        "log-copy",
                        "Copy",
                        BtnKind::Secondary,
                        true,
                        p,
                        move |_, w, cx| emit_copy(UiAction::CopyText(lines.join("\n")), w, cx),
                    ))
                })
                .child(clickable_btn(
                    "log-report",
                    "Send Report…",
                    BtnKind::Secondary,
                    true,
                    p,
                    cx.on(UiAction::OpenReport),
                )),
        );
    sheet("dlg-log", "Log", 760.0, cx).child(under_title).child(text)
}

pub(super) fn shortcuts(keys: &ShortcutsVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let mut body = div().id("keys-scroll").min_h_0().overflow_y_scroll().flex().flex_col().gap(px(2.0));
    for (group, rows) in &keys.groups {
        body = body.child(group_title(group, p));
        for (title, label) in rows {
            body = body.child(
                div()
                    .w_full()
                    .py(px(8.0))
                    .border_t_1()
                    .border_color(p.border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .child(div().text_size(px(13.0)).text_color(p.text).child(title.clone()))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .bg(p.surface0)
                            .border_1()
                            .border_color(p.border)
                            .text_size(px(11.5))
                            .text_color(p.subtext)
                            .child(label.clone()),
                    ),
            );
        }
    }
    sheet("dlg-keys", "Keyboard Shortcuts", 480.0, cx).child(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_cache_reuses_arc_and_caps_to_last_lines() {
        let mut cache = LogLineCache::default();
        let text: String = (0..1500).map(|n| format!("line-{n:04}\n")).collect();
        let (first, changed) = cache.lines(1, &text);
        assert!(changed);
        assert_eq!(first.len(), LOG_LINES);
        assert_eq!(first[0], "line-0500");
        assert_eq!(first[LOG_LINES - 1], "line-1499");

        // Same read and content reuses the cached Arc without re-splitting.
        let (second, changed) = cache.lines(1, &text);
        assert!(!changed);
        assert!(Arc::ptr_eq(&first, &second));

        // A new read refreshes the cache.
        let (third, changed) = cache.lines(2, &text);
        assert!(changed);
        assert!(!Arc::ptr_eq(&first, &third));
        assert_eq!(third.len(), LOG_LINES);
    }

    #[test]
    fn about_svg_icon_is_cached_by_static_slice() {
        const SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'/>";
        let a = cached_svg_icon(SVG);
        let b = cached_svg_icon(SVG);
        assert!(Arc::ptr_eq(&a, &b));
    }
}
