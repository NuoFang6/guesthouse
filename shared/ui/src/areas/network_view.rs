//! The Network and access area, drawn: the cards it puts on a machine's tabs, where GTK has them.

mod remote;

use super::network::{
    BridgeVm, CardShareVm, EntryVm, ForwardsVm, McpVm, NetworkAction, NetworkAdvancedVm, NetworkArea,
    NetworkField, NetworkVm, RemoteAccessVm, SharingVm,
};
use super::placement::CardId;
use super::{Cards, PageCx};
use crate::components::{
    BtnKind, card, card_header, clickable_btn, setting_block, setting_row, toggle_switch,
};
use crate::model::{TabId, UiAction};
use crate::text_input::TextFieldId;
use gpui::{AnyElement, Div, FontWeight, IntoElement, ParentElement, Styled, div, px};

const VM_MUST_BE_OFF: &str = "The VM must be off to change these.";
const THROUGH_NOTE: &str = "Such as a VPN's interface";
const DNS_NOTE: &str = "Leave it empty, and the machine finds one at each start.";
const PASST_TITLE: &str = "Newer NAT Engine";
const FORWARDS_HELP: &str = "A program on this PC connects to a host port, and reaches a port in the guest. Only \
                             this PC reaches it that way. Other PCs can reach the guest when its network is Bridged.";
const ACCESS_NOTE: &str = "Only a port forward from this PC reaches them, whatever the network. Forward a host port \
                           to the guest port each one says.";
const TOKEN_NOTE: &str = "This machine was installed before each machine had its own token. Choose the token file \
                          it was installed with.";
const VIRTIOFS_NOTE: &str = "The Linux guest needs the updated guesthouse-share.service.";
const PROJECT_WARNING: &str = "Turning this on reveals all hidden files and folders, including .env secrets \
    and .git. With write access, the guest can change Git configuration and hooks that may run code on your Mac.";
const MCP_NOTE: &str = "Off by default. When turned on, local AI tools using ruxn-mcp can see this machine, take \
                        screenshots, and send keyboard and mouse input while it runs.";
const FIELD_WIDTH: f32 = 220.0;

/// Adds the area's cards for `tab` to `out`, below the tab's own.
pub(crate) fn sections(tab: TabId, area: &NetworkArea, cx: &PageCx, out: &mut Cards) {
    out.put(tab, CardId::Token, || area.token.as_ref().map(|_| token(cx)));
    out.put(tab, CardId::CardShare, || area.card_share.as_deref().map(|cards| card_share(cards, cx)));
    out.put(tab, CardId::NetworkMode, || area.network.as_ref().map(|network| network_card(network, cx)));
    out.put(tab, CardId::Forwards, || area.forwards.as_ref().map(|forwards| forwards_card(forwards, cx)));
    out.put(tab, CardId::NetworkAdvanced, || {
        area.advanced.as_ref().map(|advanced| advanced_card(advanced, cx))
    });
    out.put(tab, CardId::Sharing, || area.sharing.as_ref().map(|sharing| sharing_card(sharing, cx)));
    out.put(tab, CardId::RemoteView, || area.remote_view.as_ref().map(|view| remote::card(view, cx)));
    out.put(tab, CardId::RemoteAccess, || {
        area.remote_access.as_ref().map(|access| remote_access(access, cx))
    });
    out.put(tab, CardId::Mcp, || area.mcp.as_ref().map(|mcp| mcp_card(mcp, cx)));
}

fn act(action: NetworkAction) -> UiAction {
    UiAction::Network(action)
}

/// A line of small muted text, as GTK's group descriptions and notes.
pub(super) fn note(text: &str, cx: &PageCx) -> Div {
    div().text_size(px(11.5)).text_color(cx.p.subtext).child(text.to_owned())
}

pub(super) fn button(
    id: &str,
    label: &str,
    kind: BtnKind,
    enabled: bool,
    action: UiAction,
    cx: &PageCx,
) -> AnyElement {
    clickable_btn(id.to_owned(), label, kind, enabled, cx.p, cx.on(action)).into_any_element()
}

pub(super) fn switch(id: &str, on: bool, enabled: bool, action: UiAction, cx: &PageCx) -> AnyElement {
    toggle_switch(id.to_owned(), on, enabled, cx.p, cx.on(action)).into_any_element()
}

/// A card with its title, and GTK's group description under it when there is one.
pub(super) fn group(title: &str, description: Option<&str>, cx: &PageCx) -> Div {
    card(cx.p).child(heading(card_header(title, None, cx.p), description, cx))
}

/// A card's header with GTK's group description just under it.
fn heading(header: Div, description: Option<&str>, cx: &PageCx) -> Div {
    div().flex().flex_col().gap(px(2.0)).child(header).children(description.map(|text| note(text, cx)))
}

/// A text field with an Apply button while what's typed isn't saved.
fn entry(id: &str, field: NetworkField, entry: &EntryVm, enabled: bool, cx: &PageCx) -> AnyElement {
    let input = cx.text_field(format!("network-{id}"), TextFieldId::Network(field), &entry.value, "");
    div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(div().w(px(FIELD_WIDTH)).child(input))
        .children(entry.changed().then(|| {
            button(
                &format!("network-{id}-apply"),
                "Apply",
                BtnKind::Primary,
                enabled,
                act(NetworkAction::Apply(field)),
                cx,
            )
        }))
        .into_any_element()
}

fn token(cx: &PageCx) -> Div {
    let choose =
        button("network-token", "Choose", BtnKind::Secondary, true, act(NetworkAction::ChooseToken), cx);
    group("Guest Token", None, cx)
        .child(setting_row("Token", "None, so the app can't reach the guest", choose, cx.p))
        .child(note(TOKEN_NOTE, cx))
}

fn network_card(network: &NetworkVm, cx: &PageCx) -> Div {
    let edit = network.can_edit;
    let modes =
        cx.choices("network-mode", &network.modes, network.mode, edit, |n| act(NetworkAction::ChooseMode(n)));
    let mut card = group("Network", network.note.as_deref(), cx)
        .child(setting_row("Mode", &network.mode_short, modes.into_any_element(), cx.p))
        // GTK has the rest of what the mode means behind an info button.
        .children((!network.mode_long.is_empty()).then(|| note(&network.mode_long, cx)));
    if let Some(mtu) = &network.large_mtu {
        let toggle = switch(
            "network-large-mtu",
            mtu.on,
            mtu.unavailable.is_none(),
            act(NetworkAction::ToggleLargeMtu),
            cx,
        );
        card = card.child(setting_row("Large MTU", "32,768 bytes on the link to QEMU. Takes effect at the next start.", toggle, cx.p))
            .child(note("Guest apps such as WireGuard that size UDP packets to the link may lose packets on other networks.", cx));
        if let Some(reason) = &mtu.unavailable {
            card = card.child(note(reason, cx));
        }
    }
    if let Some(through) = &network.through {
        let names = cx.choices("network-through", &through.names, through.chosen, edit, |n| {
            act(NetworkAction::ChooseThrough(n))
        });
        card = card.child(setting_block(
            "Send Traffic Only Through",
            THROUGH_NOTE,
            names.into_any_element(),
            cx.p,
        ));
    }
    if let Some(dns) = &network.dns {
        card = card.child(setting_row(
            "DNS Server",
            DNS_NOTE,
            entry("dns", NetworkField::Dns, dns, edit, cx),
            cx.p,
        ));
    }
    if let Some(bridge) = &network.bridge {
        card = bridge_rows(card, bridge, edit, cx);
    }
    card
}

fn bridge_rows(card: Div, bridge: &BridgeVm, edit: bool, cx: &PageCx) -> Div {
    let name = entry("bridge", NetworkField::Bridge, &bridge.name, edit, cx);
    let help = bridge.help.as_ref();
    let show = help.map(|help| {
        let label = if help.open { "Hide" } else { "Show What to Do" };
        button("network-bridge-help", label, BtnKind::Secondary, true, act(NetworkAction::BridgeHelp), cx)
    });
    let card = card.child(setting_row("Bridge", "", name, cx.p)).child(setting_row(
        "Bridge Status",
        &bridge.status,
        show.unwrap_or_else(|| div().into_any_element()),
        cx.p,
    ));
    let Some(help) = help.filter(|help| help.open) else { return card };
    // GTK says this in a dialog, "One Step Needs Root"; here it opens under the row.
    let mut steps = div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(12.0))
        .rounded(px(8.0))
        .bg(cx.p.surface0)
        .child(
            div()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.p.text)
                .child("One Step Needs Root"),
        )
        .child(note(&format!("{} This page sees it as soon as it is done.", help.body), cx));
    if let Some(commands) = &help.commands {
        let copy = button(
            "network-bridge-copy",
            "Copy",
            BtnKind::Secondary,
            true,
            UiAction::CopyText(commands.clone()),
            cx,
        );
        steps = steps.child(
            div()
                .flex()
                .items_start()
                .justify_between()
                .gap(px(12.0))
                .child(div().text_size(px(12.0)).text_color(cx.p.text).child(commands.clone()))
                .child(copy),
        );
    }
    card.child(steps)
}

fn forwards_card(forwards: &ForwardsVm, cx: &PageCx) -> Div {
    let edit = forwards.can_edit;
    let add = button(
        "network-forward-add",
        "Add",
        BtnKind::Secondary,
        edit && forwards.adding.is_none(),
        act(NetworkAction::StartAddingForward),
        cx,
    );
    let header = div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .child(card_header("Port Forwards", None, cx.p))
        .child(add);
    let mut card =
        card(cx.p).child(heading(header, Some("From this PC only"), cx)).child(note(FORWARDS_HELP, cx));
    for (n, (title, line)) in forwards.rows.iter().enumerate() {
        let remove = button(
            &format!("network-forward-remove-{n}"),
            "Remove",
            BtnKind::Ghost,
            edit,
            act(NetworkAction::RemoveForward(n)),
            cx,
        );
        card = card.child(setting_row(title, line, remove, cx.p));
    }
    let Some(adding) = &forwards.adding else { return card };
    let protocols = cx.choices("network-forward-protocol", &adding.protocols, adding.protocol, true, |n| {
        act(NetworkAction::ChooseProtocol(n))
    });
    let field = |id: &str, field, value: &str, placeholder: &str| {
        div().w(px(120.0)).child(cx.text_field(
            format!("network-forward-{id}"),
            TextFieldId::Network(field),
            value,
            placeholder,
        ))
    };
    let buttons = div()
        .flex()
        .gap(px(6.0))
        .child(button(
            "network-forward-cancel",
            "Cancel",
            BtnKind::Secondary,
            true,
            act(NetworkAction::CancelAddingForward),
            cx,
        ))
        .child(button(
            "network-forward-confirm",
            "Add",
            BtnKind::Primary,
            adding.can_add,
            act(NetworkAction::AddForward),
            cx,
        ));
    card.child(
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pt(px(8.0))
            .border_t_1()
            .border_color(cx.p.border)
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.p.text)
                    .child("Add a Port Forward"),
            )
            .child(note(&adding.message, cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(protocols)
                    .child(field("host", NetworkField::ForwardHost, &adding.host, "Host Port"))
                    .child(field("guest", NetworkField::ForwardGuest, &adding.guest, "Guest Port"))
                    .child(buttons),
            ),
    )
}

fn remote_access(access: &RemoteAccessVm, cx: &PageCx) -> Div {
    let mut card = group("Remote Access", Some("Through a port forward"), cx).child(note(ACCESS_NOTE, cx));
    for (n, row) in access.rows.iter().enumerate() {
        let toggle = switch(
            &format!("network-access-{n}"),
            row.on,
            row.can_toggle,
            act(NetworkAction::ToggleService(n)),
            cx,
        );
        card = card.child(setting_row(&row.name, &row.note, toggle, cx.p));
    }
    card
}

#[cfg(target_os = "macos")]
fn clipboard_rows(mut card: Div, sharing: &SharingVm, cx: &PageCx) -> Div {
    use guesthouse_clipboard_core::policy::{Switch, ToGuest};
    let p = sharing.clipboard_policy;
    let mode = p.clipboard_to_guest;
    let mut choices = div().flex().flex_wrap().gap(px(6.0));
    for (value, label) in
        [(ToGuest::Off, "Off"), (ToGuest::Command, "On Command"), (ToGuest::Automatic, "Automatic")]
    {
        let kind = if value == mode { BtnKind::Primary } else { BtnKind::Secondary };
        choices = choices.child(button(
            &format!("clipboard-{}", value.name()),
            label,
            kind,
            true,
            act(NetworkAction::ClipboardMode(value)),
            cx,
        ));
    }
    let summary = match mode {
        ToGuest::Off => "The guest cannot read your Mac clipboard or receive drops.",
        ToGuest::Command => "The guest sees only what you send with ⌃⌘V or the viewer menu while focused.",
        ToGuest::Automatic => {
            "While a guest window has focus, any guest app can see available formats and request the contents without a paste."
        }
    };
    card =
        card.child(setting_row("Mac → Guest", "", choices.into_any_element(), cx.p)).child(note(summary, cx));
    if mode == ToGuest::Automatic {
        card = card.child(note("Older helpers require ⌃⌘V. Finder copies always require confirmation.", cx));
    }
    let send = mode != ToGuest::Off && !p.clipboard_plain_text;
    let receive = p.clipboard_to_mac && !p.clipboard_plain_text;
    for (key, title, detail, enabled) in [
        (
            Switch::ToMac,
            "Guest → Mac",
            "Guest copies can replace your Mac clipboard while a guest window has focus.",
            true,
        ),
        (
            Switch::PlainText,
            "Plain Text Only",
            "Only text crosses, without formatting, images, files or drags.",
            true,
        ),
        (
            Switch::FilesToGuest,
            "Copy Files to Guest",
            "The guest receives Finder items only after you confirm.",
            send,
        ),
        (
            Switch::FilesToMac,
            "Copy Files to Mac",
            "The guest can put file copies on your Mac clipboard.",
            receive,
        ),
        (Switch::DragToGuest, "Drag to Guest", "The guest receives files you drop into its window.", send),
        (Switch::DragToMac, "Drag to Mac", "You can drag guest files out to Finder.", receive),
    ] {
        let on = key.on(p);
        let toggle =
            switch(key.key(), on && enabled, enabled, act(NetworkAction::ClipboardSwitch(key, !on)), cx);
        card = card.child(setting_row(title, detail, toggle, cx.p));
    }
    card
}

fn sharing_card(sharing: &SharingVm, cx: &PageCx) -> Div {
    let mut card = group("Sharing", None, cx);
    if let Some(on) = sharing.clipboard {
        let toggle = switch("network-clipboard", on, true, act(NetworkAction::ToggleClipboard), cx);
        let description = if cfg!(target_os = "macos") {
            "By default, guest apps can request Mac copies whenever this machine has focus."
        } else {
            "Copied text, both ways"
        };
        card = card.child(setting_row("Clipboard", description, toggle, cx.p));
        #[cfg(target_os = "macos")]
        {
            card = clipboard_rows(card, sharing, cx);
        }
    }
    if let Some(on) = sharing.drag_files {
        let toggle = switch("network-drag-files", on, true, act(NetworkAction::ToggleDragFiles), cx);
        card = card.child(setting_row("Drag Files", "Both ways, as copies", toggle, cx.p));
    }
    let edit = sharing.can_edit;
    #[cfg(target_os = "macos")]
    let mac_on = sharing.mac_folders.as_ref().is_some_and(|f| f.enabled);
    #[cfg(not(target_os = "macos"))]
    let mac_on = false;
    #[cfg(target_os = "macos")]
    if let Some(mac) = &sharing.mac_folders {
        let can_change = edit && !sharing.has_folder;
        let toggle = switch("mac-folders", mac.enabled, can_change, act(NetworkAction::ToggleMacFolders), cx);
        let detail = if sharing.has_folder {
            "Clear the shared folder first to use this drive for Mac folders."
        } else if mac.enabled {
            "Windows sees these folders on one drive. Its own libraries stay in place."
        } else {
            "Preview what Windows will see on one drive when you turn this on."
        };
        card = card.child(setting_row("Mac Folders", detail, toggle, cx.p));
        if !sharing.has_folder {
            for (index, (name, choices)) in mac.folders.iter().enumerate() {
                let mode = cx.choices(
                    &format!("mac-folder-{index}"),
                    &choices.names,
                    choices.chosen,
                    can_change,
                    |n| act(NetworkAction::MacFolderMode(index, n)),
                );
                card = card.child(setting_row(name, &format!("~/{name}"), mode.into_any_element(), cx.p));
            }
            card = card.child(note("Read & Write lets Windows change and delete files. macOS may ask for access to each selected folder at startup.",cx));
            if !edit {
                card = card.child(note(
                    "Shut down Windows to change or remove access. Changes require a restart.",
                    cx,
                ));
            }
        }
    }
    let buttons = div()
        .flex()
        .gap(px(6.0))
        .child(button(
            "network-folder-choose",
            "Choose",
            BtnKind::Secondary,
            edit,
            act(NetworkAction::ChooseFolder),
            cx,
        ))
        .children(sharing.has_folder.then(|| {
            button(
                "network-folder-clear",
                "Clear",
                BtnKind::Secondary,
                edit,
                act(NetworkAction::ClearFolder),
                cx,
            )
        }));
    if !mac_on && !sharing.folder.is_empty() {
        card = card.child(setting_row("Shared Folder", &sharing.folder, buttons.into_any_element(), cx.p));
    }
    if sharing.has_folder || mac_on {
        card = card.child(note(&format!("The guest sees it {}.", sharing.folder_place), cx));
    }
    #[cfg(target_os = "macos")]
    if sharing.has_folder || mac_on {
        let toggle = switch(
            "mac-share-quarantine",
            sharing.quarantine,
            edit,
            act(NetworkAction::ToggleShareQuarantine),
            cx,
        );
        card = card.child(setting_row(
            "Quarantine Guest Files",
            "Mark files the guest writes. macOS may ask before opening programs or scripts, including your own builds.",
            toggle,
            cx.p,
        ));
    }
    #[cfg(target_os = "macos")]
    if let Some(drive) = &sharing.drive {
        let control = if edit {
            entry("drive", NetworkField::Drive, drive, edit, cx)
        } else {
            note(if drive.saved.is_empty() { "Automatic" } else { &drive.saved }, cx).into_any_element()
        };
        card = card.child(setting_row(
            "Preferred Drive",
            "A–Z or blank for automatic. Windows uses a free letter if the preferred one is taken.",
            control,
            cx.p,
        ));
    }
    if sharing.has_folder {
        let virtiofs = sharing.virtiofs.as_ref().filter(|v| v.on);
        let toggle =
            switch("network-read-only", sharing.read_only, edit, act(NetworkAction::ToggleReadOnly), cx);
        let line = if virtiofs.is_some_and(|v| v.project_files == Some(true)) {
            if sharing.read_only {
                "Turn off to let the guest change and delete project files on your Mac."
            } else {
                "The guest can change and delete project files on your Mac."
            }
        } else if virtiofs.is_some() && sharing.read_only {
            "Turn off to let all guest users change and delete files in this folder."
        } else if virtiofs.is_some() {
            "All guest users can change and delete files in this folder."
        } else if sharing.read_only {
            "The guest can read the files in this folder."
        } else {
            "The guest can change and delete files in this folder."
        };
        card = card.child(setting_row("Read Only", line, toggle, cx.p));
    }
    if let Some(virtiofs) = &sharing.virtiofs {
        let toggle = switch(
            "network-virtiofs",
            virtiofs.on,
            virtiofs.can_toggle,
            act(NetworkAction::ToggleVirtioFs),
            cx,
        );
        let line = if virtiofs.on
            && virtiofs.can_toggle
            && (!sharing.read_only || virtiofs.project_files == Some(true))
        {
            "Choosing a folder or returning to 9p turns Read Only on and Project Files off."
        } else if virtiofs.can_toggle {
            "Applies on the next boot."
        } else if virtiofs.on {
            "Shut down the machine to change the shared folder transport."
        } else {
            "Shut down the VM and turn on Read Only to enable VirtIO-FS."
        };
        card = card
            .child(setting_row("VirtIO-FS (Experimental)", line, toggle, cx.p))
            .child(note(VIRTIOFS_NOTE, cx));
        if let Some(on) = virtiofs.project_files {
            let toggle =
                switch("network-project-files", on, edit, act(NetworkAction::ToggleProjectFiles), cx);
            let line = if edit {
                "Linux sees UID 1000 as owner. It can change guest permissions and file times. Mac permissions stay the same."
            } else {
                "Shut down the machine to change Project Files."
            };
            card = card
                .child(setting_row("Project Files", line, toggle, cx.p))
                .child(note(PROJECT_WARNING, cx).text_color(cx.p.red).font_weight(FontWeight::MEDIUM));
        }
    }
    card
}

fn mcp_card(mcp: &McpVm, cx: &PageCx) -> Div {
    let toggle = switch("network-mcp", mcp.allowed, true, act(NetworkAction::ToggleMcp), cx);
    let line = "Lets a local MCP client capture frames and send input to this machine";
    group("AI / MCP", None, cx)
        .child(setting_row("Allow MCP control", line, toggle, cx.p))
        .child(note(MCP_NOTE, cx))
}

fn advanced_card(advanced: &NetworkAdvancedVm, cx: &PageCx) -> Div {
    let edit = advanced.can_edit;
    let mut card =
        group("Network Adapter", advanced.note.as_deref().or((!edit).then_some(VM_MUST_BE_OFF)), cx);
    if let Some(passt) = &advanced.passt {
        let toggle = switch("network-passt", passt.on, passt.can_toggle, act(NetworkAction::TogglePasst), cx);
        card = card.child(setting_row(PASST_TITLE, &passt.subtitle, toggle, cx.p));
    }
    let new = button("network-mac-new", "New", BtnKind::Secondary, edit, act(NetworkAction::NewMac), cx);
    let mac = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .child(entry("mac", NetworkField::Mac, &advanced.mac, edit, cx))
        .child(new);
    card.child(setting_row("MAC Address", "", mac.into_any_element(), cx.p))
}

fn card_share(cards: &[CardShareVm], cx: &PageCx) -> Div {
    let mut out = group("Sharing the Card", None, cx);
    for shown in cards {
        let mut block = div()
            .flex()
            .flex_col()
            .child(
                div()
                    .pt(px(4.0))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.p.text)
                    .child(shown.name.clone()),
            )
            .children(shown.note.as_deref().map(|text| note(text, cx)));
        for (title, line) in &shown.rows {
            block = block.child(setting_row(title, line, div().into_any_element(), cx.p));
        }
        out = out.child(block);
    }
    out
}
