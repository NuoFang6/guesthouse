//! Remote View, drawn: its switch, how to connect, pairing, and the paired devices, each in a
//! section of its own.

use super::{act, button, said, side_by_side, switch_row};
use crate::areas::PageCx;
use crate::areas::devices::QuestionVm;
use crate::areas::network::{
    DeviceVm, NetworkAction, PairingVm, RemoteViewAction, RemoteViewVm, remote::ConnectVm,
};
use crate::areas::rows::{explanation, question, titled};
use crate::components::{BtnKind, Section, setting_row, toggle_switch};
use crate::model::UiAction;
use gpui::{AnyElement, Div, IntoElement, ParentElement, Styled, div, px};

const CONNECT_NOTE: &str = "A device that is already paired connects to this address. To add another device, press \
                            Pair a New Device.";
const PAIRING_NOTE: &str = "Only devices you accepted here can connect. Anyone on the same network can ask to pair \
                            while pairing is open.";

fn ask(action: RemoteViewAction) -> UiAction {
    act(NetworkAction::RemoteView(action))
}

pub(super) fn sections(view: &RemoteViewVm, cx: &PageCx) -> Vec<AnyElement> {
    let allow = NetworkAction::RemoteView(RemoteViewAction::Allow(!view.allowed));
    let words = ["rv-allow", "Allow viewing from other devices", &view.headline];
    let switch =
        titled(cx, "Remote View", &view.description).child(switch_row(words, view.allowed, true, allow, cx));
    let connect = view.connect.as_ref().map(|vm| connect(vm, cx));
    let pairing =
        view.pairing.as_ref().map(|vm| titled(cx, "Pairing", PAIRING_NOTE).children(pairing_rows(vm, cx)));
    let devices = view.devices.as_ref().map(|all| devices(all, cx));
    [Some(switch), connect, pairing, devices]
        .into_iter()
        .flatten()
        .map(IntoElement::into_any_element)
        .collect()
}

fn connect(connect: &ConnectVm, cx: &PageCx) -> Section {
    let mut section = titled(cx, "Connect from remoteman", CONNECT_NOTE);
    if let Some((shown, copied)) = &connect.address {
        let copy = UiAction::CopyText(copied.clone());
        let copy = button("rv-copy", "Copy Address", BtnKind::Secondary, true, copy, cx);
        section = section.child(setting_row("Address", shown, copy, cx.p));
    } else if let Some(port) = &connect.port {
        section = section.child(said("Port", port, cx));
    }
    section.children(connect.fingerprint.as_ref().map(|print| said("Fingerprint", print, cx)))
}

fn pairing_rows(pairing: &PairingVm, cx: &PageCx) -> Vec<Div> {
    let one = |id, label, kind, enabled, action| button(id, label, kind, enabled, ask(action), cx);
    match pairing {
        PairingVm::Waiting { title, detail } => {
            let answers = side_by_side([
                one("rv-decline", "Decline", BtnKind::Secondary, true, RemoteViewAction::Decline),
                one("rv-accept", "Accept", BtnKind::Primary, true, RemoteViewAction::Accept),
            ]);
            vec![setting_row(title, detail, answers, cx.p)]
        }
        PairingVm::Open { left, steps } => {
            let stop = one("rv-stop", "Stop", BtnKind::Secondary, true, RemoteViewAction::ClosePairing);
            let steps = div().w_full().pb(px(10.0)).child(explanation(cx, steps));
            vec![setting_row("Pairing is open", left, stop, cx.p), steps]
        }
        PairingVm::Closed { text, can_open } => {
            let label = "Pair a New Device";
            let open = one("rv-open", label, BtnKind::Secondary, *can_open, RemoteViewAction::OpenPairing);
            vec![setting_row(text, "", open, cx.p)]
        }
    }
}

fn devices(all: &[DeviceVm], cx: &PageCx) -> Section {
    let section = titled(cx, "Devices that can view this machine", "");
    if all.is_empty() {
        let next = "Press Pair a New Device to add one.";
        return section.child(said("No device has been paired yet", next, cx));
    }
    section.children(all.iter().flat_map(|device| device_rows(device, cx)))
}

/// A device's row, under it the question before it is removed, and what it is allowed.
fn device_rows(device: &DeviceVm, cx: &PageCx) -> Vec<Div> {
    let key = &device.fingerprint;
    let one = |what: &str, label, kind, action| {
        button(&format!("rv-{what}-{key}"), label, kind, true, ask(action), cx)
    };
    let label = if device.expanded { "Hide" } else { "Permissions" };
    let mut controls = vec![one("expand", label, BtnKind::Secondary, RemoteViewAction::Expand(key.clone()))];
    if device.connected {
        let drop = RemoteViewAction::Disconnect(key.clone());
        controls.push(one("drop", "Disconnect", BtnKind::Secondary, drop));
    }
    if device.confirming.is_none() {
        controls.push(one("remove", "Remove", BtnKind::Danger, RemoteViewAction::AskRemove(key.clone())));
    }
    let mut rows = vec![setting_row(&device.name, &device.line, side_by_side(controls), cx.p)];
    rows.extend(device.confirming.as_ref().map(|words| remove_question(words, key, cx)));
    if device.expanded && !device.permissions.is_empty() {
        rows.push(permissions(device, cx));
    }
    rows
}

/// The question before a device is removed. The host says it in one line, the question first.
fn remove_question(words: &str, key: &str, cx: &PageCx) -> Div {
    let (title, body) = words
        .split_once("? ")
        .map_or((words.to_owned(), String::new()), |(title, body)| (format!("{title}?"), body.to_owned()));
    let vm = QuestionVm {
        id: format!("rv-remove-{key}"),
        title,
        body,
        block: None,
        confirm: Some(("Remove".to_owned(), true)),
    };
    let yes = ask(RemoteViewAction::Remove(key.to_owned()));
    question(cx, &vm, yes, ask(RemoteViewAction::CancelRemove), None)
}

/// What a device may do, a switch for each.
fn permissions(device: &DeviceVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let switches = device.permissions.iter().map(|permission| {
        let action = ask(RemoteViewAction::Permission {
            fingerprint: device.fingerprint.clone(),
            what: permission.what.clone(),
            on: !permission.on,
        });
        let id = format!("rv-allow-{}-{}", permission.what, device.fingerprint);
        div()
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(toggle_switch(id, permission.on, true, p, cx.on(action)))
            .child(div().text_size(px(13.0)).text_color(p.text).child(permission.label.clone()))
    });
    let panel = div()
        .w_full()
        .rounded(px(14.0))
        .bg(p.surface0)
        .px(px(14.0))
        .py(px(12.0))
        .flex()
        .flex_wrap()
        .gap_x(px(24.0))
        .gap_y(px(10.0))
        .children(switches);
    div().w_full().pb(px(12.0)).child(panel)
}
