//! How a machine is connected: the Connection section, with its mode and what belongs to that mode,
//! and the Network Adapter section.

use super::{AUTOMATIC, act, button, entry, side_by_side, switch_row};
use crate::areas::PageCx;
use crate::areas::devices::QuestionVm;
use crate::areas::network::{
    BridgeHelpVm, BridgeVm, LargeMtuVm, NetworkAction, NetworkAdvancedVm, NetworkField, NetworkVm,
};
use crate::areas::rows::{question, titled};
use crate::components::{BtnKind, Section, setting_block, setting_row};
use gpui::{Div, IntoElement, ParentElement, Styled, div};

const VM_MUST_BE_OFF: &str = "The VM must be off to change these.";
const MTU_LINE: &str = "32,768 bytes on the link to QEMU. Takes effect at the next start. Guest apps such as \
                        WireGuard that size UDP packets to the link may lose packets on other networks.";
const THROUGH_LINE: &str = "Such as a VPN's interface";
const DNS_LINE: &str = "Leave it empty, and the machine finds one at each start.";

pub(super) fn section(network: &NetworkVm, cx: &PageCx) -> Section {
    let edit = network.can_edit;
    let modes =
        cx.choices("network-mode", &network.modes, network.mode, edit, |n| act(NetworkAction::ChooseMode(n)));
    let mode = if network.mode_long.is_empty() {
        network.mode_short.clone()
    } else {
        format!("{}\n{}", network.mode_short, network.mode_long)
    };
    let mut section = titled(cx, "Connection", network.note.as_deref().unwrap_or_default())
        .child(setting_row("Mode", &mode, modes.into_any_element(), cx.p))
        .children(network.large_mtu.as_ref().map(|mtu| large_mtu(mtu, cx)));
    if let Some(through) = &network.through {
        let names = cx.choices("network-through", &through.names, through.chosen, edit, |n| {
            act(NetworkAction::ChooseThrough(n))
        });
        // As many as this computer has, so they go under the title, where they can wrap. In a row of
        // their own they stay as wide as they are.
        let names = div().w_full().flex().child(names);
        section = section.child(setting_block(
            "Send Traffic Only Through",
            THROUGH_LINE,
            names.into_any_element(),
            cx.p,
        ));
    }
    if let Some(dns) = &network.dns {
        let field = entry("dns", NetworkField::Dns, dns, AUTOMATIC, edit, cx);
        section = section.child(setting_row("DNS Server", DNS_LINE, field, cx.p));
    }
    section.children(network.bridge.as_ref().map(|vm| bridge(vm, edit, cx)).into_iter().flatten())
}

fn large_mtu(mtu: &LargeMtuVm, cx: &PageCx) -> Div {
    let line = match &mtu.unavailable {
        Some(why) => format!("{MTU_LINE}\n{why}"),
        None => MTU_LINE.to_owned(),
    };
    let words = ["network-large-mtu", "Large MTU", &line];
    switch_row(words, mtu.on, mtu.unavailable.is_none(), NetworkAction::ToggleLargeMtu, cx)
}

/// The bridge's name, how it is, and what to do about it while that is open.
fn bridge(bridge: &BridgeVm, edit: bool, cx: &PageCx) -> Vec<Div> {
    let name = entry("bridge", NetworkField::Bridge, &bridge.name, "", edit, cx);
    let show = bridge.help.as_ref().map_or_else(
        || div().into_any_element(),
        |help| {
            let label = if help.open { "Hide" } else { "Show What to Do" };
            let action = act(NetworkAction::BridgeHelp);
            button("network-bridge-help", label, BtnKind::Secondary, true, action, cx)
        },
    );
    let mut rows =
        vec![setting_row("Bridge", "", name, cx.p), setting_row("Bridge Status", &bridge.status, show, cx.p)];
    rows.extend(bridge.help.as_ref().filter(|help| help.open).map(|help| bridge_steps(help, cx)));
    rows
}

/// What to do about the bridge, with the commands that do it. Its Close is the row's Hide.
fn bridge_steps(help: &BridgeHelpVm, cx: &PageCx) -> Div {
    let vm = QuestionVm {
        id: "network-bridge".to_owned(),
        title: "One Step Needs Root".to_owned(),
        body: format!("{} This page sees it as soon as it is done.", help.body),
        block: help.commands.clone(),
        confirm: None,
    };
    let close = act(NetworkAction::BridgeHelp);
    question(cx, &vm, close.clone(), close, None)
}

/// The machine's network card: what carries its traffic, and its address.
pub(super) fn adapter(advanced: &NetworkAdvancedVm, cx: &PageCx) -> Section {
    let edit = advanced.can_edit;
    let note = advanced.note.as_deref().or((!edit).then_some(VM_MUST_BE_OFF));
    let mut section = titled(cx, "Network Adapter", note.unwrap_or_default());
    if let Some(passt) = &advanced.passt {
        let words = ["network-passt", "Newer NAT Engine", &passt.subtitle];
        section =
            section.child(switch_row(words, passt.on, passt.can_toggle, NetworkAction::TogglePasst, cx));
    }
    let new = button("network-mac-new", "New", BtnKind::Secondary, edit, act(NetworkAction::NewMac), cx);
    let mac = side_by_side([entry("mac", NetworkField::Mac, &advanced.mac, "", edit, cx), new]);
    section.child(setting_row("MAC Address", "", mac, cx.p))
}
