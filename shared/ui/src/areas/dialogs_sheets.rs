//! About Guesthouse, the log, a plugin's details and the keyboard shortcuts.

use super::super::PageCx;
use super::super::dialogs::{AboutVm, DialogsAction, Link, LogVm, PluginDetailsVm, ShortcutsVm};
use super::{on_mac, under_title, well};
use crate::components::{
    BtnKind, chip, clickable_btn, copy_line, large_btn, row_words, section, section_block,
};
use crate::model::UiAction;
use crate::sheet::{foot, scroll, sheet};
use gpui::{
    AnyElement, App, ClickEvent, Div, FontWeight, IntoElement, ListAlignment, ListState, ParentElement,
    Stateful, StatefulInteractiveElement, Styled, Window, div, list, px,
};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

const ON_A_PC: &str = "Runs VMs that use this PC's GPU while the PC keeps using it too: Windows, Linux, Android \
                       and macOS, on NVIDIA, AMD and Intel cards. Some of these are still previews.";
const ON_A_MAC: &str = "Runs virtual machines with real graphics on this Mac, while the Mac keeps using its GPU \
                        too.";
const LICENSE: &str = "Personal use only, under the RUXN Personal Use License 1.1.";
const MARKS: &str = "Windows, macOS, Android and the cards' names are trademarks of their owners. Guesthouse isn't \
                     made or endorsed by Microsoft, Apple, Google, NVIDIA, AMD or Intel.";
const ABOUT_ICON_SIZE: f32 = 84.0;
/// About has no title beside its close button, so its column starts right under that, without the gap.
const NO_GAP: f32 = -12.0;
/// The most of the log's end that is drawn, as one line each.
const LOG_LINES: usize = 1000;
/// Extra vertical pixels rendered above and below the visible log viewport while scrolling.
const LOG_OVERDRAW: f32 = 120.0;
/// The log's box, where the window has room for it.
const LOG_HEIGHT: f32 = 440.0;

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

/// Words in the middle of About.
fn centered(words: &str) -> Div {
    div().w_full().text_center().child(words.to_owned())
}

/// The Mac app says "Version" itself; the Linux app gives the bare number.
fn version_words(version: &str) -> String {
    let bare = version.starts_with(|c: char| c.is_ascii_digit());
    if bare { format!("Version {version}") } else { version.to_owned() }
}

pub(super) fn about(about: &AboutVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let link = |id: &'static str, label: &str, link: Link| {
        let open = cx.on(UiAction::Dialogs(DialogsAction::OpenLink(link)));
        clickable_btn(id, label, BtnKind::Secondary, true, p, open)
    };
    let what = if on_mac(cx) { ON_A_MAC } else { ON_A_PC };
    let column = scroll("about-body")
        .items_center()
        .children(about.icon_svg.map(|svg| gpui::img(cached_svg_icon(svg)).size(px(ABOUT_ICON_SIZE))))
        .child(
            div()
                .w_full()
                .child(centered("Guesthouse").text_size(px(24.0)).font_weight(FontWeight::SEMIBOLD))
                .child(centered(&version_words(&about.version)).text_color(p.muted)),
        )
        .child(centered(what).line_height(px(20.0)).text_color(p.subtext))
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_center()
                .gap(px(6.0))
                .child(link("about-web", "Website", Link::Website))
                .child(link("about-issues", "Report a Problem", Link::Issues))
                .child(link("about-discord", "Discord", Link::Discord)),
        )
        .child(
            div()
                .w_full()
                .pt(px(14.0))
                .border_t_1()
                .border_color(p.rule)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .text_size(px(12.5))
                .text_color(p.muted)
                .child(centered(LICENSE))
                .child(centered(MARKS)),
        );
    sheet("dlg-about", "", 460.0, cx).child(column.mt(px(NO_GAP)))
}

/// Only the text scrolls. The plugin's name and the buttons stay in view.
pub(super) fn plugin_details(details: &PluginDetailsVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let text = Arc::clone(&details.text);
    let emit = cx.emitter();
    let copy = move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
        emit(UiAction::CopyText(text.to_string()), w, cx);
    };
    let body =
        well("plugin-details-text", p).overflow_y_scroll().child(gpui::SharedString::from(&details.text));
    let buttons = foot()
        .child(large_btn("plugin-details-copy", "Copy", BtnKind::Secondary, true, p, copy))
        .child(done("plugin-details-done", cx));
    // Wide enough for the 80 columns a license is written in.
    sheet("plugin-details", details.title, 660.0, cx)
        .child(under_title(&details.name, p))
        .child(body)
        .child(buttons)
}

/// The button that closes a sheet with nothing to answer.
fn done(id: &'static str, cx: &PageCx) -> Stateful<Div> {
    large_btn(id, "Done", BtnKind::Primary, true, cx.p, cx.on(UiAction::CloseModal))
}

/// The lines of the log to draw, and the list that keeps where they are scrolled to; `None` while
/// there are none.
fn log_lines(log: &LogVm) -> Option<(Arc<Vec<String>>, ListState)> {
    let text = log.text.as_deref().filter(|text| !text.is_empty())?;
    let (lines, changed) = LOG_CACHE.with_borrow_mut(|cache| cache.lines(log.read, text));
    let list = LOG_LIST.with_borrow(ListState::clone);
    if changed || list.item_count() != lines.len() {
        list.reset(lines.len());
    }
    Some((lines, list))
}

pub(super) fn log(log: &LogVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let shown = log_lines(log);
    // A click on a line copies it; Copy joins what is shown, on its click.
    let body: AnyElement = match &shown {
        None if log.text.is_none() => "Reading the log…".into_any_element(),
        None => "The log is empty.".into_any_element(),
        Some((lines, state)) => {
            let (lines, emit, palette) = (Arc::clone(lines), cx.emitter(), *p);
            list(state.clone(), move |ix, _, _| {
                let line = &lines[ix];
                let (copied, emit) = (line.clone(), Rc::clone(&emit));
                copy_line(("log-line", ix), line, &palette, move |_, w, cx| {
                    emit(UiAction::CopyText(copied.clone()), w, cx)
                })
                .into_any_element()
            })
            .size_full()
            .into_any_element()
        }
    };
    let report = cx.on(UiAction::OpenReport);
    let copy = shown.map(|(lines, _)| {
        let emit = cx.emitter();
        large_btn("log-copy", "Copy", BtnKind::Secondary, true, p, move |_, w, cx| {
            emit(UiAction::CopyText(lines.join("\n")), w, cx)
        })
    });
    let buttons = foot()
        .child(large_btn("log-report", "Send Report…", BtnKind::Secondary, true, p, report).mr_auto())
        .children(copy)
        .child(done("log-done", cx));
    sheet("dlg-log", "Log", 760.0, cx)
        .child(under_title(&log.path, p))
        // One height, whatever is in it, so that the sheet doesn't jump once the log is read.
        .child(well("log-text", p).h(px(LOG_HEIGHT)).child(body))
        .child(buttons)
}

pub(super) fn shortcuts(keys: &ShortcutsVm, cx: &PageCx) -> Stateful<Div> {
    let p = cx.p;
    let row = |(title, keys): &(String, String)| {
        section_block(p).py(px(6.0)).child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.0))
                .child(row_words(title, "", p).min_w_0())
                .child(chip(p).px(px(11.0)).text_color(p.subtext).child(keys.clone())),
        )
    };
    let groups = keys.groups.iter().map(|(title, rows)| section(title, p).children(rows.iter().map(row)));
    sheet("dlg-keys", "Keyboard Shortcuts", 500.0, cx).child(scroll("keys-scroll").children(groups))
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
    fn about_says_version_once() {
        assert_eq!(version_words("0.22.0"), "Version 0.22.0");
        assert_eq!(version_words("Version 0.22.0 (12)"), "Version 0.22.0 (12)");
    }

    #[test]
    fn about_svg_icon_is_cached_by_static_slice() {
        const SVG: &[u8] = b"<svg xmlns='http://www.w3.org/2000/svg' width='1' height='1'/>";
        let a = cached_svg_icon(SVG);
        let b = cached_svg_icon(SVG);
        assert!(Arc::ptr_eq(&a, &b));
    }
}
