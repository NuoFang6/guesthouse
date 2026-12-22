//! The Port Forwards section: the form for a new one while it is open, then the ones there are.

use super::{act, button, host_word, side_by_side};
use crate::areas::PageCx;
use crate::areas::network::{AddForwardVm, ForwardsVm, NetworkAction, NetworkField};
use crate::areas::rows::titled;
use crate::components::{BtnKind, Section, row_words, section_block, setting_row};
use crate::text_input::TextFieldId;
use gpui::{Div, IntoElement, ParentElement, Styled, div, px};

/// Room for the words a port's field shows while it is empty.
const PORT_FIELD: f32 = 116.0;

pub(super) fn section(forwards: &ForwardsVm, cx: &PageCx) -> Section {
    let edit = forwards.can_edit;
    let add = button(
        "network-forward-add",
        "Add",
        BtnKind::Secondary,
        edit && forwards.adding.is_none(),
        act(NetworkAction::StartAddingForward),
        cx,
    );
    let host = host_word(cx);
    let note = format!(
        "A program on this {host} connects to a host port, and reaches a port in the guest. Only this {host} \
         reaches it that way. Other PCs can reach the guest when its network is Bridged."
    );
    let mut section = titled(cx, "Port Forwards", &note)
        .right(add)
        .children(forwards.adding.as_ref().map(|adding| new_forward(adding, cx)));
    if forwards.rows.is_empty() && forwards.adding.is_none() {
        section = section.child(setting_row("No port forwards yet", "", div().into_any_element(), cx.p));
    }
    section.children(forwards.rows.iter().enumerate().map(|(n, (title, line))| {
        let id = format!("network-forward-remove-{n}");
        let remove =
            button(&id, "Remove", BtnKind::Secondary, edit, act(NetworkAction::RemoveForward(n)), cx);
        setting_row(title, line, remove, cx.p)
    }))
}

/// The forward being added: what it does, or what is wrong with what is typed, then its fields.
fn new_forward(adding: &AddForwardVm, cx: &PageCx) -> Div {
    let protocols = cx.choices("network-forward-protocol", &adding.protocols, adding.protocol, true, |n| {
        act(NetworkAction::ChooseProtocol(n))
    });
    let port = |id: &str, field, value: &str, placeholder: &str| {
        let id = format!("network-forward-{id}");
        div().w(px(PORT_FIELD)).child(cx.text_field(id, TextFieldId::Network(field), value, placeholder))
    };
    let answer = |id, label, kind, enabled, action| button(id, label, kind, enabled, act(action), cx);
    let answers = [
        answer(
            "network-forward-cancel",
            "Cancel",
            BtnKind::Secondary,
            true,
            NetworkAction::CancelAddingForward,
        ),
        answer("network-forward-confirm", "Add", BtnKind::Primary, adding.can_add, NetworkAction::AddForward),
    ];
    let fields = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.0))
        .child(protocols)
        .child(port("host", NetworkField::ForwardHost, &adding.host, "Host Port"))
        .child(port("guest", NetworkField::ForwardGuest, &adding.guest, "Guest Port"))
        .child(div().ml_auto().child(side_by_side(answers)));
    section_block(cx.p).child(row_words("Add a Port Forward", &adding.message, cx.p)).child(fields)
}
