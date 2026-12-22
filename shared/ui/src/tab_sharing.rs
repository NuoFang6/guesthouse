//! The Windows app's Sharing page: Remote View, which shows the machine on other devices, the devices
//! paired for it with what each may do, and what local AI tools may do.

use crate::areas::PageCx;
use crate::components::{
    BtnKind, Section, chip, clickable_btn, notice_banner, row_words, section, section_block, setting_row,
    toggle_switch,
};
use crate::model::{MachineVm, RemoteDeviceVm, SharingVm, UiAction};
use crate::tabs::page_column;
use crate::theme::monospace_family;
use gpui::{AnyElement, Div, FontWeight, IntoElement, ParentElement, SharedString, Styled, div, px};

/// The code two people compare when a device is paired.
const CODE_TEXT: f32 = 22.0;

/// Draws the Sharing page.
pub(crate) fn render_sharing(m: &MachineVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let sh = &m.sharing;
    let devices = (!sh.rv_devices.is_empty()).then(|| {
        let rows = sh.rv_devices.iter().enumerate();
        section("Paired Devices", p)
            .note("What each device may do while it views this machine.")
            .children(rows.map(|(n, device)| device_row(n, device, cx)))
    });
    page_column().child(remote_view(m, cx)).children(devices).child(ai_tools(m, cx))
}

fn copy(id: &'static str, label: &str, text: &str, cx: &PageCx) -> AnyElement {
    let p = cx.p;
    let copy = cx.on(UiAction::CopyText(text.to_owned()));
    clickable_btn(id, label, BtnKind::Secondary, true, p, copy).into_any_element()
}

fn remote_view(m: &MachineVm, cx: &PageCx) -> Section {
    let p = cx.p;
    let sh = &m.sharing;
    let allow = toggle_switch(
        "sh-rv-toggle",
        sh.rv_enabled,
        sh.rv_toggle_enabled,
        p,
        cx.on(UiAction::ToggleRemoteView(m.name.clone())),
    );
    // Under the switch, as they are about it: why it was refused, who has the screen, what waits.
    let notes: Vec<Div> = [&sh.rv_note, &sh.rv_viewer_note, &sh.rv_held_note]
        .into_iter()
        .flatten()
        .map(|note| notice_banner(note, false, p))
        .collect();
    let address = sh.rv_address.as_ref().map(|address| {
        setting_row("Connection Address", address, copy("sh-copy-addr", "Copy", address, cx), p)
    });
    let fingerprint = sh
        .rv_fingerprint
        .as_ref()
        .map(|print| setting_row("Host Fingerprint", print, copy("sh-copy-fp", "Copy", print, cx), p));
    section("Remote View", p)
        .note(&sh.rv_status)
        .child(setting_row(
            "Allow Remote View Connections",
            "Streams this machine's screen to paired devices on your network.",
            allow.into_any_element(),
            p,
        ))
        .children((!notes.is_empty()).then(|| section_block(p).children(notes)))
        .children(pairing(sh, &m.name, cx))
        .children(address)
        .children(fingerprint)
}

/// Where pairing stands: a device that waits for an answer, pairing that is open, or what opens it.
fn pairing(sh: &SharingVm, machine: &str, cx: &PageCx) -> Option<Div> {
    let p = cx.p;
    let status = sh.rv_pairing_status.as_deref();
    let button = |id, label, kind, enabled, action| clickable_btn(id, label, kind, enabled, p, cx.on(action));
    if let Some((device, code)) = &sh.rv_pending_device {
        let answers = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(px(6.0))
            .child(
                div()
                    .mr(px(10.0))
                    .text_size(px(CODE_TEXT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.accent)
                    .child(code.clone()),
            )
            .child(button("sh-rv-decline", "Decline", BtnKind::Danger, true, UiAction::DeclineRemotePairing))
            .child(button("sh-rv-accept", "Accept", BtnKind::Primary, true, UiAction::AcceptRemotePairing));
        let check = "Check that this code matches the one shown on the device before you accept.";
        let about = status.map_or(check.to_owned(), |left| format!("{check} {left}."));
        return Some(setting_row(&format!("{device} Wants to Pair"), &about, answers.into_any_element(), p));
    }
    if sh.rv_pairing_open {
        let stop =
            button("sh-rv-stop-pair", "Stop Pairing", BtnKind::Secondary, true, UiAction::StopRemotePairing);
        let about = status.unwrap_or("Enter the PIN on the viewing device.");
        return Some(setting_row("Pairing Is Open", about, stop.into_any_element(), p));
    }
    if sh.rv_enabled && sh.rv_can_open_pairing {
        let label = if sh.rv_pin_busy { "Opening…" } else { "Pair Device" };
        let ask = UiAction::RequestRemotePin(machine.to_owned());
        let open = button("sh-rv-gen-pin", label, BtnKind::Secondary, !sh.rv_pin_busy, ask);
        return Some(setting_row("Pairing", status.unwrap_or_default(), open.into_any_element(), p));
    }
    status.map(|status| section_block(p).child(row_words("Pairing", status, p)))
}

/// A paired device, and under it a switch for each thing it may do.
fn device_row(n: usize, device: &RemoteDeviceVm, cx: &PageCx) -> Div {
    let p = cx.p;
    let remove = clickable_btn(
        SharedString::from(format!("sh-dev-rm-{n}")),
        "Remove",
        BtnKind::Danger,
        true,
        p,
        cx.on(UiAction::RemoveRemoteDevice(device.fingerprint.clone())),
    );
    let head = div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(row_words(&device.name, &device.line, p).flex_1().min_w_0())
        .child(remove);
    let allowed = device.permissions.iter().enumerate().map(|(at, (what, label, now))| {
        let turn = UiAction::ToggleRemotePermission {
            fingerprint: device.fingerprint.clone(),
            what: what.clone(),
            on: !now,
        };
        let id = SharedString::from(format!("sh-dev-{n}-perm-{at}"));
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(div().text_size(px(13.0)).text_color(p.subtext).child(label.clone()))
            .child(toggle_switch(id, *now, true, p, cx.on(turn)))
    });
    section_block(p)
        .child(head)
        .child(div().w_full().flex().flex_wrap().gap_x(px(22.0)).gap_y(px(10.0)).children(allowed))
}

fn ai_tools(m: &MachineVm, cx: &PageCx) -> Section {
    let p = cx.p;
    let sh = &m.sharing;
    let allow = toggle_switch(
        "sh-mcp-toggle",
        sh.mcp_enabled,
        sh.mcp_can_toggle,
        p,
        cx.on(UiAction::ToggleMcp(m.name.clone())),
    );
    let clients = sh.mcp_clients.iter().map(|(name, found)| {
        let (words, fill, state) =
            if *found { (p.green, p.green_bg, "Detected") } else { (p.muted, p.surface0, "Not found") };
        chip(p).bg(fill).text_color(words).child(format!("{name}: {state}"))
    });
    section("AI Tools", p)
        .note("They reach the machine through the Model Context Protocol (MCP).")
        .child(setting_row("Allow MCP Control", &cx.model.host.mcp_note, allow.into_any_element(), p))
        .children((!sh.mcp_clients.is_empty()).then(|| {
            section_block(p)
                .child(row_words("Clients on This PC", "", p))
                .child(div().flex().flex_wrap().gap(px(6.0)).children(clients))
        }))
        .children((!sh.mcp_config_snippet.is_empty()).then(|| config(&sh.mcp_config_snippet, cx)))
}

/// What to put in a client's own settings so that it finds the machines: shown, and copied whole.
fn config(text: &str, cx: &PageCx) -> Div {
    let p = cx.p;
    let lines =
        text.lines().map(|line| div().child(if line.is_empty() { " ".to_owned() } else { line.to_owned() }));
    section_block(p)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(px(12.0))
                .child(row_words("Client Config", "For an MCP client's own settings.", p).flex_1().min_w_0())
                .child(copy("sh-copy-mcp", "Copy Config", text, cx)),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .rounded(px(14.0))
                .bg(p.surface0)
                .px(px(14.0))
                .py(px(10.0))
                .font_family(monospace_family())
                .text_size(px(12.0))
                .text_color(p.subtext)
                .flex()
                .flex_col()
                .children(lines),
        )
}
