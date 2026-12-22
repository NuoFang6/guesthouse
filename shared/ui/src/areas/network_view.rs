//! The Network and access area, drawn: the sections it puts on a machine's pages. The Network page's
//! are `network_view/connection.rs` and `forwards.rs`; the Sharing page's are `sharing.rs` for the
//! clipboard and the folders, `remote.rs` for Remote View, and here Remote Access and AI Tools. The
//! guest token and the graphics card's sharing, on other pages, are here too.

mod connection;
mod forwards;
mod remote;
mod sharing;

use super::network::{CardShareVm, EntryVm, McpVm, NetworkAction, NetworkArea, NetworkField, RemoteAccessVm};
use super::placement::CardId;
use super::rows::titled;
use super::{Cards, PageCx};
use crate::components::{
    BtnKind, DivWhenExt, Section, clickable_btn, row_words, section_block, setting_row, toggle_switch,
};
use crate::model::{TabId, UiAction};
use crate::text_input::TextFieldId;
use gpui::{AnyElement, Div, IntoElement, ParentElement, Styled, div, px};

const TOKEN_NOTE: &str = "This machine was installed before each machine had its own token. Choose the token file \
                          it was installed with.";
const MCP_LINE: &str = "Off by default. When turned on, local AI tools using ruxn-mcp can see this machine, take \
                        screenshots, and send keyboard and mouse input while it runs.";

/// What an empty field says when the machine then finds the value itself.
const AUTOMATIC: &str = "Automatic";

/// A row's text field, as wide as the Devices area's.
const FIELD_WIDTH: f32 = 220.0;

/// How dim a field is whose text can't be saved now.
const LOCKED: f32 = 0.5;

/// Adds the area's sections for `tab` to `out`, below the tab's own.
pub(crate) fn sections(tab: TabId, area: &NetworkArea, cx: &PageCx, out: &mut Cards) {
    out.put(tab, CardId::Token, || area.token.as_ref().map(|_| token(cx)));
    out.put(tab, CardId::CardShare, || area.card_share.as_deref().map(|cards| card_share(cards, cx)));
    out.put(tab, CardId::NetworkMode, || area.network.as_ref().map(|vm| connection::section(vm, cx)));
    out.put(tab, CardId::Forwards, || area.forwards.as_ref().map(|vm| forwards::section(vm, cx)));
    out.put(tab, CardId::NetworkAdvanced, || area.advanced.as_ref().map(|vm| connection::adapter(vm, cx)));
    out.put_all(tab, CardId::Sharing, || {
        area.sharing.as_ref().map(|vm| sharing::sections(vm, cx)).unwrap_or_default()
    });
    out.put_all(tab, CardId::RemoteView, || {
        area.remote_view.as_ref().map(|vm| remote::sections(vm, cx)).unwrap_or_default()
    });
    out.put(tab, CardId::RemoteAccess, || area.remote_access.as_ref().map(|vm| remote_access(vm, cx)));
    out.put(tab, CardId::Mcp, || area.mcp.as_ref().map(|vm| ai_tools(vm, cx)));
}

fn act(action: NetworkAction) -> UiAction {
    UiAction::Network(action)
}

/// Whether the window is the Mac app's, which alone fills `mac_settings`. Asked of the model, as the
/// preview shows either app's pages on any computer.
fn on_mac(cx: &PageCx) -> bool {
    cx.model.areas.dialogs.mac_settings.is_some()
}

/// What the words call the computer Guesthouse runs on.
fn host_word(cx: &PageCx) -> &'static str {
    if on_mac(cx) { "Mac" } else { "PC" }
}

fn button(id: &str, label: &str, kind: BtnKind, enabled: bool, action: UiAction, cx: &PageCx) -> AnyElement {
    clickable_btn(id.to_owned(), label, kind, enabled, cx.p, cx.on(action)).into_any_element()
}

/// Controls side by side, for a row's end.
fn side_by_side(items: impl IntoIterator<Item = AnyElement>) -> AnyElement {
    div().flex().flex_wrap().items_center().justify_end().gap(px(6.0)).children(items).into_any_element()
}

/// A row with a switch.
fn switch_row(
    [id, title, subtitle]: [&str; 3],
    on: bool,
    enabled: bool,
    action: NetworkAction,
    cx: &PageCx,
) -> Div {
    let switch = toggle_switch(id.to_owned(), on, enabled, cx.p, cx.on(act(action)));
    setting_row(title, subtitle, switch.into_any_element(), cx.p)
}

/// A row that only says something: a title and a line, or a value.
fn said(title: &str, line: &str, cx: &PageCx) -> Div {
    section_block(cx.p).child(row_words(title, line, cx.p))
}

/// A text field with an Apply button while what's typed isn't saved. `empty` is what it says with
/// nothing in it.
fn entry(
    id: &str,
    field: NetworkField,
    entry: &EntryVm,
    empty: &str,
    enabled: bool,
    cx: &PageCx,
) -> AnyElement {
    let input = cx.text_field(format!("network-{id}"), TextFieldId::Network(field), &entry.value, empty);
    let apply = entry.changed().then(|| {
        let action = act(NetworkAction::Apply(field));
        button(&format!("network-{id}-apply"), "Apply", BtnKind::Primary, enabled, action, cx)
    });
    let input = div().w(px(FIELD_WIDTH)).when(!enabled, |d| d.opacity(LOCKED)).child(input);
    side_by_side([input.into_any_element()].into_iter().chain(apply))
}

fn token(cx: &PageCx) -> Section {
    let choose =
        button("network-token", "Choose", BtnKind::Secondary, true, act(NetworkAction::ChooseToken), cx);
    titled(cx, "Guest Token", TOKEN_NOTE).child(setting_row(
        "Token",
        "None, so the app can't reach the guest",
        choose,
        cx.p,
    ))
}

fn remote_access(access: &RemoteAccessVm, cx: &PageCx) -> Section {
    let note = format!(
        "Only a port forward from this {} reaches them, whatever the network. Forward a host port to the \
         guest port each one says.",
        host_word(cx)
    );
    titled(cx, "Remote Access", &note).children(access.rows.iter().enumerate().map(|(n, service)| {
        let id = format!("network-access-{n}");
        let words = [id.as_str(), &service.name, &service.note];
        switch_row(words, service.on, service.can_toggle, NetworkAction::ToggleService(n), cx)
    }))
}

fn ai_tools(mcp: &McpVm, cx: &PageCx) -> Section {
    let words = ["network-mcp", "Allow MCP Control", MCP_LINE];
    titled(cx, "AI Tools", "").child(switch_row(words, mcp.allowed, true, NetworkAction::ToggleMcp, cx))
}

/// How each graphics card is shared: its name, the whole card's line, then each machine's.
fn card_share(cards: &[CardShareVm], cx: &PageCx) -> Section {
    titled(cx, "Sharing the Card", "").children(cards.iter().flat_map(|card| {
        let head = said(&card.name, card.note.as_deref().unwrap_or_default(), cx);
        [head].into_iter().chain(card.rows.iter().map(|(title, line)| said(title, line, cx)))
    }))
}
