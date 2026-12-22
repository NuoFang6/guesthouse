//! What only the Mac app shares: which way the clipboard, files and drags cross, the Mac's own
//! folders on a Windows drive, and that drive's letter.

use super::{place, switch_row};
use crate::areas::PageCx;
use crate::areas::network::{NetworkAction, NetworkField, SharingVm};
use crate::areas::network_view::{AUTOMATIC, act, entry};
use crate::components::{row_note, setting_row};
use gpui::{Div, IntoElement, ParentElement, Styled, div, px};
use guesthouse_clipboard_core::policy::{Switch, ToGuest};

const WRITE_WARNING: &str = "Read & Write lets Windows change and delete files. macOS may ask for access to each \
                             selected folder at startup.";
const SHUT_DOWN: &str = "Shut down Windows to change or remove access. Changes require a restart.";
const QUARANTINE_LINE: &str = "Mark files the guest writes. macOS may ask before opening programs or scripts, \
                               including your own builds.";
const DRIVE_LINE: &str =
    "A–Z or blank for automatic. Windows uses a free letter if the preferred one is taken.";

/// What crosses, and which way.
pub(super) fn clipboard_rows(sharing: &SharingVm, cx: &PageCx) -> Vec<Div> {
    let policy = sharing.clipboard_policy;
    let mode = policy.clipboard_to_guest;
    let modes = [ToGuest::Off, ToGuest::Command, ToGuest::Automatic];
    let labels = ["Off", "On Command", "Automatic"].map(String::from);
    let chosen = modes.iter().position(|each| *each == mode).unwrap_or(usize::MAX);
    let choices = cx.choices("clipboard-to-guest", &labels, chosen, true, |n| {
        act(NetworkAction::ClipboardMode(modes[n]))
    });
    let line = match mode {
        ToGuest::Off => "The guest cannot read your Mac clipboard or receive drops.",
        ToGuest::Command => "The guest sees only what you send with ⌃⌘V or the viewer menu while focused.",
        ToGuest::Automatic => {
            "While a guest window has focus, any guest app can see available formats and request the contents \
             without a paste. Older helpers require ⌃⌘V. Finder copies always require confirmation."
        }
    };
    let send = mode != ToGuest::Off && !policy.clipboard_plain_text;
    let receive = policy.clipboard_to_mac && !policy.clipboard_plain_text;
    let switches = [
        (
            Switch::ToMac,
            "Guest to Mac",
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
    ];
    let mut rows = vec![setting_row("Mac to Guest", line, choices.into_any_element(), cx.p)];
    rows.extend(switches.map(|(key, title, line, enabled)| {
        let on = key.on(policy);
        let action = NetworkAction::ClipboardSwitch(key, !on);
        // What something else keeps from crossing shows as off, whatever it is set to.
        switch_row([key.key(), title, line], on && enabled, enabled, action, cx)
    }));
    rows
}

/// Mac Folders, and what Windows may do in each while no folder of the person's own is shared.
pub(super) fn folder_rows(sharing: &SharingVm, cx: &PageCx) -> Vec<Div> {
    let Some(mac) = &sharing.mac_folders else { return Vec::new() };
    let can_change = sharing.can_edit && !sharing.has_folder;
    let line = if sharing.has_folder {
        "Clear the shared folder first to use this drive for Mac folders.".to_owned()
    } else if mac.enabled {
        format!(
            "Windows sees these folders on one drive. Its own libraries stay in place.\n{}",
            place(sharing)
        )
    } else {
        "Preview what Windows will see on one drive when you turn this on.".to_owned()
    };
    let words = ["mac-folders", "Mac Folders", &line];
    let mut rows = vec![switch_row(words, mac.enabled, can_change, NetworkAction::ToggleMacFolders, cx)];
    if sharing.has_folder {
        return rows;
    }
    rows.extend(mac.folders.iter().enumerate().map(|(index, (name, choices))| {
        let id = format!("mac-folder-{index}");
        let mode = cx.choices(&id, &choices.names, choices.chosen, can_change, |n| {
            act(NetworkAction::MacFolderMode(index, n))
        });
        setting_row(name, &format!("~/{name}"), mode.into_any_element(), cx.p)
    }));
    let note =
        if sharing.can_edit { WRITE_WARNING.to_owned() } else { format!("{WRITE_WARNING}\n{SHUT_DOWN}") };
    rows.push(row_note(&note, cx.p));
    rows
}

/// What the Mac does with files the guest writes, and the drive's letter in Windows.
pub(super) fn drive_rows(sharing: &SharingVm, cx: &PageCx) -> Vec<Div> {
    let edit = sharing.can_edit;
    let mac_on = sharing.mac_folders.as_ref().is_some_and(|folders| folders.enabled);
    let mut rows = Vec::new();
    if sharing.has_folder || mac_on {
        let words = ["mac-share-quarantine", "Quarantine Guest Files", QUARANTINE_LINE];
        rows.push(switch_row(words, sharing.quarantine, edit, NetworkAction::ToggleShareQuarantine, cx));
    }
    if let Some(drive) = &sharing.drive {
        let control = if edit {
            entry("drive", NetworkField::Drive, drive, AUTOMATIC, edit, cx)
        } else {
            let letter = if drive.saved.is_empty() { AUTOMATIC } else { &drive.saved };
            div().text_size(px(13.0)).text_color(cx.p.muted).child(letter.to_owned()).into_any_element()
        };
        rows.push(setting_row("Preferred Drive", DRIVE_LINE, control, cx.p));
    }
    rows
}
